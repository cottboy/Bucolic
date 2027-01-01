mod browser;
mod files;
mod folders;
mod open;
mod rules;
mod transfer;
use super::{Confirm, Confirmable, Picker, Shared, picker, style::*};
use anyhow::{Result, anyhow};
use bucolic::{
    compare::Comparison,
    config::{Options, Session, Settings},
    files::{Data, Loaded, Source, TextPair},
    job::{Job, Progress, background},
    merge::{FolderMerge, MergePlan},
    model::{Mode, OTHER_ARCHIVES, Side, ZIP_PACKAGES, format_size, leaf},
    storage::Hub,
    sync::{Plan, Review, Strategy},
    text::Document,
    tr,
};
use files::FileUi;
use folders::FolderUi;
use gpui::{
    component::{input::InputEvent, scroll::Scrollbar},
    prelude::*,
    *,
};
use std::{
    collections::BTreeSet,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct MergeLink {
    owner: WeakEntity<Tab>,
    comparison: std::sync::Weak<Comparison>,
    index: usize,
    previous: Option<Arc<[u8]>>,
    paths: [String; 2],
    base: String,
}

pub(super) enum TabEvent {
    Open(Session),
    OpenText(Session, Side, usize, usize),
    MergeText(Session, Box<MergeLink>),
    Activate(WeakEntity<Tab>),
    Connect(Slot),
    Recent(Session),
    Favorite(Session),
    Written(Arc<bucolic::storage::FileRef>),
    Unreadable(String, String),
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Slot {
    Path(Side),
    Base,
    Output,
}

struct Active {
    job: Job,
    started: Instant,
    work: Work,
}

#[derive(Clone, Copy, PartialEq)]
enum Work {
    #[cfg(windows)]
    Choose,
    Load,
    Read,
    Compare,
    Prepare,
    Save,
    Other,
}

impl Work {
    fn replaceable(self) -> bool {
        matches!(self, Self::Load | Self::Read)
    }
}

enum Dialog {
    Browser(Box<browser::Browser>),
    Find(folders::FindForm),
    Found(Arc<bucolic::compare::search::Found>),
    Moved(Arc<Vec<[usize; 2]>>, usize),
    Transfer(Arc<bucolic::sync::Transfer>),
    Receipt(Arc<folders::Receipt>),
    Plan(Box<Review>),
    MergePlan(Arc<MergePlan>),
    Rules(Box<rules::Form>),
    Details(String, Vec<String>),
    More,
    FileTools,
    Rename(Side, usize, Field),
    EditData(files::EditData),
    SaveAs(Box<files::SaveAs>, u64),
}

pub(super) struct Tab {
    shared: Shared,
    pub focus: FocusHandle,
    mode: Mode,
    paths: [Field; 2],
    base: Field,
    output: Field,
    search: Field,
    options: Options,
    title: String,
    loaded: Option<Session>,
    busy: Option<Active>,
    status: String,
    error: bool,
    folders: FolderUi,
    file: FileUi,
    modal: Option<Dialog>,
    confirm: Option<Confirm<Self>>,
    side: Side,
    single: Option<Side>,
    issues: [Option<String>; 2],
    motion: super::motion::Smooth,
    preview_motion: super::motion::Smooth,
    scroll: UniformListScrollHandle,
    preview_scroll: UniformListScrollHandle,
    pub(super) jump: Option<(Side, usize, usize)>,
    pub(super) merge_link: Option<MergeLink>,
}

impl EventEmitter<TabEvent> for Tab {}
impl Confirmable for Tab {
    fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }
    fn pending(&mut self) -> &mut Option<Confirm<Self>> {
        &mut self.confirm
    }
}

impl Tab {
    fn path_hint(mode: Mode, side: Side) -> &'static str {
        if mode == Mode::Transfer && side == Side::Right {
            tr!("tab.hint_transfer_target")
        } else if mode.folder() {
            tr!("tab.hint_folder")
        } else if mode == Mode::Registry && cfg!(windows) {
            tr!("tab.hint_registry")
        } else if mode == Mode::Registry {
            tr!("tab.hint_registry_wine")
        } else {
            tr!("tab.hint_file")
        }
    }

    /// 切换界面语言后，重新填入各输入框的灰色提示。
    pub(super) fn refresh_hints(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mode = self.mode;
        for side in Side::BOTH {
            let hint = Self::path_hint(mode, side);
            self.paths[side.index()].update(cx, |s, cx| s.set_placeholder(hint, w, cx));
        }
        let search = if mode.folder() { tr!("tab.hint_filter") } else { tr!("actions.find_what") };
        self.search.update(cx, |s, cx| s.set_placeholder(search, w, cx));
        let base = tr!("tab.hint_base");
        self.base.update(cx, |s, cx| s.set_placeholder(base, w, cx));
        let output =
            if mode == Mode::Transfer { tr!("tab.hint_output_name") } else { tr!("tab.hint_output") };
        self.output.update(cx, |s, cx| s.set_placeholder(output, w, cx));
    }

    pub fn new(session: Session, shared: Shared, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let paths =
            Side::BOTH.map(|s| field(&session.paths[s.index()], Self::path_hint(session.mode, s), w, cx));
        let search = field(
            "",
            if session.mode.folder() { tr!("tab.hint_filter") } else { tr!("actions.find_what") },
            w,
            cx,
        );
        let base = field(&session.base, tr!("tab.hint_base"), w, cx);
        let output = field(
            &session.output,
            if session.mode == Mode::Transfer { tr!("tab.hint_output_name") } else { tr!("tab.hint_output") },
            w,
            cx,
        );
        for current in paths.iter().chain([&base, &output]) {
            cx.subscribe_in(current, w, |s, _, event: &InputEvent, w, cx| match event {
                InputEvent::PressEnter { .. } => s.load(false, w, cx),
                InputEvent::Change => {
                    s.discard_read(cx);
                    cx.emit(TabEvent::Refresh);
                    cx.notify();
                }
                _ => {}
            })
            .detach();
        }
        cx.subscribe_in(&search, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::Change => {
                if s.mode.folder() {
                    s.folders.rebuild(&value(&s.search, cx));
                    s.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                cx.notify();
            }
            InputEvent::PressEnter { shift, .. } => {
                s.next(*shift, true, w, cx);
            }
            _ => {}
        })
        .detach();
        let file = FileUi::new(w, cx);
        let mut tab = Self {
            shared,
            mode: session.mode,
            paths,
            search,
            base,
            output,
            focus: cx.focus_handle(),
            options: session.options,
            title: session.title,
            busy: None,
            loaded: None,
            status: tr!("common.ready").into(),
            error: false,
            folders: FolderUi::default(),
            file,
            modal: None,
            confirm: None,
            side: Side::Left,
            single: None,
            issues: [None, None],
            jump: None,
            merge_link: None,
            motion: Default::default(),
            preview_motion: Default::default(),
            scroll: UniformListScrollHandle::new(),
            preview_scroll: UniformListScrollHandle::new(),
        };
        if tab.mode == Mode::Edit && session.paths[0].is_empty() {
            tab.blank(w, cx);
        }
        tab
    }

    pub fn session(&self, cx: &App) -> Session {
        Session {
            title: self.title.clone(),
            mode: self.mode,
            paths: Side::BOTH.map(|s| value(&self.paths[s.index()], cx).trim().trim_matches('"').to_owned()),
            base: value(&self.base, cx).trim().to_owned(),
            output: value(&self.output, cx).trim().to_owned(),
            options: self.options.clone(),
        }
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub(super) fn change_label(&mut self, name: String, cx: &mut Context<Self>) {
        self.title = name.clone();
        if let Some(session) = &mut self.loaded {
            session.title = name;
        }
        cx.notify();
    }
    pub fn label(&self, cx: &App) -> String {
        self.session(cx).label()
    }
    pub fn working(&self) -> bool {
        self.busy.is_some()
    }
    fn location_locked(&self) -> bool {
        self.busy.as_ref().is_some_and(|active| !active.work.replaceable())
    }
    fn location_input(&self, field: &Field, p: Palette) -> impl IntoElement {
        compact_input(field, p).readonly(self.location_locked()).cleanable(true)
    }
    fn can_start(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(active) = &self.busy {
            self.fail(
                match active.work {
                    Work::Save | Work::Prepare => tr!("tab.wait_save"),
                    _ => tr!("tab.wait_task"),
                },
                cx,
            );
            return false;
        }
        true
    }
    fn discard_read(&mut self, cx: &mut Context<Self>) {
        if self.busy.as_ref().is_some_and(|active| active.work.replaceable()) {
            self.stop(cx);
        }
    }
    fn keep_edit(&mut self, cx: &mut Context<Self>) {
        if self.busy.as_ref().is_some_and(|active| active.work == Work::Load) {
            self.stop(cx);
            self.info(tr!("tab.kept_edits"), cx);
        }
    }
    // 重新选择位置可以直接替换读取请求，已开始的写入仍要等设备确认。
    fn change_location(&mut self, cx: &mut Context<Self>) -> bool {
        self.discard_read(cx);
        self.can_start(cx)
    }
    fn current_job(&self, job: &Job) -> bool {
        self.busy.as_ref().is_some_and(|active| Arc::ptr_eq(&active.job, job))
    }
    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &self.busy else { return };
        active.job.cancel();
        // 读取可以立即放弃结果。写入必须等设备确认完成或撤销，避免再次覆盖同一文件。
        if active.work.replaceable() || active.work == Work::Prepare {
            self.busy = None;
            self.info(tr!("tab.stopped_waiting"), cx);
            cx.emit(TabEvent::Refresh);
        }
        cx.notify();
    }
    pub fn dirty(&self, cx: &App) -> bool {
        self.file.dirty(cx) || self.folders.unwritten
    }
    pub fn set_path(&mut self, side: Side, path: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.title.clear();
        self.side = side;
        set_input(&self.paths[side.index()], path, w, cx);
        if path.starts_with('@') {
            self.paths[side.index()].update(cx, |s, cx| s.focus(w, cx));
        }
        cx.emit(TabEvent::Refresh);
        cx.notify();
    }

    fn info(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.status = message.into();
        self.error = false;
        cx.notify();
    }
    fn fail(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.status = message.into();
        self.error = true;
        cx.notify();
    }
    fn show(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        self.preview_motion.stop();
        self.preview_scroll = UniformListScrollHandle::new();
        self.modal = Some(dialog);
        cx.notify();
    }
    fn dismiss(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.modal, Some(Dialog::Browser(_))) {
            self.discard_read(cx);
        }
        self.preview_motion.stop();
        self.modal = None;
        self.focus.focus(w, cx);
        cx.notify();
    }

    fn run<T: Send + 'static>(
        &mut self,
        desc: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
        task: impl FnOnce(Arc<Hub>, Settings, Job) -> Result<T> + Send + 'static,
        complete: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.run_task(Work::Other, desc, w, cx, task, complete);
    }

    fn run_task<T: Send + 'static>(
        &mut self,
        work: Work,
        desc: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
        task: impl FnOnce(Arc<Hub>, Settings, Job) -> Result<T> + Send + 'static,
        complete: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !self.can_start(cx) {
            return;
        }
        let job = Progress::new();
        job.start(0, desc);
        self.error = false;
        self.status = String::new();
        self.busy = Some(Active { job: job.clone(), started: Instant::now(), work });
        let settings = self.shared.config();
        let hub = self.shared.hub.clone();
        super::watch_progress(job.clone(), cx, Self::current_job);
        cx.spawn_in(w, async move |this, cx| {
            let current = job.clone();
            let result = background(move || {
                job.check()?;
                let value = task(hub, settings, job.clone())?;
                if !matches!(work, Work::Save | Work::Other) {
                    job.check()?;
                }
                Ok(value)
            })
            .await;
            let _ = cx.update(move |w, cx| {
                let _ = this.update(cx, |s, cx| {
                    // 已停止的慢请求可能在下一次打开之后才返回，不能清掉新任务或替换内容。
                    if !s.current_job(&current) {
                        cx.background_spawn(async move { drop(result) }).detach();
                        return;
                    }
                    s.busy = None;
                    s.error = false;
                    match result {
                        Ok(v) => complete(s, v, w, cx),
                        Err(e) => s.fail(format!("{e:#}"), cx),
                    }
                    cx.emit(TabEvent::Refresh);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.emit(TabEvent::Refresh);
        cx.notify();
    }

    fn blank(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let pair =
            TextPair { docs: [Document::new(""), Document::new("")], diff: Default::default(), base: None };
        self.install(Loaded { sources: Default::default(), data: Data::Text(pair), mode: Mode::Edit }, w, cx);
    }

    pub fn load_if_ready(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let session = self.session(cx);
        if self.ready(&session) {
            self.load(false, w, cx);
        }
    }

    fn ready(&self, session: &Session) -> bool {
        match self.mode {
            Mode::Transfer => session.paths.iter().all(|path| !path.is_empty()),
            Mode::Edit => !session.paths[0].is_empty(),
            _ => session.paths.iter().any(|path| !path.is_empty()),
        }
    }

    fn select_loaded(&mut self, session: &Session, issues: [Option<String>; 2]) {
        self.issues = issues;
        let available =
            Side::BOTH.map(|s| !session.paths[s.index()].is_empty() && self.issues[s.index()].is_none());
        self.single = match available {
            [true, false] => Some(Side::Left),
            [false, true] => Some(Side::Right),
            _ => None,
        };
        if let Some(side) = self.single {
            self.side = side;
        }
        self.motion.stop();
        self.loaded = Some(session.clone());
    }

    fn load(&mut self, refresh: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.change_location(cx) {
            return;
        }
        let session = self.session(cx);
        {
            use bucolic::storage::DEVICE_ROOT;
            for side in Side::BOTH {
                if session.paths[side.index()] == DEVICE_ROOT {
                    self.pick(Slot::Path(side), w, cx);
                    return;
                }
            }
            if self.mode.merge() && session.base == DEVICE_ROOT {
                self.pick(Slot::Base, w, cx);
                return;
            }
            if self.mode.merge() && session.output == DEVICE_ROOT {
                self.pick(Slot::Output, w, cx);
                return;
            }
        }
        if !self.ready(&session) {
            if self.mode == Mode::Text && self.file.loaded.is_some() {
                self.recompare_text(w, cx);
                return;
            }
            self.fail(
                if self.mode == Mode::Transfer { tr!("tab.pick_transfer") } else { tr!("tab.pick_location") },
                cx,
            );
            return;
        }
        if self.dirty(cx) {
            self.confirm(
                tr!("tab.reload"),
                tr!("tab.reload_detail"),
                tr!("tab.reload"),
                w,
                cx,
                move |s, w, cx| s.begin_load(session, refresh, w, cx),
            );
            return;
        }
        self.begin_load(session, refresh, w, cx);
    }
    fn begin_load(&mut self, session: Session, refresh: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Transfer {
            self.prepare_transfer(session, w, cx);
            return;
        }
        let current = session.clone();
        if self.mode.folder() {
            let mut folders = self.folders.for_reload();
            let query = value(&self.search, cx);
            self.run_task(
                Work::Load,
                tr!("tab.comparing_folders"),
                w,
                cx,
                move |hub, settings, job| {
                    let (cmp, issues) = Comparison::preview_paths(&hub, &session, &settings, refresh, &job)?;
                    let merge = if session.mode == Mode::FolderMerge
                        && session.single_side().is_none()
                        && issues.iter().all(Option::is_none)
                    {
                        Some(FolderMerge::prepare(&cmp, &session, &hub, &settings, &job)?)
                    } else {
                        None
                    };
                    job.check()?;
                    job.start(0, tr!("tab.sorting_list"));
                    folders.set(cmp, merge, &query);
                    Ok((folders, issues))
                },
                move |s, (folders, issues), w, cx| {
                    s.install_folders(folders, Work::Load, w, cx, move |s, cx| {
                        s.select_loaded(&current, issues);
                        if s.single.is_none() && s.issues.iter().any(Option::is_some) {
                            s.fail(tr!("tab.folder_open_failed"), cx);
                        } else {
                            s.info(s.folders.summary(), cx);
                            cx.emit(TabEvent::Recent(current));
                        }
                    });
                },
            );
        } else {
            let previous = self
                .merge_link
                .as_ref()
                .filter(|link| session.paths == link.paths && session.base == link.base)
                .and_then(|link| link.previous.clone());
            self.run_task(
                Work::Load,
                tr!("tab.opening_file"),
                w,
                cx,
                move |hub, settings, job| {
                    let (loaded, issues) = Loaded::preview(&hub, &session, &settings, &job)?;
                    job.check()?;
                    job.start(0, tr!("tab.preparing"));
                    let paired = session.single_side().is_none() && issues.iter().all(Option::is_none);
                    Ok((loaded.map(|file| files::Prepared::new(file, paired, previous)), issues))
                },
                move |s, (loaded, issues), w, cx| {
                    for (path, error) in current.paths.iter().zip(&issues) {
                        if let Some(reason) = error {
                            cx.emit(TabEvent::Unreadable(path.clone(), reason.clone()));
                        }
                    }
                    s.select_loaded(&current, issues);
                    if let Some(loaded) = loaded {
                        s.install_prepared(loaded, w, cx);
                        cx.emit(TabEvent::Recent(current));
                    } else {
                        s.file = FileUi::new(w, cx);
                        s.fail(tr!("tab.file_open_failed"), cx);
                    }
                },
            );
        }
    }

    pub fn dropped(
        &mut self,
        paths: &ExternalPaths,
        to: Option<Side>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.paths().is_empty()
            || self.modal.is_some()
            || self.confirm.is_some()
            || !self.change_location(cx)
        {
            return;
        }
        if paths.paths().len() > 1 {
            for (i, path) in paths.paths().iter().take(2).enumerate() {
                self.set_path(Side::BOTH[i], &path.display().to_string(), w, cx);
            }
        } else {
            let path = &paths.paths()[0];
            let side = to.unwrap_or_else(|| {
                if value(&self.paths[0], cx).is_empty() || self.mode == Mode::Edit {
                    Side::Left
                } else {
                    Side::Right
                }
            });
            self.set_path(side, &path.display().to_string(), w, cx);
        }
        self.load_if_ready(w, cx);
    }

    fn pick(&mut self, slot: Slot, w: &mut Window, cx: &mut Context<Self>) {
        if !self.change_location(cx) {
            return;
        }
        let current = match slot {
            Slot::Path(side) => &self.paths[side.index()],
            Slot::Base => &self.base,
            Slot::Output => &self.output,
        };
        #[cfg(not(windows))]
        if value(current, cx).trim().starts_with(bucolic::storage::DEVICE_ROOT) {
            self.browse(slot, value(current, cx).trim(), w, cx);
            return;
        }
        let kind = if self.wants_folder(slot) {
            Picker::Folder
        } else if slot == Slot::Output {
            Picker::Save
        } else {
            Picker::File
        };
        self.choose_location(kind, "", &value(current, cx), w, cx, move |s, name, w, cx| {
            s.picked(slot, name, w, cx);
        });
    }

    fn picked(&mut self, slot: Slot, name: String, w: &mut Window, cx: &mut Context<Self>) {
        match slot {
            Slot::Path(side) => self.set_path(side, &name, w, cx),
            Slot::Base => set_input(&self.base, name, w, cx),
            Slot::Output => set_input(&self.output, name, w, cx),
        }
        if slot != Slot::Output {
            self.load_if_ready(w, cx);
        }
    }

    fn swap(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let [a, b] = self.session(cx).paths;
        if self.dirty(cx) || !self.change_location(cx) {
            self.fail(tr!("tab.finish_first"), cx);
            return;
        }
        self.options.pairing.swap(0, 1);
        self.set_path(Side::Left, &b, w, cx);
        self.set_path(Side::Right, &a, w, cx);
        self.load_if_ready(w, cx);
    }

    fn select_input(&self, side: Side, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let index = side.index();
        let name = if self.mode == Mode::Transfer {
            if side == Side::Left { tr!("common.source") } else { tr!("common.target") }
        } else if self.mode == Mode::Edit {
            tr!("tab.file")
        } else {
            side.label()
        };
        h().id(("path-row", index))
            .flex_1()
            .gap(px(5.))
            .child(
                text(name, 12., if side == self.side { p.accent } else { p.muted })
                    .mr(px(2.))
                    .flex_shrink_0(),
            )
            .child(flex().child(self.location_input(&self.paths[index], p)))
            .child(
                btn(("browse", index), "folder-open", "", Tone::Ghost, p)
                    .on_click(cx.listener(move |s, _, w, cx| s.pick(Slot::Path(side), w, cx))),
            )
            .child(
                btn(("remote", index), "cloud", "", Tone::Ghost, p)
                    .on_click(cx.listener(move |s, _, w, cx| s.remote(Slot::Path(side), w, cx))),
            )
            .on_drop(cx.listener(move |s, files: &ExternalPaths, w, cx| {
                cx.stop_propagation();
                s.dropped(files, Some(side), w, cx);
            }))
    }

    fn header(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let s = self.session(cx);
        let starred = self.shared.settings.borrow().favorites.iter().any(|item| item.same_setup(&s));
        let mut paths = h().gap(px(6.)).w_full().child(self.select_input(Side::Left, p, cx));
        if self.mode != Mode::Edit {
            paths = paths
                .when(self.mode == Mode::Transfer, |pnl| pnl.child(icon("arrow-right", 16., p.accent)))
                .when(self.mode != Mode::Transfer, |pnl| {
                    pnl.child(
                        btn("swap", "arrow-left-right", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.swap(w, cx))),
                    )
                })
                .child(self.select_input(Side::Right, p, cx));
        }
        let mut root = v()
            .gap(px(3.))
            .bg(p.panel)
            .border_b_1()
            .border_color(p.line)
            .px(px(9.))
            .pt(px(3.))
            .pb(px(5.))
            .flex_shrink_0();
        let mut bar = h()
            .gap(px(4.))
            .child(icon(icon_name(self.mode), 16., p.muted))
            .child(strong(self.mode.label(), 13., p.text).flex_shrink_0())
            .child(btn("star", "star", "", if starred { Tone::On } else { Tone::Ghost }, p).on_click(
                cx.listener(|s, _, _, cx| {
                    let session = s.session(cx);
                    if session.paths.iter().all(String::is_empty) {
                        s.fail(tr!("tab.pick_favorite"), cx);
                        return;
                    }
                    cx.emit(TabEvent::Favorite(session));
                }),
            ))
            .child(sep(p));
        if self.mode.folder() || matches!(self.mode, Mode::Text | Mode::Merge) {
            bar = bar.child(
                btn(
                    "rules",
                    "sliders-horizontal",
                    if self.mode.folder() { self.options.compare.label() } else { tr!("tab.rules") },
                    Tone::Ghost,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.edit_rules(w, cx))),
            );
        }
        if self.mode.folder() {
            bar = bar.child(btn("archive", "archive", tr!("tab.archive_button"), Tone::Ghost, p).on_click(
                cx.listener(|s, _, w, cx| {
                    if !s.change_location(cx) {
                        return;
                    }
                    let side = if value(&s.paths[0], cx).is_empty() { Side::Left } else { Side::Right };
                    picker(
                        rfd::AsyncFileDialog::new().set_title(tr!("tab.open_archive")).add_filter(
                            tr!("tab.archive_filter"),
                            &[ZIP_PACKAGES, OTHER_ARCHIVES, &["bcsnap"]].concat(),
                        ),
                        Picker::File,
                        w,
                        cx,
                        move |s, path, w, cx| {
                            s.set_path(side, &path.display().to_string(), w, cx);
                            s.load_if_ready(w, cx);
                        },
                    );
                }),
            ));
        }
        if self.mode.folder() && self.folder_actions_inline(w) {
            bar = bar.child(sep(p)).child(self.folder_toolbar(p, false, cx).flex_1()).child(sep(p));
        } else {
            bar = bar.child(flex());
        }
        bar = bar.child(
            btn("reload", "refresh-cw", tr!("browser.force_refresh"), Tone::Ghost, p)
                .on_click(cx.listener(|s, _, w, cx| s.load(true, w, cx))),
        );
        root = root.child(bar).child(paths);
        if let Some(loaded) = &self.loaded
            && (loaded.paths != s.paths || loaded.base != s.base)
            && (self.file.loaded.is_some() || self.folders.cmp.is_some())
        {
            root = root.child(cut(tr!("tab.showing_previous", loaded.label()), 12., p.amber));
        }
        if self.issues.iter().any(Option::is_some) {
            let mut errors = h().gap(px(16.));
            for side in Side::BOTH {
                let mut slot = h().flex_1().min_w_0();
                if let Some(issue) = &self.issues[side.index()] {
                    let detail = issue.clone();
                    slot = slot.child(
                        h().id(("path-issue", side.index()))
                            .w_full()
                            .gap(px(6.))
                            .cursor_pointer()
                            .child(icon("circle-alert", 15., p.red))
                            .child(cut(tr!("tab.side_failed", side, issue), 12.5, p.red))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.show(
                                    Dialog::Details(tr!("tab.side_failed_title", side), vec![detail.clone()]),
                                    cx,
                                )
                            })),
                    );
                }
                errors = errors.child(slot);
                if self.mode == Mode::Edit {
                    break;
                }
            }
            root = root.child(errors);
        }
        if self.mode.merge() {
            root = root.child(
                h().gap(px(6.))
                    .child(strong(tr!("common.base"), 12.5, p.muted))
                    .child(flex().child(self.location_input(&self.base, p)))
                    .child(
                        btn("base", "folder-open", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.pick(Slot::Base, w, cx))),
                    )
                    .child(
                        btn("base-cloud", "cloud", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.remote(Slot::Base, w, cx))),
                    )
                    .child(strong(tr!("common.output"), 12.5, p.muted).ml(px(16.)))
                    .child(flex().child(self.location_input(&self.output, p)))
                    .child(
                        btn("out", "folder-open", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.pick(Slot::Output, w, cx))),
                    )
                    .child(
                        btn("out-cloud", "cloud", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.remote(Slot::Output, w, cx))),
                    ),
            );
        }
        root
    }

    fn footer(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let base = h()
            .h(px(26.))
            .gap(px(6.))
            .px(px(9.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.line)
            .bg(if self.error { p.red_bg } else { p.panel });
        if let Some(active) = &self.busy {
            #[cfg(windows)]
            if active.work == Work::Choose {
                return base.child(text(tr!("tab.system_dialog"), 12.5, p.text));
            }
            let paused = active.job.paused.load(Relaxed);
            base.child(icon("loader-circle", 15., p.accent))
                .child(cut(active.job.description(active.started), 12.5, p.text).flex_1())
                .when(self.error, |b| b.child(cut(self.status.clone(), 12., p.red).max_w(px(270.))))
                .child(text(tr!("tab.elapsed", active.started.elapsed().as_secs()), 12., p.muted))
                .when_some(active.job.fraction(), |b, fraction| {
                    b.child(
                        div()
                            .h(px(5.))
                            .w(px(170.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(p.line)
                            .child(div().h_full().bg(p.primary).w(relative(fraction))),
                    )
                })
                .child(
                    btn(
                        "pause",
                        if paused { "play" } else { "pause" },
                        if paused { tr!("common.resume") } else { tr!("common.pause") },
                        Tone::Ghost,
                        p,
                    )
                    .h(px(23.))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(a) = &s.busy {
                            a.job.pause(!paused);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    btn("cancel", "square", tr!("common.stop"), Tone::Danger, p)
                        .h(px(26.))
                        .on_click(cx.listener(|s, _, _, cx| s.stop(cx))),
                )
        } else {
            base.child(icon(
                if self.error { "circle-alert" } else { "circle-check" },
                15.,
                if self.error { p.red } else { p.accent },
            ))
            .child(
                h().id("status-detail")
                    .flex_1()
                    .cursor_pointer()
                    .child(cut(self.status.clone(), 12.5, if self.error { p.red } else { p.muted }))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.show(Dialog::Details(tr!("tab.task_details").into(), vec![s.status.clone()]), cx)
                    })),
            )
            .when(self.folders.receipt.is_some(), |b| {
                b.child(
                    btn("receipt", "list-checks", tr!("tab.sync_log"), Tone::Ghost, p).h(px(26.)).on_click(
                        cx.listener(|s, _, _, cx| {
                            if let Some(r) = &s.folders.receipt {
                                s.show(Dialog::Receipt(r.clone()), cx);
                            }
                        }),
                    ),
                )
            })
            .when(self.mode.folder(), |b| b.child(text(self.folders.selection_label(), 12., p.muted)))
        }
    }

    fn keys(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let ctrl = k.modifiers.control || k.modifiers.platform;
        if self.confirm.is_some() {
            if k.key == "escape" {
                self.confirm = None;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.modal.is_some() {
            if k.key == "f5" && matches!(self.modal, Some(Dialog::Browser(_))) {
                self.refresh_browser(w, cx);
                cx.stop_propagation();
            } else if k.key == "escape" {
                self.dismiss(w, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.mode == Mode::Hex && self.file.loaded.is_some() {
            let panel = match (ctrl, k.key.as_str()) {
                (true, "f") => Some(files::Panel::Find),
                (true, "h") => Some(files::Panel::Replace),
                (true, "g") => Some(files::Panel::Go),
                _ => None,
            };
            if panel.is_some() || k.key == "f3" || k.key == "escape" {
                if k.key == "escape" {
                    self.hex_escape(w, cx);
                } else if k.key == "f3" {
                    self.hex_find(k.modifiers.shift, cx);
                } else {
                    self.hex_panel(panel, w, cx);
                }
                cx.stop_propagation();
                return;
            }
        }
        match (ctrl, k.key.as_str()) {
            (_, "f5") => self.load(true, w, cx),
            (_, "f7") => self.next(true, false, w, cx),
            (_, "f8") => self.next(false, false, w, cx),
            (true, "f") if self.mode.folder() && k.modifiers.shift => self.find_form(w, cx),
            (true, "h") if self.mode == Mode::Text || self.mode == Mode::Edit => self.prepare_replace(w, cx),
            (true, "f") if self.mode != Mode::Edit && !self.file.editing => {
                self.search.update(cx, |s, cx| s.focus(w, cx))
            }
            (true, "s") if !self.mode.folder() => self.save_current(k.modifiers.shift, w, cx),
            (true, "o") => self.pick(Slot::Path(self.side), w, cx),
            (false, "escape") => {
                self.focus.focus(w, cx);
                self.folders.selected.clear();
                cx.notify();
            }
            _ if self.focus.is_focused(w) => {
                if self.mode.folder() {
                    self.folder_key(k, w, cx);
                } else {
                    self.file_key(k, w, cx);
                }
            }
            _ => (),
        }
    }

    fn next(&mut self, prev: bool, search: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.mode.folder() {
            self.folder_next(prev, w, cx);
        } else {
            self.file_next(prev, search, w, cx);
        }
    }

    fn details(&self, title: &str, lines: &[String], p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let data = lines.join("\n");
        let mut body = v().gap(px(9.));
        for line in lines.iter().take(500) {
            body = body.child(text(line.clone(), 13., p.text).flex_shrink_0());
        }
        if lines.len() > 500 {
            body = body.child(text(tr!("tab.preview_limit"), 12., p.muted));
        }
        modal(
            700.,
            title,
            p,
            body,
            h().gap(px(8.))
                .child(
                    btn("copy", "copy", tr!("common.copy_all"), Tone::Border, p).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(data.clone()))
                    }),
                )
                .child(self.cancel(tr!("common.close"), p, cx)),
        )
    }
    fn cancel(&self, label: &'static str, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        btn("cancel-dialog", "", label, Tone::Border, p).on_click(cx.listener(|s, _, w, cx| s.dismiss(w, cx)))
    }
}

impl Render for Tab {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.shared.palette();
        if self.file.editing
            && self.single.is_none()
            && self.mode == Mode::Text
            && (self.file.live.width != w.viewport_size().width || self.file.live.theme != p.dark)
        {
            self.file.live.width = w.viewport_size().width;
            cx.on_next_frame(w, |s, _, cx| s.mark_editors(cx));
        }
        if self.file.wrap && self.file.editing && self.mode == Mode::Text {
            self.align_wrapped(w, cx);
        }
        // 进度只占底栏，读取完成前仍可操作上次打开的内容。
        let body = if self.mode == Mode::Transfer {
            self.transfer_view(p, cx)
        } else if self.mode.folder() {
            self.folder_view(p, w, cx)
        } else {
            self.file_view(p, w, cx)
        };
        let mut root = v()
            .relative()
            .size_full()
            .bg(p.bg)
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::keys))
            .child(self.header(p, w, cx))
            .child(body)
            .child(self.footer(p, cx));
        if let Some(pending) = &self.confirm {
            root = root.child(pending.render(p, cx));
        } else if let Some(dialog) = &self.modal {
            let content = match dialog {
                Dialog::Browser(b) => self.browser_dialog(b, p, cx),
                Dialog::Find(f) => self.find_dialog(f, p, cx),
                Dialog::Found(list) => self.found_dialog(list, p, cx),
                Dialog::Moved(pairs, n) => self.moved_dialog(pairs, *n, p, cx),
                Dialog::Transfer(t) => self.transfer_preview(t, p, cx),
                Dialog::Rules(f) => self.rules_dialog(f, p, cx),
                Dialog::Details(title, lines) => self.details(title, lines, p, cx),
                Dialog::More => self.folder_menu(p, cx),
                Dialog::Rename(side, i, field) => self.rename_dialog(*side, *i, field, p, cx),
                Dialog::Receipt(r) => self.receipt_dialog(r, p, cx),
                Dialog::Plan(plan) => self.preview(plan, p, cx),
                Dialog::MergePlan(plan) => self.merge_preview(plan, p, cx),
                Dialog::FileTools => self.file_tools(p, cx),
                Dialog::EditData(edit) => self.edit_data_dialog(edit, p, cx),
                Dialog::SaveAs(data, revision) => self.save_dialog(data, *revision, p, cx),
            };
            root = root.child(content);
        }
        root
    }
}
