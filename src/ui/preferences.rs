use super::*;
use anyhow::{Context as _, Result, ensure};
use bucolic::{
    config::{Profile, Protocol},
    job::Progress,
    model::{format_size, format_time, leaf},
    storage::CacheStats,
    sync::{Backup, BackupRecord, restore_file, restore_group},
};
use std::time::Instant;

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
    testing: bool,
}

impl RemoteForm {
    fn new(existing: Option<(usize, Profile)>, w: &mut Window, cx: &mut App) -> Self {
        let index = existing.as_ref().map(|v| v.0);
        let p = existing.map(|v| v.1).unwrap_or_default();
        let password = cx.new(|cx| {
            gpui::component::input::InputState::new(w, cx).masked(true).placeholder(
                if !p.password().is_empty() {
                    "留空沿用原账号的密码"
                } else {
                    "默认仅在本次运行中使用"
                },
            )
        });
        let name = field(&p.name, "例如 家里的网盘", w, cx);
        name.update(cx, |s, cx| s.focus(w, cx));
        Self {
            index,
            protocol: p.protocol,
            name,
            address: field(&p.address, "请输入完整地址", w, cx),
            user: field(&p.user, "登录账号", w, cx),
            password,
            bucket: field(&p.bucket, "存储桶名称", w, cx),
            region: field(&p.region, "默认 us-east-1", w, cx),
            key: field(&p.private_key, "使用密码时留空", w, cx),
            remember: !p.password.is_empty(),
            trust_first: p.trust_first,
            message: String::new(),
            testing: false,
        }
    }

    fn profile(&self, settings: &Settings, cx: &App) -> Result<Profile> {
        let get = |f: &Field| value(f, cx).trim().to_owned();
        let p = self.protocol;
        let drive = p.drive();
        let bucket = matches!(p, Protocol::S3 | Protocol::Azure);
        let mut profile = Profile {
            name: get(&self.name),
            protocol: p,
            address: get(&self.address),
            user: if drive { String::new() } else { get(&self.user) },
            bucket: if bucket { get(&self.bucket) } else { String::new() },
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
            "已经有叫这个名字的连接了"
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
    pub(super) restoring: Option<bucolic::job::Job>,
    page: usize,
}

impl Preferences {
    pub fn new(config: &Settings, w: &mut Window, cx: &mut App) -> Self {
        Self {
            remote: None,
            workers: field(&config.workers.to_string(), "1–32", w, cx),
            ttl: field(&config.cache_seconds.to_string(), "0 表示不缓存", w, cx),
            font: field(&config.font_size.to_string(), "8–23", w, cx),
            draft: config.clone(),
            backups: vec![],
            backup_state: BackupState::Ready,
            restoring: None,
            page: 0,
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
    pub(super) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.shared.settings.borrow_mut();
        cfg.dark = !cfg.dark;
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
        self.message = Some(format!("已保存连接「{name}」"));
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
        form.message = "正在连接并读取目录…".into();
        cx.notify();
        let id = form.name.entity_id();
        cx.spawn_in(w, async move |this, cx| {
            let at = Instant::now();
            let result = cx
                .background_spawn(async move {
                    let hub = Hub::new();
                    hub.connect(&profile, "", &cfg)
                        .and_then(|s| s.list("", true, &CacheStats::default()))
                        .map(|v| v.len())
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if let Some(f) = shell.prefs.remote.as_mut().filter(|f| f.name.entity_id() == id) {
                    f.testing = false;
                    f.message = match result {
                        Ok(n) => {
                            format!("连接成功，根目录共 {n} 项，耗时 {:.2} 秒", at.elapsed().as_secs_f64())
                        }
                        Err(e) => format!("连接失败，{e:#}"),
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
            Err(e) => self.message = Some(format!("未能移除连接，{e:#}")),
        }
        cx.notify();
    }

    pub(super) fn remotes(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let cfg = self.shared.settings.borrow();
        let count = cfg.profiles.len();
        let mut header = h().gap(px(8.)).child(strong("远端连接", 20., p.text)).child(flex());
        if count > 0 {
            header = header.child(btn("clear-remotes", "trash", "清空连接", Tone::Border, p).on_click(
                cx.listener(move |s, _, w, cx| {
                    let detail = format!(
                        "确定移除全部 {count} 个连接和保存的密码吗？远端文件会保留。相关收藏需要重新添加同名连接才能使用。"
                    );
                    s.confirm("清空远端连接", detail, "清空连接", w, cx, |s, _, cx| {
                        s.remove_profiles(None, cx)
                    });
                }),
            ));
        }
        let mut body = page("remotes").child(
            header.child(
                btn("add-connect", "plus", "添加连接", Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.edit_profile(None, w, cx))),
            ),
        );
        if let Some((tab, side)) = &self.target {
            body = body.child(
                h().px(px(15.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(p.active)
                    .child(text(format!("为「{}」选择{side}位置", tab.read(cx).label(cx)), 14., p.accent))
                    .child(flex())
                    .child(btn("cancel-source", "x", "取消", Tone::Ghost, p).on_click(cx.listener(
                        |s, _, w, cx| {
                            if let Some((t, _)) = s.target.take()
                                && let Some(i) = s.tabs.iter().position(|v| v == &t)
                            {
                                s.select(i, w, cx);
                            }
                        },
                    ))),
            );
        }
        body = body.child(text(
            "添加一次后，可以在任意一侧使用 @连接名/子目录。共享盘也能直接填写路径。",
            13.5,
            p.muted,
        ));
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
                                    Protocol::Sftp | Protocol::Ftp | Protocol::Ftps => "server",
                                    Protocol::S3 | Protocol::Azure => "database",
                                    _ => "cloud",
                                },
                                20.,
                                p.accent,
                            )))
                            .child(
                                v().flex_1().gap(px(3.)).child(strong(protocol.name(), 14., p.text)).child(
                                    cut(
                                        if protocol.drive() {
                                            "使用访问令牌连接网盘"
                                        } else {
                                            protocol.example()
                                        },
                                        12.,
                                        p.muted,
                                    ),
                                ),
                            )
                            .child(icon("plus", 16., p.faint))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.edit_profile(None, w, cx);
                                let f = s.prefs.remote.as_mut().unwrap();
                                f.protocol = protocol;
                                if protocol.drive() {
                                    set_input(&f.address, "/", w, cx);
                                }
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
                            btn(("edit-remote", i), "pencil", "编辑", Tone::Ghost, p)
                                .on_click(cx.listener(move |s, _, w, cx| s.edit_profile(Some(i), w, cx))),
                        )
                        .child(btn(("rm-remote", i), "trash", "移除", Tone::Ghost, p).on_click(cx.listener(
                            move |s, _, w, cx| {
                                s.confirm(
                                    "移除连接",
                                    "同时清除此连接保存的密码，远端文件不受影响。确定移除吗？",
                                    "移除连接",
                                    w,
                                    cx,
                                    move |s, _, cx| s.remove_profiles(Some(i), cx),
                                );
                            },
                        )))
                        .child(
                            btn(
                                ("use-remote", i),
                                "arrow-right",
                                if self.target.is_some() { "选用" } else { "开始比较" },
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
        for (i, group) in Protocol::ALL.chunks(5).enumerate() {
            let mut row = h().gap(px(4.));
            for (j, &proto) in group.iter().enumerate() {
                row = row.child(chip(("proto", 5 * i + j), proto.name(), proto == f.protocol, p).on_click(
                    cx.listener(move |s, _, w, cx| {
                        let f = s.prefs.remote.as_mut().unwrap();
                        if f.protocol != proto {
                            f.protocol = proto;
                            set_input(&f.address, if proto.drive() { "/" } else { "" }, w, cx);
                            set_input(&f.password, "", w, cx);
                            f.message.clear();
                            cx.notify();
                        }
                    }),
                ));
            }
            form = form.child(row);
        }
        let bucket = matches!(f.protocol, Protocol::S3 | Protocol::Azure);
        form = form.child(input("连接名称", &f.name, p)).child(
            v().gap(px(4.))
                .child(input(if f.protocol.drive() { "网盘内的起始目录" } else { "地址" }, &f.address, p))
                .child(text(format!("示例    {}", f.protocol.example()), 12., p.muted)),
        );
        if bucket {
            let mut row = h().items_start().gap(px(13.)).child(input(
                if f.protocol == Protocol::S3 { "存储桶" } else { "容器" },
                &f.bucket,
                p,
            ));
            if f.protocol == Protocol::S3 {
                row = row.child(input("区域", &f.region, p));
            }
            form = form.child(row);
        }
        let mut auth = h().items_start().gap(px(13.));
        if !f.protocol.drive() {
            auth = auth.child(input(
                if f.protocol == Protocol::S3 {
                    "访问密钥 ID"
                } else if f.protocol == Protocol::Smb {
                    "账号（可用当前登录账号）"
                } else {
                    "账号"
                },
                &f.user,
                p,
            ));
        }
        auth = auth.child(
            v().gap(px(6.))
                .flex_1()
                .child(strong(
                    if f.protocol.drive() {
                        "访问令牌"
                    } else if bucket {
                        "密钥密码"
                    } else {
                        "密码"
                    },
                    13.,
                    p.muted,
                ))
                .child(compact_input(&f.password, p).mask_toggle()),
        );
        form = form.child(auth);
        if f.protocol == Protocol::Sftp {
            form = form
                .child(h().gap(px(10.)).items_end().child(input("密钥文件（可选）", &f.key, p)).child(
                    btn("pick-key", "folder-open", "选择", Tone::Border, p).on_click(cx.listener(
                        |_, _, w, cx| {
                            picker(
                                rfd::AsyncFileDialog::new().set_title("选择密钥文件"),
                                Picker::File,
                                w,
                                cx,
                                |s, path, w, cx| {
                                    if let Some(f) = &s.prefs.remote {
                                        set_input(&f.key, path.display().to_string(), w, cx);
                                    }
                                },
                            );
                        },
                    )),
                ))
                .child(
                    check("trust", "首次连接时信任并记录主机，以后检查是否有变更", f.trust_first, p)
                        .on_click(cx.listener(|s, _, _, cx| {
                            let f = s.prefs.remote.as_mut().unwrap();
                            f.trust_first = !f.trust_first;
                            cx.notify();
                        })),
                );
        }
        form = form.child(
            check("remember", "记住密码或访问令牌（明文保存在本机设置文件中）", f.remember, p).on_click(
                cx.listener(|s, _, _, cx| {
                    let f = s.prefs.remote.as_mut().unwrap();
                    f.remember = !f.remember;
                    cx.notify();
                }),
            ),
        );
        if f.protocol == Protocol::Ftp || value(&f.address, cx).starts_with("http://") {
            form = form.child(text("当前方式可能明文传输账号和文件，建议使用受保护的连接。", 12., p.amber));
        }
        if !f.message.is_empty() {
            form = form.child(text(
                f.message.clone(),
                13.,
                if f.message.starts_with("连接成功") { p.accent } else { p.amber },
            ));
        }
        let footer = h()
            .w_full()
            .gap(px(10.))
            .child(
                btn(
                    "test-remote",
                    "plug-zap",
                    if f.testing { "正在测试…" } else { "测试连接" },
                    Tone::Border,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.test_remote(w, cx))),
            )
            .child(flex())
            .child(btn("remote-back", "", "取消", Tone::Ghost, p).on_click(cx.listener(|s, _, w, cx| {
                s.prefs.remote = None;
                s.focus.focus(w, cx);
                cx.notify();
            })))
            .child(btn("remote-save", "check", "保存连接", Tone::Primary, p).on_click(cx.listener(
                |s, _, w, cx| {
                    if let Err(e) = s.save_profile(w, cx)
                        && let Some(f) = s.prefs.remote.as_mut()
                    {
                        f.message = format!("{e:#}");
                        cx.notify();
                    }
                },
            )));
        modal(625., if f.index.is_some() { "编辑远端连接" } else { "添加远端连接" }, p, form, footer)
    }
}

impl Shell {
    fn apply_settings(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let mut cfg = self.shared.config();
        let draft = &self.prefs.draft;
        cfg.workers = value(&self.prefs.workers, cx).trim().parse().context("并行数量请填写整数")?;
        cfg.cache_seconds = value(&self.prefs.ttl, cx).trim().parse().context("缓存时间请填写秒数")?;
        cfg.font_size = value(&self.prefs.font, cx).trim().parse().context("字号请填写整数")?;
        ensure!((1..=32).contains(&cfg.workers), "并行数量可设为 1 到 32");
        ensure!(cfg.cache_seconds <= 86400, "缓存时间最长 86400 秒");
        ensure!(Settings::FONT_RANGE.contains(&cfg.font_size), "字号可设为 8 到 23");
        cfg.verify = draft.verify;
        cfg.resume = draft.resume;
        cfg.restore = draft.restore;
        cfg.disk_cache = draft.disk_cache;
        cfg.backup = draft.backup;
        if !cfg.disk_cache && self.shared.settings.borrow().disk_cache {
            self.shared.hub.clear_cache()?;
        }
        cfg.save()?;
        set_theme(&cfg, cx);
        *self.shared.settings.borrow_mut() = cfg;
        self.message = Some("设置已保存".into());
        for t in &self.tabs {
            t.update(cx, |_, cx| cx.notify());
        }
        Ok(())
    }

    pub(super) fn settings(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let cfg = &self.prefs.draft;
        let option = |id: &'static str, label: &'static str, val: bool, toggle: fn(&mut Settings)| {
            check(id, label, val, p).on_click(cx.listener(move |s, _, _, cx| {
                toggle(&mut s.prefs.draft);
                cx.notify();
            }))
        };
        let save = btn("save-settings", "check", "保存设置", Tone::Primary, p).on_click(cx.listener(
            |s, _, _, cx| {
                if let Err(e) = s.apply_settings(cx) {
                    s.message = Some(format!("{e:#}"));
                }
                cx.notify();
            },
        ));
        let appearance = panel(p).child(strong("外观与启动", 14., p.text)).child(
            h().gap(px(20.))
                .child(v().w(px(210.)).child(input("文件列表和正文字号（8–23）", &self.prefs.font, p)))
                .child(option("restore", "下次启动时恢复上次打开的标签", cfg.restore, |c| {
                    c.restore = !c.restore
                })),
        );
        const PROJECT: &str = "https://github.com/cottboy/Bucolic";
        let about = panel(p).child(strong("关于", 14., p.text)).child(
            h().gap(px(12.)).child(logo(36.)).child(
                v().gap(px(3.))
                    .child(h().gap(px(10.)).child(strong("Bucolic", 15., p.text)).child(text(
                        concat!("版本 ", env!("CARGO_PKG_VERSION")),
                        13.,
                        p.muted,
                    )))
                    .child(
                        h().gap(px(8.)).child(text("项目地址", 13., p.muted)).child(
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
            .child(h().child(strong("设置", 20., p.text)).child(flex()).child(save))
            .child(appearance)
            .child(panel(p).child(strong("传输与速度",14.,p.text))
                .child(h().gap(px(20.)).items_start()
                    .child(input("同时处理的文件数（1–32）",&self.prefs.workers,p))
                    .child(input("远端列表保留时间（秒）",&self.prefs.ttl,p)))
                .child(text("建议从 8 个开始。遇到服务器限速时可调小。保留时间填 0 可关闭列表缓存，按 F5 随时重新获取。",13.,p.muted))
                .child(option("disk","将远端文件列表和同步记录保存在这台电脑上",cfg.disk_cache,|c|c.disk_cache = !c.disk_cache))
                .child(option("resume","远端大文件下载中断时，暂存已下载部分以便续传",cfg.resume,|c|c.resume = !c.resume))
                .child(h().gap(px(12.)).child(btn("clear-cache","eraser","清理缓存",Tone::Border,p).on_click(cx.listener(|s,_,_,cx|{
                    s.message=Some(match s.shared.hub.clear_cache().and_then(|_|bucolic::sync::clear_downloads()){Ok(())=>"已清理缓存".into(),Err(e)=>format!("清理失败，{e:#}")});cx.notify();
                }))).child(text("清除列表、同步记录和未完成的下载，保留原文件和备份。",12.,p.muted))))
            .child(panel(p).child(strong("文件保护",14.,p.text))
                .child(option("backup","覆盖和删除前，将原文件保存在本机备份中",cfg.backup,|c|c.backup = !c.backup))
                .child(option("verify","传输完成后，再次读取两侧并核对内容",cfg.verify,|c|c.verify = !c.verify))
                .child(text("开启备份后，覆盖或删除云端文件前会先下载完整的旧文件。写后核对也会增加流量。",13.,p.muted)))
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
            let (list, failures, first_error) = cx
                .background_spawn(async move {
                    let mut failures = 0;
                    let mut first_error = None;
                    // 仅处理确认时的列表，之后新生成的备份会保留。
                    for record in remove {
                        if let Err(error) = record.remove() {
                            failures += 1;
                            first_error.get_or_insert(error);
                        }
                    }
                    (Backup::list(), failures, first_error)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.prefs.backup_state = BackupState::Ready;
                match list {
                    Ok(list) => {
                        s.prefs.backups = list;
                        s.prefs.page = s.prefs.page.min(s.prefs.backups.len().saturating_sub(1) / 50);
                        if let Some(error) = first_error {
                            s.message = Some(format!("有 {failures} 份备份未能完整删除，{error:#}"));
                        }
                    }
                    Err(e) => {
                        s.prefs.backups.clear();
                        s.message = Some(format!("读取备份失败，请刷新重试，{e:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_group(&mut self, record: &BackupRecord, w: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<_> = self.prefs.backups.iter().filter(|v| record.same_group(v)).cloned().collect();
        let n = items.len();
        picker(
            rfd::AsyncFileDialog::new().set_title(format!("选择保存位置，将新建一个文件夹，恢复 {n} 份备份")),
            Picker::Folder,
            w,
            cx,
            move |s, dest, w, cx| {
                if s.prefs.restoring.is_some() || s.prefs.deleting_backups() {
                    return;
                }
                let job = Progress::new();
                s.prefs.restoring = Some(job.clone());
                s.message = Some(format!("正在核对并恢复 {n} 个文件…"));
                cx.notify();
                cx.spawn_in(w, async move |this, cx| {
                    let result = cx.background_spawn(async move { restore_group(&items, &dest, &job) }).await;
                    let _ = this.update(cx, |s, cx| {
                        s.prefs.restoring = None;
                        s.message = Some(match result {
                            Ok(path) => format!("已恢复 {n} 个文件到 {}", path.display()),
                            Err(e) => format!("恢复未完成，{e:#}"),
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
            rfd::AsyncFileDialog::new().set_title("将备份恢复到").set_file_name(leaf(&record.original)),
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
        let job = Progress::new();
        self.prefs.restoring = Some(job.clone());
        self.message = Some("正在核对并恢复备份…".into());
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let file = hub.file(&dest.display().to_string(), &config)?;
                    let existing = file.stat()?;
                    restore_file(&record, &file, existing.as_ref(), &job)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.prefs.restoring = None;
                s.message = Some(match result {
                    Ok(_) => "备份已恢复".into(),
                    Err(e) => format!("恢复失败，{e:#}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn backups(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let n = self.prefs.backups.len();
        let from = self.prefs.page * 50;
        let mut header = h().gap(px(8.)).child(strong("本地备份", 20., p.text)).child(flex());
        if self.prefs.backup_state != BackupState::Ready {
            let status =
                if self.prefs.deleting_backups() { "正在删除备份…" } else { "正在读取备份…" };
            return page("backup-list").child(header).child(text(status, 13., p.muted));
        }
        let bytes = self.prefs.backups.iter().fold(0u64, |s, r| s.saturating_add(r.stamp.size));
        if n > 0 && self.prefs.restoring.is_none() {
            header = header.child(btn("clear-backups", "trash", "清空备份", Tone::Border, p).on_click(
                cx.listener(move |s, _, w, cx| {
                    let detail = format!(
                        "将永久删除列表中全部 {n} 份本地备份，共 {}，包括其他页的备份。原文件不受影响。此操作无法撤销，确定清空吗？",
                        format_size(bytes)
                    );
                    s.confirm("清空本地备份", detail, "清空备份", w, cx, |s, w, cx| {
                        let records = std::mem::take(&mut s.prefs.backups);
                        s.update_backups(records, w, cx);
                    });
                }),
            ));
        }
        let mut body = page("backup-list")
            .child(
                header.child(
                    btn("refresh-backups", "refresh-cw", "刷新", Tone::Border, p)
                        .on_click(cx.listener(|s, _, w, cx| s.load_backups(w, cx))),
                ),
            )
            .child(text(
                format!(
                    "共 {n} 份，使用 {}。恢复整批会新建文件夹，按原来的目录结构放回同一次操作的所有备份。",
                    format_size(bytes)
                ),
                13.,
                p.muted,
            ));
        if self.prefs.restoring.is_some() {
            return body.child(btn("cancel-restore", "square", "停止恢复", Tone::Danger, p).on_click(
                cx.listener(|s, _, _, cx| {
                    if let Some(job) = &s.prefs.restoring {
                        job.cancel();
                    }
                    cx.notify();
                }),
            ));
        }
        if n == 0 {
            body = body.child(empty(
                "archive-restore",
                "还没有备份",
                "覆盖或删除文件前保存的副本会显示在这里。",
                p,
            ));
        }
        if n > 50 {
            body = body.child(
                h().gap(px(14.))
                    .child(btn("prev-backups", "chevron-left", "上一页", Tone::Border, p).on_click(
                        cx.listener(|s, _, _, cx| {
                            s.prefs.page = s.prefs.page.saturating_sub(1);
                            cx.notify();
                        }),
                    ))
                    .child(text(format!("第 {} / {} 页", self.prefs.page + 1, n.div_ceil(50)), 13., p.muted))
                    .child(btn("next-backups", "chevron-right", "下一页", Tone::Border, p).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if from + 50 < n {
                                s.prefs.page += 1;
                                cx.notify();
                            }
                        }),
                    )),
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
                            btn(("restore-batch", i), "folders", "恢复整批…", Tone::Border, p)
                                .on_click(cx.listener(move |s, _, w, cx| s.export_group(&item, w, cx))),
                        )
                        .child(
                            btn(("restore", i), "download", "恢复到…", Tone::Border, p).on_click(
                                cx.listener(move |s, _, w, cx| s.export_backup(record.clone(), w, cx)),
                            ),
                        )
                        .child(btn(("delete-backup", i), "trash", "", Tone::Ghost, p).on_click(cx.listener(
                            move |s, _, w, cx| {
                                let record = to_delete.clone();
                                s.confirm(
                                    "移除这个备份",
                                    "只删除此备份副本，不能撤销。确定删除吗？",
                                    "删除备份",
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
