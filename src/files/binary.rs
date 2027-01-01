use crate::model::Side;
use crate::tr;
use anyhow::{Context, Result, ensure};
use memchr::memmem;
use std::{collections::VecDeque, ops::Range, sync::Arc};

pub const MAX_BINARY: usize = 256 * 1024 * 1024;

// 每一步只保存被换掉的片段。撤销和重做时交换片段，避免为每次输入保存整份文件。
#[derive(Clone)]
struct ByteChange {
    side: Side,
    at: usize,
    previous: Vec<u8>,
    written: usize,
    revision: u64,
}

#[derive(Clone)]
pub struct HexPair {
    pub bytes: [Arc<Vec<u8>>; 2],
    pub different: Vec<usize>,
    single: Option<Side>,
    undo: VecDeque<ByteChange>,
    redo: Vec<ByteChange>,
    revisions: [u64; 2],
    saved: [u64; 2],
    next_revision: u64,
}

impl HexPair {
    pub fn new(bytes: [Vec<u8>; 2]) -> Self {
        Self::open(bytes, None)
    }

    pub(super) fn open(bytes: [Vec<u8>; 2], single: Option<Side>) -> Self {
        let mut pair = Self {
            bytes: bytes.map(Arc::new),
            different: vec![],
            single,
            undo: VecDeque::new(),
            redo: vec![],
            revisions: [0; 2],
            saved: [0; 2],
            next_revision: 1,
        };
        pair.update_rows(0, 0, 1);
        pair
    }

    pub fn row(&self, side: Side, index: usize) -> &[u8] {
        let bytes = &self.bytes[side.index()];
        let start = index.saturating_mul(16).min(bytes.len());
        &bytes[start..(start + 16).min(bytes.len())]
    }
    pub fn len(&self) -> usize {
        self.bytes[0].len().max(self.bytes[1].len()).div_ceil(16)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dirty(&self, side: Side) -> bool {
        self.revisions[side.index()] != self.saved[side.index()]
    }
    pub fn revision(&self, side: Side) -> u64 {
        self.revisions[side.index()]
    }
    pub fn mark_saved(&mut self, side: Side, revision: u64) {
        self.saved[side.index()] = revision;
    }

    // 等长覆盖只需核对受影响的行，插入和删除则从变化处向后检查。
    fn update_rows(&mut self, at: usize, old: usize, new: usize) {
        if self.single.is_some() {
            return;
        }
        let start = at / 16;
        let end = if old == new { (at + new).div_ceil(16) } else { self.len() };
        let a = self.different.partition_point(|i| *i < start);
        let b = if old == new { self.different.partition_point(|i| *i < end) } else { self.different.len() };
        let [l, r] = &self.bytes;
        let rows = (start..end).filter(|i| {
            let off = i * 16;
            l.get(off..(off + 16).min(l.len())) != r.get(off..(off + 16).min(r.len()))
        });
        self.different.splice(a..b, rows);
    }

    pub fn edit(&mut self, side: Side, row: usize, data: &[u8]) -> Result<()> {
        let start = row.checked_mul(16).context(tr!("hex.position_out_of_range"))?;
        let end = start.saturating_add(16).min(self.bytes[side.index()].len());
        self.replace(side, start..end, data)?;
        Ok(())
    }

    pub fn replace(&mut self, side: Side, range: Range<usize>, data: &[u8]) -> Result<bool> {
        ensure!(self.single.is_none_or(|s| s == side), tr!("hex.open_side_first"));
        let i = side.index();
        let bytes = &mut self.bytes[i];
        let old = bytes.get(range.clone()).context(tr!("hex.selection_out_of_range"))?;
        ensure!(
            data.len() <= MAX_BINARY && bytes.len() - old.len() + data.len() <= MAX_BINARY,
            tr!("hex.too_large_after_edit")
        );
        if old == data {
            return Ok(false);
        }
        let at = range.start;
        let previous = Arc::make_mut(bytes).splice(range.clone(), data.iter().copied()).collect();
        self.undo.push_back(ByteChange {
            side,
            at,
            previous,
            written: data.len(),
            revision: self.revisions[i],
        });
        self.revisions[i] = self.next_revision;
        self.next_revision += 1;
        self.redo.clear();
        self.trim_history();
        self.update_rows(at, range.len(), data.len());
        Ok(true)
    }

    fn trim_history(&mut self) {
        let mut budget = 0usize;
        let mut keep = 0;
        for delta in self.undo.iter().rev().take(500) {
            budget += delta.previous.len().max(delta.written);
            if keep > 0 && budget > 64 * 1024 * 1024 {
                break;
            }
            keep += 1;
        }
        self.undo.drain(..self.undo.len() - keep);
    }

    pub fn history(&mut self, redo: bool) -> Result<(Side, usize)> {
        let mut delta = if redo { self.redo.pop() } else { self.undo.pop_back() }
            .context(tr!("common.nothing_to_restore"))?;
        let (side, at) = (delta.side, delta.at);
        let bytes = Arc::make_mut(&mut self.bytes[side.index()]);
        let new = delta.previous.len();
        let old = delta.written;
        delta.previous = bytes.splice(at..at + old, delta.previous).collect();
        delta.written = new;
        std::mem::swap(&mut delta.revision, &mut self.revisions[side.index()]);
        if redo {
            self.undo.push_back(delta);
        } else {
            self.redo.push(delta);
        }
        self.update_rows(at, old, new);
        Ok((side, at))
    }

    pub fn find(&self, side: Side, needle: &[u8], from: usize, backwards: bool) -> Option<usize> {
        if needle.is_empty() {
            return None;
        }
        let data = self.bytes[side.index()].as_slice();
        let start = from.min(data.len());
        if backwards {
            let limit = start.saturating_add(needle.len() - 1).min(data.len());
            memmem::rfind(&data[..limit], needle).or_else(|| memmem::rfind(data, needle))
        } else {
            memmem::find(&data[start..], needle).map(|n| n + start).or_else(|| memmem::find(data, needle))
        }
    }

    pub fn replace_all(&mut self, side: Side, needle: &[u8], replacement: &[u8]) -> Result<(usize, usize)> {
        ensure!(!needle.is_empty(), tr!("hex.enter_needle_form"));
        let data = &self.bytes[side.index()];
        let mut hits = memmem::find_iter(data, needle);
        let Some(first) = hits.next() else {
            return Ok((0, 0));
        };
        if needle == replacement {
            return Ok((0, first));
        }
        let mut out = Vec::new();
        let mut offset = first;
        let mut count = 0usize;
        for pos in std::iter::once(first).chain(hits) {
            count += 1;
            ensure!(
                data.len() - count * needle.len() + count * replacement.len() <= MAX_BINARY,
                tr!("hex.replace_too_large")
            );
            out.extend_from_slice(&data[offset..pos]);
            out.extend_from_slice(replacement);
            offset = pos + needle.len();
        }
        self.replace(side, first..offset, &out)?;
        Ok((count, first))
    }
}

pub fn hex_text(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(data.len() * 3);
    for byte in data {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(&mut out, "{byte:02X}");
    }
    out
}
pub fn parse_hex(s: &str) -> Result<Vec<u8>> {
    let digits = s.split_whitespace().collect::<String>();
    ensure!(
        digits.len().is_multiple_of(2) && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        tr!("hex.bytes_hint")
    );
    (0..digits.len()).step_by(2).map(|i| Ok(u8::from_str_radix(&digits[i..i + 2], 16)?)).collect()
}
