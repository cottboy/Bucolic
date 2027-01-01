use super::*;
use bucolic::tr;
use bucolic::{
    model::{Kind, Stamp, combine, format_time, parent, validate_key, validate_name},
    storage::{CacheStats, DEVICE_ROOT, device_address, device_key},
};

impl std::fmt::Display for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Path(side) => side.label(),
            Self::Base => tr!("common.base"),
            Self::Output => tr!("common.output"),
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
    virtual_dirs: bool,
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
        if self.root == DEVICE_ROOT { device_address(&path) } else { combine(&self.root, &path) }
    }
}

impl Tab {
    pub(super) fn remote(&mut self, slot: Slot, w: &mut Window, cx: &mut Context<Self>) {
        if !self.change_location(cx) {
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
        if !self.change_location(cx) {
            return;
        }
        let decoded;
        let (root, path) = if location.starts_with(DEVICE_ROOT) {
            decoded = match device_key(location) {
                Ok(path) => path,
                Err(e) => {
                    self.fail(e.to_string(), cx);
                    return;
                }
            };
            (DEVICE_ROOT, decoded.as_str())
        } else {
            location.split_once('/').unwrap_or((location, ""))
        };
        let path = path.trim_matches('/');
        let folder = self.wants_folder(slot);
        let (dir, name) = if folder || path.is_empty() { (path, "") } else { (parent(path), leaf(path)) };
        let address = field(dir, tr!("browser.address_hint"), w, cx);
        let filter = field("", tr!("browser.filter_hint"), w, cx);
        let name = field(name, tr!("browser.name_hint"), w, cx);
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
            if let Some(Dialog::Browser(b)) = &s.modal {
                match ev {
                    InputEvent::Change => s.discard_read(cx),
                    InputEvent::PressEnter { .. } => {
                        let dir = value(&b.address, cx).trim().replace('\\', "/");
                        s.fetch_dir(dir.trim_matches('/').to_string(), false, w, cx);
                    }
                    _ => {}
                }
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
                virtual_dirs: false,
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
        if !self.change_location(cx) {
            return;
        }
        let Some(Dialog::Browser(b)) = &mut self.modal else { return };
        let id = b.address.entity_id();
        if dir != b.dir && !value(&b.filter, cx).is_empty() {
            set_input(&b.filter, "", w, cx);
            b.rebuild(cx);
        }
        let root = b.root.clone();
        self.run_task(
            Work::Read,
            tr!("browser.reading"),
            w,
            cx,
            move |hub, cfg, job| {
                if !dir.is_empty() {
                    validate_key(&dir)?;
                }
                #[cfg(not(windows))]
                if root == DEVICE_ROOT && dir.is_empty() {
                    let list = bucolic::storage::device_list()?;
                    return Ok((dir, Ok(list.into_iter().collect::<Vec<_>>()), 0, true));
                }
                let (store, key) = if root == DEVICE_ROOT {
                    (hub.folder(&device_address(&dir), &cfg)?, "")
                } else {
                    (hub.folder(&root, &cfg)?, dir.as_str())
                };
                let stats = CacheStats::default();
                let list = match store.list_with_progress(key, refresh, &stats, Some(&job)) {
                    Ok(list) => list,
                    Err(error) => return Ok((dir, Err(format!("{error:#}")), 0, false)),
                };
                let mut entries = list.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
                entries.sort_by_cached_key(|(k, v)| (!v.is_dir(), k.to_lowercase()));
                job.check()?;
                store.flush();
                Ok((dir, Ok(entries), stats.counts().0, store.virtual_dirs()))
            },
            move |s, (dir, entries, hits, virtual_dirs), w, cx| {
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
                            s.fail(tr!("browser.open_failed", reason), cx);
                            return;
                        }
                    };
                    b.note = tr!(
                        "browser.count",
                        entries.len(),
                        if hits > 0 { tr!("browser.use_list") } else { tr!("browser.loaded") }
                    );
                    b.dir = dir;
                    b.entries = entries;
                    b.new_dir = false;
                    b.virtual_dirs = virtual_dirs;
                    set_input(&b.address, &b.dir, w, cx);
                    b.rebuild(cx);
                    s.preview_motion.stop();
                    s.preview_scroll = UniformListScrollHandle::new();
                    s.status = b.note.clone();
                } else {
                    s.info(tr!("browser.stopped"), cx);
                }
            },
        );
    }

    fn browse_click(&mut self, i: usize, open: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.change_location(cx) {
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
            self.fail(tr!("browser.link_skipped"), cx);
            return;
        }
        self.error = false;
        b.selected = Some(i);
        if stamp.is_dir() && open {
            let key = combine(&b.dir, name);
            self.fetch_dir(key, false, w, cx);
        } else if stamp.file() && !b.folder {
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
        if !self.change_location(cx) {
            return;
        }
        let Some(Dialog::Browser(b)) = &self.modal else { return };
        let slot = b.slot;
        let picked = b.selected.and_then(|i| b.entries.get(i));
        let path = if b.folder {
            if let Some((name, stamp)) = picked {
                if !stamp.is_dir() {
                    self.fail(tr!("browser.pick_folder"), cx);
                    return;
                }
                b.location(name)
            } else {
                b.location("")
            }
        } else if slot == Slot::Output {
            let name = value(&b.name, cx);
            if let Err(e) = validate_name(&name) {
                self.fail(tr!("browser.file_name_invalid", e), cx);
                return;
            }
            b.location(&name)
        } else {
            let Some((name, stamp)) = picked else {
                self.fail(tr!("browser.pick_from_list"), cx);
                return;
            };
            if stamp.is_dir() {
                let dir = combine(&b.dir, name);
                self.fetch_dir(dir, false, w, cx);
                return;
            }
            b.location(name)
        };
        if path == DEVICE_ROOT {
            self.fail(tr!("browser.pick_device_folder"), cx);
            return;
        }
        self.dismiss(w, cx);
        match slot {
            Slot::Path(side) => self.set_path(side, &path, w, cx),
            Slot::Base => set_input(&self.base, &path, w, cx),
            Slot::Output => set_input(&self.output, &path, w, cx),
        }
        self.info(tr!("browser.selected", path), cx);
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
            self.fail(tr!("browser.folder_name_invalid", e), cx);
            return;
        }
        let parent = b.dir.clone();
        let root = b.root.clone();
        let path = combine(&parent, &name);
        self.run(
            tr!("browser.creating_folder"),
            w,
            cx,
            move |hub, cfg, _| {
                let (store, key) = if root == DEVICE_ROOT {
                    (hub.folder(&device_address(&parent), &cfg)?, name.as_str())
                } else {
                    (hub.folder(&root, &cfg)?, path.as_str())
                };
                store.create_directory(key)?;
                store.flush();
                Ok(parent)
            },
            |s, parent, w, cx| s.fetch_dir(parent, false, w, cx),
        );
    }

    pub(super) fn browser_dialog(&self, b: &Browser, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let bar = h()
            .gap(px(7.))
            .child(
                btn("switch-remote", "cloud-cog", tr!("browser.switch_connection"), Tone::Border, p)
                    .on_click(cx.listener(|s, _, w, cx| {
                        if !s.change_location(cx) {
                            return;
                        }
                        if let Some(Dialog::Browser(b)) = &s.modal {
                            let slot = b.slot;
                            s.dismiss(w, cx);
                            cx.emit(TabEvent::Connect(slot));
                        }
                    })),
            )
            .child(btn("browse-up", "arrow-up", tr!("browser.up"), Tone::Ghost, p).on_click(cx.listener(
                |s, _, w, cx| {
                    if let Some(Dialog::Browser(b)) = &s.modal {
                        s.fetch_dir(parent(&b.dir).to_owned(), false, w, cx);
                    }
                },
            )))
            .child(flex().child(compact_input(&b.address, p).prefix(text(
                if b.root == DEVICE_ROOT { b.root.clone() } else { format!("{}/", b.root) },
                12.,
                p.accent,
            ))))
            .child(
                btn("browse-refresh", "refresh-cw", tr!("browser.force_refresh"), Tone::Border, p)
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
                                .child(file_icon(stamp.kind, name, size, p, None))
                                .child(
                                    cut(name.clone(), size, if dir || !b.folder { p.text } else { p.faint })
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
                    .when(!b.virtual_dirs && !(b.slot == Slot::Output && !b.folder), |row| {
                        row.child(
                            btn(
                                "new-remote-dir",
                                "folder-plus",
                                if b.new_dir {
                                    tr!("browser.confirm_new")
                                } else {
                                    tr!("browser.new_folder")
                                },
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
                                tr!("browser.reading_ellipsis")
                            } else {
                                tr!("browser.no_matches")
                            },
                            "",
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
            body = body.child(input(
                if b.new_dir { tr!("browser.folder_name") } else { tr!("browser.output_name") },
                &b.name,
                p,
            ));
        }
        if self.error {
            body = body.child(text(self.status.clone(), 13., p.red));
        }
        let note = self.busy.as_ref().map_or_else(
            || b.note.clone(),
            |a| tr!("browser.elapsed", a.job.description(a.started), a.started.elapsed().as_secs()),
        );
        let action = if b.folder {
            if b.selected.is_some() { tr!("browser.use_selected") } else { tr!("browser.use_current") }
        } else {
            tr!("browser.pick_file")
        };
        let footer = h()
            .w_full()
            .gap(px(9.))
            .child(cut(note, 12., p.muted).flex_1())
            .when(self.busy.as_ref().is_some_and(|a| a.work == Work::Read), |b| {
                b.child(
                    btn("stop-list", "square", tr!("common.stop"), Tone::Danger, p)
                        .on_click(cx.listener(|s, _, _, cx| s.stop(cx))),
                )
            })
            .child(self.cancel(tr!("common.cancel"), p, cx))
            .child(
                btn("browse-choose", "check", action, Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.use_selection(w, cx))),
            );
        modal(795., &tr!("browser.pick_slot", b.slot, b.location("")), p, body, footer)
    }
}
