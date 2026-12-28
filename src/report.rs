use crate::{
    compare::{Comparison, Status},
    files::{Data, Loaded, hex_text},
    job::Job,
    model::{Side, extension, format_size, format_time},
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
    headers: &'static [&'static str],
    content: Content<'a>,
    only_diff: bool,
}

pub fn folders(c: &Comparison, only_diff: bool) -> Report<'_> {
    Report {
        title: format!("文件夹比较　{}", c.summary.describe()),
        sources: [c.stores[0].location.clone(), c.stores[1].location.clone()],
        headers: &["状态", "相对路径", "左侧大小", "左侧修改时间", "右侧大小", "右侧修改时间", "判断依据"],
        content: Content::Folders(c),
        only_diff,
    }
}

pub fn files(loaded: &Loaded, only_diff: bool) -> Report<'_> {
    let headers: &[&str] = match &loaded.data {
        Data::Text(_) => &["状态", "左行", "左侧内容", "右行", "右侧内容"],
        Data::Hex(_) => &["状态", "偏移", "左侧", "右侧"],
        _ => &["状态", "项目", "左侧", "右侧"],
    };
    Report {
        title: loaded.mode.label().to_owned(),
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
    fn visit(&self, job: &Job, mut write: impl FnMut(Vec<String>) -> Result<()>) -> Result<()> {
        let mut emit = |row| {
            job.scanned.fetch_add(1, Relaxed);
            write(row)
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
                            |stamp| {
                                [
                                    if stamp.is_dir() { "文件夹".into() } else { format_size(stamp.size) },
                                    format_time(stamp.modified),
                                ]
                            },
                        )
                    };
                    let [a, b] = props(Side::Left);
                    let [x, y] = props(Side::Right);
                    emit(vec![
                        row.status_label().into(),
                        row.display_path(),
                        a,
                        b,
                        x,
                        y,
                        row.detail.clone(),
                    ])?;
                }

                return Ok(());
            }
        };
        let label = |diff: bool| if diff { Status::Changed } else { Status::Same }.label().to_owned();
        match &loaded.data {
            Data::Text(text) => {
                for r in &text.diff.rows {
                    job.check()?;
                    if only_diff && r.hunk.is_none() {
                        continue;
                    }
                    let mut row = vec![if r.ignored { "忽略".into() } else { label(r.hunk.is_some()) }];
                    for s in 0..2 {
                        row.push(r.lines[s].map_or_else(String::new, |i| (i + 1).to_string()));
                        row.push(r.lines[s].map_or_else(String::new, |i| text.docs[s].line(i).to_owned()));
                    }
                    emit(row)?;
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
                        emit(vec![
                            label(diff),
                            format!("第 {} 行，第 {} 列", i + 1, col[0].unwrap_or(j) + 1),
                            t.cell(Side::Left, i, j).unwrap_or("").to_string(),
                            t.cell(Side::Right, i, j).unwrap_or("").to_string(),
                        ])?;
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
                    emit(vec![label(a != b), format!("{:08X}", i * 16), hex_text(a), hex_text(b)])?;
                }
            }
            Data::Properties(props) => {
                for prop in props {
                    job.check()?;
                    if only_diff && !prop.different() {
                        continue;
                    }
                    emit(vec![
                        label(prop.different()),
                        prop.key.clone(),
                        prop.values[0].clone().unwrap_or_default(),
                        prop.values[1].clone().unwrap_or_default(),
                    ])?;
                }
            }
            Data::Image(p) => {
                let size = |s: usize| format!("{} × {}", p.images[s].width(), p.images[s].height());
                emit(vec![label(p.changed != 0), p.description(), size(0), size(1)])?;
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
                            && (!cfg!(windows)
                                || original.to_string_lossy().to_lowercase()
                                    != out.to_string_lossy().to_lowercase()),
                        "报告不能覆盖正在比较的文件"
                    );
                }
            }
        }
        let ext = extension(&path.to_string_lossy());
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        let mut buf = BufWriter::with_capacity(256 * 1024, &mut temp);
        job.start(0, "正在写入报告");
        job.scanned.store(0, Relaxed);
        match ext.as_str() {
            "json" => {
                buf.write_all(br#"{"title":"#)?;
                serde_json::to_writer(&mut buf, &self.title)?;
                buf.write_all(br#","sources":"#)?;
                serde_json::to_writer(&mut buf, &self.sources)?;
                buf.write_all(br#","headers":"#)?;
                serde_json::to_writer(&mut buf, self.headers)?;
                buf.write_all(br#","rows":["#)?;
                let mut first = true;
                self.visit(job, |row| {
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
                csv.write_record(self.headers)?;
                self.visit(job, |row| {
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
                buf.write_all(HTML.as_bytes())?;
                write!(
                    buf,
                    "<b>Bucolic</b><h1>{}</h1><p>左侧　{}<br>右侧　{}</p><small>生成于 {}</small><table><thead><tr>",
                    escape(&self.title),
                    escape(&self.sources[0]),
                    escape(&self.sources[1]),
                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
                )?;
                for header in self.headers {
                    write!(buf, "<th>{}</th>", escape(header))?;
                }
                buf.write_all(b"</tr></thead><tbody>")?;
                let mut count = 0usize;
                self.visit(job, |row| {
                    let class = match row[0].as_str() {
                        "相同" | "忽略" | "大小相同" | "大小时间相同" | "内容相同" | "规则相同"
                        | "上次已核对" | "已同步" => "",
                        "仅左侧" => "l",
                        "仅右侧" => "r",
                        "读取失败" | "冲突" | "两侧都修改" => "x",
                        _ => "d",
                    };
                    write!(buf, "<tr class=\"{class}\">")?;
                    for cell in row {
                        write!(buf, "<td>{}</td>", escape(&cell))?;
                    }
                    buf.write_all(b"</tr>\n")?;
                    count += 1;
                    Ok(())
                })?;
                write!(buf, "</tbody></table><small>共 {count} 行</small></body></html>")?;
            }
            _ => bail!("请选择 HTML、JSON、CSV 或 TSV 报告"),
        }
        buf.flush()?;
        drop(buf);
        job.check()?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}

const HTML: &str = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'"><title>Bucolic 比较报告</title><style>
body{font:14px/1.55 "Microsoft YaHei UI",sans-serif;color:#1b2937;margin:32px}h1{font-size:20px}b{color:#007964}p{overflow-wrap:anywhere}table{border-collapse:collapse;width:100%}td,th{padding:8px;border:1px solid #dbe3ea;white-space:pre-wrap;overflow-wrap:anywhere;text-align:left}th{background:#eff4f7;position:sticky;top:0}tr.d{background:#fff7e6}tr.l{background:#eaf3ff}tr.r{background:#e9f8ee}tr.x{background:#ffebeb}td:first-child{white-space:nowrap;width:6em}small{color:#5e758d}@media print{body{margin:0}tr{break-inside:avoid}th{position:static}}</style><body>"#;
