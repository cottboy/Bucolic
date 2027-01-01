use super::*;
use anyhow::{Context as _, Result, ensure};
use bucolic::tr;
use bucolic::{
    config::{Profile, Protocol},
    i18n::Language,
    job::Progress,
    model::{format_size, format_time, leaf},
    storage::CacheStats,
    sync::{Backup, BackupRecord, restore_file, restore_group},
};
use std::{cell::Cell, rc::Rc, time::Instant};

pub(super) struct RemoteForm {
    index: Option<usize>,
    protocol: Protocol,
    name: Field,
    address: Field,
    user: Field,
    password: Field,
    bucket: Field,
    region: Field,
    key: Field,
    remember: bool,
    trust_first: bool,
    message: String,
    // 测试成功的提示用强调色，其余提示用提醒色。
    connected: bool,
    testing: bool,
}

impl RemoteForm {
    fn new(existing: Option<(usize, Profile)>, w: &mut Window, cx: &mut App) -> Self {
        let index = existing.as_ref().map(|v| v.0);
        let p = existing.map(|v| v.1).unwrap_or_default();
        let password = cx.new(|cx| {
            gpui::component::input::InputState::new(w, cx).masked(true).placeholder(
                if !p.password().is_empty() {
                    tr!("prefs.password_keep")
                } else {
                    tr!("prefs.password_session")
                },
            )
        });
        let name = field(&p.name, tr!("prefs.name_example"), w, cx);
        name.update(cx, |s, cx| s.focus(w, cx));
        Self {
            index,
            protocol: p.protocol,
            name,
            address: field(&p.address, tr!("prefs.address_hint"), w, cx),
            user: field(&p.user, tr!("prefs.login"), w, cx),
            password,
            bucket: field(&p.bucket, tr!("prefs.bucket_hint"), w, cx),
            region: field(&p.region, tr!("prefs.region_hint"), w, cx),
            key: field(&p.private_key, tr!("prefs.key_hint"), w, cx),
            remember: !p.password.is_empty(),
            trust_first: p.trust_first,
            message: String::new(),
            connected: false,
            testing: false,
        }
    }

    fn profile(&self, settings: &Settings, cx: &App) -> Result<Profile> {
        let get = |f: &Field| value(f, cx).trim().to_owned();
        let p = self.protocol;
        let mut profile = Profile {
            name: get(&self.name),
            protocol: p,
            address: get(&self.address),
            user: get(&self.user),
            bucket: if p == Protocol::S3 { get(&self.bucket) } else { String::new() },
            region: if p == Protocol::S3 { get(&self.region) } else { String::new() },
            private_key: if p == Protocol::Sftp { get(&self.key) } else { String::new() },
            password: value(&self.password, cx),
            trust_first: p == Protocol::Sftp && self.trust_first,
            session_password: String::new(),
        };
        if profile.password.is_empty()
            && let Some(i) = self.index
        {
            let old = &settings.profiles[i];
            let renamed = Profile { name: profile.name.clone(), ..old.clone() };
            if renamed.id() == profile.id() {
                profile.password = old.password().to_owned();
            }
        }
        if !self.remember {
            profile.session_password = std::mem::take(&mut profile.password);
        }
        profile.check()?;
        ensure!(
            !settings
                .profiles
                .iter()
                .enumerate()
                .any(|(idx, current)| Some(idx) != self.index
                    && current.name.eq_ignore_ascii_case(&profile.name)),
            tr!("prefs.duplicate_name")
        );
        Ok(profile)
    }
}

#[derive(PartialEq)]
enum BackupState {
    Ready,
    Loading,
    Deleting,
}

pub(super) struct Preferences {
    pub remote: Option<RemoteForm>,
    workers: Field,
    ttl: Field,
    font: Field,
    draft: Settings,
    backups: Vec<BackupRecord>,
    backup_state: BackupState,
    pub(super) restoring: Option<(Job, Instant)>,
    clearing: bool,
    page: usize,
    // 设置页里语言下拉框是否展开，以及展开的列表在窗口里的位置。
    pub(super) language_open: bool,
    language_menu: MenuBounds,
}

/// 语言下拉框里的选项顺序。
const LANGUAGE_OPTIONS: [Language; 3] = [Language::System, Language::ZhCn, Language::En];

/// 语言在下拉框里显示的名字。
fn language_name(language: Language) -> &'static str {
    match language {
        Language::System => tr!("prefs.language_system"),
        other => other.native_name(),
    }
}

impl Preferences {
    pub fn new(config: &Settings, w: &mut Window, cx: &mut App) -> Self {
        Self {
            remote: None,
            workers: field(&config.workers.to_string(), "1–32", w, cx),
            ttl: field(&config.cache_seconds.to_string(), tr!("prefs.ttl_hint"), w, cx),
            font: field(&config.font_size.to_string(), "8–23", w, cx),
            draft: config.clone(),
            backups: vec![],
            backup_state: BackupState::Ready,
            restoring: None,
            clearing: false,
            page: 0,
            language_open: false,
            language_menu: Rc::new(Cell::new(None)),
        }
    }
    pub(super) fn deleting_backups(&self) -> bool {
        self.backup_state == BackupState::Deleting
    }
    pub fn refresh(&mut self, config: &Settings, w: &mut Window, cx: &mut App) {
        self.draft = config.clone();
        set_input(&self.workers, config.workers.to_string(), w, cx);
        set_input(&self.ttl, config.cache_seconds.to_string(), w, cx);
        set_input(&self.font, config.font_size.to_string(), w, cx);
        self.refresh_hints(w, cx);
    }

    /// 切换界面语言后，重新填入设置页输入框的灰色提示。
    fn refresh_hints(&mut self, w: &mut Window, cx: &mut App) {
        self.workers.update(cx, |s, cx| s.set_placeholder("1–32", w, cx));
        self.ttl.update(cx, |s, cx| s.set_placeholder(tr!("prefs.ttl_hint"), w, cx));
        self.font.update(cx, |s, cx| s.set_placeholder("8–23", w, cx));
    }
}

fn panel(p: Palette) -> Div {
    v().gap(px(7.))
        .flex_shrink_0()
        .px(px(15.))
        .py(px(11.))
        .rounded(px(7.))
        .border_1()
        .border_color(p.line)
        .bg(p.panel)
}
fn page(id: &'static str) -> Stateful<Div> {
    v().id(id).h_full().flex_1().px(px(22.)).py(px(16.)).gap(px(10.)).overflow_y_scroll()
}

impl Shell {
    pub(super) fn toggle_theme(&mut self, _window: &Window, cx: &mut Context<Self>) {
        let mut cfg = self.shared.settings.borrow_mut();
        cfg.dark = !cfg.dark;
        #[cfg(windows)]
        set_titlebar(_window, cfg.dark);
        set_theme(&cfg, cx);
        drop(cfg);
        self.save(cx);
    }

    pub(super) fn edit_profile(&mut self, index: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        let current = index.map(|index| (index, self.shared.settings.borrow().profiles[index].clone()));
        self.prefs.remote = Some(RemoteForm::new(current, w, cx));
        cx.notify();
    }

    fn save_profile(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let Some(form) = self.prefs.remote.as_ref() else { return Ok(()) };
        let mut cfg = self.shared.config();
        let new = form.profile(&cfg, cx)?;
        let name = new.name.clone();
        let old = if let Some(i) = form.index {
            Some(std::mem::replace(&mut cfg.profiles[i], new.clone()))
        } else {
            cfg.profiles.push(new.clone());
            None
        };
        if let Some(old) = old.as_ref()
            && old.name != new.name
        {
            let from = old.location();
            for session in cfg.favorites.iter_mut().chain(&mut cfg.recent).chain(&mut cfg.workspace) {
                for path in session.paths.iter_mut().chain([&mut session.base, &mut session.output]) {
                    if path == &from || path.starts_with(&format!("{from}/")) {
                        *path = format!("{}{}", new.location(), &path[from.len()..]);
                    }
                }
            }
        }
        cfg.save()?;
        *self.shared.settings.borrow_mut() = cfg;
        self.shared.hub.disconnect();
        self.prefs.remote = None;
        self.message = Some(tr!("prefs.connection_saved", name));
        if let Some((tab, side)) = self.target.take() {
            self.use_remote(&tab, side, &new.location(), w, cx);
        }
        cx.notify();
        Ok(())
    }

    fn use_remote(
        &mut self,
        tab: &Entity<Tab>,
        side: Slot,
        location: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(i) = self.tabs.iter().position(|t| t == tab) {
            self.select(i, w, cx);
            tab.update(cx, |tab, cx| tab.browse(side, location, w, cx));
        }
    }

    fn test_remote(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.prefs.remote.as_mut() else { return };
        if form.testing {
            return;
        }
        let cfg = self.shared.config();
        let profile = match form.profile(&cfg, cx) {
            Ok(v) => v,
            Err(e) => {
                form.message = format!("{e:#}");
                cx.notify();
                return;
            }
        };
        form.testing = true;
        form.message = tr!("prefs.connecting").into();
        cx.notify();
        let id = form.name.entity_id();
        cx.spawn_in(w, async move |this, cx| {
            let at = Instant::now();
            let result = background(move || {
                let hub = Hub::new();
                hub.connect(&profile, "", &cfg)
                    .and_then(|s| s.list("", true, &CacheStats::default()))
                    .map(|v| v.len())
            })
            .await;
            let _ = this.update(cx, |shell, cx| {
                if let Some(f) = shell.prefs.remote.as_mut().filter(|f| f.name.entity_id() == id) {
                    f.testing = false;
                    f.connected = result.is_ok();
                    f.message = match result {
                        Ok(n) => {
                            tr!("prefs.connected", n, at.elapsed().as_secs_f64())
                        }
                        Err(e) => tr!("prefs.connect_failed", e),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn remove_profiles(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let mut cfg = self.shared.config();
        if let Some(i) = index {
            cfg.profiles.remove(i);
        } else {
            cfg.profiles.clear();
        }
        match cfg.save() {
            Ok(()) => {
                *self.shared.settings.borrow_mut() = cfg;
                self.prefs.draft.profiles.clear();
                self.shared.hub.disconnect();
                self.message = None;
            }
            Err(e) => self.message = Some(tr!("prefs.remove_failed", e)),
        }
        cx.notify();
    }

    pub(super) fn remotes(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let cfg = self.shared.settings.borrow();
        let count = cfg.profiles.len();
        let mut header = h().gap(px(8.)).child(strong(tr!("nav.remote"), 20., p.text)).child(flex());
        if count > 0 {
            header = header.child(
                btn("clear-remotes", "trash", tr!("prefs.clear_connections"), Tone::Border, p).on_click(
                    cx.listener(move |s, _, w, cx| {
                        let detail = tr!("prefs.clear_connections_detail", count);
                        s.confirm(
                            tr!("prefs.clear_connections_title"),
                            detail,
                            tr!("prefs.clear_connections"),
                            w,
                            cx,
                            |s, _, cx| s.remove_profiles(None, cx),
                        );
                    }),
                ),
            );
        }
        let mut body = page("remotes").child(
            header.child(
                btn("add-connect", "plus", tr!("prefs.add_connection"), Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.edit_profile(None, w, cx))),
            ),
        );
        if let Some((tab, side)) = &self.target {
            body = body.child(
                h().px(px(15.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(p.active)
                    .child(text(tr!("prefs.pick_side", tab.read(cx).label(cx), side), 14., p.accent))
                    .child(flex())
                    .child(btn("cancel-source", "x", tr!("common.cancel"), Tone::Ghost, p).on_click(
                        cx.listener(|s, _, w, cx| {
                            if let Some((t, _)) = s.target.take()
                                && let Some(i) = s.tabs.iter().position(|v| v == &t)
                            {
                                s.select(i, w, cx);
                            }
                        }),
                    )),
            );
        }
        body = body.child(text(tr!("prefs.connections_hint"), 13.5, p.muted));
        if cfg.profiles.is_empty() {
            let mut picker = v().gap(px(12.)).mt(px(5.));
            for (line, group) in Protocol::ALL.chunks(2).enumerate() {
                let mut row = h().gap(px(12.));
                for (j, &protocol) in group.iter().enumerate() {
                    row = row.child(
                        h().id(("protocol", line * 2 + j))
                            .flex_1()
                            .gap(px(13.))
                            .rounded(px(7.))
                            .bg(p.panel)
                            .border_1()
                            .border_color(p.line)
                            .px(px(11.))
                            .py(px(9.))
                            .cursor_pointer()
                            .hover(move |s| s.border_color(p.accent))
                            .child(h().size(px(25.)).justify_center().child(icon(
                                match protocol {
                                    Protocol::Smb => "network",
                                    Protocol::Sftp | Protocol::Ftps => "server",
                                    Protocol::S3 => "database",
                                    _ => "cloud",
                                },
                                20.,
                                p.accent,
                            )))
                            .child(
                                v().flex_1()
                                    .gap(px(3.))
                                    .child(strong(protocol.name(), 14., p.text))
                                    .child(cut(protocol.example(), 12., p.muted)),
                            )
                            .child(icon("plus", 16., p.faint))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.edit_profile(None, w, cx);
                                s.prefs.remote.as_mut().unwrap().protocol = protocol;
                            })),
                    );
                }
                picker = picker.child(row);
            }
            body = body.child(picker);
        }
        for (i, profile) in cfg.profiles.iter().enumerate() {
            let location = profile.location();
            body = body.child(
                panel(p).child(
                    h().gap(px(14.))
                        .child(icon("cloud", 24., p.accent))
                        .child(
                            v().flex_1()
                                .gap(px(5.))
                                .child(strong(
                                    format!("{}    ·    {}", profile.name, profile.protocol.name()),
                                    15.,
                                    p.text,
                                ))
                                .child(cut(profile.address.clone(), 13., p.muted)),
                        )
                        .child(
                            btn(("edit-remote", i), "pencil", tr!("common.edit"), Tone::Ghost, p)
                                .on_click(cx.listener(move |s, _, w, cx| s.edit_profile(Some(i), w, cx))),
                        )
                        .child(btn(("rm-remote", i), "trash", tr!("common.remove"), Tone::Ghost, p).on_click(
                            cx.listener(move |s, _, w, cx| {
                                s.confirm(
                                    tr!("prefs.remove_connection"),
                                    tr!("prefs.remove_connection_detail"),
                                    tr!("prefs.remove_connection"),
                                    w,
                                    cx,
                                    move |s, _, cx| s.remove_profiles(Some(i), cx),
                                );
                            }),
                        ))
                        .child(
                            btn(
                                ("use-remote", i),
                                "arrow-right",
                                if self.target.is_some() {
                                    tr!("prefs.use")
                                } else {
                                    tr!("prefs.start_compare")
                                },
                                Tone::Primary,
                                p,
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Some((tab, side)) = s.target.take() {
                                    s.use_remote(&tab, side, &location, w, cx);
                                } else {
                                    s.open_mode(Mode::Folders, w, cx);
                                    if let Some(t) = s.tabs.last() {
                                        t.update(cx, |tab, cx| {
                                            tab.browse(Slot::Path(Side::Right), &location, w, cx)
                                        });
                                    }
                                }
                            })),
                        ),
                ),
            );
        }
        body
    }

    pub(super) fn remote_editor(&self, f: &RemoteForm, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut form = v().gap(px(13.)).flex_shrink_0();
        let mut row = h().gap(px(4.));
        for (i, proto) in Protocol::ALL.into_iter().enumerate() {
            row = row.child(chip(("proto", i), proto.name(), proto == f.protocol, p).on_click(cx.listener(
                move |s, _, w, cx| {
                    let f = s.prefs.remote.as_mut().unwrap();
                    if f.protocol != proto {
                        f.protocol = proto;
                        set_input(&f.address, "", w, cx);
                        set_input(&f.password, "", w, cx);
                        f.message.clear();
                        cx.notify();
                    }
                },
            )));
        }
        form = form.child(row);
        form = form.child(input(tr!("prefs.connection_name"), &f.name, p)).child(
            v().gap(px(4.)).child(input(tr!("prefs.address"), &f.address, p)).child(text(
                tr!("prefs.example", f.protocol.example()),
                12.,
                p.muted,
            )),
        );
        if f.protocol == Protocol::S3 {
            form = form.child(
                h().items_start().gap(px(13.)).child(input(tr!("prefs.bucket"), &f.bucket, p)).child(input(
                    tr!("prefs.region"),
                    &f.region,
                    p,
                )),
            );
        }
        let user_label = match f.protocol {
            Protocol::S3 => tr!("prefs.access_key"),
            Protocol::Smb => tr!("prefs.account_smb"),
            _ => tr!("prefs.account"),
        };
        let mut auth = h().items_start().gap(px(13.)).child(input(user_label, &f.user, p));
        auth = auth.child(
            v().gap(px(6.))
                .flex_1()
                .child(strong(
                    if f.protocol == Protocol::S3 { tr!("prefs.secret_key") } else { tr!("prefs.password") },
                    13.,
                    p.muted,
                ))
                .child(compact_input(&f.password, p).mask_toggle()),
        );
        form = form.child(auth);
        if f.protocol == Protocol::Sftp {
            form = form
                .child(h().gap(px(10.)).items_end().child(input(tr!("prefs.key_file"), &f.key, p)).child(
                    btn("pick-key", "folder-open", tr!("common.choose"), Tone::Border, p).on_click(
                        cx.listener(|_, _, w, cx| {
                            picker(
                                rfd::AsyncFileDialog::new().set_title(tr!("prefs.pick_key_file")),
                                Picker::File,
                                w,
                                cx,
                                |s, path, w, cx| {
                                    if let Some(f) = &s.prefs.remote {
                                        set_input(&f.key, path.display().to_string(), w, cx);
                                    }
                                },
                            );
                        }),
                    ),
                ))
                .child(check("trust", tr!("prefs.trust_first"), f.trust_first, p).on_click(cx.listener(
                    |s, _, _, cx| {
                        let f = s.prefs.remote.as_mut().unwrap();
                        f.trust_first = !f.trust_first;
                        cx.notify();
                    },
                )));
        }
        form = form.child(check("remember", tr!("prefs.remember"), f.remember, p).on_click(cx.listener(
            |s, _, _, cx| {
                let f = s.prefs.remote.as_mut().unwrap();
                f.remember = !f.remember;
                cx.notify();
            },
        )));
        if matches!(f.protocol, Protocol::WebDav | Protocol::S3)
            && value(&f.address, cx).to_ascii_lowercase().starts_with("http://")
        {
            form = form.child(text(tr!("prefs.plain_warning"), 12., p.amber));
        }
        if !f.message.is_empty() {
            form = form.child(text(f.message.clone(), 13., if f.connected { p.accent } else { p.amber }));
        }
        let footer = h()
            .w_full()
            .gap(px(10.))
            .child(
                btn(
                    "test-remote",
                    "plug-zap",
                    if f.testing { tr!("prefs.testing") } else { tr!("prefs.test_connection") },
                    Tone::Border,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.test_remote(w, cx))),
            )
            .child(flex())
            .child(btn("remote-back", "", tr!("common.cancel"), Tone::Ghost, p).on_click(cx.listener(
                |s, _, w, cx| {
                    s.prefs.remote = None;
                    s.focus.focus(w, cx);
                    cx.notify();
                },
            )))
            .child(btn("remote-save", "check", tr!("prefs.save_connection"), Tone::Primary, p).on_click(
                cx.listener(|s, _, w, cx| {
                    if let Err(e) = s.save_profile(w, cx)
                        && let Some(f) = s.prefs.remote.as_mut()
                    {
                        f.message = format!("{e:#}");
                        cx.notify();
                    }
                }),
            ));
        modal(
            625.,
            if f.index.is_some() { tr!("prefs.edit_connection") } else { tr!("prefs.add_remote_connection") },
            p,
            form,
            footer,
        )
    }
}

impl Shell {
    fn clear_cache(&mut self, downloads: bool, cx: &mut Context<Self>) {
        if self.prefs.clearing {
            return;
        }
        self.prefs.clearing = true;
        self.message = Some(tr!("prefs.clearing_cache").into());
        let hub = self.shared.hub.clone();
        cx.spawn(async move |this, cx| {
            let result = background(move || {
                hub.clear_cache()?;
                if downloads {
                    bucolic::sync::clear_downloads()?;
                }
                Ok(())
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                s.prefs.clearing = false;
                s.message = Some(match result {
                    Ok(()) => tr!("prefs.cache_cleared").into(),
                    Err(e) => tr!("prefs.clear_failed", e),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let mut cfg = self.shared.config();
        let draft = &self.prefs.draft;
        cfg.workers = value(&self.prefs.workers, cx).trim().parse().context(tr!("prefs.workers_integer"))?;
        cfg.cache_seconds = value(&self.prefs.ttl, cx).trim().parse().context(tr!("prefs.ttl_integer"))?;
        cfg.font_size = value(&self.prefs.font, cx).trim().parse().context(tr!("prefs.font_integer"))?;
        ensure!((1..=32).contains(&cfg.workers), tr!("prefs.workers_range"));
        ensure!(cfg.cache_seconds <= 86400, tr!("prefs.ttl_range"));
        ensure!(Settings::FONT_RANGE.contains(&cfg.font_size), tr!("prefs.font_range"));
        cfg.verify = draft.verify;
        cfg.resume = draft.resume;
        cfg.restore = draft.restore;
        cfg.disk_cache = draft.disk_cache;
        cfg.backup = draft.backup;
        cfg.language = draft.language;
        let clear = !cfg.disk_cache && self.shared.settings.borrow().disk_cache;
        cfg.save()?;
        set_theme(&cfg, cx);
        *self.shared.settings.borrow_mut() = cfg;
        self.message = Some(tr!("prefs.saved").into());
        if clear {
            self.clear_cache(false, cx);
        }
        for t in &self.tabs {
            t.update(cx, |_, cx| cx.notify());
        }
        Ok(())
    }

    /// 立即切换界面语言并保存，不需要再点保存设置。
    fn switch_language(&mut self, language: Language, w: &mut Window, cx: &mut Context<Self>) {
        self.prefs.language_open = false;
        self.prefs.draft.language = language;
        let mut cfg = self.shared.config();
        cfg.language = language;
        bucolic::i18n::set_language(language.resolve());
        gpui::component::set_locale(language.resolve().code());
        for tab in &self.tabs {
            tab.update(cx, |tab, cx| tab.refresh_hints(w, cx));
        }
        self.prefs.refresh_hints(w, cx);
        self.message = None;
        match cfg.save() {
            Ok(()) => *self.shared.settings.borrow_mut() = cfg,
            Err(e) => self.message = Some(tr!("prefs.language_save_failed", e)),
        }
        cx.notify();
    }

    pub(super) fn settings(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let cfg = &self.prefs.draft;
        let option = |id: &'static str, label: &'static str, val: bool, toggle: fn(&mut Settings)| {
            check(id, label, val, p).on_click(cx.listener(move |s, _, _, cx| {
                toggle(&mut s.prefs.draft);
                cx.notify();
            }))
        };
        let save = btn("save-settings", "check", tr!("prefs.save_settings"), Tone::Primary, p).on_click(
            cx.listener(|s, _, _, cx| {
                if let Err(e) = s.apply_settings(cx) {
                    s.message = Some(format!("{e:#}"));
                }
                cx.notify();
            }),
        );
        let appearance = panel(p).child(strong(tr!("prefs.appearance"), 14., p.text)).child(
            h().gap(px(20.))
                .child(v().w(px(210.)).child(input(tr!("prefs.font_label"), &self.prefs.font, p)))
                .child(option("restore", tr!("prefs.restore_tabs"), cfg.restore, |c| c.restore = !c.restore))
                .child(
                    v().w(px(210.)).gap(px(6.)).child(strong(tr!("prefs.language"), 13., p.muted)).child(
                        dropdown(
                            "language",
                            language_name(cfg.language),
                            self.prefs.language_open,
                            210.,
                            p,
                            self.prefs.language_menu.clone(),
                            LANGUAGE_OPTIONS
                                .into_iter()
                                .enumerate()
                                .map(|(i, lang)| {
                                    choice(("lang", i), language_name(lang), lang == cfg.language, p)
                                        .on_click(
                                            cx.listener(move |s, _, w, cx| s.switch_language(lang, w, cx)),
                                        )
                                })
                                .collect(),
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.prefs.language_open = !s.prefs.language_open;
                            cx.notify();
                        }))
                        // 点到列表和框以外的地方就收起。
                        .on_mouse_down_out(cx.listener(
                            |s, e: &MouseDownEvent, _, cx| {
                                let inside =
                                    s.prefs.language_menu.get().is_some_and(|b| b.contains(&e.position));
                                if !inside {
                                    s.prefs.language_open = false;
                                    cx.notify();
                                }
                            },
                        )),
                    ),
                ),
        );
        const PROJECT: &str = "https://github.com/cottboy/Bucolic";
        let about = panel(p).child(strong(tr!("prefs.about"), 14., p.text)).child(
            h().gap(px(12.)).child(logo(36.)).child(
                v().gap(px(3.))
                    .child(h().gap(px(10.)).child(strong("Bucolic", 15., p.text)).child(text(
                        tr!("prefs.version", env!("CARGO_PKG_VERSION")),
                        13.,
                        p.muted,
                    )))
                    .child(
                        h().gap(px(8.)).child(text(tr!("prefs.project"), 13., p.muted)).child(
                            h().id("project-link")
                                .gap(px(5.))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .text_color(p.blue)
                                .hover(|s| s.underline())
                                .child(PROJECT)
                                .child(icon("external-link", 13., p.blue))
                                .on_click(|_, _, cx| cx.open_url(PROJECT)),
                        ),
                    ),
            ),
        );
        page("settings-page")
            .child(h().child(strong(tr!("common.settings"), 20., p.text)).child(flex()).child(save))
            .child(appearance)
            .child(
                panel(p)
                    .child(strong(tr!("prefs.transfer"), 14., p.text))
                    .child(
                        h().gap(px(20.))
                            .items_start()
                            .child(input(tr!("prefs.workers_label"), &self.prefs.workers, p))
                            .child(input(tr!("prefs.ttl_label"), &self.prefs.ttl, p)),
                    )
                    .child(text(tr!("prefs.transfer_hint"), 13., p.muted))
                    .child(option("disk", tr!("prefs.disk_cache"), cfg.disk_cache, |c| {
                        c.disk_cache = !c.disk_cache
                    }))
                    .child(option("resume", tr!("prefs.resume"), cfg.resume, |c| c.resume = !c.resume))
                    .child(
                        h().gap(px(12.))
                            .child(
                                btn("clear-cache", "eraser", tr!("prefs.clear_cache"), Tone::Border, p)
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.clear_cache(true, cx);
                                    })),
                            )
                            .child(text(tr!("prefs.clear_cache_hint"), 12., p.muted)),
                    ),
            )
            .child(
                panel(p)
                    .child(strong(tr!("prefs.protection"), 14., p.text))
                    .child(option("backup", tr!("prefs.backup"), cfg.backup, |c| c.backup = !c.backup))
                    .child(option("verify", tr!("prefs.verify"), cfg.verify, |c| c.verify = !c.verify))
                    .child(text(tr!("prefs.protection_hint"), 13., p.muted)),
            )
            .child(about)
    }

    pub(super) fn load_backups(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.prefs.page = 0;
        self.update_backups(Vec::new(), w, cx);
    }

    fn update_backups(&mut self, remove: Vec<BackupRecord>, w: &mut Window, cx: &mut Context<Self>) {
        if self.prefs.backup_state != BackupState::Ready {
            return;
        }
        self.prefs.backup_state =
            if remove.is_empty() { BackupState::Loading } else { BackupState::Deleting };
        self.message = None;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let result = background(move || {
                let mut failures = 0;
                let mut first_error = None;
                // 仅处理确认时的列表，之后新生成的备份会保留。
                for record in remove {
                    if let Err(error) = record.remove() {
                        failures += 1;
                        first_error.get_or_insert(error);
                    }
                }
                Ok((Backup::list()?, failures, first_error))
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                s.prefs.backup_state = BackupState::Ready;
                match result {
                    Ok((list, failures, first_error)) => {
                        s.prefs.backups = list;
                        s.prefs.page = s.prefs.page.min(s.prefs.backups.len().saturating_sub(1) / 50);
                        if let Some(error) = first_error {
                            s.message = Some(tr!("prefs.backups_delete_failed", failures, error));
                        }
                    }
                    Err(e) => {
                        s.prefs.backups.clear();
                        s.message = Some(tr!("prefs.backups_load_failed", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn begin_restore(&mut self, cx: &mut Context<Self>) -> Job {
        let job = Progress::new();
        job.start(0, tr!("prefs.restoring"));
        self.prefs.restoring = Some((job.clone(), Instant::now()));
        watch_progress(job.clone(), cx, |s, task| {
            s.prefs.restoring.as_ref().is_some_and(|(job, _)| Arc::ptr_eq(job, task))
        });
        self.message = None;
        cx.notify();
        job
    }

    fn export_group(&mut self, record: &BackupRecord, w: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<_> = self.prefs.backups.iter().filter(|v| record.same_group(v)).cloned().collect();
        let n = items.len();
        picker(
            rfd::AsyncFileDialog::new().set_title(tr!("prefs.pick_restore_folder", n)),
            Picker::Folder,
            w,
            cx,
            move |s, dest, w, cx| {
                if s.prefs.restoring.is_some() || s.prefs.deleting_backups() {
                    return;
                }
                let job = s.begin_restore(cx);
                cx.spawn_in(w, async move |this, cx| {
                    let result = background(move || restore_group(&items, &dest, &job)).await;
                    let _ = this.update(cx, |s, cx| {
                        s.prefs.restoring = None;
                        s.message = Some(match result {
                            Ok(path) => tr!("prefs.restored_files", n, path.display()),
                            Err(e) => tr!("prefs.restore_incomplete", e),
                        });
                        cx.notify();
                    });
                })
                .detach();
            },
        );
    }

    fn export_backup(&mut self, record: BackupRecord, w: &mut Window, cx: &mut Context<Self>) {
        picker(
            rfd::AsyncFileDialog::new()
                .set_title(tr!("prefs.restore_backup_to"))
                .set_file_name(leaf(&record.original)),
            Picker::Save,
            w,
            cx,
            move |s, dest, w, cx| s.restore_to(record, dest, w, cx),
        );
    }
    fn restore_to(
        &mut self,
        record: BackupRecord,
        dest: std::path::PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = self.shared.config();
        let hub = self.shared.hub.clone();
        if self.prefs.restoring.is_some() || self.prefs.deleting_backups() {
            return;
        }
        let job = self.begin_restore(cx);
        cx.spawn_in(w, async move |this, cx| {
            let result = background(move || {
                let file = hub.file(&dest.display().to_string(), &config)?;
                let existing = file.stat()?;
                restore_file(&record, &file, existing.as_ref(), &job)
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                s.prefs.restoring = None;
                s.message = Some(match result {
                    Ok(_) => tr!("prefs.backup_restored").into(),
                    Err(e) => tr!("prefs.restore_failed", e),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn backups(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let n = self.prefs.backups.len();
        let from = self.prefs.page * 50;
        let mut header = h().gap(px(8.)).child(strong(tr!("nav.backups"), 20., p.text)).child(flex());
        if self.prefs.backup_state != BackupState::Ready {
            let status = if self.prefs.deleting_backups() {
                tr!("prefs.deleting_backups")
            } else {
                tr!("prefs.reading_backups")
            };
            return page("backup-list").child(header).child(text(status, 13., p.muted));
        }
        let bytes = self.prefs.backups.iter().fold(0u64, |s, r| s.saturating_add(r.stamp.size));
        if n > 0 && self.prefs.restoring.is_none() {
            header = header.child(
                btn("clear-backups", "trash", tr!("prefs.clear_backups"), Tone::Border, p).on_click(
                    cx.listener(move |s, _, w, cx| {
                        let detail = tr!("prefs.clear_backups_detail", n, format_size(bytes));
                        s.confirm(
                            tr!("prefs.clear_backups_title"),
                            detail,
                            tr!("prefs.clear_backups"),
                            w,
                            cx,
                            |s, w, cx| {
                                let records = std::mem::take(&mut s.prefs.backups);
                                s.update_backups(records, w, cx);
                            },
                        );
                    }),
                ),
            );
        }
        let mut body = page("backup-list")
            .child(
                header.child(
                    btn("refresh-backups", "refresh-cw", tr!("common.refresh"), Tone::Border, p)
                        .on_click(cx.listener(|s, _, w, cx| s.load_backups(w, cx))),
                ),
            )
            .child(text(tr!("prefs.backup_total", n, format_size(bytes)), 13., p.muted));
        if let Some((job, at)) = &self.prefs.restoring {
            let detail = tr!("prefs.elapsed", job.description(*at), at.elapsed().as_secs());
            return body.child(text(detail, 13., p.text)).child(
                btn("cancel-restore", "square", tr!("prefs.stop_restore"), Tone::Danger, p).on_click(
                    cx.listener(|s, _, _, cx| {
                        if let Some((job, _)) = &s.prefs.restoring {
                            job.cancel();
                        }
                        cx.notify();
                    }),
                ),
            );
        }
        if n == 0 {
            body = body.child(empty(
                "archive-restore",
                tr!("prefs.no_backups"),
                tr!("prefs.no_backups_hint"),
                p,
            ));
        }
        if n > 50 {
            body = body.child(
                h().gap(px(14.))
                    .child(
                        btn("prev-backups", "chevron-left", tr!("common.previous_page"), Tone::Border, p)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.prefs.page = s.prefs.page.saturating_sub(1);
                                cx.notify();
                            })),
                    )
                    .child(text(tr!("prefs.page", self.prefs.page + 1, n.div_ceil(50)), 13., p.muted))
                    .child(
                        btn("next-backups", "chevron-right", tr!("common.next_page"), Tone::Border, p)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if from + 50 < n {
                                    s.prefs.page += 1;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        for (i, r) in self.prefs.backups.iter().enumerate().skip(from).take(50) {
            let record = r.clone();
            let item = r.clone();
            let to_delete = r.clone();
            body = body.child(
                panel(p).child(
                    h().gap(px(14.))
                        .child(icon("file-clock", 21., p.accent))
                        .child(v().flex_1().gap(px(4.)).child(cut(r.original.clone(), 14., p.text)).child(
                            text(
                                format!("{}     {}", format_time(r.created), format_size(r.stamp.size)),
                                12.,
                                p.muted,
                            ),
                        ))
                        .child(
                            btn(("restore-batch", i), "folders", tr!("prefs.restore_batch"), Tone::Border, p)
                                .on_click(cx.listener(move |s, _, w, cx| s.export_group(&item, w, cx))),
                        )
                        .child(
                            btn(("restore", i), "download", tr!("prefs.restore_to"), Tone::Border, p)
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.export_backup(record.clone(), w, cx)),
                                ),
                        )
                        .child(btn(("delete-backup", i), "trash", "", Tone::Ghost, p).on_click(cx.listener(
                            move |s, _, w, cx| {
                                let record = to_delete.clone();
                                s.confirm(
                                    tr!("prefs.remove_backup"),
                                    tr!("prefs.remove_backup_detail"),
                                    tr!("prefs.delete_backup"),
                                    w,
                                    cx,
                                    move |s, w, cx| s.update_backups(vec![record], w, cx),
                                );
                            },
                        ))),
                ),
            );
        }
        body
    }
}
