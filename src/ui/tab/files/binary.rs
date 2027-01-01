use super::*;
use anyhow::{Context as _, ensure};
use bucolic::files::HexPair;
use bucolic::tr;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::ui::tab) enum Panel {
    Find,
    Replace,
    Go,
}

#[derive(Default)]
pub(super) struct Cursor {
    at: usize,
    anchor: Option<usize>,
    drag: Option<usize>,
    text: bool,
    insert: bool,
    high: Option<u8>,
    composing: String,
}

impl Cursor {
    pub(super) fn pending(&self) -> bool {
        self.high.is_some()
    }
    fn selection(&self) -> Range<usize> {
        let a = self.anchor.unwrap_or(self.at);
        a.min(self.at)..a.max(self.at)
    }
    fn select(&mut self, range: Range<usize>) {
        self.at = range.start;
        self.anchor = (range.start != range.end).then_some(range.end);
        self.high = None;
        self.drag = None;
        self.composing.clear();
    }
}

pub(super) struct BinaryUi {
    pub(super) cursor: Cursor,
    pub(super) panel: Option<Panel>,
    replacement: Field,
    offset: Field,
    find_text: bool,
}
impl BinaryUi {
    pub fn new(w: &mut Window, cx: &mut Context<Tab>) -> Self {
        let replacement = field("", tr!("hex.replace_hint"), w, cx);
        let offset = field("", tr!("hex.offset_hint"), w, cx);
        cx.subscribe_in(&replacement, w, |s, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                s.hex_replace(false, w, cx);
            }
        })
        .detach();
        cx.subscribe_in(&offset, w, |s, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                s.hex_jump(w, cx);
            }
        })
        .detach();
        Self { cursor: Cursor::default(), panel: None, replacement, offset, find_text: false }
    }
}

fn character(bytes: &[u8], at: usize) -> Option<char> {
    let first = *bytes.get(at)?;
    let count = match first {
        0..=127 => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    std::str::from_utf8(bytes.get(at..at + count)?).ok()?.chars().next()
}

// 右栏按完整字符移动，即使一个中文字跨了两行也不截断它。
fn char_start(bytes: &[u8], at: usize) -> usize {
    if at >= bytes.len() || bytes[at] & 0xc0 != 0x80 {
        return at;
    }
    (at.saturating_sub(3)..at)
        .rev()
        .find(|&i| character(bytes, i).is_some_and(|c| i + c.len_utf8() > at))
        .unwrap_or(at)
}
fn char_end(bytes: &[u8], at: usize) -> usize {
    let start = char_start(bytes, at);
    (start + character(bytes, start).map_or(1, char::len_utf8)).min(bytes.len())
}

impl FileUi {
    fn hex(&self) -> &HexPair {
        let Some(Data::Hex(data)) = self.data() else { unreachable!() };
        data
    }
    fn hex_mut(&mut self) -> &mut HexPair {
        let Some(Loaded { data: Data::Hex(data), .. }) = &mut self.loaded else { unreachable!() };
        data
    }
    fn byte_count(&self, side: Side) -> usize {
        self.hex().bytes[side.index()].len()
    }
    fn hex_row_count(&self) -> usize {
        if self.only_diff {
            self.hex().different.len()
        } else {
            self.hex().bytes.iter().map(|b| b.len() / 16 + 1).max().unwrap_or(1)
        }
    }
}

impl Tab {
    pub(super) fn hex_bookmark(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.file.byte_count(self.side) < row * 16 && self.single.is_none() {
            self.side = self.side.other();
        }
        let at = (row * 16).min(self.file.byte_count(self.side));
        self.file.binary.cursor.select(at..at);
        self.hex_reveal(true, cx);
    }

    fn hex_range(&self, one: bool) -> Range<usize> {
        let c = &self.file.binary.cursor;
        let data = &self.file.hex().bytes[self.side.index()];
        let mut range = c.selection();
        if one && range.is_empty() {
            range.end = if c.text { char_end(data, c.at) } else { (c.at + 1).min(data.len()) };
        }
        range
    }

    fn hex_reveal(&mut self, center: bool, cx: &mut Context<Self>) {
        let f = &mut self.file;
        let row = f.binary.cursor.at / 16;
        f.cursor = Some(row);
        let pos = if f.only_diff {
            f.hex().different.binary_search(&row).unwrap_or_else(|_| {
                f.only_diff = false;
                row
            })
        } else {
            row
        };
        self.motion.stop();
        self.scroll
            .scroll_to_item(pos, if center { ScrollStrategy::Center } else { ScrollStrategy::Nearest });
        cx.notify();
    }

    fn hex_changed(&mut self, at: usize, cx: &mut Context<Self>) {
        self.keep_edit(cx);
        let f = &mut self.file;
        f.dirty[0] = f.hex().dirty(Side::Left);
        f.dirty[1] = f.hex().dirty(Side::Right);
        f.binary.cursor.select(at..at);
        self.hex_reveal(false, cx);
        self.info(
            if self.file.dirty[self.side.index()] { tr!("hex.unsaved_hint") } else { tr!("hex.unchanged") },
            cx,
        );
        cx.emit(TabEvent::Refresh);
    }

    pub(super) fn hex_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if !redo && self.file.binary.cursor.high.take().is_some() {
            self.info(tr!("hex.byte_cancelled"), cx);
            return;
        }
        match self.file.hex_mut().history(redo) {
            Ok((side, at)) => {
                self.side = side;
                self.hex_changed(at, cx);
                self.info(if redo { tr!("actions.redone") } else { tr!("actions.undone") }, cx);
            }
            Err(e) => self.fail(e.to_string(), cx),
        }
    }

    pub(super) fn hex_copy_side(&mut self, from: Side, cx: &mut Context<Self>) {
        if self.single.is_some() {
            return;
        }
        let dest = from.other();
        let selected = self.hex_range(false);
        let row = self.file.cursor.unwrap_or(0);
        let h = self.file.hex_mut();
        let out = if selected.is_empty() {
            let bytes = h.row(from, row).to_owned();
            if bytes.is_empty() {
                self.fail(tr!("hex.row_empty"), cx);
                return;
            }
            h.edit(dest, row, &bytes).map(|()| row * 16)
        } else {
            let Some(bytes) = h.bytes[from.index()].get(selected.clone()).map(<[u8]>::to_vec) else {
                self.fail(tr!("hex.range_missing"), cx);
                return;
            };
            let at = selected.start;
            let end = selected.end.min(h.bytes[dest.index()].len());
            h.replace(dest, at..end, &bytes).map(|_| at)
        };
        match out {
            Ok(at) => {
                self.side = dest;
                self.hex_changed(at, cx);
            }
            Err(e) => self.fail(e.to_string(), cx),
        }
    }

    fn hex_write(&mut self, bytes: &[u8], typed: bool, cx: &mut Context<Self>) -> Result<()> {
        ensure!(self.hex_editable(), tr!("hex.wait_operation"));
        let c = &self.file.binary.cursor;
        let mut range = c.selection();
        let data = &self.file.hex().bytes[self.side.index()];
        if c.text && typed && range.is_empty() {
            range.start = char_start(data, range.start);
            range.end = range.start;
        }
        if range.is_empty() && !c.insert {
            if c.text && typed {
                for _ in std::str::from_utf8(bytes)?.chars() {
                    range.end = char_end(data, range.end);
                }
            } else {
                range.end = (range.start + bytes.len()).min(data.len());
            }
        }
        let next = range.start + bytes.len();
        self.file.hex_mut().replace(self.side, range, bytes)?;
        self.hex_changed(next, cx);
        Ok(())
    }

    fn hex_editable(&self) -> bool {
        self.confirm.is_none() && self.modal.is_none() && matches!(self.file.data(), Some(Data::Hex(_)))
    }

    fn hex_input(&mut self, text: &str, cx: &mut Context<Self>) -> Result<()> {
        if text.is_empty() || !self.hex_editable() || self.file.hex_row_count() == 0 {
            return Ok(());
        }
        self.file.binary.cursor.composing.clear();
        if self.file.binary.cursor.text {
            return self.hex_write(text.as_bytes(), true, cx);
        }
        if text.len() == 1 {
            if text == " " {
                return Ok(());
            }
            let digit =
                text.chars().next().and_then(|c| c.to_digit(16)).context(tr!("hex.hex_digits"))? as u8;
            if let Some(high) = self.file.binary.cursor.high.take() {
                self.hex_write(&[(high << 4) | digit], false, cx)
            } else {
                self.keep_edit(cx);
                self.file.binary.cursor.high = Some(digit);
                self.info(tr!("hex.one_more_digit"), cx);
                Ok(())
            }
        } else {
            self.hex_write(&parse_hex(text)?, false, cx)
        }
    }

    fn hex_remove(&mut self, back: bool, cx: &mut Context<Self>) -> Result<()> {
        if self.file.binary.cursor.high.take().is_some() {
            self.info(tr!("hex.byte_cancelled"), cx);
            return Ok(());
        }
        let mut range = self.hex_range(!back);
        if range.is_empty() && back {
            let before = range.start.saturating_sub(1);
            range.start = if self.file.binary.cursor.text {
                char_start(&self.file.hex().bytes[self.side.index()], before)
            } else {
                before
            };
        }
        let pos = range.start;
        self.file.hex_mut().replace(self.side, range, &[])?;
        self.hex_changed(pos, cx);
        Ok(())
    }

    fn hex_clipboard(&mut self, cut: bool, cx: &mut Context<Self>) -> Result<()> {
        let range = self.hex_range(true);
        ensure!(range.len() <= 16 * 1024 * 1024, tr!("hex.copy_too_large"));
        ensure!(!range.is_empty(), tr!("hex.pick_first"));
        let data = &self.file.hex().bytes[self.side.index()][range];
        let text = if self.file.binary.cursor.text {
            let text = std::str::from_utf8(data).context(tr!("hex.not_utf8"))?;
            ensure!(!text.contains('\0'), tr!("hex.has_nul"));
            text.to_owned()
        } else {
            hex_text(data)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if cut {
            self.hex_remove(false, cx)?;
        } else {
            self.info(tr!("hex.copied"), cx);
        }
        Ok(())
    }

    fn hex_move(&mut self, key: &str, ctrl: bool, shift: bool, w: &Window, cx: &mut Context<Self>) {
        let c = &self.file.binary.cursor;
        let bytes = &self.file.hex().bytes[self.side.index()];
        let pos = c.at;
        let page = page_rows(&self.scroll, self.hex_sizes(w).2) * 16;
        let next = match key {
            "left" if c.text => char_start(bytes, pos.saturating_sub(1)),
            "right" if c.text => char_end(bytes, pos),
            "left" => pos.saturating_sub(1),
            "right" => pos + 1,
            "up" => pos.saturating_sub(16),
            "down" => pos + 16,
            "pageup" => pos.saturating_sub(page),
            "pagedown" => pos + page,
            "home" if ctrl => 0,
            "end" if ctrl => bytes.len(),
            "home" => pos / 16 * 16,
            "end" => pos / 16 * 16 + 15,
            _ => pos,
        }
        .min(bytes.len());
        let next = if c.text { char_start(bytes, next) } else { next };
        let c = &mut self.file.binary.cursor;
        c.high = None;
        c.drag = None;
        c.anchor = shift.then_some(c.anchor.unwrap_or(pos));
        c.at = next;
        self.hex_reveal(false, cx);
    }

    fn hex_mode(&mut self, text: bool, w: &mut Window, cx: &mut Context<Self>) {
        let pos = self.file.binary.cursor.at;
        if text && self.file.binary.cursor.selection().is_empty() {
            self.file.binary.cursor.at = char_start(&self.file.hex().bytes[self.side.index()], pos);
        }
        self.file.binary.cursor.text = text;
        self.file.binary.cursor.high = None;
        self.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn hex_key(&mut self, k: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        if !self.hex_editable() {
            return;
        }
        let ctrl = k.modifiers.control || k.modifiers.platform;
        let key = k.key.as_str();
        if self.file.only_diff && self.file.hex_row_count() == 0 && !(ctrl && matches!(key, "z" | "y")) {
            return;
        }
        let result = match (ctrl, key) {
            (true, "c" | "x") => self.hex_clipboard(key == "x", cx),
            (true, "v") => cx
                .read_from_clipboard()
                .and_then(|c| c.text())
                .context(tr!("actions.no_clipboard_text"))
                .and_then(|s| {
                    if self.file.binary.cursor.text {
                        self.hex_write(s.as_bytes(), true, cx)
                    } else {
                        let bytes = parse_hex(&s)?;
                        ensure!(!bytes.is_empty(), tr!("hex.nothing_to_paste"));
                        self.hex_write(&bytes, false, cx)
                    }
                }),
            (false, "backspace" | "delete") => self.hex_remove(key == "backspace", cx),
            _ => {
                match (ctrl, key) {
                    (true, "a") => {
                        let len = self.file.byte_count(self.side);
                        self.file.binary.cursor.select(0..len);
                        self.hex_reveal(false, cx);
                    }
                    (true, "z" | "y") => self.hex_history(key == "y" || k.modifiers.shift, cx),
                    (true, "left" | "right") => {
                        self.hex_copy_side(if key == "left" { Side::Right } else { Side::Left }, cx)
                    }
                    (false, "tab") => self.hex_mode(!self.file.binary.cursor.text, w, cx),
                    (false, "insert") => self.file.binary.cursor.insert = !self.file.binary.cursor.insert,
                    (false, "enter") if self.file.binary.cursor.text => {
                        if let Err(e) = self.hex_write(b"\n", true, cx) {
                            self.fail(e.to_string(), cx);
                        }
                    }
                    (false, "left" | "right" | "up" | "down" | "pageup" | "pagedown")
                    | (_, "home" | "end") => self.hex_move(key, ctrl, k.modifiers.shift, w, cx),
                    _ => return,
                }
                Ok(())
            }
        };
        if let Err(e) = result {
            self.fail(e.to_string(), cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::ui::tab) fn hex_panel(
        &mut self,
        panel: Option<Panel>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.file.data(), Some(Data::Hex(_))) {
            return;
        }
        let b = &mut self.file.binary;
        if panel != Some(Panel::Go) && b.panel.is_none() && value(&self.search, cx).is_empty() {
            b.find_text = b.cursor.text;
        }
        b.panel = panel;
        match panel {
            None => self.focus.focus(w, cx),
            Some(Panel::Go) => b.offset.update(cx, |s, cx| s.focus(w, cx)),
            _ => self.search.update(cx, |s, cx| s.focus(w, cx)),
        }
        cx.notify();
    }

    pub(in crate::ui::tab) fn hex_escape(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.file.binary.cursor;
        if c.high.take().is_some() {
            self.info(tr!("hex.byte_cancelled"), cx);
        } else if self.file.binary.panel.is_some() {
            self.hex_panel(None, w, cx);
        } else {
            c.anchor = None;
            self.focus.focus(w, cx);
        }
        cx.notify();
    }

    pub(in crate::ui::tab) fn hex_pending(&self) -> bool {
        self.file.binary.cursor.high.is_some()
    }

    fn hex_jump(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.hex_editable() {
            return;
        }
        let address = value(&self.file.binary.offset, cx);
        let address = address.trim();
        let pos = if let Some(hex) = address.strip_prefix("0x").or_else(|| address.strip_prefix("0X")) {
            usize::from_str_radix(hex, 16)
        } else {
            address.parse::<usize>()
        };
        let len = self.file.byte_count(self.side);
        if let Ok(at) = pos
            && at <= len
        {
            self.file.binary.cursor.select(at..at);
            self.hex_panel(None, w, cx);
            self.hex_reveal(true, cx);
            self.info(tr!("hex.jumped", format!("{at:08X}")), cx);
        } else {
            self.fail(tr!("hex.offset_range", len), cx);
        }
    }

    fn hex_query(&self, input: &Field, cx: &App) -> Result<Vec<u8>> {
        let query = value(input, cx);
        if self.file.binary.find_text { Ok(query.into_bytes()) } else { parse_hex(&query) }
    }

    fn hex_needle(&self, cx: &App) -> Result<Vec<u8>> {
        let needle = self.hex_query(&self.search, cx)?;
        ensure!(!needle.is_empty(), tr!("hex.enter_needle"));
        Ok(needle)
    }

    pub(in crate::ui::tab) fn hex_find(&mut self, prev: bool, cx: &mut Context<Self>) {
        if !self.hex_editable() {
            return;
        }
        let needle = match self.hex_needle(cx) {
            Ok(v) => v,
            Err(e) => {
                self.fail(e.to_string(), cx);
                return;
            }
        };
        let range = self.hex_range(false);
        let from = if prev { range.start } else { range.end };
        if let Some(at) = self.file.hex().find(self.side, &needle, from, prev) {
            self.file.binary.cursor.select(at..at + needle.len());
            self.file.binary.cursor.text = self.file.binary.find_text;
            self.hex_reveal(true, cx);
            let wrap = if prev && at >= from || !prev && at < from { tr!("hex.wrapped") } else { "" };
            self.info(tr!("hex.found", wrap, self.side, format!("{at:08X}"), needle.len()), cx);
        } else {
            self.info(tr!("hex.no_match", self.side), cx);
        }
    }

    pub(super) fn hex_difference(&mut self, prev: bool, cx: &mut Context<Self>) {
        let f = &self.file;
        let changes = &f.hex().different;
        if changes.is_empty() {
            self.info(tr!("hex.no_more_differences"), cx);
            return;
        }
        let row = match (prev, f.cursor) {
            (false, Some(i)) => changes[changes.partition_point(|&r| r <= i) % changes.len()],
            (true, Some(i)) => {
                changes[(changes.partition_point(|&r| r < i) + changes.len() - 1) % changes.len()]
            }
            (false, None) => changes[0],
            _ => changes[changes.len() - 1],
        };
        let [l, r] = Side::BOTH.map(|side| f.hex().row(side, row));
        let pos = row * 16 + (0..16).find(|&i| l.get(i) != r.get(i)).unwrap_or(0);
        if f.byte_count(self.side) <= pos {
            self.side = self.side.other();
        }
        self.file.binary.cursor.select(pos..pos + 1);
        self.hex_reveal(true, cx);
        self.info(tr!("hex.difference_at", format!("{pos:08X}")), cx);
    }

    fn hex_replace(&mut self, all: bool, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.hex_editable() {
            return;
        }
        let mut run = || -> Result<()> {
            let needle = self.hex_needle(cx)?;
            let replacement = self.hex_query(&self.file.binary.replacement, cx)?;
            ensure!(needle != replacement, tr!("hex.same_find_replace"));
            if all {
                let (count, at) = self.file.hex_mut().replace_all(self.side, &needle, &replacement)?;
                if count > 0 {
                    self.hex_changed(at, cx);
                    self.file.binary.cursor.select(at..at + replacement.len());
                    self.hex_reveal(true, cx);
                }
                self.info(tr!("hex.replaced", self.side, count), cx);
            } else {
                let mut range = self.hex_range(false);
                if self.file.hex().bytes[self.side.index()][range.clone()] != needle {
                    let Some(pos) = self.file.hex().find(self.side, &needle, range.end, false) else {
                        self.info(tr!("hex.not_found"), cx);
                        return Ok(());
                    };
                    range = pos..pos + needle.len();
                }
                self.file.hex_mut().replace(self.side, range.clone(), &replacement)?;
                let next = range.start + replacement.len();
                self.hex_changed(next, cx);
                self.hex_find(false, cx);
                self.info(tr!("hex.replaced_one"), cx);
            }
            Ok(())
        };
        if let Err(e) = run() {
            self.fail(e.to_string(), cx);
        }
    }

    fn hex_click(
        &mut self,
        side: Side,
        at: usize,
        as_text: bool,
        shift: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.hex_editable() {
            return;
        }
        let bytes = &self.file.hex().bytes[side.index()];
        let at = if as_text { char_start(bytes, at) } else { at };
        let anchor = if shift && side == self.side {
            self.file.binary.cursor.anchor.unwrap_or(self.file.binary.cursor.at)
        } else {
            at
        };
        let end = if shift && at >= anchor {
            if as_text { char_end(bytes, at) } else { (at + 1).min(bytes.len()) }
        } else {
            at
        };
        self.side = side;
        self.file.cursor = Some(at / 16);
        let c = &mut self.file.binary.cursor;
        c.select(at..at);
        c.text = as_text;
        c.at = end;
        c.anchor = (anchor != end).then_some(anchor);
        c.drag = Some(anchor);
        self.focus.focus(w, cx);
        cx.notify();
    }

    fn hex_drag(&mut self, side: Side, at: usize, cx: &mut Context<Self>) {
        let c = &self.file.binary.cursor;
        let Some(anchor) = c.drag else {
            return;
        };
        if self.side != side || !self.hex_editable() {
            return;
        }
        let bytes = &self.file.hex().bytes[side.index()];
        let start = |i| if c.text { char_start(bytes, i) } else { i };
        let end = |i| if c.text { char_end(bytes, i) } else { (i + 1).min(bytes.len()) };
        let (tail, head) = if at < anchor { (end(anchor), start(at)) } else { (start(anchor), end(at)) };
        if (c.anchor, c.at) != (Some(tail), head) {
            let c = &mut self.file.binary.cursor;
            c.anchor = Some(tail);
            c.at = head;
            self.file.cursor = Some(at / 16);
            cx.notify();
        }
    }

    fn hex_tools(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let c = &self.file.binary.cursor;
        let dual = self.single.is_none();
        let compact = w.viewport_size().width < px(1130.);
        let mut bar =
            h().flex_shrink_0().h(px(33.)).px(px(10.)).gap(px(4.)).border_b_1().border_color(p.line);
        if dual {
            let only = self.file.only_diff;
            bar = bar
                .child(
                    chip(
                        "hex-filter",
                        if only { tr!("hex.show_all") } else { tr!("common.differences_only") },
                        only,
                        p,
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.file.only_diff = !only;
                        s.scroll = UniformListScrollHandle::new();
                        s.motion.stop();
                        if !only {
                            s.file.cursor = None;
                            s.hex_difference(false, cx);
                        } else {
                            s.hex_reveal(true, cx);
                        }
                        s.focus.focus(w, cx);
                        cx.notify();
                    })),
                )
                .child(
                    btn("hex-previous", "chevron-up", "", Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, _, cx| s.hex_difference(true, cx))),
                )
                .child(
                    btn("hex-next", "chevron-down", "", Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, _, cx| s.hex_difference(false, cx))),
                )
                .child(
                    btn(
                        "hex-left",
                        "arrow-left",
                        if compact { "" } else { tr!("common.left") },
                        Tone::Border,
                        p,
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.hex_copy_side(Side::Right, cx))),
                )
                .child(
                    btn(
                        "hex-right",
                        "arrow-right",
                        if compact { "" } else { tr!("common.right") },
                        Tone::Border,
                        p,
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.hex_copy_side(Side::Left, cx))),
                )
                .child(sep(p));
        }
        for (i, label) in [tr!("rules.bytes"), tr!("hex.text")].into_iter().enumerate() {
            bar = bar.child(
                chip(("hex-zone", i), label, c.text == (i == 1), p)
                    .on_click(cx.listener(move |s, _, w, cx| s.hex_mode(i == 1, w, cx))),
            );
        }
        bar.child(
            btn(
                "hex-insert",
                "",
                if c.insert { tr!("hex.insert") } else { tr!("common.overwrite") },
                if c.insert { Tone::On } else { Tone::Border },
                p,
            )
            .on_click(cx.listener(|s, _, w, cx| {
                s.file.binary.cursor.insert = !s.file.binary.cursor.insert;
                s.focus.focus(w, cx);
                cx.notify();
            })),
        )
        .child(
            btn("hex-undo", "undo-2", "", Tone::Ghost, p)
                .on_click(cx.listener(|s, _, _, cx| s.hex_history(false, cx))),
        )
        .child(
            btn("hex-redo", "redo-2", "", Tone::Ghost, p)
                .on_click(cx.listener(|s, _, _, cx| s.hex_history(true, cx))),
        )
        .child(flex())
        .child(
            btn("hex-jump", "crosshair", tr!("hex.jump"), Tone::Ghost, p)
                .on_click(cx.listener(|s, _, w, cx| s.hex_panel(Some(Panel::Go), w, cx))),
        )
        .child(
            btn("hex-find", "replace", tr!("actions.find_replace"), Tone::Ghost, p)
                .on_click(cx.listener(|s, _, w, cx| s.hex_panel(Some(Panel::Replace), w, cx))),
        )
        .child(
            btn(
                "hex-save",
                "save",
                if !dual {
                    tr!("common.save")
                } else if self.side == Side::Left {
                    tr!("actions.save_left")
                } else {
                    tr!("actions.save_right")
                },
                Tone::Border,
                p,
            )
            .on_click(cx.listener(|s, _, w, cx| s.save_current(false, w, cx))),
        )
        .child(
            btn("hex-more", "ellipsis", "", Tone::Ghost, p)
                .on_click(cx.listener(|s, _, _, cx| s.show(Dialog::FileTools, cx))),
        )
    }

    fn hex_search_bar(&self, panel: Panel, p: Palette, cx: &mut Context<Self>) -> Div {
        let b = &self.file.binary;
        let mut bar = h().h(px(33.)).flex_shrink_0().bg(p.subtle).gap(px(6.)).px(px(12.)).child(strong(
            self.side.label(),
            12.,
            p.accent,
        ));
        if panel == Panel::Go {
            bar = bar
                .child(text(tr!("hex.jump_to"), 13., p.muted))
                .child(div().w(px(290.)).child(compact_input(&b.offset, p).cleanable(true)))
                .child(
                    btn("jump", "arrow-right", tr!("hex.jump"), Tone::Primary, p)
                        .on_click(cx.listener(|s, _, w, cx| s.hex_jump(w, cx))),
                )
                .child(flex());
        } else {
            for (i, label) in [tr!("rules.bytes"), tr!("hex.text")].into_iter().enumerate() {
                bar = bar.child(chip(("query-mode", i), label, b.find_text == (i == 1), p).on_click(
                    cx.listener(move |s, _, w, cx| {
                        s.file.binary.find_text = i == 1;
                        s.search.update(cx, |e, cx| e.focus(w, cx));
                        cx.notify();
                    }),
                ));
            }
            bar = bar
                .child(flex().child(compact_input(&self.search, p).cleanable(true)))
                .child(
                    btn("before", "chevron-up", "", Tone::Border, p)
                        .on_click(cx.listener(|s, _, _, cx| s.hex_find(true, cx))),
                )
                .child(
                    btn("after", "chevron-down", tr!("common.find"), Tone::Border, p)
                        .on_click(cx.listener(|s, _, _, cx| s.hex_find(false, cx))),
                );
            if panel == Panel::Replace {
                bar = bar
                    .child(flex().child(compact_input(&b.replacement, p).cleanable(true)))
                    .child(
                        btn("replace-next", "", tr!("common.replace"), Tone::Border, p)
                            .on_click(cx.listener(|s, _, w, cx| s.hex_replace(false, w, cx))),
                    )
                    .child(
                        btn("replace-all", "", tr!("common.replace_all"), Tone::Primary, p)
                            .on_click(cx.listener(|s, _, w, cx| s.hex_replace(true, w, cx))),
                    );
            } else {
                bar = bar.child(
                    btn("replace-open", "replace", tr!("common.replace"), Tone::Border, p)
                        .on_click(cx.listener(|s, _, w, cx| s.hex_panel(Some(Panel::Replace), w, cx))),
                );
            }
        }
        bar.child(
            btn("close-query", "x", "", Tone::Ghost, p)
                .on_click(cx.listener(|s, _, w, cx| s.hex_panel(None, w, cx))),
        )
    }

    fn hex_sizes(&self, w: &Window) -> (f32, f32, f32) {
        let width = f32::from(w.viewport_size().width) / if self.single.is_some() { 1. } else { 2. };
        let address = if width < 550. { 62. } else { 82. };
        let unit = ((width - address - 26.) / 48.).clamp(7.4, 17.);
        let font = (unit * 1.38).min(self.shared.settings.borrow().font_size as f32);
        (address, unit, font)
    }

    fn hex_heading(&self, p: Palette, w: &Window) -> Div {
        let (address, unit, font) = self.hex_sizes(w);
        let mut header = h().h(px(22.)).bg(p.bg).border_b_1().border_color(p.line).flex_shrink_0();
        for side in Side::BOTH {
            if self.single.is_some_and(|active| active != side) {
                continue;
            }
            let mut pane = h()
                .flex_1()
                .border_l_1()
                .border_color(p.line)
                .child(text(tr!("hex.position"), 12., p.muted).w(px(address)).text_center());
            for i in 0..16 {
                let here = self.side == side && i == self.file.binary.cursor.at % 16;
                pane = pane.child(
                    text(format!("{i:02X}"), font.min(12.), if here { p.accent } else { p.faint })
                        .font_family(mono())
                        .w(px(2. * unit))
                        .text_center(),
                );
            }
            header = header.child(pane.child(text(tr!("hex.text_utf8"), 12., p.muted).ml(px(14.))));
        }
        header
    }

    fn hex_row(&self, row: usize, p: Palette, w: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let f = &self.file;
        let pair = f.hex();
        let c = &f.binary.cursor;
        let selected = c.selection();
        let (address, unit, font) = self.hex_sizes(w);
        let mut line = h()
            .id(("binary-row", row))
            .h(px(row_height(font)))
            .w_full()
            .bg(if f.cursor == Some(row) { p.subtle } else { p.panel })
            .when(f.marked.contains(&row), |s| s.border_l_2().border_color(p.amber));
        for side in Side::BOTH {
            if self.single.is_some_and(|s| s != side) {
                continue;
            }
            let data = &pair.bytes[side.index()];
            let other = &pair.bytes[side.other().index()];
            let mut pane = h()
                .id(("byte-pane", side.index()))
                .flex_1()
                .h_full()
                .overflow_hidden()
                .border_l_1()
                .border_color(p.line)
                .child(
                    h().w(px(address)).flex_shrink_0().justify_center().child(
                        text(
                            format!("{:08X}", 16 * row),
                            font.min(if address < 70. { 11. } else { 12.5 }),
                            if self.side == side && f.cursor == Some(row) { p.accent } else { p.faint },
                        )
                        .font_family(mono()),
                    ),
                );
            for as_text in [false, true] {
                let mut strip = h()
                    .id(("byte-strip", usize::from(as_text)))
                    .h_full()
                    .flex_shrink_0()
                    .when(as_text, |a| a.ml(px(9.)).pl(px(5.)).border_l_1().border_color(p.line));
                for col in 0..16 {
                    let pos = row * 16 + col;
                    let byte = data.get(pos);
                    let current = self.side == side && pos == c.at;
                    let active = current && c.text == as_text;
                    let diff = self.single.is_none() && byte != other.get(pos);
                    let marked = self.side == side && selected.contains(&pos);
                    let mut color = if as_text { p.muted } else { p.text };
                    let mut bg = if diff {
                        if side == Side::Left { p.red_bg } else { p.green_bg }
                    } else {
                        transparent_black()
                    };
                    if marked || current {
                        bg = p.active;
                        color = p.accent;
                    }
                    if active {
                        bg = p.primary;
                        color = white();
                    }
                    let value = if !as_text
                        && current
                        && let Some(high) = c.high
                    {
                        format!("{high:X}_")
                    } else if let Some(byte) = byte {
                        if as_text {
                            character(data, pos).filter(|c| !c.is_control()).unwrap_or('·').to_string()
                        } else {
                            format!("{byte:02X}")
                        }
                    } else if pos == data.len() {
                        "+".into()
                    } else {
                        String::new()
                    };
                    let mut cell = h()
                        .id(("byte", col))
                        .w(px(unit * if as_text { 1. } else { 2. }))
                        .flex_shrink_0()
                        .justify_center()
                        .h_full()
                        .bg(bg)
                        .when(current && !active, |a| a.border_1().border_color(p.accent))
                        .child(
                            text(value, if as_text { font.min(unit + 1.) } else { font }, color)
                                .font_family(mono())
                                .whitespace_nowrap(),
                        );
                    if pos <= data.len() {
                        cell = cell
                            .cursor_text()
                            .hover(move |a| a.bg(if active { p.primary } else { p.hover }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                                    s.hex_click(side, pos, as_text, e.modifiers.shift, w, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_move(cx.listener(move |s, e: &MouseMoveEvent, _, cx| {
                                if e.dragging() {
                                    s.hex_drag(side, pos, cx);
                                }
                            }));
                    }
                    strip = strip.child(cell);
                }
                pane = pane.child(strip);
            }
            line = line.child(pane);
        }
        line
    }

    pub(super) fn hex_view(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let f = &self.file;
        let mut root = v().flex_1().overflow_hidden().bg(p.panel).child(self.hex_tools(p, w, cx));
        if let Some(panel) = f.binary.panel {
            root = root.child(self.hex_search_bar(panel, p, cx));
        }
        root = root.child(self.file_columns(p, cx)).child(self.hex_heading(p, w));
        let count = f.hex_row_count();
        let list = uniform_list(
            "hex-list",
            count,
            cx.processor(move |s, range: Range<usize>, w, cx| {
                range
                    .filter_map(|pos| {
                        let row = if s.file.only_diff { *s.file.hex().different.get(pos)? } else { pos };
                        Some(s.hex_row(row, p, w, cx))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        if count == 0 {
            root = root.child(empty(
                "circle-check",
                tr!("hex.no_differences"),
                tr!("hex.no_differences_hint"),
                p,
            ));
        } else {
            let view = cx.entity();
            let focus = self.focus.clone();
            let input = canvas(
                |_, _, _| (),
                move |bounds, _, w, cx| {
                    w.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                },
            )
            .absolute()
            .inset_0();
            root = root.child(
                v().relative()
                    .flex_1()
                    .child(list)
                    .child(self.motion.list(&self.scroll, cx))
                    .child(Scrollbar::vertical(&self.scroll))
                    .when(self.hex_editable(), |v| v.child(input))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|s, _, _, _| s.file.binary.cursor.drag = None),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|s, _, _, _| s.file.binary.cursor.drag = None),
                    ),
            );
        }
        let c = &f.binary.cursor;
        let at = c.at;
        root.child(
            h().h(px(24.))
                .gap(px(14.))
                .px(px(14.))
                .flex_shrink_0()
                .bg(p.subtle)
                .child(strong(format!("{} · 0x{at:08X}  ({at})", self.side), 12., p.accent))
                .child(text(tr!("hex.selected_bytes", c.selection().len()), 12., p.text))
                .child(text(if c.text { tr!("hex.text_utf8") } else { tr!("hex.hexadecimal") }, 12., p.muted))
                .when(!c.composing.is_empty(), |a| a.child(cut(c.composing.clone(), 13., p.accent)))
                .child(flex())
                .child(cut(tr!("hex.keys_hint"), 12., p.muted)),
        )
    }
}

// 只把输入法正在组合的文字交给系统，提交后才真正改写文件内容。
impl EntityInputHandler for Tab {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf16 = self.file.binary.cursor.composing.encode_utf16().collect::<Vec<_>>();
        let part = utf16.get(range.clone())?;
        *adjusted = Some(range);
        String::from_utf16(part).ok()
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let n = self.file.binary.cursor.composing.encode_utf16().count();
        Some(UTF16Selection { range: n..n, reversed: false })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let n = self.file.binary.cursor.composing.encode_utf16().count();
        (n != 0).then_some(0..n)
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.file.binary.cursor.composing.clear();
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        input: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = self.hex_input(input, cx) {
            self.fail(e.to_string(), cx);
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        input: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file.binary.cursor.composing = input.to_owned();
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let state = self.scroll.0.borrow();
        let c = &self.file.binary.cursor;
        let row = if self.file.only_diff {
            self.file.hex().different.binary_search(&(c.at / 16)).ok()?
        } else {
            c.at / 16
        };
        let (address, unit, font) = self.hex_sizes(w);
        let height = px(row_height(font));
        let y = (height * row + state.base_handle.offset().y).clamp(px(0.), bounds.size.height);
        let width = bounds.size.width / if self.single.is_some() { 1. } else { 2. };
        let x = if self.single.is_some() { px(0.) } else { width * self.side.index() }
            + px(address
                + if c.text { 14. + unit * (32 + c.at % 16) as f32 } else { unit * 2. * (c.at % 16) as f32 });
        Some(Bounds::new(bounds.origin + point(x, y), size(px(1.), height)))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
