use super::*;
use bucolic::{
    model::{Kind, Stamp, combine, format_time, parent, validate_key, validate_name},
    storage::{CacheStats, PHONE_ROOT, Store, phone_address, phone_key},
};

impl std::fmt::Display for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Path(side) => side.label(),
            Self::Base => "原稿",
            Self::Output => "输出",
        })
    }
}

pub(super) struct Browser {
    slot: Slot,
    folder: bool,
    root: String,
    dir: String,
    address: Field,
    filter: Field,
    name: Field,
    entries: Vec<(String, Stamp)>,
    visible: Vec<usize>,
    selected: Option<usize>,
    note: String,
    new_dir: bool,
    can_create: bool,
    phone: Option<Store>,
}

impl Browser {
    fn rebuild(&mut self, cx: &App) {
        let q = value(&self.filter, cx).trim().to_lowercase();
        self.selected = None;
        self.visible = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, item)| q.is_empty() || item.0.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
    }
    fn location(&self, name: &str) -> String {
        let path = combine(&self.dir, name);
        if self.root == PHONE_ROOT { phone_address(&path) } else { combine(&self.root, &path) }
    }
}

impl Tab {
    pub(super) fn phone(&mut self, slot: Slot, w: &mut Window, cx: &mut Context<Self>) {
        let path = match slot {
            Slot::Path(side) => value(&self.paths[side.index()], cx),
            Slot::Base => value(&self.base, cx),
            Slot::Output => return,
        };
        self.browse(slot, if path.starts_with(PHONE_ROOT) { &path } else { PHONE_ROOT }, w, cx);
    }

    pub(super) fn phone_button(side: Side, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        btn(("pick-phone", side.index()), "smartphone", "手机", Tone::Border, p)
            .on_click(cx.listener(move |s, _, w, cx| s.phone(Slot::Path(side), w, cx)))
    }

    pub(super) fn remote(&mut self, slot: Slot, w: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        let address = match slot {
            Slot::Path(s) => &self.paths[s.index()],
            Slot::Base => &self.base,
            Slot::Output => &self.output,
        };
        let stored = value(address, cx);
        if stored.starts_with('@') {
            self.browse(slot, &stored, w, cx);
        } else {
            cx.emit(TabEvent::Connect(slot));
        }
    }

    pub(in crate::ui) fn browse(
        &mut self,
        slot: Slot,
        location: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.working() {
            return;
        }
        let decoded;
        let (root, path) = if location.starts_with(PHONE_ROOT) {
            decoded = phone_key(location).unwrap_or_default();
            (PHONE_ROOT, decoded.as_str())
        } else {
            location.split_once('/').unwrap_or((location, ""))
        };
        let path = path.trim_matches('/');
        let folder = self.wants_folder(slot);
        let (dir, name) = if folder || path.is_empty() { (path, "") } else { (parent(path), leaf(path)) };
        let address = field(dir, "输入子目录后按回车，可留空", w, cx);
        let filter = field("", "在当前目录查找", w, cx);
        let name = field(name, "输入名称", w, cx);
        cx.subscribe_in(&filter, w, |s, _, ev: &InputEvent, w, cx| {
            if let Some(Dialog::Browser(b)) = &mut s.modal {
                match ev {
                    InputEvent::Change => {
                        b.rebuild(cx);
                        s.preview_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(&i) = b.visible.first() {
                            s.browse_click(i, true, w, cx);
                        }
                    }
                    _ => {}
                }
            }
        })
        .detach();
        cx.subscribe_in(&address, w, |s, _, ev: &InputEvent, w, cx| {
            if matches!(ev, InputEvent::PressEnter { .. })
                && let Some(Dialog::Browser(b)) = &s.modal
            {
                let dir = value(&b.address, cx).trim().replace('\\', "/");
                s.fetch_dir(dir.trim_matches('/').to_string(), false, w, cx);
            }
        })
        .detach();
        self.show(
            Dialog::Browser(Box::new(Browser {
                slot,
                folder,
                root: root.to_owned(),
                dir: dir.into(),
                address,
                filter,
                name,
                entries: vec![],
                visible: vec![],
                selected: None,
                note: String::new(),
                new_dir: false,
                can_create: false,
                phone: None,
            })),
            cx,
        );
        self.fetch_dir(dir.into(), false, w, cx);
    }

    pub(super) fn refresh_browser(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Browser(b)) = &self.modal {
            self.fetch_dir(b.dir.clone(), true, w, cx);
        }
    }

    fn fetch_dir(&mut self, dir: String, refresh: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        let Some(Dialog::Browser(b)) = &self.modal else { return };
        let id = b.address.entity_id();
        let root = b.root.clone();
        let phone = root == PHONE_ROOT;
        let opened = if refresh { None } else { b.phone.clone() };
        self.run(
            if phone { "正在读取手机目录" } else { "正在读取远端目录" },
            w,
            cx,
            move |hub, cfg, job| {
                if !dir.is_empty() {
                    validate_key(&dir)?;
                }
                let store = match opened {
                    Some(store) => store,
                    None => hub.folder(&root, &cfg)?,
                };
                let stats = CacheStats::default();
                let list = match store.list(&dir, refresh, &stats) {
                    Ok(list) => list,
                    Err(error) => return Ok((dir, Err(format!("{error:#}")), 0, None)),
                };
                let mut entries = list.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
                entries.sort_by_cached_key(|(k, v)| (!v.is_dir(), k.to_lowercase()));
                job.check()?;
                store.flush();
                Ok((dir, Ok(entries), stats.counts().0, Some(store)))
            },
            move |s, (dir, entries, hits, store), w, cx| {
                if let Some(Dialog::Browser(b)) = &mut s.modal
                    && b.address.entity_id() == id
                {
                    let entries = match entries {
                        Ok(entries) => entries,
                        Err(reason) => {
                            if parent(&dir) == b.dir
                                && let Some((_, stamp)) =
                                    b.entries.iter_mut().find(|(name, _)| name == leaf(&dir))
                            {
                                stamp.issue = Some(reason.clone());
                                b.selected = None;
                            }
                            s.fail(format!("无法打开目录 · {reason}"), cx);
                            return;
                        }
                    };
                    b.note = format!(
                        "{} 项    ·    {}",
                        entries.len(),
                        if phone {
                            "手机只读，可复制到电脑"
                        } else if hits > 0 {
                            "使用已读取的列表"
                        } else {
                            "已从远端读取"
                        }
                    );
                    b.dir = dir;
                    b.entries = entries;
                    b.new_dir = false;
                    b.can_create = store.as_ref().is_some_and(|s| s.writable() && !s.virtual_dirs());
                    if phone {
                        b.phone = store;
                    }
                    set_input(&b.address, &b.dir, w, cx);
                    set_input(&b.filter, "", w, cx);
                    b.rebuild(cx);
                    s.preview_motion.stop();
                    s.preview_scroll = UniformListScrollHandle::new();
                    s.status = b.note.clone();
                } else {
                    s.info("已停止浏览", cx);
                }
            },
        );
    }

    fn browse_click(&mut self, i: usize, open: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        let Some(Dialog::Browser(b)) = &mut self.modal else { return };
        let Some((name, stamp)) = b.entries.get(i) else {
            return;
        };
        if let Some(issue) = &stamp.issue {
            b.note = format!("{name} · {issue}");
            cx.notify();
            return;
        }
        if stamp.kind == Kind::Link {
            self.fail("已跳过链接", cx);
            return;
        }
        self.error = false;
        b.selected = Some(i);
        if stamp.is_dir() && open {
            let key = combine(&b.dir, name);
            self.fetch_dir(key, false, w, cx);
        } else if stamp.file() && (!b.folder || b.root == PHONE_ROOT) {
            if b.slot == Slot::Output {
                set_input(&b.name, name, w, cx);
            }
            if open {
                self.use_selection(w, cx);
            }
        }
        cx.notify();
    }

    fn use_selection(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        let Some(Dialog::Browser(b)) = &self.modal else { return };
        let slot = b.slot;
        let picked = b.selected.and_then(|i| b.entries.get(i));
        if b.root == PHONE_ROOT && b.dir.is_empty() {
            if let Some((name, _)) = picked {
                self.fetch_dir(name.clone(), false, w, cx);
            } else {
                self.fail("请先选择手机，再打开手机里的存储空间", cx);
            }
            return;
        }
        // 手机浏览器允许直接打开单个文件，切回原标签后还能继续浏览。
        if b.folder
            && b.root == PHONE_ROOT
            && let Some((name, stamp)) = picked
            && stamp.file()
        {
            let mode = Mode::for_path(name);
            if mode.folder() {
                self.fail("请先把压缩包或快照复制到电脑，再查看其中的文件", cx);
                return;
            }
            cx.emit(TabEvent::Open(Session {
                mode,
                paths: [b.location(name), String::new()],
                options: self.options.clone(),
                ..Default::default()
            }));
            return;
        }
        let path = if b.folder {
            if let Some((name, stamp)) = picked {
                if !stamp.is_dir() {
                    self.fail("请选择一个文件夹，或双击文件夹进入", cx);
                    return;
                }
                b.location(name)
            } else {
                b.location("")
            }
        } else if slot == Slot::Output {
            let name = value(&b.name, cx);
            if let Err(e) = validate_name(&name) {
                self.fail(format!("请填写文件名，{e}"), cx);
                return;
            }
            b.location(&name)
        } else {
            let Some((name, stamp)) = picked else {
                self.fail("请先在列表里选择文件", cx);
                return;
            };
            if stamp.is_dir() {
                let dir = combine(&b.dir, name);
                self.fetch_dir(dir, false, w, cx);
                return;
            }
            b.location(name)
        };
        self.dismiss(w, cx);
        match slot {
            Slot::Path(side) => self.set_path(side, &path, w, cx),
            Slot::Base => set_input(&self.base, &path, w, cx),
            Slot::Output => set_input(&self.output, &path, w, cx),
        }
        self.info(format!("已选择 {path}"), cx);
        if slot != Slot::Output {
            self.load_if_ready(w, cx);
        }
    }

    fn create_remote_dir(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        let Some(Dialog::Browser(b)) = &mut self.modal else { return };
        if !b.new_dir {
            b.new_dir = true;
            set_input(&b.name, "", w, cx);
            b.name.update(cx, |s, cx| s.focus(w, cx));
            cx.notify();
            return;
        }
        let name = value(&b.name, cx);
        if let Err(e) = validate_name(&name) {
            self.fail(format!("请检查文件夹名，{e}"), cx);
            return;
        }
        let parent = b.dir.clone();
        let root = b.root.clone();
        let path = combine(&parent, &name);
        self.run(
            "正在创建目录",
            w,
            cx,
            move |hub, cfg, _| {
                let store = hub.folder(&root, &cfg)?;
                store.create_directory(&path)?;
                store.flush();
                Ok(parent)
            },
            |s, parent, w, cx| s.fetch_dir(parent, false, w, cx),
        );
    }

    pub(super) fn browser_dialog(&self, b: &Browser, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let phone = b.root == PHONE_ROOT;
        let bar = h()
            .gap(px(7.))
            .when(phone, |row| {
                row.child(
                    btn("devices", "smartphone", "所有设备", Tone::Border, p)
                        .on_click(cx.listener(|s, _, w, cx| s.fetch_dir(String::new(), true, w, cx))),
                )
            })
            .when(!phone, |row| {
                row.child(btn("switch-remote", "cloud-cog", "更换连接", Tone::Border, p).on_click(
                    cx.listener(|s, _, w, cx| {
                        if s.working() {
                            return;
                        }
                        if let Some(Dialog::Browser(b)) = &s.modal {
                            let slot = b.slot;
                            s.dismiss(w, cx);
                            cx.emit(TabEvent::Connect(slot));
                        }
                    }),
                ))
            })
            .child(btn("browse-up", "arrow-up", "上一级", Tone::Ghost, p).on_click(cx.listener(
                |s, _, w, cx| {
                    if let Some(Dialog::Browser(b)) = &s.modal {
                        s.fetch_dir(parent(&b.dir).to_owned(), false, w, cx);
                    }
                },
            )))
            .child(flex().child(compact_input(&b.address, p).prefix(text(
                if phone { PHONE_ROOT.to_owned() } else { format!("{}/", b.root) },
                12.,
                p.accent,
            ))))
            .child(
                btn("browse-refresh", "refresh-cw", "强制刷新", Tone::Border, p)
                    .on_click(cx.listener(|s, _, w, cx| s.refresh_browser(w, cx))),
            );
        let list = uniform_list(
            "browse-list",
            b.visible.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                let Some(Dialog::Browser(b)) = &s.modal else { return vec![] };
                range
                    .filter_map(|pos| {
                        let i = *b.visible.get(pos)?;
                        let (name, stamp) = &b.entries[i];
                        let selected = b.selected == Some(i);
                        let dir = stamp.is_dir();
                        let size = s.shared.settings.borrow().font_size as f32;
                        Some(
                            h().id(("remote-entry", i))
                                .w_full()
                                .h(px(row_height(size)))
                                .gap(px(6.))
                                .px(px(8.))
                                .cursor_pointer()
                                .bg(if selected { p.active } else { p.panel })
                                .hover(move |s| s.bg(if selected { p.active } else { p.subtle }))
                                .child(file_icon(stamp.kind, name, size, p))
                                .child(
                                    cut(
                                        name.clone(),
                                        size,
                                        if dir || !b.folder || b.root == PHONE_ROOT {
                                            p.text
                                        } else {
                                            p.faint
                                        },
                                    )
                                    .flex_1(),
                                )
                                .child(
                                    text(
                                        stamp.size_label(),
                                        size.min(12.),
                                        if stamp.issue.is_some() { p.red } else { p.muted },
                                    )
                                    .w(px(84.)),
                                )
                                .child(
                                    cut(
                                        stamp.issue.clone().unwrap_or_else(|| format_time(stamp.modified)),
                                        size.min(12.),
                                        if stamp.issue.is_some() { p.red } else { p.muted },
                                    )
                                    .w(px(147.)),
                                )
                                .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                                    s.browse_click(i, e.click_count() > 1, w, cx)
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.preview_scroll)
        .size_full();
        let mut body = v()
            .flex_shrink_0()
            .gap(px(10.))
            .child(bar)
            .child(
                h().gap(px(12.))
                    .child(div().w(px(222.)).child(
                        compact_input(&b.filter, p).prefix(icon("search", 15., p.faint)).cleanable(true),
                    ))
                    .child(flex())
                    .when(b.can_create && !(b.slot == Slot::Output && !b.folder), |row| {
                        row.child(
                            btn(
                                "new-remote-dir",
                                "folder-plus",
                                if b.new_dir { "确认新建" } else { "新建文件夹" },
                                Tone::Ghost,
                                p,
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.create_remote_dir(w, cx))),
                        )
                    }),
            )
            .child(
                v().relative()
                    .h(px(281.))
                    .flex_shrink_0()
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(6.))
                    .overflow_hidden()
                    .when(b.visible.is_empty(), |s| {
                        s.child(empty(
                            "folder-open",
                            if self.working() {
                                "正在读取…"
                            } else if phone && b.entries.is_empty() && b.dir.is_empty() {
                                "没有找到手机"
                            } else {
                                "没有匹配的项目"
                            },
                            if phone && !self.working() && b.entries.is_empty() && b.dir.is_empty() {
                                "请连接数据线，解锁手机并允许传输文件或照片，再点强制刷新。"
                            } else {
                                ""
                            },
                            p,
                        ))
                    })
                    .when(!b.visible.is_empty(), |s| {
                        s.child(list)
                            .child(self.preview_motion.list(&self.preview_scroll, cx))
                            .child(Scrollbar::vertical(&self.preview_scroll))
                    }),
            );
        if b.new_dir || b.slot == Slot::Output && !b.folder {
            body = body.child(input(if b.new_dir { "文件夹名称" } else { "输出文件名" }, &b.name, p));
        }
        if self.error {
            body = body.child(div().w_full().text_size(px(13.)).text_color(p.red).child(self.status.clone()));
        }
        let note = if self.working() { "正在读取，请稍候" } else { &b.note };
        let action = if phone && b.dir.is_empty() {
            "打开设备"
        } else if phone
            && b.folder
            && b.selected.and_then(|i| b.entries.get(i)).is_some_and(|(_, item)| item.file())
        {
            "打开文件"
        } else if b.folder {
            if b.selected.is_some() { "选择此文件夹" } else { "使用当前目录" }
        } else {
            "选择文件"
        };
        let footer = h()
            .w_full()
            .gap(px(9.))
            .child(text(note.to_string(), 12., p.muted))
            .child(flex())
            .child(self.cancel("取消", p, cx))
            .child(
                btn("browse-choose", "check", action, Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.use_selection(w, cx))),
            );
        let title = if phone { "浏览手机".to_owned() } else { format!("选择{}位置", b.slot) };
        modal(795., &format!("{title}    ·    {}", b.location("")), p, body, footer)
    }
}
