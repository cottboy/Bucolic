use super::*;
use bucolic::tr;
use bucolic::{model::format_time, sync::Transfer};

impl Tab {
    // 整份复制始终使用原文件，图片、表格和提取的文字都不经过编辑器重新编码。
    pub(super) fn preview_file_copy(&mut self, side: Side, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if !self.can_start(cx) {
            return;
        }
        if self.dirty(cx) {
            self.fail(tr!("transfer.save_first"), cx);
            return;
        }
        if self.loaded.as_ref().is_none_or(|s| s.paths != self.session(cx).paths) {
            self.fail(tr!("transfer.location_changed"), cx);
            return;
        }
        let Some(pair) = &self.file.loaded else { return };
        let src = &pair.sources[side.index()];
        let dst = &pair.sources[side.other().index()];
        let (Some(from), Some(source), Some(to), Some(old)) = (&src.file, &src.stamp, &dst.file, &dst.stamp)
        else {
            self.fail(tr!("transfer.open_both"), cx);
            return;
        };
        if from.same_as(to) {
            self.fail(tr!("transfer.same_file"), cx);
            return;
        }
        if !to.store.writable() {
            self.fail(tr!("transfer.target_readonly"), cx);
            return;
        }
        let transfer =
            Transfer { from: from.clone(), to: to.clone(), source: source.clone(), old: Some(old.clone()) };
        self.show(Dialog::Transfer(Arc::new(transfer)), cx);
    }

    pub(super) fn wants_folder(&self, slot: Slot) -> bool {
        self.mode.folder() || self.mode == Mode::Transfer && slot == Slot::Path(Side::Right)
    }

    pub(super) fn prepare_transfer(&mut self, session: Session, w: &mut Window, cx: &mut Context<Self>) {
        self.run_task(
            Work::Load,
            tr!("transfer.checking"),
            w,
            cx,
            move |hub, cfg, _| {
                let [from, to] = &session.paths;
                let transfer = Transfer::prepare(&hub, &cfg, from, to, &session.output)?;
                Ok((session, transfer))
            },
            |s, (session, transfer), _, cx| {
                s.loaded = Some(session);
                s.info(tr!("transfer.source_found", format_size(transfer.source.size)), cx);
                s.show(Dialog::Transfer(Arc::new(transfer)), cx);
            },
        );
    }

    fn run_transfer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Transfer(transfer)) = self.modal.take() else {
            return;
        };
        let copying = self.mode != Mode::Transfer;
        let current = self.session(cx);
        if self.loaded.as_ref().is_none_or(|s| if copying { s.paths != current.paths } else { *s != current })
        {
            self.fail(tr!("transfer.preview_stale"), cx);
            return;
        }
        if copying && self.dirty(cx) {
            self.fail(tr!("transfer.save_first"), cx);
            return;
        }
        let dest = transfer.to.path();
        let written = Arc::new(transfer.to.clone());
        self.run_task(
            Work::Save,
            tr!("sync.transferring"),
            w,
            cx,
            move |_, cfg, job| {
                let at = Instant::now();
                let stamp = transfer.run(&cfg, &job)?;
                Ok((stamp, at.elapsed()))
            },
            move |s, (stamp, time), w, cx| {
                cx.emit(TabEvent::Written(written));
                if copying && s.session(cx).paths == current.paths && !s.dirty(cx) {
                    s.load(false, w, cx);
                    return;
                }
                s.info(tr!("transfer.done", format_size(stamp.size), time.as_secs_f64(), dest), cx);
                if let Some(session) = &s.loaded {
                    cx.emit(TabEvent::Recent(session.clone()));
                }
            },
        );
    }

    pub(super) fn transfer_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut panels = h().flex_1().items_stretch().min_h_0();
        for side in Side::BOTH {
            let left = side == Side::Left;
            let name = if left { tr!("transfer.source_file") } else { tr!("transfer.target_folder") };
            let path = value(&self.paths[side.index()], cx);
            let color = if left { p.blue } else { p.green };
            if !left {
                panels = panels.child(div().w_px().bg(p.line));
            }
            panels = panels.child(
                v().id(("fast", side.index()))
                    .items_center()
                    .justify_center()
                    .flex_1()
                    .px(px(20.))
                    .gap(px(13.))
                    .child(h().size(px(40.)).justify_center().child(icon(
                        if left { "file-up" } else { "folder-down" },
                        30.,
                        color,
                    )))
                    .child(strong(name, 18., p.text))
                    .child(cut(
                        if path.is_empty() {
                            tr!("transfer.drop_hint", name)
                        } else {
                            compact_path(&path, 48)
                        },
                        13.,
                        p.muted,
                    ))
                    .child(
                        h().gap(px(9.))
                            .mt(px(10.))
                            .child(
                                btn(
                                    ("pick-fast", side.index()),
                                    "folder-open",
                                    if left { tr!("browser.pick_file") } else { tr!("common.choose_folder") },
                                    Tone::Border,
                                    p,
                                )
                                .on_click(cx.listener(move |s, _, w, cx| s.pick(Slot::Path(side), w, cx))),
                            )
                            .child(
                                btn(
                                    ("fast-remote", side.index()),
                                    "cloud",
                                    tr!("nav.remote"),
                                    Tone::Border,
                                    p,
                                )
                                .on_click(cx.listener(move |s, _, w, cx| s.remote(Slot::Path(side), w, cx))),
                            ),
                    )
                    .on_drop(cx.listener(move |s, files: &ExternalPaths, w, cx| {
                        cx.stop_propagation();
                        s.dropped(files, Some(side), w, cx);
                    })),
            );
        }
        v().flex_1().bg(p.panel).child(panels).child(
            h().min_h(px(82.))
                .px(px(22.))
                .gap(px(12.))
                .bg(p.bg)
                .border_t_1()
                .border_color(p.line)
                .child(
                    v().flex_1().gap(px(5.)).child(strong(tr!("transfer.title"), 14., p.text)).child(text(
                        tr!("transfer.hint"),
                        13.,
                        p.muted,
                    )),
                )
                .child(text(tr!("transfer.target_name"), 13., p.muted))
                .child(div().w(px(235.)).child(self.location_input(&self.output, p)))
                .child(
                    btn("check-transfer", "send", tr!("transfer.preview"), Tone::Primary, p)
                        .on_click(cx.listener(|s, _, w, cx| s.load(false, w, cx))),
                ),
        )
    }

    pub(super) fn transfer_preview(&self, t: &Transfer, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let target = if let Some(old) = &t.old {
            tr!("transfer.overwrite_info", format_size(old.size), format_time(old.modified))
        } else {
            tr!("transfer.new_file").into()
        };
        let mut body = v()
            .gap(px(10.))
            .child(strong(tr!("common.source"), 13., p.blue))
            .child(text(t.from.path(), 14., p.text))
            .child(text(
                format!("{}    {}", format_size(t.source.size), format_time(t.source.modified)),
                12.5,
                p.muted,
            ))
            .child(rule(p))
            .child(strong(tr!("common.target"), 13., p.green))
            .child(text(t.to.path(), 14., p.text))
            .child(text(target, 13., if t.old.is_some() { p.amber } else { p.muted }));
        if t.old.is_some() {
            body = body.child(text(
                if self.shared.settings.borrow().backup {
                    tr!("transfer.backup_on")
                } else {
                    tr!("transfer.backup_off")
                },
                13.,
                p.amber,
            ));
        }
        modal(
            645.,
            if self.mode == Mode::Transfer {
                tr!("transfer.preview_title")
            } else {
                tr!("transfer.copy_preview_title")
            },
            p,
            body,
            h().gap(px(10.)).child(self.cancel(tr!("common.cancel"), p, cx)).child(
                btn(
                    "run-transfer",
                    "send",
                    if self.mode != Mode::Transfer {
                        tr!("transfer.confirm_copy")
                    } else if t.old.is_some() {
                        tr!("transfer.confirm_send")
                    } else {
                        tr!("transfer.confirm")
                    },
                    Tone::Primary,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.run_transfer(w, cx))),
            ),
        )
    }
}
