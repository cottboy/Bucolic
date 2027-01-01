mod code;
pub use code::run_code_reader;
pub mod info;
mod library;
pub mod picture;
mod save;
pub use save::{SaveAs, SaveRequest};
pub mod table;

use crate::tr;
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
use std::io::{Cursor, Read};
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

    pub fn restored_language(&self) -> Option<&'static str> {
        if !self.converted {
            return None;
        }
        match extension(&self.file.as_ref()?.key).as_str() {
            "class" => Some("java"),
            "dll" | "exe" => Some("cs"),
            _ => None,
        }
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

mod binary;
pub use binary::{HexPair, hex_text, parse_hex};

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

/// 每侧只读取一次。把出错的一侧留空，另一侧直接复用已读的数据。
fn usable<T>(results: [Result<T>; 2], issues: &mut [Option<String>; 2], blank: impl Fn() -> T) -> [T; 2] {
    let [left, right] = results;
    let mut resolve = |i: usize, result: Result<T>| {
        result.unwrap_or_else(|e| {
            issues[i].get_or_insert_with(|| format!("{e:#}"));
            blank()
        })
    };
    [resolve(0, left), resolve(1, right)]
}

impl Loaded {
    pub fn comparison_label(&self) -> &'static str {
        if self.sources.iter().any(|s| s.restored_language().is_some()) {
            tr!("files.decompiled_comparison")
        } else if self.mode == Mode::Version
            && self
                .sources
                .iter()
                .any(|s| crate::model::OBJECT_FILES.contains(&extension(&s.path()).as_str()))
        {
            tr!("files.library_comparison")
        } else {
            self.mode.label()
        }
    }

    pub fn open(hub: &Hub, session: &Session, settings: &Settings, job: &Job) -> Result<Self> {
        let (loaded, issues) = Self::preview(hub, session, settings, job)?;
        for (side, issue) in Side::BOTH.into_iter().zip(issues) {
            if let Some(issue) = issue {
                bail!(tr!("files.cannot_read_side", side, issue));
            }
        }
        loaded.context(tr!("common.pick_file"))
    }

    pub fn preview(
        hub: &Hub,
        session: &Session,
        settings: &Settings,
        job: &Job,
    ) -> Result<(Option<Self>, [Option<String>; 2])> {
        let mut issues = [None, None];
        let mut current = session.clone();
        let mode = session.mode;
        let paths = &session.paths;
        job.start(0, tr!("files.reading"));
        let read = |side: Side| -> Result<_> {
            let path = &paths[side.index()];
            if mode == Mode::Edit && side == Side::Right
                || mode == Mode::Registry && info::live_registry(path)
                || path.is_empty()
            {
                return Ok((Source::default(), vec![]));
            }
            job.check()?;
            let file = hub.file(path, settings)?;
            job.check()?;
            let stamp = file.stat()?.with_context(|| tr!("files.not_exist", path))?;
            job.check()?;
            ensure!(stamp.file(), tr!("files.pick_regular"));
            if mode == Mode::Media && stamp.size > 64 * 1024 * 1024 && file.store.local_root.is_some() {
                return Ok((Source { file: Some(file), stamp: Some(stamp), converted: false }, Vec::new()));
            }
            let limit = match mode {
                Mode::Text | Mode::Merge | Mode::Edit => MAX_TEXT,
                Mode::Hex => binary::MAX_BINARY as u64,
                _ => 384 * 1024 * 1024,
            };
            ensure!(stamp.size <= limit, tr!("files.too_large_for_viewer", format_size(limit)));
            if session.single_side().is_some() {
                job.start_bytes(stamp.size, tr!("files.reading"));
            }
            let mut data = Vec::with_capacity(stamp.size as usize);
            Metered::new(file.store.read(&file.key)?, job).take(stamp.size + 1).read_to_end(&mut data)?;
            job.check()?;
            ensure!(data.len() as u64 == stamp.size, tr!("files.length_changed"));
            if session.single_side().is_some() {
                job.start(0, tr!("files.checking_info"));
            }
            file.store.checked(&file.key, Some(&stamp))?;
            Ok((Source { file: Some(file), stamp: Some(stamp), converted: false }, data))
        };
        let (a, b) = rayon::join(|| read(Side::Left), || read(Side::Right));
        let [(left, l), (right, r)] = usable([a, b], &mut issues, Default::default);
        let mut sources = [left, right];
        job.check()?;
        for (path, issue) in current.paths.iter_mut().zip(&issues) {
            if issue.is_some() {
                path.clear();
            }
        }
        let paths = &current.paths;
        if paths.iter().all(String::is_empty) {
            return Ok((None, issues));
        }
        job.start(0, tr!("files.analyzing"));
        let single = current.single_side();
        let data = match mode {
            Mode::Text | Mode::Merge | Mode::Edit => {
                if mode == Mode::Text
                    && paths.iter().zip([&l, &r]).any(|(name, bytes)| {
                        bytes.starts_with(b"\x89PNG")
                            || bytes.starts_with(b"MZ") && !matches!(extension(name).as_str(), "dll" | "exe")
                    })
                {
                    return Ok((
                        Some(Self {
                            sources,
                            data: Data::Hex(HexPair::open([l, r], single)),
                            mode: Mode::Hex,
                        }),
                        issues,
                    ));
                }
                let read = |path: &str, bytes: &[u8]| document(path, bytes, &session.options.text, job);
                let (left, right) = rayon::join(|| read(&paths[0], &l), || read(&paths[1], &r));
                let docs = [left, right];
                if mode == Mode::Text
                    && docs.iter().any(|res| res.is_err())
                    && [&l, &r].iter().any(|v| v.contains(&0))
                    && paths.iter().all(|v| !converted(&extension(v)))
                {
                    return Ok((
                        Some(Self {
                            sources,
                            data: Data::Hex(HexPair::open([l, r], single)),
                            mode: Mode::Hex,
                        }),
                        issues,
                    ));
                }
                let [(left, c0), (mut right, c1)] = usable(docs, &mut issues, || (Document::new(""), false));
                let paired = single.is_none() && issues.iter().all(Option::is_none);
                sources[0].converted = c0;
                sources[1].converted = c1;
                if paired
                    && matches!(extension(&paths[1]).as_str(), "patch" | "diff")
                    && !left.text.is_empty()
                {
                    right = left.with_text(text::apply_patch(&left.text, &right.text)?);
                    sources[1].converted = true;
                }
                let base = if mode == Mode::Merge && paired && !session.base.is_empty() {
                    let bytes = hub.file(&session.base, settings)?.read(MAX_TEXT)?;
                    Some(read(&session.base, &bytes)?.0)
                } else {
                    None
                };
                let pair = if mode == Mode::Edit || !paired {
                    TextPair { docs: [left, right], diff: Alignment::default(), base: None }
                } else {
                    TextPair::new([left, right], base, &session.options.text)?
                };
                Data::Text(pair)
            }
            Mode::Hex => Data::Hex(HexPair::open([l, r], single)),
            Mode::Image => {
                let read = |i: usize, data: &[u8]| {
                    if paths[i].is_empty() { Ok(None) } else { picture::load(data).map(Some) }
                };
                let (a, b) = rayon::join(|| read(0, &l), || read(1, &r));
                let images = usable([a, b], &mut issues, || None);
                Data::Image(match images {
                    [Some(l), Some(r)] => Pictures::pair(l, r)?,
                    [Some(l), None] => Pictures::single(l, Side::Left),
                    [None, Some(r)] => Pictures::single(r, Side::Right),
                    _ => return Ok((None, issues)),
                })
            }
            Mode::Table => {
                let (a, b) = rayon::join(|| Book::parse(&paths[0], &l), || Book::parse(&paths[1], &r));
                Data::Table(Grid::new(usable([a, b], &mut issues, || Book {
                    sheets: vec![Default::default()],
                    delimiter: b',',
                    ..Default::default()
                }))?)
            }
            Mode::Media => {
                let media = |i: usize, bytes| {
                    if paths[i].is_empty() {
                        Ok(Default::default())
                    } else {
                        info::media_properties(&sources[i], bytes)
                    }
                };
                let (a, b) = rayon::join(|| media(0, l), || media(1, r));
                Data::Properties(info::align(usable([a, b], &mut issues, Default::default)))
            }
            Mode::Version | Mode::Registry => {
                let props = |s: usize, bytes: &[u8]| {
                    if paths[s].is_empty() {
                        Ok(Default::default())
                    } else if mode == Mode::Registry && info::live_registry(&paths[s]) {
                        info::registry(&paths[s])
                    } else {
                        info::properties(
                            mode,
                            &paths[s],
                            bytes,
                            sources[s].stamp.as_ref().context(tr!("files.pick_file_first"))?,
                        )
                    }
                };
                let (a, b) = rayon::join(|| props(0, &l), || props(1, &r));
                Data::Properties(info::align(usable([a, b], &mut issues, Default::default)))
            }
            _ => bail!(tr!("files.pick_mode")),
        };
        job.check()?;
        let opened = paths.iter().zip(&issues).any(|(p, issue)| !p.is_empty() && issue.is_none());
        Ok((opened.then_some(Self { sources, data, mode }), issues))
    }
}

pub fn check_archive(bytes: &[u8]) -> Result<()> {
    let archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    ensure!(archive.len() <= 50_000, tr!("files.too_many_entries"));
    let mut size = 0u64;
    for i in 0..archive.len() {
        let item = archive.by_index_data(i)?;
        size = size.saturating_add(item.size());
        ensure!(size <= 384 * 1024 * 1024, tr!("files.too_large_expanded"));
    }
    Ok(())
}

fn converted(ext: &str) -> bool {
    matches!(ext, "pdf" | "docx" | "docm" | "odt" | "rtf" | "pptx" | "class" | "dll" | "exe")
}

fn document(name: &str, bytes: &[u8], rules: &TextRules, job: &Job) -> Result<(Document, bool)> {
    let ext = extension(name);
    if !converted(&ext) {
        let doc = Document::parse(bytes)?.with_language(&ext);
        if rules.pretty && ext == "json" {
            let json: serde_json::Value = serde_json::from_str(&doc.text).context(tr!("files.bad_json"))?;
            return Ok((doc.with_text(serde_json::to_string_pretty(&json)?), true));
        }
        return Ok((doc, false));
    }
    let text = match ext.as_str() {
        "class" | "dll" | "exe" => {
            let language = if ext == "class" {
                ensure!(bytes.starts_with(b"\xca\xfe\xba\xbe"), tr!("files.bad_class"));
                "java"
            } else {
                ensure!(info::managed(bytes), tr!("files.dotnet_only"));
                "cs"
            };
            job.start(0, tr!("files.decompiling"));
            return Ok((Document::new(code::source(bytes, job)?).with_language(language), true));
        }
        "pdf" => pdf_extract::extract_text_from_mem(bytes)
            .map_err(|e| anyhow::anyhow!(tr!("files.pdf_failed", e)))?,
        "rtf" => rtf_parser::RtfDocument::try_from(std::str::from_utf8(bytes)?)
            .map_err(|_| anyhow::anyhow!(tr!("files.rtf_failed")))?
            .get_text(),
        _ => office_text(bytes, &ext)?,
    };
    ensure!(!text.trim().is_empty(), tr!("files.no_text"));
    ensure!(text.len() as u64 <= MAX_TEXT, tr!("files.too_much_text"));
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
        ensure!(xml.size() <= MAX_TEXT, tr!("files.page_too_large"));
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
