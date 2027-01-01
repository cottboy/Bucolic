use super::*;
use bucolic::tr;
use gpui::component::input::{
    LineDecoration, LineDecorationCollection, LineDecorationProvider, OverviewRulerDecoration,
    OverviewRulerDecorationCollection, Position, Spacer, SpacerProvider, TextDecoration,
    TextDecorationCollection,
};
use std::{ops::Range, rc::Rc};

struct Marks {
    lines: Vec<usize>,

    tint: Hsla,
    ink: Hsla,
    glyph: &'static str,
}

struct Vertical {
    pairs: Rc<Vec<[Option<usize>; 2]>>,
    views: [WeakEntity<EditorState>; 2],
    trailing: [usize; 2],
    wrap: bool,
    side: usize,
    color: Hsla,
}

impl SpacerProvider for Vertical {
    fn spacers(&self, lines: Range<usize>, cx: &App) -> Vec<Spacer> {
        // 自动换行可能在多帧内完成。每次布局都以编辑器实际测量的行高补空行。
        let [Some(a), Some(b)] = self.views.each_ref().map(|v| v.upgrade()) else { return vec![] };
        let maps = [a.read(cx).display_map(), b.read(cx).display_map()];
        let mut result = vec![];
        let mut blank = 0usize;

        for pair in self.pairs.iter() {
            let heights = [0, 1].map(|i| {
                let Some(line) = pair[i] else {
                    return 0;
                };
                if self.wrap && line < maps[i].buffer_line_count() {
                    maps[i].visible_wrap_row_count_for_buffer_line(line).max(1)
                } else {
                    1
                }
            });
            if let Some(n) = pair[self.side]
                && blank > 0
                && heights[self.side] > 0
            {
                if lines.contains(&n) {
                    result.push(Spacer::above(n, blank).with_background(self.color));
                }
                blank = 0;
            }
            blank += heights[1 - self.side].saturating_sub(heights[self.side]);
        }
        // 编辑器可能额外显示文件结尾换行产生的空白行。
        let end = self.trailing;
        let last = maps[self.side].buffer_line_count().saturating_sub(1);
        blank = blank.saturating_add(end[1 - self.side].saturating_sub(end[self.side]));
        if blank > 0 && lines.contains(&last) {
            result.push(Spacer::below(last, blank).with_background(self.color));
        }
        result
    }
}

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        let index = self.lines.partition_point(|&i| i < rows.start);
        self.lines[index..]
            .iter()
            .take_while(|&&i| i < rows.end)
            .map(|&i| {
                LineDecoration::new(i).with_background(self.tint).with_gutter_icon(self.glyph, self.ink)
            })
            .collect()
    }
    fn has_gutter_icons(&self) -> bool {
        true
    }
}

#[derive(Default)]
pub(in crate::ui::tab) struct Live {
    revision: u64,
    pub pending: bool,
    lines: [Option<LineDecorationCollection>; 2],
    parts: [Option<TextDecorationCollection>; 2],
    ruler: [Option<OverviewRulerDecorationCollection>; 2],
    pub master: usize,
    pub linked: bool,
    pub cursor: [Option<usize>; 2],
    pub width: Pixels,
    pub theme: bool,
    versions: Option<[usize; 2]>,
}

impl Live {
    pub fn new() -> Self {
        Self { linked: true, ..Default::default() }
    }
    pub fn invalidate(&mut self) {
        self.revision += 1;
        self.pending = false;
    }
}

impl FileUi {
    pub(super) fn clear_marks(&mut self, cx: &mut App) {
        for i in 0..2 {
            if let Some(handle) = self.live.lines[i].take() {
                handle.dispose(cx);
            }
            if let Some(handle) = self.live.ruler[i].take() {
                handle.dispose(cx);
            }
            if let Some(handle) = &self.live.parts[i] {
                handle.set(Vec::new(), cx);
            }
            self.editors[i].update(cx, |e, cx| e.set_spacer_provider(None, cx));
        }
    }
}

impl Tab {
    pub(in crate::ui::tab) fn align_wrapped(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.single.is_some() || !self.file.editing || self.mode != Mode::Text || self.file.live.pending {
            return;
        }
        let current = [0, 1].map(|i| self.file.editors[i].read(cx).display_map().version());
        if self.file.live.versions == Some(current) {
            return;
        }
        self.file.live.versions = Some(current);
        for editor in self.file.editors.iter().take(2) {
            editor.update(cx, |e, cx| e.refresh_spacers(cx));
        }
        cx.on_next_frame(w, |s, w, cx| s.align_wrapped(w, cx));
    }

    pub(super) fn live_changed(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.mode == Mode::Merge && index == 2 {
            self.file.conflicts =
                self.file.editor_text(2, cx).lines().filter(|l| l.starts_with("<<<<<<< ")).count();
        }
        if self.single.is_some() || self.mode != Mode::Text || !self.file.editing || index >= 2 {
            return;
        }
        let live = &mut self.file.live;
        live.revision += 1;
        live.pending = true;
        live.master = index;
        let revision = live.revision;
        self.status = tr!("live.checking").into();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(210)).await;
            let Ok(Some((docs, rules))) = this.read_with(cx, |s, cx| {
                if !s.file.editing || s.file.live.revision != revision {
                    return None;
                }
                let pair = s.file.pair()?;
                let docs = std::array::from_fn(|i| {
                    let mut doc = pair.docs[i].with_text(s.file.editor_text(i, cx));
                    doc.eol = pair.docs[i].eol;
                    doc
                });
                Some((docs, s.options.text.clone()))
            }) else {
                return;
            };
            let diff = cx.background_spawn(async move { TextPair::new(docs, None, &rules) }).await;
            let _ = this.update(cx, |s, cx| {
                if !s.file.editing || s.file.live.revision != revision {
                    return;
                }
                s.file.live.pending = false;
                match diff {
                    Err(e) => s.fail(format!("{e:#}"), cx),
                    Ok(pair) => {
                        if let Some(loaded) = &mut s.file.loaded {
                            loaded.data = Data::Text(pair);
                        }
                        let old = s.file.cursor;
                        s.file.reset_rows();
                        s.file.cursor = old.filter(|&i| i < s.file.rows.len());
                        s.mark_editors(cx);
                        s.info(s.file.summary(), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn track_editor(
        &mut self,
        i: usize,
        editor: Entity<EditorState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single.is_some() || self.mode != Mode::Text || !self.file.editing || i > 1 {
            return;
        }
        let state = editor.read(cx);
        let pos = state.cursor_position().line as usize;
        let offset = state.scroll_offset();
        let focused = state.focus_handle(cx).is_focused(w);
        if self.file.live.linked && self.file.live.master == i {
            let other = &self.file.editors[1 - i];
            let y = other.read(cx).scroll_y_f64();
            if (y - f64::from(f32::from(offset.y))).abs() >= 0.8 {
                other.update(cx, |other, cx| other.set_scroll_y_f64(f64::from(f32::from(offset.y)), cx));
            }
        }
        if focused && !self.file.live.pending && self.file.live.cursor[i] != Some(pos) {
            self.file.live.cursor[i] = Some(pos);
            if let Some(pair) = self.file.pair() {
                let at = pair.diff.rows.iter().position(|r| r.lines[i] == Some(pos));
                if at != self.file.cursor {
                    self.file.cursor = at;
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn go_to_edit_line(&mut self, row: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.file.pair() else { return };
        let Some(entry) = t.diff.rows.get(row) else { return };
        let mut index = self.side.index();
        if entry.lines[index].is_none() {
            index = 1 - index;
        }
        if let Some(line) = entry.lines[index] {
            self.file.live.master = index;
            self.file.editors[index].update(cx, |e, cx| {
                e.set_cursor_position(Position::new(line as u32, 0), w, cx);
                e.focus(w, cx);
            });
        }
    }

    pub(in crate::ui::tab) fn mark_editors(&mut self, cx: &mut Context<Self>) {
        if self.single.is_some() || !self.file.editing || self.mode != Mode::Text {
            return;
        }
        let p = self.shared.palette();
        self.file.live.theme = p.dark;
        let Some(t) = self.file.pair() else { return };
        let editors = &self.file.editors;
        let pairs: Rc<Vec<_>> = Rc::new(t.diff.rows.iter().map(|r| r.lines).collect());
        let views = [editors[0].downgrade(), editors[1].downgrade()];
        let trailing =
            t.docs.each_ref().map(|doc| usize::from(doc.text.ends_with(['\n', '\r']) || doc.text.is_empty()));
        let wrap = self.file.wrap;
        let mut sides = [
            Marks { lines: vec![], tint: p.red_bg, ink: p.red, glyph: "icons/minus.svg" },
            Marks { lines: vec![], tint: p.green_bg, ink: p.green, glyph: "icons/plus.svg" },
        ];
        let mut inline: [Vec<TextDecoration>; 2] = Default::default();
        let mut rulers: [Vec<OverviewRulerDecoration>; 2] = Default::default();
        let mut budget = 7500;
        let deadline = Instant::now() + Duration::from_millis(32);
        for row in &t.diff.rows {
            for i in 0..2 {
                let Some(n) = row.lines[i] else {
                    continue;
                };

                if row.hunk.is_some() {
                    sides[i].lines.push(n);
                    let range = t.docs[i].bytes(n..n + 1);
                    rulers[i].push(OverviewRulerDecoration::new(range).with_color(sides[i].ink));
                }
            }
            if row.hunk.is_some()
                && budget > 0
                && Instant::now() < deadline
                && let [Some(a), Some(b)] = row.lines
            {
                let left = t.docs[0].line(a);
                let right = t.docs[1].line(b);
                if left.len() + right.len() <= 5000 {
                    let changed = text::inline(left, right);
                    for (s, line) in [(0, a), (1, b)] {
                        let start = t.docs[s].bytes(line..line).start;
                        let color = match (s, p.dark) {
                            (0, false) => 0xffccc9,
                            (0, true) => 0x692f39,
                            (_, false) => 0xaeeac5,
                            _ => 0x19563c,
                        };
                        for span in &changed[s] {
                            inline[s].push(TextDecoration::new(
                                start + span.start..start + span.end,
                                HighlightStyle {
                                    background_color: Some(rgb(color).into()),
                                    ..Default::default()
                                },
                            ));
                        }
                    }
                }
                budget -= 1;
            }
        }
        self.file.live.versions = None;

        for (i, marks) in sides.into_iter().enumerate() {
            let marks = Rc::new(marks);
            let live = &mut self.file.live;
            if let Some(previous) = live.lines[i].take() {
                previous.dispose(cx);
            }
            if let Some(previous) = live.ruler[i].take() {
                previous.dispose(cx);
            }
            if let Some(handle) = &live.parts[i] {
                handle.set(std::mem::take(&mut inline[i]), cx);
            }
            let ruler = std::mem::take(&mut rulers[i]);
            editors[i].update(cx, |e, cx| {
                e.set_spacer_provider(
                    Some(Rc::new(Vertical {
                        pairs: pairs.clone(),
                        views: views.clone(),
                        trailing,
                        wrap,
                        side: i,
                        color: p.subtle,
                    })),
                    cx,
                );
                if live.parts[i].is_none() {
                    live.parts[i] = Some(e.create_decorations_collection(std::mem::take(&mut inline[i]), cx));
                }
                live.lines[i] = Some(e.create_line_decorations_collection(marks, cx));
                live.ruler[i] = Some(e.create_overview_ruler_decorations_collection(ruler, cx));
            });
        }
    }
}
