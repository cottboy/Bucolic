use super::*;
use bucolic::tr;
use bucolic::{
    files::{
        hex_text, parse_hex,
        picture::{Pictures, Transform, View},
        table::GridOptions,
    },
    model::extension,
    text::{self, Choice, Codec},
};
use gpui::component::{
    input::{Editor, EditorState},
    slider::{Slider, SliderEvent, SliderState, SliderValue},
};

pub(super) use bucolic::files::SaveAs;
mod actions;
mod binary;
pub(super) use binary::Panel;
mod display;
mod live;
mod viewer;

pub(super) enum EditData {
    Cell(Side, usize, usize, Field),
    Replace(Field, Field, bool, bool),
    Table(Field, Field, Field, bool, bool),
}
pub(super) struct Prepared {
    loaded: Loaded,
    pictures: Vec<Arc<RenderImage>>,
    merge: Option<(String, String, usize)>,
}

impl Prepared {
    // 转换整张图片和生成合并稿都可能耗时，完成后再交给界面显示。
    pub(super) fn new(loaded: Loaded, paired: bool, previous: Option<Arc<[u8]>>) -> Self {
        let mut pictures = vec![];
        let mut merge = None;
        match &loaded.data {
            Data::Image(pic) => pictures = FileUi::picture_data(pic),
            Data::Text(t) if loaded.mode == Mode::Merge && paired => {
                let (original, n) = if let Some(base) = &t.base {
                    text::auto_merge(&base.text, &t.docs[0].text, &t.docs[1].text)
                } else {
                    (t.docs[0].text.to_string(), 0)
                };
                let (output, conflicts) = match previous.as_deref().and_then(|b| Document::parse(b).ok()) {
                    Some(doc) => (doc.text.to_string(), 0),
                    None => (original.clone(), n),
                };
                merge = Some((original, output, conflicts));
            }
            _ => {}
        }
        Self { loaded, pictures, merge }
    }
}

pub(super) struct FileUi {
    pub loaded: Option<Loaded>,
    binary: binary::BinaryUi,
    editors: [Entity<EditorState>; 3],
    dirty: [bool; 3],
    revisions: [u64; 3],
    pub(super) editing: bool,
    pub(super) live: live::Live,
    only_diff: bool,
    rows: Vec<usize>,
    cursor: Option<usize>,
    choices: Vec<Choice>,
    conflicts: usize,
    pictures: Vec<Arc<RenderImage>>,
    zoom: f32,
    viewer: viewer::Viewer,
    col: usize,
    horizontal: Entity<SliderState>,
    pub(super) wrap: bool,
    marked: BTreeSet<usize>,
    last_query: String,
    original_merge: Option<String>,
}

impl FileUi {
    pub fn new(w: &mut Window, cx: &mut Context<Tab>) -> Self {
        let editors = std::array::from_fn(|i| {
            let editor =
                cx.new(|cx| EditorState::new(w, cx).line_number(true).soft_wrap(false).searchable(true));
            cx.subscribe_in(&editor, w, move |s, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    s.mark_modified(i, cx);
                    s.live_changed(i, cx);
                    cx.emit(TabEvent::Refresh);
                    cx.notify();
                }
                InputEvent::Focus if i < 2 => {
                    s.side = Side::BOTH[i];
                    s.file.live.master = i;
                    cx.notify();
                }
                _ => {}
            })
            .detach();
            if i < 2 {
                cx.observe_in(&editor, w, move |s, editor, w, cx| s.track_editor(i, editor, w, cx)).detach();
            }
            editor
        });
        let horizontal = cx.new(|_| SliderState::new().min(0.).max(100.).step(0.01));
        cx.subscribe(&horizontal, |s, _, event: &SliderEvent, cx| {
            if let SliderEvent::Change(SliderValue::Single(n)) = event {
                s.file.col = (*n / 100. * s.file.last_column() as f32).round() as usize;
                cx.notify();
            }
        })
        .detach();
        Self {
            horizontal,
            loaded: None,
            binary: binary::BinaryUi::new(w, cx),
            live: live::Live::new(),
            editors,
            dirty: [false; 3],
            revisions: [0; 3],
            editing: false,
            only_diff: false,
            rows: vec![],
            cursor: None,
            choices: vec![],
            conflicts: 0,
            pictures: vec![],
            viewer: viewer::Viewer::default(),
            zoom: 0.,
            col: 0,
            wrap: false,
            marked: BTreeSet::new(),
            last_query: String::new(),
            original_merge: None,
        }
    }
    pub fn dirty(&self, _: &App) -> bool {
        self.dirty.iter().any(|v| *v) || self.binary.cursor.pending()
    }
    fn revision(&self, index: usize) -> u64 {
        match self.data() {
            Some(Data::Hex(h)) => h.revision(Side::BOTH[index]),
            _ => self.revisions[index],
        }
    }
    fn data(&self) -> Option<&Data> {
        self.loaded.as_ref().map(|l| &l.data)
    }
    fn pair(&self) -> Option<&TextPair> {
        if let Some(Data::Text(t)) = self.data() { Some(t) } else { None }
    }
    fn editor_text(&self, index: usize, cx: &App) -> String {
        self.editors[index].read(cx).value().to_string()
    }
    fn set_editor(&self, index: usize, text: String, w: &mut Window, cx: &mut App) {
        self.editors[index].update(cx, |e, cx| e.set_value(text, w, cx));
    }
    fn last_column(&self) -> usize {
        match self.data() {
            Some(Data::Text(t)) => {
                t.docs.iter().map(|d| d.longest).max().unwrap_or_default().saturating_sub(1)
            }
            Some(Data::Table(t)) => t.columns.len().saturating_sub(1),
            _ => 0,
        }
    }
    fn set_column(&mut self, col: usize, w: &mut Window, cx: &mut App) {
        let last = self.last_column();
        self.col = col.min(last);
        let value = self.col as f32 * 100. / last.max(1) as f32;
        self.horizontal.update(cx, |s, cx| s.set_value(value, w, cx));
    }
    fn reset_rows(&mut self) {
        let only = self.only_diff;
        self.rows = match self.data() {
            Some(Data::Text(t)) => t
                .diff
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| (!only || r.hunk.is_some()).then_some(i))
                .collect(),
            Some(Data::Table(t)) => t
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| (!only || !r.changed.is_empty()).then_some(i))
                .collect(),
            Some(Data::Properties(props)) => {
                props.iter().enumerate().filter_map(|(i, r)| (!only || r.different()).then_some(i)).collect()
            }
            _ => vec![],
        };
        self.cursor = None;
    }
    fn changed(&self, i: usize) -> bool {
        match self.data() {
            Some(Data::Text(t)) => t.diff.rows[i].hunk.is_some(),
            Some(Data::Hex(_)) => false,
            Some(Data::Table(t)) => !t.rows[i].changed.is_empty(),
            Some(Data::Properties(props)) => props[i].different(),
            _ => false,
        }
    }
    fn summary(&self) -> String {
        match self.data() {
            Some(Data::Text(t)) => {
                tr!("files.text_summary", t.diff.hunks.len(), t.docs[0].count(), t.docs[1].count())
            }
            Some(Data::Hex(h)) => {
                tr!("files.hex_summary", h.different.len(), h.bytes[0].len(), h.bytes[1].len())
            }
            Some(Data::Properties(props)) => {
                tr!("files.props_summary", props.len(), props.iter().filter(|p| p.different()).count())
            }
            Some(Data::Table(t)) => tr!(
                "files.table_summary",
                t.rows.len(),
                t.columns.len(),
                t.rows.iter().map(|r| r.changed.len()).sum::<usize>()
            ),
            Some(Data::Image(p)) => p.description(),
            _ => tr!("common.ready").into(),
        }
    }
    fn hunk(&self) -> Option<usize> {
        self.pair()?.diff.rows.get(self.cursor?)?.hunk
    }
    fn picture_data(p: &Pictures) -> Vec<Arc<RenderImage>> {
        let render = |image: &image::RgbaImage| {
            let mut frame = image.clone();
            for px in frame.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            Arc::new(RenderImage::new([image::Frame::new(frame)]))
        };
        if p.single.is_some() {
            let image = render(&p.result);
            vec![image; 3]
        } else {
            vec![render(&p.images[0]), render(&p.images[1]), render(&p.result)]
        }
    }
}

impl Tab {
    fn mark_modified(&mut self, index: usize, cx: &mut Context<Self>) {
        self.keep_edit(cx);
        self.file.revisions[index] += 1;
        self.file.dirty[index] = true;
    }

    pub(super) fn install(&mut self, loaded: Loaded, w: &mut Window, cx: &mut Context<Self>) {
        self.install_prepared(Prepared::new(loaded, self.single.is_none(), None), w, cx);
    }

    pub(super) fn install_prepared(&mut self, prepared: Prepared, w: &mut Window, cx: &mut Context<Self>) {
        let Prepared { loaded, pictures, merge } = prepared;
        let focused = self.focus.contains_focused(w, cx);
        let session = self.session(cx);
        if self
            .merge_link
            .as_ref()
            .is_some_and(|link| session.paths != link.paths || session.base != link.base)
        {
            self.merge_link = None;
        }
        let f = &mut self.file;
        f.live.invalidate();
        self.mode = loaded.mode;
        f.editing = self.mode == Mode::Edit || self.single.is_some() && matches!(loaded.data, Data::Text(_));
        if self.single.is_some() {
            f.clear_marks(cx);
        }
        f.dirty = [false; 3];
        f.only_diff = false;
        f.pictures = pictures;
        f.viewer = viewer::Viewer::default();
        f.zoom = 0.;
        f.col = 0;
        f.marked.clear();
        f.binary.cursor = Default::default();
        f.binary.panel = None;
        f.original_merge = None;
        f.conflicts = 0;
        if let Data::Text(t) = &loaded.data {
            for i in 0..2 {
                let language = loaded.sources[i]
                    .restored_language()
                    .map(str::to_owned)
                    .unwrap_or_else(|| extension(&loaded.sources[i].path()));
                f.editors[i].update(cx, |e, cx| e.set_highlighter(language, cx));
                f.set_editor(i, t.docs[i].text.to_string(), w, cx);
            }
            f.choices = vec![Choice::Left; t.diff.hunks.len()];
            if let Some((original, output, conflicts)) = merge {
                f.original_merge = Some(original);
                f.conflicts = conflicts;
                f.set_editor(2, output, w, cx);
            }
        }
        f.loaded = Some(loaded);
        f.reset_rows();
        f.set_column(0, w, cx);
        self.scroll = UniformListScrollHandle::new();
        if let Some((side, line, col)) = self.jump.take() {
            self.side = side;
            if f.editing {
                f.editors[side.index()].update(cx, |e, cx| {
                    e.set_cursor_position(
                        gpui::component::input::Position::new(line as u32, col as u32),
                        w,
                        cx,
                    );
                    if focused {
                        e.focus(w, cx);
                    }
                });
            } else if let Some(t) = f.pair()
                && let Some(pos) = t.diff.rows.iter().position(|r| r.lines[side.index()] == Some(line))
            {
                f.cursor = Some(pos);
                f.set_column(col.saturating_sub(15), w, cx);
                self.scroll.scroll_to_item(pos, ScrollStrategy::Center);
            }
        }
        if let Some(side) = self.single {
            if f.editing && focused {
                f.editors[side.index()].update(cx, |e, cx| e.focus(w, cx));
            }
            self.info(self.single_summary(side), cx);
        } else {
            self.info(self.file.summary(), cx);
        }
    }

    fn single_summary(&self, side: Side) -> String {
        let size = self
            .file
            .loaded
            .as_ref()
            .and_then(|f| f.sources[side.index()].stamp.as_ref())
            .map(|v| format_size(v.size))
            .unwrap_or_default();
        let extra = match self.file.data() {
            Some(Data::Image(pic)) => pic.description(),
            Some(Data::Text(t)) => {
                tr!("files.doc_info", t.docs[side.index()].count(), t.docs[side.index()].codec.label())
            }
            Some(Data::Table(t)) => tr!("files.grid_info", t.rows.len(), t.columns.len()),
            Some(Data::Hex(_)) => tr!("files.hex_editable").into(),
            _ => tr!("files.single_view").into(),
        };
        format!("{side} · {size} · {extra}")
    }

    pub(super) fn recompare_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        let Some(pair) = self.file.pair() else {
            return;
        };
        let docs = std::array::from_fn(|i| {
            let doc = &pair.docs[i];
            if self.file.dirty[i] {
                doc.with_text(text::normalize_eol(&self.file.editor_text(i, cx), doc.eol))
            } else {
                doc.clone()
            }
        });
        let base = pair.base.clone();
        let rules = self.options.text.clone();
        self.file.live.invalidate();
        self.run_task(
            Work::Compare,
            tr!("files.recomparing"),
            w,
            cx,
            move |_, _, _| TextPair::new(docs, base, &rules),
            |s, t, w, cx| {
                if let Some(loaded) = &mut s.file.loaded {
                    s.file.choices = vec![Choice::Left; t.diff.hunks.len()];
                    loaded.data = Data::Text(t);
                }
                s.file.editing = false;
                s.file.reset_rows();
                s.file.set_column(0, w, cx);
                s.focus.focus(w, cx);
                s.info(s.file.summary(), cx);
            },
        );
    }

    pub(super) fn file_next(&mut self, prev: bool, search: bool, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.file.data(), Some(Data::Hex(_))) {
            if search {
                self.hex_find(prev, cx);
            } else {
                self.hex_difference(prev, cx);
            }
            return;
        }
        let f = &mut self.file;
        let total = f.rows.len();
        if total == 0 {
            return;
        }
        let query = if search { value(&self.search, cx).to_lowercase() } else { String::new() };
        let start =
            f.cursor.and_then(|i| f.rows.binary_search(&i).ok()).unwrap_or(if prev { 0 } else { total - 1 });
        let current = f.hunk();
        if let Some(Data::Table(t)) = f.data() {
            let here = f.cursor.map(|r| (r, f.col));
            let mut next = None;
            // 按单元格而非整行导航，同一行有多处修改时也能逐个定位。
            for offset in 0..=total {
                let pos = if prev { (start + total - offset) % total } else { (start + offset) % total };
                let row = f.rows[pos];
                if offset == 0 && here.is_none() {
                    continue;
                }
                let matches = |c: &usize| {
                    if offset == 0 && (if prev { *c >= f.col } else { *c <= f.col }) {
                        return false;
                    }
                    if query.is_empty() {
                        t.rows[row].changed.binary_search(c).is_ok()
                    } else {
                        Side::BOTH
                            .into_iter()
                            .any(|s| t.cell(s, row, *c).is_some_and(|v| v.to_lowercase().contains(&query)))
                    }
                };
                let found = if prev {
                    (0..t.columns.len()).rev().find(matches)
                } else {
                    (0..t.columns.len()).find(matches)
                };
                if let Some(col) = found {
                    next = Some((pos, row, col));
                    break;
                }
            }
            if let Some((pos, row, col)) = next {
                f.cursor = Some(row);
                f.set_column(col, w, cx);
                f.last_query = query;
                self.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                if !search {
                    self.focus.focus(w, cx);
                }
                self.info(tr!("files.position", row + 1, col + 1), cx);
            } else {
                self.info(if search { tr!("files.no_match_cell") } else { tr!("files.no_diff_cell") }, cx);
            }
            return;
        }
        for n in 1..=total {
            let pos = if prev { (start + total - n) % total } else { (start + n) % total };
            let idx = f.rows[pos];
            let hit = if query.is_empty() {
                f.changed(idx)
                    && (current.is_none() || f.pair().is_none_or(|t| t.diff.rows[idx].hunk != current))
            } else {
                match f.data() {
                    Some(Data::Text(t)) => Side::BOTH.iter().any(|s| {
                        t.diff.rows[idx].lines[s.index()]
                            .is_some_and(|line| t.docs[s.index()].line(line).to_lowercase().contains(&query))
                    }),
                    Some(Data::Properties(v)) => {
                        v[idx].key.to_lowercase().contains(&query)
                            || v[idx].values.iter().flatten().any(|v| v.to_lowercase().contains(&query))
                    }
                    Some(Data::Table(t)) => (0..t.columns.len()).any(|c| {
                        Side::BOTH
                            .iter()
                            .any(|s| t.cell(*s, idx, c).is_some_and(|v| v.to_lowercase().contains(&query)))
                    }),
                    _ => false,
                }
            };
            if hit {
                if let Some(t) = f.pair()
                    && !f.editing
                {
                    let lines = [0usize, 1]
                        .map(|i| t.diff.rows[idx].lines[i].map(|n| t.docs[i].line(n)).unwrap_or_default());
                    let column = if query.is_empty() {
                        if lines[0] == lines[1] {
                            0
                        } else {
                            lines[0].chars().zip(lines[1].chars()).take_while(|(a, b)| a == b).count()
                        }
                    } else {
                        lines
                            .iter()
                            .find_map(|s| {
                                let lower = s.to_lowercase();
                                lower.find(&query).map(|i| lower[..i].chars().count())
                            })
                            .unwrap_or_default()
                    };
                    let visible = ((f32::from(w.viewport_size().width) * 0.5 - 80.)
                        / (self.shared.settings.borrow().font_size as f32 * 0.91))
                        .max(14.) as usize;
                    f.set_column(
                        if column > visible.saturating_sub(6) { column.saturating_sub(12) } else { 0 },
                        w,
                        cx,
                    );
                }
                f.cursor = Some(idx);
                f.last_query = query;
                self.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                if f.editing {
                    self.go_to_edit_line(idx, w, cx);
                } else if !search {
                    self.focus.focus(w, cx);
                }
                cx.notify();
                return;
            }
        }
        self.info(if search { tr!("hex.not_found") } else { tr!("hex.no_more_differences") }, cx);
    }

    pub(super) fn file_key(&mut self, k: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.file.data(), Some(Data::Hex(_))) {
            self.hex_key(k, w, cx);
            return;
        }
        let ctrl = k.modifiers.control || k.modifiers.platform;
        match (ctrl, k.key.as_str()) {
            (false, "up" | "down" | "pageup" | "pagedown") if !self.file.rows.is_empty() => {
                let step = if matches!(k.key.as_str(), "pageup" | "pagedown") {
                    page_rows(&self.scroll, self.shared.settings.borrow().font_size as f32)
                } else {
                    1
                };
                let pos =
                    self.file.cursor.and_then(|i| self.file.rows.binary_search(&i).ok()).map_or(0, |i| {
                        if matches!(k.key.as_str(), "down" | "pagedown") {
                            (i + step).min(self.file.rows.len() - 1)
                        } else {
                            i.saturating_sub(step)
                        }
                    });
                self.file.cursor = Some(self.file.rows[pos]);
                self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            (true, "z" | "y") if matches!(self.mode, Mode::Table | Mode::Hex) => {
                self.data_history(k.key == "y" || k.modifiers.shift, cx)
            }
            (false, "left" | "right") if matches!(self.mode, Mode::Text | Mode::Merge) => {
                let delta = if k.modifiers.shift { 30 } else { 3 };
                self.file.set_column(
                    if k.key == "left" { self.file.col.saturating_sub(delta) } else { self.file.col + delta },
                    w,
                    cx,
                );
            }
            (false, "left" | "right") if self.mode == Mode::Table => {
                let last = match self.file.data() {
                    Some(Data::Table(t)) => t.columns.len().saturating_sub(1),
                    _ => 0,
                };
                self.file.set_column(
                    if k.key == "left" {
                        self.file.col.saturating_sub(1)
                    } else {
                        (self.file.col + 1).min(last)
                    },
                    w,
                    cx,
                );
            }
            (false, "home" | "end") if matches!(self.mode, Mode::Text | Mode::Merge | Mode::Table) => {
                self.file.set_column(if k.key == "home" { 0 } else { self.file.last_column() }, w, cx);
            }
            (true, "right" | "left") if self.mode == Mode::Table && k.modifiers.shift => {
                self.copy_cell(if k.key == "right" { Side::Left } else { Side::Right }, cx);
            }
            (true, "right") => self.take_side(Side::Left, w, cx),
            (true, "left") => self.take_side(Side::Right, w, cx),
            (false, "enter") => self.edit_current(w, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn file_view(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let Some(data) = self.file.data() else {
            let mut panes = h().flex_1().min_h_0().items_stretch().bg(p.panel);
            for side in Side::BOTH {
                if side == Side::Right {
                    panes = panes.child(div().w_px().bg(p.line));
                }
                let path = value(&self.paths[side.index()], cx);
                let mut panel = v()
                    .id(("file-pane", side.index()))
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(15.))
                    .px(px(20.))
                    .child(art(self.mode, 38.))
                    .child(strong(
                        if path.is_empty() {
                            tr!("files.choose_side_file", side)
                        } else {
                            compact_path(&path, 33)
                        },
                        17.,
                        p.text,
                    ))
                    .child(text(tr!("files.drop_hint"), 13., p.muted));
                let mut actions = h().gap(px(9.)).child(
                    btn(
                        ("choose-file", side.index()),
                        "folder-open",
                        tr!("files.open_file"),
                        Tone::Border,
                        p,
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.pick(Slot::Path(side), w, cx))),
                );
                if matches!(self.mode, Mode::Text | Mode::Merge) {
                    actions = actions.child(
                        btn(
                            ("paste", side.index()),
                            "clipboard-paste",
                            tr!("files.paste_text"),
                            Tone::Border,
                            p,
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.paste_text(side, w, cx))),
                    );
                }
                panel = panel.child(actions).on_drop(cx.listener(move |s, paths: &ExternalPaths, w, cx| {
                    cx.stop_propagation();
                    s.dropped(paths, Some(side), w, cx);
                }));
                panes = panes.child(panel);
            }
            return v().flex_1().child(panes);
        };
        if let Data::Hex(_) = data {
            return self.hex_view(p, w, cx);
        }
        let mut root = v().flex_1().bg(p.panel).overflow_hidden().child(self.file_toolbar(p, w, cx));
        if let Data::Image(pic) = data {
            return root.child(self.picture_view(pic, p, w, cx));
        }
        if self.file.editing || self.mode == Mode::Edit {
            if self.mode == Mode::Text || self.single.is_some() {
                root = root.child(self.file_columns(p, cx));
            }
            let mut editors = h().flex_1().min_h_0().items_stretch();
            for side in Side::BOTH {
                if self.single.is_some_and(|active| side != active)
                    || self.mode == Mode::Edit && side == Side::Right
                {
                    continue;
                }
                if side == Side::Right && self.single.is_none() {
                    editors = editors.child(div().w_px().bg(p.line));
                }
                editors = editors.child(
                    v().id(("editor-pane", side.index()))
                        .relative()
                        .child(self.motion.editor(&self.file.editors[side.index()], cx))
                        .flex_1()
                        .on_hover(cx.listener(move |s, over: &bool, _, _| {
                            if *over {
                                s.file.live.master = side.index();
                            }
                        }))
                        .child(
                            Editor::new(&self.file.editors[side.index()])
                                .h(relative(1.))
                                .bordered(false)
                                .readonly(
                                    self.modal.is_some()
                                        || self.confirm.is_some()
                                        || self.busy.as_ref().is_some_and(|a| a.work == Work::Compare),
                                ),
                        ),
                );
            }
            return root.child(editors);
        }
        root = root.child(self.file_columns(p, cx));
        let list = uniform_list(
            "file-list",
            self.file.rows.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, w, cx| {
                range.filter(|&pos| pos < s.file.rows.len()).map(|pos| s.file_line(pos, p, w, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let content = if self.file.rows.is_empty() {
            empty("circle-check", tr!("files.no_differences"), tr!("files.no_differences_hint"), p)
        } else {
            v().relative()
                .flex_1()
                .child(list)
                .child(self.motion.list(&self.scroll, cx))
                .child(Scrollbar::vertical(&self.scroll))
        };
        root = root.child(content);
        let cols = self.file.last_column() + 1;
        if (matches!(self.mode, Mode::Text | Mode::Merge) && (cols > 28 || self.file.col > 0))
            || self.mode == Mode::Table && cols > 3
        {
            root = root.child(
                h().h(px(26.))
                    .border_t_1()
                    .border_color(p.line)
                    .bg(p.panel)
                    .gap(px(10.))
                    .px(px(12.))
                    .flex_shrink_0()
                    .child(btn("first-col", "chevrons-left", "", Tone::Ghost, p).h(px(24.)).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.file.set_column(0, w, cx);
                            cx.notify();
                        }),
                    ))
                    .child(div().flex_1().child(Slider::new(&self.file.horizontal)))
                    .child(btn("last-col", "chevrons-right", "", Tone::Ghost, p).h(px(24.)).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.file.set_column(s.file.last_column(), w, cx);
                            cx.notify();
                        }),
                    ))
                    .child(text(tr!("files.column", self.file.col + 1, cols), 12., p.muted)),
            );
        }
        if self.mode == Mode::Merge && self.single.is_none() {
            root = root.child(self.output_view(p, w, cx));
        }
        root
    }
}
