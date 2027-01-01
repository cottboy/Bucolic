mod home;
mod motion;
mod preferences;
pub mod style;
mod tab;
mod tabs;

use bucolic::{
    config::{Session, Settings},
    job::{Job, Progress, background},
    launcher::{Startup, startup},
    model::{Mode, Side},
    storage::Hub,
    tr,
};
use gpui::{prelude::*, *};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Instant};
use style::*;
use tab::{Slot, Tab, TabEvent};

// 刷新进度不依赖存储设备返回数据，设备没有回应时仍然可以操作界面。
fn watch_progress<T: 'static>(job: Job, cx: &mut Context<T>, current: fn(&T, &Job) -> bool) {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
            let active = this.update(cx, |s, cx| {
                if !current(s, &job) {
                    return false;
                }
                cx.notify();
                true
            });
            if !matches!(active, Ok(true)) {
                break;
            }
        }
    })
    .detach();
}

#[derive(Clone)]
struct Shared {
    settings: Rc<RefCell<Settings>>,
    hub: Arc<Hub>,
}
impl Shared {
    fn palette(&self) -> Palette {
        Palette::new(self.settings.borrow().dark)
    }
    fn config(&self) -> Settings {
        self.settings.borrow().clone()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Remote,
    Recent,
    Favorites,
    Settings,
    Help,
    Backups,
}

pub struct Shell {
    shared: Shared,
    focus: FocusHandle,
    tabs: Vec<Entity<Tab>>,
    opening: Vec<(Job, Instant)>,
    tab_scroll: ScrollHandle,
    active: Option<usize>,
    page: Page,
    page_scroll: ScrollHandle,
    motion: motion::Smooth,
    auto_scroll: Option<motion::AutoScroll>,
    message: Option<String>,
    prefs: preferences::Preferences,
    editing_favorite: Option<(Session, Field)>,
    confirm: Option<Confirm<Self>>,
    target: Option<(Entity<Tab>, Slot)>,
}

type OnAccept<T> = Box<dyn FnOnce(&mut T, &mut Window, &mut Context<T>)>;

struct Confirm<T: 'static> {
    title: String,
    detail: String,
    accept: String,
    action: OnAccept<T>,
}

trait Confirmable: Sized + 'static {
    fn pending(&mut self) -> &mut Option<Confirm<Self>>;
    fn focus_handle(&self) -> FocusHandle;
    fn confirm(
        &mut self,
        title: &str,
        detail: impl Into<String>,
        accept: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.focus_handle().focus(w, cx);
        *self.pending() = Some(Confirm {
            title: title.into(),
            detail: detail.into(),
            accept: accept.into(),
            action: Box::new(action),
        });
        cx.notify();
    }
}

impl<T: Confirmable> Confirm<T> {
    fn render(&self, p: Palette, cx: &mut Context<T>) -> Stateful<Div> {
        let footer = h()
            .gap(px(10.))
            .child(btn("keep-working", "", tr!("common.cancel"), Tone::Border, p).on_click(cx.listener(
                |s, _, _, cx| {
                    s.pending().take();
                    cx.notify();
                },
            )))
            .child(btn("confirm-action", "check", self.accept.clone(), Tone::Destructive, p).on_click(
                cx.listener(|s, _, w, cx| {
                    if let Some(pending) = s.pending().take() {
                        (pending.action)(s, w, cx);
                    }
                    cx.notify();
                }),
            ));
        modal(485., &self.title, p, text(self.detail.clone(), 14., p.muted).line_height(px(24.)), footer)
    }
}

impl Confirmable for Shell {
    fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }
    fn pending(&mut self) -> &mut Option<Confirm<Self>> {
        &mut self.confirm
    }
}

enum Picker {
    File,
    Folder,
    Save,
}

/// 系统选择框在独立线程上等待，避免光标和进度更新在同一次界面回调里重入。
fn picker<T: 'static>(
    dialog: rfd::AsyncFileDialog,
    mode: Picker,
    w: &mut Window,
    cx: &mut Context<T>,
    apply: impl FnOnce(&mut T, std::path::PathBuf, &mut Window, &mut Context<T>) + 'static,
) {
    let dialog = dialog.set_parent(w);
    cx.spawn_in(w, async move |this, cx| {
        let chosen = match mode {
            Picker::File => dialog.pick_file().await,
            Picker::Folder => dialog.pick_folder().await,
            Picker::Save => dialog.save_file().await,
        };
        if let Some(chosen) = chosen {
            let _ = cx.update(|w, cx| {
                let _ = this.update(cx, |s, cx| {
                    apply(s, chosen.path().to_owned(), w, cx);
                    cx.notify();
                });
            });
        }
    })
    .detach();
}

impl Shell {
    pub fn new(
        config: Settings,
        error: Option<String>,
        start: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        {
            set_titlebar(window, config.dark);
            // 系统外观变化会重设标题栏，仍以软件内的选择为准。
            cx.observe_window_appearance(window, |s, w, _| {
                let settings = s.shared.settings.clone();
                w.on_next_frame(move |w, _| set_titlebar(w, settings.borrow().dark));
            })
            .detach();
        }
        #[cfg(target_os = "linux")]
        window.request_decorations(WindowDecorations::Client);
        let restore = if start.is_none() && config.restore { config.workspace.clone() } else { vec![] };
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let prefs = preferences::Preferences::new(&config, window, cx);
        let mut state = Self {
            shared: Shared { settings: Rc::new(RefCell::new(config)), hub: Hub::new() },
            focus,
            tabs: vec![],
            opening: vec![],
            tab_scroll: ScrollHandle::new(),
            active: None,
            page: Page::Home,
            page_scroll: ScrollHandle::new(),
            motion: Default::default(),
            auto_scroll: None,
            message: error,
            prefs,
            editing_favorite: None,
            target: None,
            confirm: None,
        };
        cx.subscribe_self(Self::start_scroll).detach();
        cx.observe_window_activation(window, |s, w, cx| {
            if !w.is_window_active() && s.auto_scroll.take().is_some() {
                cx.notify();
            }
        })
        .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |this, cx| this.can_quit(w, cx)).unwrap_or(true)
        });
        for session in restore.into_iter().take(30) {
            state.open(session, false, window, cx);
        }
        if let Some(args) = start {
            let options = state.shared.settings.borrow().default_options.clone();
            state.open_external(window, cx, move || match startup(args)? {
                Startup::Open(mut session) => {
                    session.options = options;
                    Ok(Some(*session))
                }
                _ => Ok(None),
            });
        }
        state
    }

    fn can_quit(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.confirm.is_some() {
            return false;
        }
        if self.prefs.deleting_backups() {
            self.message = Some(tr!("shell.deleting_backups").into());
            cx.notify();
            return false;
        }
        if self.prefs.restoring.is_some() || self.tabs.iter().any(|t| t.read(cx).working()) {
            self.message = Some(tr!("shell.tasks_running").into());
            cx.notify();
            return false;
        }
        if self.tabs.iter().any(|t| t.read(cx).dirty(cx)) {
            self.confirm(
                tr!("shell.unsaved_title"),
                tr!("shell.unsaved_detail"),
                tr!("shell.discard_quit"),
                w,
                cx,
                |s, w, cx| {
                    if s.save_workspace(w, cx) {
                        w.remove_window();
                    }
                },
            );
            return false;
        }
        self.save_workspace(w, cx)
    }

    fn save_workspace(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut cfg = self.shared.settings.borrow_mut();
        cfg.workspace = if cfg.restore {
            self.tabs.iter().map(|t| t.read(cx).session(cx)).filter(Session::safe_to_save).collect()
        } else {
            vec![]
        };
        if let Err(e) = cfg.save() {
            drop(cfg);
            self.confirm(
                tr!("shell.save_failed_title"),
                tr!("shell.save_failed_detail", e),
                tr!("shell.quit"),
                w,
                cx,
                |_, w, _| w.remove_window(),
            );
            return false;
        }
        true
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        // 打开成功后记入最近列表，不能让界面等待磁盘写完。
        let save = self.shared.settings.borrow().save_request();
        cx.spawn(async move |this, cx| {
            if let Err(e) = background(save).await {
                let _ = this.update(cx, |s, cx| {
                    s.message = Some(tr!("shell.settings_save_failed", e));
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page != Page::Remote {
            self.target = None;
        }
        self.motion.stop();
        self.auto_scroll = None;
        self.page_scroll = ScrollHandle::new();
        self.page = page;
        self.active = None;
        self.message = None;
        self.prefs.remote = None;
        self.prefs.language_open = false;
        self.editing_favorite = None;
        self.focus.focus(window, cx);
        if page == Page::Backups {
            self.load_backups(window, cx);
        }
        if page == Page::Settings {
            self.prefs.refresh(&self.shared.config(), window, cx);
        }
        window.set_window_title("Bucolic");
        cx.notify();
    }

    fn select(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.auto_scroll = None;
        if let Some(tab) = self.tabs.get(index) {
            self.target = None;
            self.active = Some(index);
            self.tab_scroll.scroll_to_item(index);
            self.message = None;
            tab.read(cx).focus.clone().focus(w, cx);
            tab.update(cx, |s, cx| s.refresh_written(w, cx));
            w.set_window_title(&format!("{}  —  Bucolic", tab.read(cx).label(cx)));
            cx.notify();
        }
    }

    fn close(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(index) {
            if tab.read(cx).working() {
                self.message = Some(tr!("shell.stop_tab_task").into());
                cx.notify();
                return;
            }
            if tab.read(cx).dirty(cx) {
                self.confirm(
                    tr!("shell.discard_title"),
                    tr!("shell.discard_detail"),
                    tr!("shell.discard_close"),
                    w,
                    cx,
                    move |s, w, cx| s.close_now(index, w, cx),
                );
            } else {
                self.close_now(index, w, cx);
            }
        }
    }

    fn close_now(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(index) {
            if self.target.as_ref().is_some_and(|t| t.0 == *tab) {
                self.target = None;
            }
            self.tabs.remove(index);
            if self.tabs.is_empty() {
                self.page(Page::Home, w, cx);
            } else if let Some(active) = self.active {
                self.select(if active > index { active - 1 } else { active.min(self.tabs.len() - 1) }, w, cx);
            }
            cx.notify();
        }
    }

    fn open_mode(&mut self, mode: Mode, w: &mut Window, cx: &mut Context<Self>) {
        let session = Session {
            mode,
            options: self.shared.settings.borrow().default_options.clone(),
            ..Default::default()
        };
        self.open(session, false, w, cx);
    }

    fn open(&mut self, session: Session, run: bool, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.add_tab(session, w, cx);
        self.select(self.tabs.len() - 1, w, cx);
        if run {
            tab.update(cx, |tab, cx| tab.load_if_ready(w, cx));
        }
    }

    fn add_tab(&mut self, session: Session, w: &mut Window, cx: &mut Context<Self>) -> Entity<Tab> {
        let tab = cx.new(|cx| Tab::new(session, self.shared.clone(), w, cx));
        cx.subscribe(&tab, |s, _, event, cx| s.start_scroll(event, cx)).detach();
        cx.subscribe_in(&tab, w, |this, tab, event, w, cx| match event {
            TabEvent::Open(session) => this.open(session.clone(), true, w, cx),
            TabEvent::MergeText(session, link) => {
                this.open(session.clone(), false, w, cx);
                if let Some(child) = this.tabs.last() {
                    child.update(cx, |s, cx| {
                        s.merge_link = Some(*link.clone());
                        s.load_if_ready(w, cx);
                    });
                }
            }
            TabEvent::Activate(weak) => {
                if let Some(parent) = weak.upgrade()
                    && let Some(i) = this.tabs.iter().position(|t| *t == parent)
                {
                    this.select(i, w, cx);
                }
            }
            TabEvent::OpenText(session, side, line, column) => {
                this.open(session.clone(), false, w, cx);
                if let Some(tab) = this.tabs.last() {
                    tab.update(cx, |t, cx| {
                        t.jump = Some((*side, *line, *column));
                        t.load_if_ready(w, cx);
                    });
                }
            }
            TabEvent::Connect(side) => {
                this.target = Some((tab.clone(), *side));
                this.page(Page::Remote, w, cx);
            }
            TabEvent::Recent(session) => {
                this.shared.settings.borrow_mut().record(session);
                this.save(cx);
                if this.active.and_then(|i| this.tabs.get(i)) == Some(tab) {
                    w.set_window_title(&format!("{}  —  Bucolic", session.label()));
                }
            }
            TabEvent::Favorite(session) => {
                if !session.safe_to_save() {
                    this.message = Some(tr!("shell.unsafe_address").to_string());
                    cx.notify();
                    return;
                }
                let mut s = this.shared.settings.borrow_mut();
                let found = s.favorites.iter().position(|v| v.same_setup(session));
                if let Some(index) = found {
                    s.favorites.remove(index);
                } else {
                    s.favorites.insert(0, session.clone());
                }
                drop(s);
                this.save(cx);
                tab.update(cx, |_, cx| cx.notify());
            }
            TabEvent::Unreadable(path, reason) => {
                for other in &this.tabs {
                    if other.read(cx).mode().folder() {
                        other.update(cx, |t, cx| t.mark_unreadable(path, reason, cx));
                    }
                }
            }
            TabEvent::Written(file) => {
                for (index, other) in this.tabs.iter().enumerate() {
                    if *other == *tab || !other.read(cx).mode().folder() {
                        continue;
                    }
                    other.update(cx, |target, cx| {
                        target.mark_written(file);
                        if this.active == Some(index) {
                            target.refresh_written(w, cx);
                        }
                    });
                }
            }
            TabEvent::Refresh => cx.notify(),
        })
        .detach();
        self.tabs.push(tab.clone());
        tab
    }

    fn dropped(&mut self, paths: &ExternalPaths, w: &mut Window, cx: &mut Context<Self>) {
        if paths.paths().is_empty() {
            return;
        }
        if let Some(tab) = self.active.and_then(|i| self.tabs.get(i)) {
            tab.update(cx, |tab, cx| tab.dropped(paths, None, w, cx));
            return;
        }
        let mut session = Session::default();
        for (i, p) in paths.paths().iter().take(2).enumerate() {
            session.paths[i] = p.to_string_lossy().into_owned();
        }
        self.open_external(w, cx, move || {
            session.mode = bucolic::launcher::auto_mode(&session.paths[0]);
            Ok(Some(session))
        });
    }

    fn open_external(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        detect: impl FnOnce() -> anyhow::Result<Option<Session>> + Send + 'static,
    ) {
        let job = Progress::new();
        let page = self.page;
        self.opening.push((job.clone(), Instant::now()));
        watch_progress(job.clone(), cx, |s, current| {
            s.opening.iter().any(|(job, _)| Arc::ptr_eq(job, current))
        });
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let result = background(detect).await;
            let _ = cx.update(|w, cx| {
                let _ = this.update(cx, |s, cx| {
                    let Some(i) = s.opening.iter().position(|(j, _)| Arc::ptr_eq(j, &job)) else { return };
                    s.opening.remove(i);
                    match result {
                        Ok(Some(session)) => {
                            // 识别期间用户可能已在其他标签工作，后台打开时不抢走焦点。
                            let tab = s.add_tab(session, w, cx);
                            if s.active.is_none()
                                && s.page == page
                                && s.confirm.is_none()
                                && s.prefs.remote.is_none()
                                && s.editing_favorite.is_none()
                            {
                                s.select(s.tabs.len() - 1, w, cx);
                            }
                            tab.update(cx, |tab, cx| tab.load_if_ready(w, cx));
                        }
                        Ok(None) => {}
                        Err(error) => s.message = Some(tr!("shell.open_failed", error)),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn keys(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if self.confirm.is_some() {
            if k.key == "escape" {
                self.confirm = None;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.editing_favorite.is_some() {
            if k.key == "escape" {
                self.editing_favorite = None;
                self.focus.focus(w, cx);
                cx.notify();
                cx.stop_propagation();
            }
            // 普通按键交给名称输入框，同时跳过主窗口的快捷键。
            return;
        }
        let ctrl = k.modifiers.control || k.modifiers.platform;
        match (ctrl, k.key.as_str()) {
            (true, "n") => self.page(Page::Home, w, cx),
            (true, "t") => self.open_mode(Mode::Folders, w, cx),
            (true, "w") => {
                if let Some(i) = self.active {
                    self.close(i, w, cx);
                }
            }
            (true, "tab") if !self.tabs.is_empty() => {
                let n = self.tabs.len();
                let i = self.active.map_or(0, |i| (i + if k.modifiers.shift { n - 1 } else { 1 }) % n);
                self.select(i, w, cx);
            }
            (true, ",") => self.page(Page::Settings, w, cx),
            (false, "f1") => self.page(Page::Help, w, cx),
            (false, "escape") if self.active.is_none() => {
                if self.prefs.language_open {
                    // 先收起展开的语言下拉框，不离开当前页。
                    self.prefs.language_open = false;
                } else if self.prefs.remote.take().is_none() {
                    self.page(Page::Home, w, cx);
                }
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for Shell {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.shared.palette();
        let mut root = v()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.text)
            .font_family(font_name())
            .text_size(px(14.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::keys))
            .on_drop(cx.listener(Self::dropped));
        #[cfg(not(windows))]
        {
            let weak = cx.weak_entity();
            let title = gpui::component::TitleBar::new()
                .bg(p.side)
                .child(strong("Bucolic", 13., p.text))
                .on_close_window(move |_, w, cx| {
                    if weak.update(cx, |s, cx| s.can_quit(w, cx)).unwrap_or(true) {
                        w.remove_window();
                    }
                });
            root = root.child(title);
        }
        if !self.tabs.is_empty() {
            root = root.child(self.tabs_bar(p, cx));
        }
        if let Some((_, started)) = self.opening.first() {
            let note = tr!("shell.identifying", started.elapsed().as_secs());
            root = root.child(
                h().px(px(12.))
                    .gap(px(8.))
                    .h(px(32.))
                    .flex_shrink_0()
                    .child(icon("loader-circle", 15., p.accent))
                    .child(text(note, 13., p.text).flex_1())
                    .child(
                        btn(
                            "stop-opening",
                            "square",
                            if self.opening.len() == 1 { tr!("common.stop") } else { tr!("shell.stop_all") },
                            Tone::Danger,
                            p,
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.opening.clear();
                            cx.notify();
                        })),
                    ),
            );
        }
        if let Some(message) = self.message.clone() {
            root = root.child(
                h().bg(p.amber_bg)
                    .px(px(20.))
                    .gap(px(10.))
                    .min_h(px(30.))
                    .flex_shrink_0()
                    .child(icon("info", 16., p.amber))
                    .child(text(message, 13., p.amber).flex_1())
                    .child(btn("dismiss", "x", "", Tone::Ghost, p).on_click(cx.listener(|s, _, _, cx| {
                        s.message = None;
                        cx.notify();
                    }))),
            );
        }
        if let Some(index) = self.active {
            root = root.child(v().flex_1().relative().child(self.tabs[index].clone()));
        } else {
            let body = match self.page {
                Page::Home => self.welcome(p, w, cx),
                Page::Recent | Page::Favorites => self.sessions(p, cx),
                Page::Remote => self.remotes(p, cx),
                Page::Settings => self.settings(p, cx),
                Page::Help => self.guide(p, cx),
                Page::Backups => self.backups(p, cx),
            };
            root = root.child(
                h().items_start().flex_1().min_h_0().child(self.sidebar(p, w, cx)).child(
                    v().relative()
                        .flex_1()
                        .h_full()
                        .bg(p.panel)
                        .rounded_l(px(9.))
                        .border_l_1()
                        .border_color(p.line)
                        .overflow_hidden()
                        .child(body.track_scroll(&self.page_scroll))
                        .child(self.motion.area(self.page_scroll.clone(), cx)),
                ),
            );
            if self.confirm.is_none()
                && let Some(form) = &self.prefs.remote
            {
                root = root.child(self.remote_editor(form, p, cx));
            }
        }
        if let Some(confirm) = &self.confirm {
            root = root.child(confirm.render(p, cx));
        } else if let Some((session, field)) = &self.editing_favorite {
            root = root.child(self.favorite_name(session, field, p, cx));
        }
        if let Some(auto) = &self.auto_scroll {
            root = root
                .capture_key_down(cx.listener(|s, e: &KeyDownEvent, _, cx| {
                    s.auto_scroll = None;
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                    }
                    cx.notify();
                }))
                .child(auto.marker(p, w, cx));
        }
        root
    }
}
