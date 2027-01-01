use crate::tr;
use crate::{
    compare::{Comparison, Status},
    files::{Data, Loaded, hex_text},
    job::Job,
    model::{Side, extension, format_time},
};
use anyhow::{Result, bail, ensure};
use std::{
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::Ordering::Relaxed,
};

enum Content<'a> {
    Folders(&'a Comparison),
    Files(&'a Loaded),
}

pub struct Report<'a> {
    title: String,
    sources: [String; 2],
    headers: Vec<&'static str>,
    content: Content<'a>,
    only_diff: bool,
}

pub fn folders(c: &Comparison, only_diff: bool) -> Report<'_> {
    Report {
        title: tr!("report.folder_title", c.summary.describe()),
        sources: [c.stores[0].location.clone(), c.stores[1].location.clone()],
        headers: vec![
            tr!("report.status"),
            tr!("report.path"),
            tr!("report.left_size"),
            tr!("report.left_modified"),
            tr!("report.right_size"),
            tr!("report.right_modified"),
            tr!("report.basis"),
        ],
        content: Content::Folders(c),
        only_diff,
    }
}

pub fn files(loaded: &Loaded, only_diff: bool) -> Report<'_> {
    let headers = match &loaded.data {
        Data::Text(_) => vec![
            tr!("report.status"),
            tr!("report.left_line"),
            tr!("report.left_content"),
            tr!("report.right_line"),
            tr!("report.right_content"),
        ],
        Data::Hex(_) => vec![tr!("report.status"), tr!("report.offset"), tr!("side.left"), tr!("side.right")],
        _ => vec![tr!("report.status"), tr!("report.item"), tr!("side.left"), tr!("side.right")],
    };
    Report {
        title: loaded.comparison_label().to_owned(),
        sources: Side::BOTH.map(|s| loaded.sources[s.index()].path()),
        headers,
        content: Content::Files(loaded),
        only_diff,
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

impl Report<'_> {
    /// 按行生成，避免大文件、宽表格和十六进制报告挤占整机内存。
    fn visit(&self, job: &Job, mut write: impl FnMut(Vec<String>, &'static str) -> Result<()>) -> Result<()> {
        let mut emit = |row, class| {
            job.scanned.fetch_add(1, Relaxed);
            write(row, class)
        };
        let only_diff = self.only_diff;
        let loaded = match self.content {
            Content::Files(data) => data,
            Content::Folders(c) => {
                for row in &c.rows {
                    if only_diff && !row.status.different() {
                        continue;
                    }
                    job.check()?;
                    let props = |s| {
                        row.stamp(s).map_or_else(
                            || [String::new(), String::new()],
                            |stamp| [stamp.size_label(), format_time(stamp.modified)],
                        )
                    };
                    let [a, b] = props(Side::Left);
                    let [x, y] = props(Side::Right);
                    emit(
                        vec![row.status_label().into(), row.display_path(), a, b, x, y, row.detail.clone()],
                        row.report_class(),
                    )?;
                }

                return Ok(());
            }
        };
        let label =
            |diff: bool| if diff { (Status::Changed.label(), "d") } else { (Status::Same.label(), "") };
        match &loaded.data {
            Data::Text(text) => {
                for r in &text.diff.rows {
                    job.check()?;
                    if only_diff && r.hunk.is_none() {
                        continue;
                    }
                    let (status, class) =
                        if r.ignored { (tr!("report.ignored"), "") } else { label(r.hunk.is_some()) };
                    let mut row = vec![status.to_owned()];
                    for s in 0..2 {
                        row.push(r.lines[s].map_or_else(String::new, |i| (i + 1).to_string()));
                        row.push(r.lines[s].map_or_else(String::new, |i| text.docs[s].line(i).to_owned()));
                    }
                    emit(row, class)?;
                }
            }
            Data::Table(t) => {
                for (i, row) in t.rows.iter().enumerate() {
                    job.check()?;
                    if only_diff && row.changed.is_empty() {
                        continue;
                    }
                    for (j, col) in t.columns.iter().enumerate() {
                        if t.ignored.contains(&j) {
                            continue;
                        }
                        let diff = row.changed.binary_search(&j).is_ok();
                        if only_diff && !diff {
                            continue;
                        }
                        let (status, class) = label(diff);
                        emit(
                            vec![
                                status.to_owned(),
                                tr!("report.cell", i + 1, col[0].unwrap_or(j) + 1),
                                t.cell(Side::Left, i, j).unwrap_or("").to_string(),
                                t.cell(Side::Right, i, j).unwrap_or("").to_string(),
                            ],
                            class,
                        )?;
                    }
                }
            }
            Data::Hex(h) => {
                for i in 0..h.len() {
                    job.check()?;
                    let (a, b) = (h.row(Side::Left, i), h.row(Side::Right, i));
                    if only_diff && a == b {
                        continue;
                    }
                    let (status, class) = label(a != b);
                    emit(
                        vec![status.to_owned(), format!("{:08X}", i * 16), hex_text(a), hex_text(b)],
                        class,
                    )?;
                }
            }
            Data::Properties(props) => {
                for prop in props {
                    job.check()?;
                    if only_diff && !prop.different() {
                        continue;
                    }
                    let (status, class) = label(prop.different());
                    emit(
                        vec![
                            status.to_owned(),
                            prop.key.clone(),
                            prop.values[0].clone().unwrap_or_default(),
                            prop.values[1].clone().unwrap_or_default(),
                        ],
                        class,
                    )?;
                }
            }
            Data::Image(p) => {
                let size = |s: usize| format!("{} × {}", p.images[s].width(), p.images[s].height());
                let (status, class) = label(p.changed != 0);
                emit(vec![status.to_owned(), p.description(), size(0), size(1)], class)?;
            }
        }

        Ok(())
    }

    pub fn save(&self, path: &Path, job: &Job) -> Result<()> {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if let Content::Files(loaded) = self.content
            && let Ok(out) = std::fs::canonicalize(path)
        {
            for input in loaded.sources.iter().filter_map(|s| s.file.as_ref()) {
                if let Some(root) = &input.store.local_root {
                    let original = root.join(&input.key);
                    ensure!(
                        original != out
                            && (input.store.case_sensitive()
                                || original.to_string_lossy().to_lowercase()
                                    != out.to_string_lossy().to_lowercase()),
                        tr!("report.no_overwrite")
                    );
                }
            }
        }
        let ext = extension(&path.to_string_lossy());
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        let mut buf = BufWriter::with_capacity(256 * 1024, &mut temp);
        job.start(0, tr!("report.writing"));
        job.scanned.store(0, Relaxed);
        match ext.as_str() {
            "json" => {
                buf.write_all(br#"{"title":"#)?;
                serde_json::to_writer(&mut buf, &self.title)?;
                buf.write_all(br#","sources":"#)?;
                serde_json::to_writer(&mut buf, &self.sources)?;
                buf.write_all(br#","headers":"#)?;
                serde_json::to_writer(&mut buf, &self.headers)?;
                buf.write_all(br#","rows":["#)?;
                let mut first = true;
                self.visit(job, |row, _| {
                    if !first {
                        buf.write_all(b",\n")?;
                    }
                    first = false;
                    serde_json::to_writer(&mut buf, &row)?;
                    Ok(())
                })?;
                buf.write_all(b"]}")?;
            }
            "csv" | "tsv" => {
                buf.write_all(&[0xef, 0xbb, 0xbf])?;
                let mut csv = csv::WriterBuilder::new()
                    .delimiter(if ext == "tsv" { b'\t' } else { b',' })
                    .from_writer(&mut buf);
                csv.write_record(&self.headers)?;
                self.visit(job, |row, _| {
                    // 阻止电子表格把文件名、路径和正文当作公式执行。
                    csv.write_record(row.into_iter().map(|s| {
                        if s.trim_start().starts_with(['=', '+', '-', '@'])
                            || s.starts_with(['\t', '\r', '\n'])
                        {
                            format!("'{s}")
                        } else {
                            s
                        }
                    }))?;
                    Ok(())
                })?;
                csv.flush()?;
            }
            "html" | "htm" => {
                write!(buf, "{}{STYLE}", tr!("report.html_head", crate::i18n::language().code()))?;
                write!(
                    buf,
                    "{}",
                    tr!(
                        "report.html_body",
                        escape(&self.title),
                        escape(&self.sources[0]),
                        escape(&self.sources[1]),
                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
                    )
                )?;
                for header in &self.headers {
                    write!(buf, "<th>{}</th>", escape(header))?;
                }
                buf.write_all(b"</tr></thead><tbody>")?;
                let mut count = 0usize;
                self.visit(job, |row, class| {
                    write!(buf, "<tr class=\"{class}\">")?;
                    for cell in row {
                        write!(buf, "<td>{}</td>", escape(&cell))?;
                    }
                    buf.write_all(b"</tr>\n")?;
                    count += 1;
                    Ok(())
                })?;
                write!(
                    buf,
                    "</tbody></table><small>{}</small></body></html>",
                    tr!("report.row_count", count)
                )?;
            }
            _ => bail!(tr!("report.pick_format")),
        }
        buf.flush()?;
        drop(buf);
        job.check()?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}

// 报告开头的语言声明和标题从翻译文件取，样式在各语言下相同。
const STYLE: &str = r#"body{font:14px/1.55 "Microsoft YaHei UI",sans-serif;color:#1b2937;margin:32px}h1{font-size:20px}b{color:#007964}p{overflow-wrap:anywhere}table{border-collapse:collapse;width:100%}td,th{padding:8px;border:1px solid #dbe3ea;white-space:pre-wrap;overflow-wrap:anywhere;text-align:left}th{background:#eff4f7;position:sticky;top:0}tr.d{background:#fff7e6}tr.l{background:#eaf3ff}tr.r{background:#e9f8ee}tr.x{background:#ffebeb}td:first-child{white-space:nowrap;width:6em}small{color:#5e758d}@media print{body{margin:0}tr{break-inside:avoid}th{position:static}}</style><body>"#;
