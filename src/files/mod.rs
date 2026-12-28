pub mod info;
pub mod picture;
pub mod table;

use crate::{
    config::{Session, Settings, TextRules},
    job::{Job, Metered},
    model::{Mode, Side, Stamp, extension, format_size},
    storage::{FileRef, Hub},
    text::{self, Alignment, Document, MAX_TEXT},
};
use anyhow::{Context, Result, bail, ensure};
use picture::Pictures;
use quick_xml::{Reader, events::Event};
use std::{
    io::{Cursor, Read},
    sync::Arc,
};
use table::{Book, Grid};

#[derive(Clone, Default)]
pub struct Source {
    pub file: Option<FileRef>,
    pub stamp: Option<Stamp>,
    pub converted: bool,
}
impl Source {
    pub fn path(&self) -> String {
        self.file.as_ref().map(FileRef::path).unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct TextPair {
    pub docs: [Document; 2],
    pub diff: Alignment,
    pub base: Option<Document>,
}

impl TextPair {
    pub fn new(docs: [Document; 2], base: Option<Document>, rules: &TextRules) -> Result<Self> {
        let diff = Alignment::diff(&docs, rules)?;
        Ok(Self { docs, diff, base })
    }
    pub fn with_edit(&self, side: Side, doc: Document, rules: &TextRules) -> Result<Self> {
        let mut docs = self.docs.clone();
        docs[side.index()] = doc;
        Self::new(docs, self.base.clone(), rules)
    }
}

#[derive(Clone)]
struct ByteChange {
    side: Side,
    at: usize,
    before: Vec<u8>,
    after: Vec<u8>,
}

#[derive(Clone)]
pub struct HexPair {
    pub bytes: [Arc<Vec<u8>>; 2],
    pub different: Vec<usize>,
    undo: Vec<ByteChange>,
    redo: Vec<ByteChange>,
}

impl HexPair {
    pub fn new(bytes: [Vec<u8>; 2]) -> Self {
        let mut pair = Self { bytes: bytes.map(Arc::new), different: vec![], undo: vec![], redo: vec![] };
        pair.refresh();
        pair
    }
    pub fn row(&self, side: Side, index: usize) -> &[u8] {
        let bytes = &self.bytes[side.index()];
        let start = (index * 16).min(bytes.len());
        &bytes[start..(start + 16).min(bytes.len())]
    }
    pub fn len(&self) -> usize {
        self.bytes[0].len().max(self.bytes[1].len()).div_ceil(16)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn refresh(&mut self) {
        self.different =
            (0..self.len()).filter(|&i| self.row(Side::Left, i) != self.row(Side::Right, i)).collect();
    }
    pub fn edit(&mut self, side: Side, index: usize, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= 16, "每行最多 16 字节");
        let bytes = Arc::make_mut(&mut self.bytes[side.index()]);
        let start = index.checked_mul(16).context("位置超出范围")?;
        ensure!(start <= bytes.len(), "两行之间还有缺失的数据，请先复制前面的内容");
        let end = (start + 16).min(bytes.len());
        let before = bytes.splice(start..end, data.iter().copied()).collect();
        if self.undo.len() == 500 {
            self.undo.remove(0);
        }
        self.undo.push(ByteChange { side, at: start, before, after: data.to_vec() });
        self.redo.clear();
        self.refresh();
        Ok(())
    }
    pub fn history(&mut self, redo: bool) -> Result<Side> {
        let stack = if redo { &mut self.redo } else { &mut self.undo };
        let delta = stack.pop().context("没有可恢复的修改")?;
        let side = delta.side;
        let bytes = Arc::make_mut(&mut self.bytes[side.index()]);
        let (old, new) = if redo { (&delta.before, &delta.after) } else { (&delta.after, &delta.before) };
        bytes.splice(delta.at..delta.at + old.len(), new.iter().copied());
        if redo {
            self.undo.push(delta);
        } else {
            self.redo.push(delta);
        }
        self.refresh();
        Ok(side)
    }
    pub fn find(&self, side: Side, needle: &[u8], from: usize) -> Option<usize> {
        if needle.is_empty() {
            return None;
        }
        let data = &self.bytes[side.index()];
        data.get(from..)
            .and_then(|s| s.windows(needle.len()).position(|v| v == needle).map(|n| n + from))
            .or_else(|| data.windows(needle.len()).position(|v| v == needle))
    }
}

pub fn hex_text(data: &[u8]) -> String {
    data.iter().map(|v| format!("{v:02X}")).collect::<Vec<_>>().join(" ")
}
pub fn parse_hex(s: &str) -> Result<Vec<u8>> {
    let digits = s.split_whitespace().collect::<String>();
    ensure!(
        digits.len().is_multiple_of(2) && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        "请每两位填写一个字节，例如 48 65 6C 6C 6F"
    );
    (0..digits.len()).step_by(2).map(|i| Ok(u8::from_str_radix(&digits[i..i + 2], 16)?)).collect()
}

#[derive(Clone)]
pub enum Data {
    Text(TextPair),
    Hex(HexPair),
    Image(Pictures),
    Table(Grid),
    Properties(Vec<info::Property>),
}

#[derive(Clone)]
pub struct Loaded {
    pub sources: [Source; 2],
    pub data: Data,
    pub mode: Mode,
}

impl Loaded {
    pub fn open(hub: &Hub, session: &Session, settings: &Settings, job: &Job) -> Result<Self> {
        let mode = session.mode;
        let paths = &session.paths;
        job.start(0, "正在读取文件");
        let read = |side: Side| -> Result<_> {
            let path = &paths[side.index()];
            if mode == Mode::Edit && side == Side::Right
                || mode == Mode::Registry && info::live_registry(path)
                || path.is_empty() && matches!(mode, Mode::Text | Mode::Edit | Mode::Merge)
            {
                return Ok((Source::default(), vec![]));
            }
            let file = hub.file(path, settings)?;
            let stamp = file.stat()?.with_context(|| format!("{path} 不存在"))?;
            ensure!(stamp.file(), "请选择普通文件");
            if mode == Mode::Media && stamp.size > 64 * 1024 * 1024 && file.store.local_root.is_some() {
                return Ok((Source { file: Some(file), stamp: Some(stamp), converted: false }, Vec::new()));
            }
            let limit = match mode {
                Mode::Text | Mode::Merge | Mode::Edit => MAX_TEXT,
                Mode::Hex => 256 * 1024 * 1024,
                _ => 384 * 1024 * 1024,
            };
            ensure!(
                stamp.size <= limit,
                "文件超出当前查看器 {} 的限制，可使用文件夹逐字节核对",
                format_size(limit)
            );
            let mut data = Vec::with_capacity(stamp.size as usize);
            Metered::new(file.store.read(&file.key)?, job).take(stamp.size + 1).read_to_end(&mut data)?;
            ensure!(data.len() as u64 == stamp.size, "文件长度已变化，请刷新");
            file.store.checked(&file.key, Some(&stamp))?;
            Ok((Source { file: Some(file), stamp: Some(stamp), converted: false }, data))
        };
        let (a, b) = rayon::join(|| read(Side::Left), || read(Side::Right));
        let ((left, l), (right, r)) = (a.context("无法读取左侧")?, b.context("无法读取右侧")?);
        let mut sources = [left, right];
        job.check()?;
        job.start(0, "正在分析内容");
        let data = match mode {
            Mode::Text | Mode::Merge | Mode::Edit => {
                if mode == Mode::Text
                    && [&l, &r].iter().any(|bytes| bytes.starts_with(b"MZ") || bytes.starts_with(b"\x89PNG"))
                {
                    return Ok(Self { sources, data: Data::Hex(HexPair::new([l, r])), mode: Mode::Hex });
                }
                let docs = [
                    document(&paths[0], &l, &session.options.text),
                    document(&paths[1], &r, &session.options.text),
                ];
                if mode == Mode::Text
                    && docs.iter().any(|res| res.is_err())
                    && [&l, &r].iter().any(|v| v.contains(&0))
                    && paths.iter().all(|v| !converted(&extension(v)))
                {
                    return Ok(Self { sources, data: Data::Hex(HexPair::new([l, r])), mode: Mode::Hex });
                }
                let [a, b] = docs;
                let (left, c0) = a?;
                let (mut right, c1) = b?;
                sources[0].converted = c0;
                sources[1].converted = c1;
                if matches!(extension(&paths[1]).as_str(), "patch" | "diff") && !left.text.is_empty() {
                    right = left.with_text(text::apply_patch(&left.text, &right.text)?);
                    sources[1].converted = true;
                }
                let base = if mode == Mode::Merge && !session.base.is_empty() {
                    let bytes = hub.file(&session.base, settings)?.read(MAX_TEXT)?;
                    Some(document(&session.base, &bytes, &session.options.text)?.0)
                } else {
                    None
                };
                let pair = if mode == Mode::Edit {
                    TextPair { docs: [left, right], diff: Alignment::default(), base: None }
                } else {
                    TextPair::new([left, right], base, &session.options.text)?
                };
                Data::Text(pair)
            }
            Mode::Hex => Data::Hex(HexPair::new([l, r])),
            Mode::Image => Data::Image(Pictures::parse([&l, &r])?),
            Mode::Table => {
                let (a, b) = rayon::join(|| Book::parse(&paths[0], &l), || Book::parse(&paths[1], &r));
                Data::Table(Grid::new([a?, b?])?)
            }
            Mode::Media => {
                let (a, b) = rayon::join(
                    || info::media_properties(&sources[0], l),
                    || info::media_properties(&sources[1], r),
                );
                Data::Properties(info::align([
                    a.context("无法读取左侧媒体")?,
                    b.context("无法读取右侧媒体")?,
                ]))
            }
            Mode::Version | Mode::Registry => {
                let props = |s: usize, bytes: &[u8]| {
                    if mode == Mode::Registry && info::live_registry(&paths[s]) {
                        info::registry(&paths[s])
                    } else {
                        info::properties(mode, bytes, sources[s].stamp.as_ref().context("请先选择文件")?)
                    }
                };
                let (a, b) = rayon::join(|| props(0, &l), || props(1, &r));
                Data::Properties(info::align([a?, b?]))
            }
            _ => bail!("请先选择文件比较方式"),
        };
        job.check()?;
        Ok(Self { sources, data, mode })
    }
}

pub fn check_archive(bytes: &[u8]) -> Result<()> {
    let archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    ensure!(archive.len() <= 50_000, "文档内的文件数量过多");
    let mut size = 0u64;
    for i in 0..archive.len() {
        let item = archive.by_index_data(i)?;
        size = size.saturating_add(item.size());
        ensure!(size <= 384 * 1024 * 1024, "文档解压后过大");
    }
    Ok(())
}

fn converted(ext: &str) -> bool {
    matches!(ext, "pdf" | "docx" | "docm" | "odt" | "rtf" | "pptx")
}

fn document(name: &str, bytes: &[u8], rules: &TextRules) -> Result<(Document, bool)> {
    let ext = extension(name);
    if !converted(&ext) {
        let doc = Document::parse(bytes)?;
        if rules.pretty && ext == "json" {
            let json: serde_json::Value = serde_json::from_str(&doc.text).context("JSON 格式不正确")?;
            return Ok((doc.with_text(serde_json::to_string_pretty(&json)?), true));
        }
        return Ok((doc, false));
    }
    let text = match ext.as_str() {
        "pdf" => {
            pdf_extract::extract_text_from_mem(bytes).map_err(|e| anyhow::anyhow!("PDF 文字读取失败，{e}"))?
        }
        "rtf" => rtf_parser::RtfDocument::try_from(std::str::from_utf8(bytes)?)
            .map_err(|_| anyhow::anyhow!("无法提取 RTF 文字"))?
            .get_text(),
        _ => office_text(bytes, &ext)?,
    };
    ensure!(!text.trim().is_empty(), "没有找到可比较的文字，扫描件请先识别文字");
    ensure!(text.len() as u64 <= MAX_TEXT, "文档文字过多");
    Ok((Document::new(text), true))
}

fn office_text(bytes: &[u8], ext: &str) -> Result<String> {
    check_archive(bytes)?;
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    let files = match ext {
        "odt" => vec!["content.xml".to_owned()],
        "pptx" => {
            let mut ids: Vec<_> = zip
                .file_names()
                .filter_map(|s| {
                    s.ok()?.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse::<u32>().ok()
                })
                .collect();
            ids.sort_unstable();
            ids.into_iter().map(|i| format!("ppt/slides/slide{i}.xml")).collect()
        }
        _ => vec!["word/document.xml".to_owned()],
    };
    let mut result = String::new();
    for file in files {
        let xml = zip.by_name(&file)?;
        ensure!(xml.size() <= MAX_TEXT, "单页文档过大");
        let mut src = String::new();
        xml.take(MAX_TEXT + 1).read_to_string(&mut src)?;
        let mut r = Reader::from_str(&src);
        let mut active = false;
        loop {
            match r.read_event()? {
                Event::Start(e) if matches!(e.local_name().as_ref(), b"t" | b"p" | b"h") => active = true,
                Event::End(e) if matches!(e.local_name().as_ref(), b"p" | b"h") => {
                    result.push('\n');
                    active = false;
                }
                Event::End(e) if e.local_name().as_ref() == b"t" => active = false,
                Event::Empty(e) if e.local_name().as_ref() == b"tab" => result.push('\t'),
                Event::Empty(e) if matches!(e.local_name().as_ref(), b"br" | b"line-break") => {
                    result.push('\n')
                }
                Event::Text(t) if active => result.push_str(&t.decode()?),
                Event::GeneralRef(e) if active => {
                    result.push_str(&quick_xml::escape::unescape(&format!("&{};", e.decode()?))?)
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    Ok(result)
}
