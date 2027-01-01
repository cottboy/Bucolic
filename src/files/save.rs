//! 将界面选中的内容做成独立的保存任务。检查位置和准备数据不写目标文件，确认后才提交。
use super::{
    Book, Data, Document, FileRef, Hub, Job, Loaded, Mode, Pictures, Settings, Source, Stamp, extension,
};
use crate::text::{self, Codec};
use anyhow::{Result, bail, ensure};
use std::sync::Arc;

// 界面只取当前内容的快照，编码、图片压缩和工作簿导出交给文件任务。
enum SaveContent<T> {
    Original(Arc<str>, Codec),
    Text { text: T, codec: Codec, eol: &'static str, merge: bool },
    Binary(Arc<Vec<u8>>),
    Picture(Pictures),
    Table(Arc<Book>, usize),
}

impl<T: ToString> SaveContent<T> {
    fn encode(self, ext: &str, original: &str) -> Result<(Vec<u8>, Option<Document>)> {
        let mut document = None;
        let bytes = match self {
            Self::Original(text, codec) => codec.encode(&text)?,
            Self::Text { text, codec, eol, merge } => {
                let value = text.to_string();
                if merge {
                    ensure!(
                        !value.lines().any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ")),
                        "合并区仍有未解决的冲突，请先处理标记行"
                    );
                }
                let normalized = text::normalize_eol(&value, eol);
                let bytes = codec.encode(&normalized)?;
                if !merge {
                    let mut doc = Document::new(normalized).with_language(ext);
                    doc.codec = codec;
                    document = Some(doc);
                }
                bytes
            }
            Self::Binary(bytes) => Arc::unwrap_or_clone(bytes),
            Self::Picture(pic) => {
                ensure!(ext == "png", "图片请使用 .png 文件名");
                pic.png()?
            }
            Self::Table(book, sheet) => match ext {
                "xlsx" => book.xlsx()?,
                "csv" | "tsv" => {
                    ensure!(book.sheets.len() == 1, "这份工作簿有多张表，请另存为 .xlsx 以保留所有表格");
                    let delimiter = if ext == "tsv" {
                        b'\t'
                    } else if extension(original) == "csv" {
                        book.delimiter
                    } else {
                        b','
                    };
                    book.export(sheet, delimiter)?
                }
                _ => bail!("表格请另存为 .xlsx、.csv 或 .tsv"),
            },
        };
        Ok((bytes, document))
    }
}

pub struct SaveRequest<T> {
    content: SaveContent<T>,
    inputs: [Source; 2],
    index: usize,
}

pub struct SaveAs {
    pub target: FileRef,
    pub old: Option<Stamp>,
    pub index: usize,
    bytes: Vec<u8>,
    document: Option<Document>,
}

impl Source {
    pub fn needs_copy(&self) -> bool {
        self.converted || self.file.as_ref().is_some_and(|f| !f.store.writable())
    }

    pub fn check_code_output(&self, target: &FileRef) -> Result<()> {
        if self.restored_language().is_some() {
            ensure!(
                Mode::for_path(&target.key) == Mode::Text && extension(&target.key) != "class",
                "还原的是文字，请另存为 .java、.cs 或 .txt 等文本文件"
            );
        }
        Ok(())
    }
}

impl Loaded {
    pub fn save_request<T>(&self, index: usize, edit: Option<T>) -> Result<SaveRequest<T>> {
        ensure!(
            index < 2 || index == 2 && self.mode == Mode::Merge && matches!(self.data, Data::Text(_)),
            "保存的文件位置无效"
        );
        let content = match &self.data {
            Data::Text(t) => {
                let doc = &t.docs[if index == 2 { 0 } else { index }];
                match edit {
                    Some(text) => {
                        SaveContent::Text { text, codec: doc.codec, eol: doc.eol, merge: index == 2 }
                    }
                    None if index < 2 => SaveContent::Original(doc.text.clone(), doc.codec),
                    None => bail!("请先检查合并结果"),
                }
            }
            Data::Hex(h) => SaveContent::Binary(h.bytes[index].clone()),
            Data::Table(t) => SaveContent::Table(t.books[index].clone(), t.sheets[index]),
            Data::Image(p) => SaveContent::Picture(p.clone()),
            Data::Properties(_) => bail!("这里可以导出报告"),
        };
        Ok(SaveRequest { content, inputs: self.sources.clone(), index })
    }
}

impl<T: ToString> SaveRequest<T> {
    pub fn merge_bytes(self) -> Result<Vec<u8>> {
        ensure!(self.index == 2, "请先选择合并结果");
        Ok(self.content.encode("", "")?.0)
    }

    pub fn prepare(
        self,
        hub: &Hub,
        settings: &Settings,
        path: &str,
        base: &str,
        job: &Job,
    ) -> Result<SaveAs> {
        let Self { content, inputs, index } = self;
        let ext = extension(path);
        let source = inputs.get(index);
        let original = source.map(Source::path).unwrap_or_default();
        let protected = source.is_some_and(Source::needs_copy)
            || index == 2
            || matches!(content, SaveContent::Picture(_))
            || matches!(content, SaveContent::Table(..)) && ext == "xlsx";
        job.check()?;
        let (bytes, document) = content.encode(&ext, &original)?;
        job.check()?;
        job.start(0, "正在检查保存位置");
        let target = hub.file(path, settings)?;
        job.check()?;
        for (i, input) in inputs.iter().enumerate() {
            if i == index || index == 2 {
                input.check_code_output(&target)?;
            }
        }
        if index == 2 && !base.is_empty() {
            ensure!(!hub.file(base, settings)?.same_as(&target), "合并结果不能覆盖共同原稿");
        }
        ensure!(
            !(protected && inputs.iter().filter_map(|s| s.file.as_ref()).any(|f| f.same_as(&target))),
            "请另选保存位置，避免覆盖原始文件"
        );
        // 原地保存使用打开时的版本，不能用刚查到的新版本替代。
        let old = match source {
            Some(s) if s.file.as_ref().is_some_and(|f| f.same_as(&target)) => s.stamp.clone(),
            _ => target.stat()?,
        };
        ensure!(old.as_ref().is_none_or(|s| s.file()), "不能覆盖目录或链接");
        Ok(SaveAs { target, old, bytes, document, index })
    }
}

impl SaveAs {
    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub fn commit(self, settings: &Settings, job: &Job) -> Result<(Stamp, Option<Document>)> {
        let stamp = crate::sync::save_file(&self.target, self.bytes, self.old.as_ref(), settings, job)?;
        Ok((stamp, self.document))
    }
}
