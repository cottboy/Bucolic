use crate::tr;
use crate::{
    model::{Side, extension},
    text::{Codec, decode},
};
use anyhow::{Context, Result, ensure};
use calamine::{Reader, open_workbook_auto_from_rs};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Cursor,
    sync::Arc,
};

#[derive(Clone, Default)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}
#[derive(Clone, Default)]
pub struct Book {
    pub sheets: Vec<Sheet>,
    pub delimiter: u8,
    pub codec: Codec,
    pub crlf: bool,
}

fn delimiter(text: &str) -> u8 {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
    let mut quotes = false;
    let mut counts = [0; 4];
    let chars = [',', '\t', ';', '|'];
    for ch in line.chars() {
        if ch == '"' {
            quotes = !quotes;
        }
        if !quotes && let Some(i) = chars.iter().position(|&v| v == ch) {
            counts[i] += 1;
        }
    }
    if counts.iter().all(|n| *n == 0) {
        return b',';
    }
    chars[(0..4).max_by_key(|i| counts[*i]).unwrap()] as u8
}

impl Book {
    pub fn parse(name: &str, bytes: &[u8]) -> Result<Self> {
        let ext = extension(name);
        if matches!(ext.as_str(), "htm" | "html") {
            return Self::from_html(bytes);
        }
        if matches!(ext.as_str(), "xls" | "xlsx" | "xlsm" | "xlsb" | "ods") {
            if bytes.starts_with(b"PK") {
                super::check_archive(bytes)?;
            }
            let mut reader =
                open_workbook_auto_from_rs(Cursor::new(bytes)).context(tr!("table.cannot_read"))?;
            let mut sheets = vec![];
            let mut cells = 0usize;
            for name in reader.sheet_names() {
                let range = reader.worksheet_range(&name)?;
                cells = cells.saturating_add(range.height().saturating_mul(range.width()));
                ensure!(cells <= 5_000_000, tr!("table.too_many_cells"));
                sheets.push(Sheet {
                    name,
                    rows: range.rows().map(|r| r.iter().map(excel_value).collect()).collect(),
                });
            }
            ensure!(!sheets.is_empty(), tr!("table.no_sheets"));
            return Ok(Self { sheets, delimiter: b',', ..Default::default() });
        }
        let (text, codec) = decode(bytes)?;
        let delim = if ext == "tsv" { b'\t' } else { delimiter(&text) };
        let mut csv = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delim)
            .from_reader(text.as_bytes());
        let mut rows = vec![];
        let mut cells = 0;
        for record in csv.records() {
            let row = record?;
            cells += row.len();
            ensure!(cells <= 5_000_000, tr!("table.too_large"));
            rows.push(row.iter().map(String::from).collect());
        }
        Ok(Self {
            sheets: vec![Sheet { name: tr!("table.data").into(), rows }],
            delimiter: delim,
            codec,
            crlf: text.contains("\r\n"),
        })
    }
}

#[derive(Default, Clone, Copy)]
pub struct GridOptions {
    pub key: Option<usize>,
    pub tolerance: f64,
    pub date_days: u32,
    pub headers: bool,
    pub sorted: bool,
}

#[derive(Clone, Default)]
pub struct GridRow {
    pub indices: [Option<usize>; 2],
    pub changed: Vec<usize>,
}

#[derive(Clone)]
struct RowChange {
    side: Side,
    sheet: usize,
    at: usize,
    before: Option<Vec<String>>,
    after: Vec<String>,
}

#[derive(Clone)]
pub struct Grid {
    pub books: [Arc<Book>; 2],
    pub sheets: [usize; 2],
    pub opts: GridOptions,
    pub columns: Vec<[Option<usize>; 2]>,
    pub rows: Vec<GridRow>,
    pub ignored: BTreeSet<usize>,
    undo: Vec<RowChange>,
    redo: Vec<RowChange>,
}

fn equal(a: &str, b: &str, opts: &GridOptions) -> bool {
    if a == b {
        return true;
    }
    if opts.tolerance > 0.
        && let (Ok(a), Ok(b)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>())
        && a.is_finite()
        && b.is_finite()
    {
        return (a - b).abs() <= opts.tolerance;
    }
    if opts.date_days > 0 {
        let date = |s: &str| {
            ["%Y-%m-%d", "%Y/%m/%d", "%Y.%m.%d", "%d/%m/%Y"]
                .iter()
                .find_map(|f| chrono::NaiveDate::parse_from_str(s, f).ok())
        };
        if let (Some(a), Some(b)) = (date(a), date(b)) {
            return (a - b).num_days().unsigned_abs() <= opts.date_days as u64;
        }
    }
    false
}

impl Grid {
    pub fn new(books: [Book; 2]) -> Result<Self> {
        let mut g = Self {
            books: books.map(Arc::new),
            sheets: [0, 0],
            opts: GridOptions::default(),
            columns: vec![],
            rows: vec![],
            ignored: BTreeSet::new(),
            undo: vec![],
            redo: vec![],
        };
        g.rebuild()?;
        Ok(g)
    }

    pub fn sheet(&self, side: Side) -> &Sheet {
        let s = side.index();
        &self.books[s].sheets[self.sheets[s]]
    }

    pub fn cell(&self, side: Side, row: usize, col: usize) -> Option<&str> {
        let s = side.index();
        let raw = self.rows.get(row)?.indices[s]?;
        let col = self.columns.get(col)?[s]?;
        self.sheet(side).rows[raw].get(col).map(String::as_str)
    }

    pub fn rebuild(&mut self) -> Result<()> {
        ensure!(self.opts.tolerance.is_finite() && self.opts.tolerance >= 0., tr!("table.bad_tolerance"));
        let [a, b] = Side::BOTH.map(|s| &self.sheet(s).rows);
        let widths = [a, b].map(|rows| rows.iter().map(|r| r.len()).max().unwrap_or(0));
        let width = widths[0].max(widths[1]);
        ensure!(width <= 16384, tr!("table.too_many_columns"));
        let columns = if self.opts.headers {
            let headers = |rows: &Vec<Vec<String>>, len: usize| {
                let mut occurrences = HashMap::new();
                (0..len)
                    .map(|i| {
                        let name = rows.first().and_then(|r| r.get(i)).cloned().unwrap_or_default();
                        let n = occurrences.entry(name.clone()).or_insert(0usize);
                        *n += 1;
                        (name, *n)
                    })
                    .collect::<Vec<_>>()
            };
            let left = headers(a, widths[0]);
            let right = headers(b, widths[1]);
            let mut r: BTreeMap<_, _> = right.iter().enumerate().map(|(i, v)| (v, i)).collect();
            let mut cols: Vec<_> = left.iter().enumerate().map(|(i, v)| [Some(i), r.remove(v)]).collect();
            for (i, v) in right.iter().enumerate() {
                if r.contains_key(v) {
                    cols.push([None, Some(i)]);
                }
            }
            cols
        } else {
            (0..width).map(|i| [(i < widths[0]).then_some(i), (i < widths[1]).then_some(i)]).collect()
        };
        let mut order = vec![];
        if let Some(key) = self.opts.key {
            let [Some(ka), Some(kb)] = *columns.get(key).context(tr!("table.key_column_missing"))? else {
                anyhow::bail!(tr!("table.key_column_both"));
            };
            let first = usize::from(self.opts.headers);
            if first == 1 {
                order.push([(!a.is_empty()).then_some(0), (!b.is_empty()).then_some(0)]);
            }
            let keys = |rows: &Vec<Vec<String>>, col: usize| {
                let mut counter = HashMap::new();
                rows.iter()
                    .skip(first)
                    .map(|v| {
                        let name = v.get(col).cloned().unwrap_or_default();
                        let n = counter.entry(name.clone()).or_insert(0usize);
                        *n += 1;
                        (name, *n)
                    })
                    .collect::<Vec<_>>()
            };
            let left = keys(a, ka);
            let right = keys(b, kb);
            let mut lookup: HashMap<_, usize> =
                right.iter().enumerate().map(|(i, k)| (k, i + first)).collect();
            let mut pairs: Vec<_> =
                left.iter().enumerate().map(|(i, k)| (k, [Some(i + first), lookup.remove(k)])).collect();
            pairs.extend(
                right
                    .iter()
                    .enumerate()
                    .filter_map(|(i, k)| lookup.contains_key(k).then_some((k, [None, Some(i + first)]))),
            );
            if self.opts.sorted {
                pairs.sort_by(|a, b| a.0.cmp(b.0));
            }
            order.extend(pairs.into_iter().map(|(_, v)| v));
        } else {
            order.extend(
                (0..a.len().max(b.len())).map(|i| [(i < a.len()).then_some(i), (i < b.len()).then_some(i)]),
            );
        }
        ensure!(order.len().saturating_mul(columns.len()) <= 20_000_000, tr!("table.too_many_blank"));
        let mut rows = Vec::with_capacity(order.len());
        for indices in order {
            let mut changed = vec![];
            for (i, col) in columns.iter().enumerate() {
                if self.ignored.contains(&i) {
                    continue;
                }
                let [x, y] =
                    [0, 1].map(|s| indices[s].and_then(|r| col[s].and_then(|c| [a, b][s][r].get(c))));
                let same = match (x, y) {
                    (Some(x), Some(y)) => equal(x, y, &self.opts),
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    changed.push(i);
                }
            }
            rows.push(GridRow { indices, changed });
        }
        self.columns = columns;
        self.rows = rows;
        Ok(())
    }

    fn replace_row(&mut self, side: Side, row: usize, line: Vec<String>) -> Result<()> {
        let s = side.index();
        let raw = self.rows.get(row).context(tr!("table.no_row"))?.indices[s];
        let sheet = &self.sheet(side).rows;
        let at = raw.unwrap_or_else(|| row.min(sheet.len()));
        let before = raw.map(|i| sheet[i].clone());
        if before.as_ref() == Some(&line) {
            return Ok(());
        }
        let change = RowChange { side, sheet: self.sheets[s], at, before, after: line };
        self.apply(&change, true)?;
        if self.undo.len() == 100 {
            self.undo.remove(0);
        }
        self.undo.push(change);
        self.redo.clear();
        Ok(())
    }

    fn apply(&mut self, change: &RowChange, forward: bool) -> Result<()> {
        let s = change.side.index();
        let apply = |grid: &mut Self, forward: bool| {
            let rows = &mut Arc::make_mut(&mut grid.books[s]).sheets[change.sheet].rows;
            match (&change.before, forward) {
                (Some(_), true) => rows[change.at].clone_from(&change.after),
                (Some(old), false) => rows[change.at].clone_from(old),
                (None, true) => rows.insert(change.at, change.after.clone()),
                (None, false) => {
                    rows.remove(change.at);
                }
            }
        };
        apply(self, forward);
        if let Err(e) = self.rebuild() {
            apply(self, !forward);
            return Err(e);
        }
        Ok(())
    }

    pub fn history(&mut self, redo: bool) -> Result<Side> {
        let stack = if redo { &mut self.redo } else { &mut self.undo };
        let change = stack.pop().context(tr!("common.nothing_to_restore"))?;
        let side = change.side;
        let result = self.apply(&change, redo);
        if redo == result.is_ok() {
            self.undo.push(change);
        } else {
            self.redo.push(change);
        }
        result?;
        Ok(side)
    }

    pub fn change_sheet(&mut self, side: Side, index: usize) -> Result<()> {
        let s = side.index();
        ensure!(index < self.books[s].sheets.len(), tr!("table.sheet_missing"));
        let previous = self.sheets[s];
        let ignored = std::mem::take(&mut self.ignored);
        let key = self.opts.key.take();
        self.sheets[s] = index;
        if let Err(e) = self.rebuild() {
            self.sheets[s] = previous;
            self.opts.key = key;
            self.ignored = ignored;
            return Err(e);
        }
        Ok(())
    }

    pub fn set_cell(&mut self, side: Side, row: usize, col: usize, new: String) -> Result<()> {
        let s = side.index();
        let column = self.columns.get(col).and_then(|v| v[s]).context(tr!("table.no_column"))?;
        let raw = self.rows.get(row).context(tr!("table.no_row"))?.indices[s];
        let mut line = raw.map(|i| self.sheet(side).rows[i].clone()).unwrap_or_default();
        if raw.is_none()
            && let Some(key) = self.opts.key
            && key != col
            && let Some(c) = self.columns[key][s]
        {
            line.resize(c + 1, String::new());
            line[c] = self.cell(side.other(), row, key).unwrap_or_default().into();
        }
        if column >= line.len() {
            line.resize(column + 1, String::new());
        }
        line[column] = new;
        self.replace_row(side, row, line)
    }

    pub fn copy_row(&mut self, from: Side, row: usize) -> Result<()> {
        let dest = from.other().index();
        let indices = self.rows.get(row).context(tr!("table.pick_row"))?.indices;
        ensure!(indices[from.index()].is_some(), tr!("table.no_data"));
        let mut line = indices[dest].map(|i| self.sheet(from.other()).rows[i].clone()).unwrap_or_default();
        if self.sheet(from.other()).rows.is_empty() {
            line = self.sheet(from).rows[indices[from.index()].unwrap()].clone();
        } else {
            for (i, c) in self.columns.iter().enumerate() {
                if self.ignored.contains(&i) || c[from.index()].is_none() {
                    continue;
                }
                if let Some(col) = c[dest] {
                    if line.len() <= col {
                        line.resize(col + 1, String::new());
                    }
                    line[col] = self.cell(from, row, i).unwrap_or_default().into();
                }
            }
        }
        self.replace_row(from.other(), row, line)
    }
}

impl Book {
    pub fn export(&self, sheet: usize, delimiter: u8) -> Result<Vec<u8>> {
        let rows = &self.sheets.get(sheet).context(tr!("table.sheet_missing"))?.rows;
        let mut csv = csv::WriterBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .terminator(if self.crlf { csv::Terminator::CRLF } else { csv::Terminator::Any(b'\n') })
            .from_writer(vec![]);
        for row in rows {
            csv.write_record(row)?;
        }
        self.codec.encode(&String::from_utf8(csv.into_inner()?)?)
    }
}

fn excel_value(value: &calamine::Data) -> String {
    if let calamine::Data::DateTime(v) = value
        && v.is_datetime()
    {
        let (year, month, day, h, m, s, ms) = v.to_ymd_hms_milli();
        let mut result = format!("{year:04}-{month:02}-{day:02}");
        if (h, m, s, ms) != (0, 0, 0, 0) {
            result.push_str(&format!(" {h:02}:{m:02}:{s:02}"));
            if ms > 0 {
                result.push_str(&format!(".{ms:03}"));
            }
        }
        return result;
    }
    value.to_string()
}

impl Book {
    /// 解析静态网页表格，只读取源文件，不执行脚本，也不联网加载资源。
    fn from_html(bytes: &[u8]) -> Result<Self> {
        use scraper::{ElementRef, Html, Selector};
        ensure!(bytes.len() <= 32 * 1024 * 1024, tr!("table.html_too_large"));
        let (text, _) = decode(bytes)?;
        let html = Html::parse_document(&text);
        let tables = Selector::parse("table").unwrap();
        let rows = Selector::parse("tr").unwrap();
        let mut sheets = vec![];
        let mut cells = 0usize;
        for table in html.select(&tables) {
            let mut data = vec![];
            let mut spans = Vec::<usize>::new();
            for row in table.select(&rows) {
                let nearest =
                    row.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().name() == "table");
                if nearest != Some(table) {
                    continue;
                }
                let mut line = vec![];
                for cell in row.child_elements().filter(|e| matches!(e.value().name(), "td" | "th")) {
                    while spans.get(line.len()).is_some_and(|n| *n > 0) {
                        line.push(String::new());
                    }
                    let span = |attr: &str| {
                        cell.attr(attr).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1)
                    };
                    let cols = span("colspan");
                    let height = span("rowspan");
                    ensure!(cols <= 16_384 - line.len() && height <= 1_048_576, tr!("table.cell_too_large"));
                    let end = line.len() + cols;
                    if spans.len() < end {
                        spans.resize(end, 0);
                    }
                    spans[line.len()..end].fill(height);
                    let value = cell.text().flat_map(str::split_whitespace).collect::<Vec<_>>().join(" ");
                    line.push(value);
                    line.resize(end, String::new());
                }
                if let Some(last) = spans.iter().rposition(|n| *n > 0) {
                    line.resize(line.len().max(last + 1), String::new());
                }
                for n in &mut spans {
                    *n = n.saturating_sub(1);
                }
                cells = cells.saturating_add(line.len());
                ensure!(cells <= 5_000_000, tr!("table.html_too_many_cells"));
                if !line.is_empty() {
                    data.push(line);
                }
            }
            if !data.is_empty() {
                sheets.push(Sheet { name: tr!("table.sheet_name", sheets.len() + 1), rows: data });
            }
        }
        ensure!(!sheets.is_empty(), tr!("table.html_no_table"));
        Ok(Self { sheets, delimiter: b',', ..Default::default() })
    }

    /// 每张工作表保留可见数据。以文本写入，避免把外部内容当成可执行公式。
    pub fn xlsx(&self) -> Result<Vec<u8>> {
        let mut book = rust_xlsxwriter::Workbook::new();
        for tab in &self.sheets {
            let sheet = book.add_worksheet();
            sheet.set_name(&tab.name)?;
            ensure!(tab.rows.len() <= 1_048_576, tr!("table.too_many_rows"));
            for (r, line) in tab.rows.iter().enumerate() {
                ensure!(line.len() <= 16_384, tr!("table.sheet_too_wide"));
                for (c, cell) in line.iter().enumerate() {
                    if !cell.is_empty() {
                        sheet.write_string(r as u32, c as u16, cell.as_str())?;
                    }
                }
            }
            sheet.autofit();
        }
        Ok(book.save_to_buffer()?)
    }
}
