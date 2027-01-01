use crate::tr;
use crate::{config::TextRules, model::Side};
use anyhow::{Context, Result, bail, ensure};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use regex::{Regex, RegexBuilder};
use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};
use std::{
    ops::Range,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use syntect::{
    easy::ScopeRegionIterator,
    parsing::{ParseState, Scope, ScopeStack, SyntaxSet},
};

pub const MAX_TEXT: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Codec {
    pub encoding: &'static Encoding,
    pub bom: bool,
}
impl Default for Codec {
    fn default() -> Self {
        Self { encoding: UTF_8, bom: false }
    }
}

impl Codec {
    pub fn label(self) -> String {
        format!("{}{}", self.encoding.name(), if self.bom { " BOM" } else { "" })
    }
    pub fn encode(self, text: &str) -> Result<Vec<u8>> {
        let mut result = vec![];
        if self.encoding == UTF_16LE || self.encoding == UTF_16BE {
            let le = self.encoding == UTF_16LE;
            if self.bom {
                result.extend(if le { [0xff, 0xfe] } else { [0xfe, 0xff] });
            }
            for ch in text.encode_utf16() {
                result.extend(if le { ch.to_le_bytes() } else { ch.to_be_bytes() });
            }
        } else {
            if self.bom && self.encoding == UTF_8 {
                result.extend([0xef, 0xbb, 0xbf]);
            }
            let (encoded, _, errors) = self.encoding.encode(text);
            ensure!(!errors, tr!("text.codec_cannot_encode"));
            result.extend_from_slice(&encoded);
        }
        Ok(result)
    }
}

pub fn decode(bytes: &[u8]) -> Result<(String, Codec)> {
    let (encoding, start) = if let Some((enc, len)) = Encoding::for_bom(bytes) {
        (enc, len)
    } else if bytes.contains(&0) {
        let sample = &bytes[..bytes.len().min(8192)];
        let even = sample.iter().step_by(2).filter(|c| **c == 0).count();
        let odd = sample.iter().skip(1).step_by(2).filter(|c| **c == 0).count();
        ensure!(
            bytes.len().is_multiple_of(2)
                && (even.max(odd) > sample.len() / 5 && even.min(odd) < even.max(odd) / 3 + 1),
            tr!("text.binary_content")
        );
        (if odd > even { UTF_16LE } else { UTF_16BE }, 0)
    } else if std::str::from_utf8(bytes).is_ok() {
        (UTF_8, 0)
    } else {
        let mut d = chardetng::EncodingDetector::new();
        d.feed(bytes, true);
        (d.guess(Some(b"cn"), true), 0)
    };
    let (text, bad) = encoding.decode_without_bom_handling(&bytes[start..]);
    ensure!(!bad && !text.contains('\0'), tr!("text.cannot_decode", encoding.name()));
    Ok((text.into_owned(), Codec { encoding, bom: start != 0 }))
}

#[derive(Clone, Debug)]
pub struct Document {
    pub text: Arc<str>,
    language: String,
    offsets: Vec<usize>,
    pub longest: usize,
    pub codec: Codec,
    pub eol: &'static str,
}

impl Document {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (text, codec) = decode(bytes)?;
        let mut doc = Self::new(text);
        doc.codec = codec;
        Ok(doc)
    }

    pub fn new(text: impl Into<Arc<str>>) -> Self {
        let text = text.into();
        let bytes = text.as_bytes();
        let mut offsets = vec![0];
        let mut eol = None;
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                offsets.push(i + 1);
                eol.get_or_insert(if i > 0 && bytes[i - 1] == b'\r' { "\r\n" } else { "\n" });
            } else if *b == b'\r' && bytes.get(i + 1) != Some(&b'\n') {
                offsets.push(i + 1);
                eol.get_or_insert("\r");
            }
        }
        if offsets.last() != Some(&text.len()) {
            offsets.push(text.len());
        }
        let longest = offsets
            .windows(2)
            .map(|pair| text[pair[0]..pair[1]].trim_end_matches(['\r', '\n']).chars().count())
            .max()
            .unwrap_or_default();
        Self {
            text,
            language: String::new(),
            offsets,
            longest,
            codec: Codec::default(),
            eol: eol.unwrap_or(if cfg!(windows) { "\r\n" } else { "\n" }),
        }
    }

    pub fn count(&self) -> usize {
        self.offsets.len() - 1
    }
    pub fn raw(&self, idx: usize) -> &str {
        &self.text[self.offsets[idx]..self.offsets[idx + 1]]
    }
    pub fn line(&self, idx: usize) -> &str {
        self.raw(idx).trim_end_matches(['\r', '\n'])
    }
    pub fn lines(&self, lines: Range<usize>) -> &str {
        &self.text[self.bytes(lines)]
    }
    pub fn bytes(&self, lines: Range<usize>) -> Range<usize> {
        self.offsets[lines.start]..self.offsets[lines.end]
    }
    pub fn encoded(&self) -> Result<Vec<u8>> {
        self.codec.encode(&self.text)
    }
    pub fn with_text(&self, text: String) -> Self {
        let mut result = Self::new(text).with_language(&self.language);
        result.codec = self.codec;
        result
    }
    pub fn with_language(mut self, extension: &str) -> Self {
        self.language = extension.into();
        self
    }
    pub fn eol_label(&self) -> &'static str {
        match self.eol {
            "\r\n" => "CRLF",
            "\r" => "CR",
            _ => "LF",
        }
    }
}

pub fn normalize_eol(s: &str, ending: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', ending)
}

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

struct Comments {
    parser: ParseState,
    scopes: ScopeStack,
    comment: Scope,
    markup: bool,
}

impl Comments {
    fn new(language: &str) -> Option<Self> {
        if language.is_empty() || language == "txt" {
            return None;
        }
        let syntax = SYNTAXES.find_syntax_by_extension(language)?;
        Some(Self {
            parser: ParseState::new(syntax),
            scopes: ScopeStack::new(),
            comment: Scope::new("comment").ok()?,
            markup: matches!(syntax.name.as_str(), "XML" | "HTML"),
        })
    }

    // 沿用编辑器的语言规则，保留跨行注释、字符串等上下文。
    fn strip(&mut self, raw: &str) -> Option<String> {
        let mut result = String::with_capacity(raw.len());
        let mut gap = false;
        let ops = self.parser.parse_line(raw, &SYNTAXES).ok()?;
        for (part, op) in ScopeRegionIterator::new(&ops, raw) {
            self.scopes.apply(op).ok()?;
            let part = part.trim_end_matches(['\r', '\n']);
            if part.is_empty() {
                continue;
            }
            if self.scopes.as_slice().iter().any(|&s| self.comment.is_prefix_of(s)) {
                gap = true;
                continue;
            }
            // 注释可以分隔两个词或运算符，移除时不能把它们拼成新词。
            if gap
                && !self.markup
                && !result.is_empty()
                && !result.ends_with(char::is_whitespace)
                && !part.starts_with(char::is_whitespace)
            {
                result.push(' ');
            }
            gap = false;
            result.push_str(part);
        }
        if gap && !self.markup {
            result.truncate(result.trim_end().len());
        }
        Some(result)
    }
}

pub struct Normalizer {
    rules: TextRules,
    ignore: Option<Regex>,
}

impl Normalizer {
    pub fn new(rules: &TextRules) -> Result<Self> {
        let ignore = if rules.pattern.is_empty() {
            None
        } else {
            Some(
                RegexBuilder::new(&rules.pattern)
                    .size_limit(2_000_000)
                    .build()
                    .context(tr!("text.bad_pattern"))?,
            )
        };
        Ok(Self { rules: rules.clone(), ignore })
    }

    fn keys(&self, d: &Document) -> (Vec<String>, Vec<usize>) {
        let parser =
            if self.rules.comments && d.longest <= 32 * 1024 { Comments::new(&d.language) } else { None };
        self.normalized(d, parser)
    }

    fn normalized(&self, d: &Document, mut parser: Option<Comments>) -> (Vec<String>, Vec<usize>) {
        let mut keys = vec![];
        let mut indexes = vec![];
        for idx in 0..d.count() {
            let line = d.line(idx);
            let mut value = if let Some(comments) = &mut parser {
                let Some(stripped) = comments.strip(d.raw(idx)) else {
                    // 无法可靠识别时，整份文件保留原文，避免遗漏真实改动。
                    return self.normalized(d, None);
                };
                stripped
            } else {
                line.to_owned()
            };
            if let Some(pat) = &self.ignore {
                value = pat.replace_all(&value, "").into_owned();
            }
            if self.rules.whitespace {
                value.retain(|c| !c.is_whitespace());
            }
            if self.rules.case {
                value = value.to_lowercase();
            }
            if (self.rules.blank || self.rules.comments && !line.trim().is_empty()) && value.trim().is_empty()
            {
                continue;
            }
            if !self.rules.line_endings {
                value.push_str(&d.raw(idx)[line.len()..]);
            }
            keys.push(value);
            indexes.push(idx);
        }
        (keys, indexes)
    }

    pub fn equal(&self, a: &Document, b: &Document) -> bool {
        self.keys(a).0 == self.keys(b).0
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Aligned {
    pub lines: [Option<usize>; 2],
    pub hunk: Option<usize>,
    pub ignored: bool,
}

#[derive(Clone, Debug)]
pub struct Hunk {
    pub ranges: [Range<usize>; 2],
    pub rows: Range<usize>,
}

#[derive(Clone, Default, Debug)]
pub struct Alignment {
    pub rows: Vec<Aligned>,
    pub hunks: Vec<Hunk>,
}

impl Alignment {
    pub fn diff(docs: &[Document; 2], rules: &TextRules) -> Result<Self> {
        ensure!(docs.iter().all(|d| d.count() <= 1_000_000), tr!("text.too_many_lines"));
        let normalizer = Normalizer::new(rules)?;
        let (a, ai) = normalizer.keys(&docs[0]);
        let (b, bi) = normalizer.keys(&docs[1]);
        let ops = capture_diff_slices_deadline(
            Algorithm::Patience,
            &a,
            &b,
            Some(Instant::now() + Duration::from_secs(3)),
        );
        let mut result = Self::default();
        let mut at = [0, 0];
        let idx = [&ai, &bi];
        for op in ops {
            let (tag, left, right) = op.as_tag_tuple();
            let ranges = [left, right];
            let different = tag != DiffTag::Equal;
            let start = result.rows.len();
            let hunk = different.then_some(result.hunks.len());
            let bounds = std::array::from_fn(|s| {
                let r = &ranges[s];
                let first = idx[s].get(r.start).copied().unwrap_or(docs[s].count());
                let end = if r.is_empty() { first } else { idx[s][r.end - 1] + 1 };
                first..end
            });
            for i in 0..ranges[0].len().max(ranges[1].len()) {
                let lines = std::array::from_fn(|s| ranges[s].clone().nth(i).map(|n| idx[s][n]));
                let to = [lines[0].unwrap_or(at[0]), lines[1].unwrap_or(at[1])];
                result.padding(&mut at, to);
                let ignored = !different
                    && lines[0].zip(lines[1]).is_some_and(|(l, r)| docs[0].raw(l) != docs[1].raw(r));
                result.rows.push(Aligned { lines, hunk, ignored });
                for s in 0..2 {
                    if lines[s].is_some() {
                        at[s] += 1;
                    }
                }
            }
            if different {
                result.hunks.push(Hunk { ranges: bounds, rows: start..result.rows.len() });
            }
        }
        result.padding(&mut at, [docs[0].count(), docs[1].count()]);
        Ok(result)
    }

    fn padding(&mut self, at: &mut [usize; 2], to: [usize; 2]) {
        while at[0] < to[0] || at[1] < to[1] {
            let lines = std::array::from_fn(|s| {
                if at[s] < to[s] {
                    let old = at[s];
                    at[s] += 1;
                    Some(old)
                } else {
                    None
                }
            });
            self.rows.push(Aligned { lines, hunk: None, ignored: true });
        }
    }

    pub fn take(&self, docs: &[Document; 2], hunk: usize, source: Side) -> Result<Document> {
        let s = source.index();
        let d = source.other().index();
        let h = self.hunks.get(hunk).context(tr!("text.pick_difference"))?;
        let mut text = docs[d].text.to_string();
        let range = docs[d].bytes(h.ranges[d].clone());
        let new = docs[s].lines(h.ranges[s].clone());
        text.replace_range(range, new);
        Ok(docs[d].with_text(text))
    }

    pub fn combine(&self, docs: &[Document; 2], choices: &[Choice]) -> String {
        let mut out = String::new();
        let mut pos = 0;
        for (i, h) in self.hunks.iter().enumerate() {
            let l = docs[0].bytes(h.ranges[0].clone());
            let r = docs[1].lines(h.ranges[1].clone());
            out.push_str(&docs[0].text[pos..l.start]);
            let left = &docs[0].text[l.clone()];
            match choices.get(i).copied().unwrap_or_default() {
                Choice::Left => out.push_str(left),
                Choice::Right => out.push_str(r),
                Choice::Both => {
                    out.push_str(left);
                    if !left.is_empty() && !left.ends_with(['\n', '\r']) && !r.is_empty() {
                        out.push_str(docs[0].eol);
                    }
                    out.push_str(r);
                }
                Choice::Skip => {}
            }
            pos = l.end;
        }
        out.push_str(&docs[0].text[pos..]);
        out
    }
}

#[derive(Copy, Clone, Default, Debug, Eq, PartialEq)]
pub enum Choice {
    #[default]
    Left,
    Right,
    Both,
    Skip,
}

pub fn auto_merge(base: &str, left: &str, right: &str) -> (String, usize) {
    let mut options = diffy::MergeOptions::new();
    // 即使文件末尾没有换行，也要让冲突提示单独占一行。
    options.set_incomplete_hunk_style(diffy::IncompleteHunkStyle::Git);
    match options.merge(base, left, right) {
        Ok(text) => (text, 0),
        Err(text) => {
            let mut output = String::with_capacity(text.len());
            let mut count = 0;
            let left = format!("<<<<<<< {}\n", Side::Left.label());
            let base = format!("||||||| {}\n", tr!("text.base_marker"));
            let right = format!(">>>>>>> {}\n", Side::Right.label());
            for line in text.split_inclusive('\n') {
                if line == "<<<<<<< ours\n" {
                    output.push_str(&left);
                    count += 1;
                } else if line == "||||||| original\n" {
                    output.push_str(&base);
                } else if line == ">>>>>>> theirs\n" {
                    output.push_str(&right);
                } else {
                    output.push_str(line);
                }
            }
            (output, count.max(1))
        }
    }
}

/// 只改冲突段。其余区域包括用户手动调整过的文字都原样保留。
pub fn resolve_conflicts(value: &str, choice: Choice, limit: usize) -> Result<String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Region {
        Text,
        Left,
        Base,
        Right,
    }
    let mut state = Region::Text;
    let mut resolved = 0;
    let mut output = String::with_capacity(value.len());
    // 标记里的称呼与生成时保持一致。
    let left = format!("<<<<<<< {}", Side::Left.label());
    let base = format!("||||||| {}", tr!("text.base_marker"));
    let right = format!(">>>>>>> {}", Side::Right.label());
    for line in value.split_inclusive('\n') {
        if resolved == limit {
            output.push_str(line);
            continue;
        }
        let text = line.trim_end_matches(['\n', '\r']);
        match (state, text) {
            (Region::Text, _) if text == left => state = Region::Left,
            (Region::Left, _) if text == base => state = Region::Base,
            (Region::Base, "=======") => state = Region::Right,
            (Region::Right, _) if text == right => {
                state = Region::Text;
                resolved += 1;
            }
            (_, _) if text == left || text == base || text == right => {
                bail!(tr!("text.conflict_marker_broken"))
            }
            (Region::Text, _) => output.push_str(line),
            (Region::Left, _) if matches!(choice, Choice::Left | Choice::Both) => output.push_str(line),
            (Region::Right, _) if matches!(choice, Choice::Right | Choice::Both) => output.push_str(line),
            _ => {}
        }
    }
    ensure!(state == Region::Text, tr!("text.incomplete_markers"));
    ensure!(resolved == limit, tr!("text.conflict_not_found"));
    Ok(output)
}

pub fn make_patch(left: &str, right: &str) -> String {
    diffy::create_patch(left, right).to_string()
}
pub fn apply_patch(original: &str, patch: &str) -> Result<String> {
    let p = diffy::Patch::from_str(patch).context(tr!("text.bad_patch"))?;
    diffy::apply(original, &p).context(tr!("text.patch_mismatch"))
}

pub fn replace(
    text: &str,
    query: &str,
    replacement: &str,
    regular: bool,
    case_sensitive: bool,
) -> Result<(String, usize)> {
    if query.is_empty() {
        bail!(tr!("text.empty_find"));
    }
    let pattern = if regular { query.to_owned() } else { regex::escape(query) };
    let re = RegexBuilder::new(&pattern).case_insensitive(!case_sensitive).size_limit(2_000_000).build()?;
    let mut result = String::with_capacity(text.len());
    let mut count = 0;
    let mut end = 0;
    for cap in re.captures_iter(text) {
        let m = cap.get(0).unwrap();
        result.push_str(&text[end..m.start()]);
        if regular {
            cap.expand(replacement, &mut result);
        } else {
            result.push_str(replacement);
        }
        ensure!(result.len() as u64 <= MAX_TEXT, tr!("text.replace_too_large"));
        end = m.end();
        count += 1;
    }
    result.push_str(&text[end..]);
    Ok((result, count))
}

/// 只给屏幕上可见的差异行计算字符范围，保持中文字符边界。
pub fn inline(left: &str, right: &str) -> [Vec<Range<usize>>; 2] {
    if left == right {
        return Default::default();
    }
    let offsets = |s: &str| s.char_indices().map(|p| p.0).chain([s.len()]).collect::<Vec<_>>();
    let (li, ri) = (offsets(left), offsets(right));
    let (lc, rc) = (left.chars().collect::<Vec<_>>(), right.chars().collect::<Vec<_>>());
    let mut result: [Vec<Range<usize>>; 2] = Default::default();
    for op in capture_diff_slices_deadline(
        Algorithm::Myers,
        &lc,
        &rc,
        Some(Instant::now() + Duration::from_millis(3)),
    ) {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        for (i, r, idx) in [(0, op.old_range(), &li), (1, op.new_range(), &ri)] {
            if !r.is_empty() {
                result[i].push(idx[r.start]..idx[r.end]);
            }
        }
    }
    result
}
