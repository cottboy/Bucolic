use super::*;
use bucolic::tr;

fn hint(mode: Mode) -> &'static str {
    match mode {
        Mode::Folders => tr!("mode.hint.folders"),
        Mode::FolderMerge => tr!("mode.hint.folder_merge"),
        Mode::Sync => tr!("mode.hint.sync"),
        Mode::Text => tr!("mode.hint.text"),
        Mode::Merge => tr!("mode.hint.merge"),
        Mode::Edit => tr!("mode.hint.edit"),
        Mode::Hex => tr!("mode.hint.hex"),
        Mode::Media => tr!("mode.hint.media"),
        Mode::Image => tr!("mode.hint.image"),
        Mode::Registry => tr!("mode.hint.registry"),
        Mode::Table => tr!("mode.hint.table"),
        Mode::Version => tr!("mode.hint.version"),
        Mode::Transfer => tr!("mode.hint.transfer"),
    }
}

impl Shell {
    pub(super) fn sidebar(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = w.viewport_size().width < px(1120.);
        let width = if narrow { 164. } else { 198. };
        let nav = |page: Page, name: &'static str, label: &'static str| {
            let selected = self.page == page;
            let color = if selected { p.text } else { p.muted };
            h().id(("nav", page as usize))
                .h(px(31.))
                .flex_shrink_0()
                .px(px(10.))
                .gap(px(9.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(if selected { p.active } else { transparent_black() })
                .hover(move |s| s.bg(if selected { p.active } else { p.hover }))
                .child(icon(name, 15., color))
                .child(text(label, 13., color).font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                }))
                .on_click(cx.listener(move |s, _, w, cx| s.page(page, w, cx)))
        };
        v().w(px(width))
            .h_full()
            .flex_shrink_0()
            .bg(p.bg)
            .px(px(10.))
            .pt(px(11.))
            .pb(px(14.))
            .gap(px(4.))
            .child(nav(Page::Home, "layout-grid", tr!("nav.new_session")))
            .child(nav(Page::Remote, "cloud", tr!("nav.remote")))
            .child(nav(Page::Favorites, "star", tr!("nav.favorites")))
            .child(nav(Page::Recent, "clock", tr!("nav.recent")))
            .child(flex())
            .child(rule(p).mb(px(7.)))
            .child(nav(Page::Backups, "archive-restore", tr!("nav.backups")))
            .child(nav(Page::Help, "circle-question-mark", tr!("nav.help")))
            .child(nav(Page::Settings, "settings", tr!("common.settings")))
    }

    pub(super) fn welcome(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let width = f32::from(w.viewport_size().width);
        let height = f32::from(w.viewport_size().height) - if self.tabs.is_empty() { 0. } else { TAB_HEIGHT };
        let narrow = width < 1120.;
        let compact = height < 720.;
        let pad = if narrow { 16. } else { 26. };
        let gap = if narrow || compact { 6. } else { 10. };
        let card_h = if compact { 54. } else { 66. };
        let mut main = v().w_full().max_w(px(1190.)).mx_auto().flex_shrink_0();
        let title = v().gap(px(6.)).flex_1().child(strong(tr!("nav.new_session"), 20., p.text)).child(text(
            tr!("home.drop_hint"),
            13.,
            p.muted,
        ));
        main = main.child(
            h().gap(px(9.))
                .child(title)
                .child(
                    btn("transfer-one", "send", tr!("mode.transfer"), Tone::Primary, p)
                        .h(px(28.))
                        .on_click(cx.listener(|s, _, w, cx| s.open_mode(Mode::Transfer, w, cx))),
                )
                .child(
                    btn("theme", if p.dark { "sun" } else { "moon" }, "", Tone::Border, p)
                        .size(px(28.))
                        .on_click(cx.listener(|s, _, w, cx| s.toggle_theme(w, cx))),
                ),
        );
        for (group, indices) in
            [(tr!("common.folder"), 0..3), (tr!("home.group_text"), 3..6), (tr!("home.group_special"), 6..12)]
        {
            main = main.child(
                h().gap(px(9.))
                    .mt(px(if compact { 12. } else { 19. }))
                    .mb(px(if compact { 5. } else { 8. }))
                    .child(strong(group, 13., p.muted))
                    .child(div().flex_1().h_px().bg(p.line)),
            );
            for (j, row) in Mode::ALL[indices].chunks(3).enumerate() {
                let mut line = h().gap(px(gap)).when(j > 0, |s| s.mt(px(gap)));
                for &mode in row {
                    let card = h()
                        .id(("mode", mode as usize))
                        .flex_1()
                        .min_w_0()
                        .h(px(card_h))
                        .gap(px(if narrow { 7. } else { 10. }))
                        .px(px(if narrow { 7. } else { 11. }))
                        .cursor_pointer()
                        .rounded(px(6.))
                        .hover(move |s| s.bg(p.hover))
                        .active(move |s| s.bg(p.active))
                        .child(art(mode, if compact || narrow { 24. } else { 29. }))
                        .child(
                            v().flex_1()
                                .gap(px(5.))
                                .child(strong(mode.label(), 14., p.text).whitespace_nowrap())
                                .child(cut(hint(mode), 12., p.muted)),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.open_mode(mode, w, cx)));
                    line = line.child(card);
                }
                main = main.child(line);
            }
        }
        v().id("welcome")
            .h_full()
            .flex_1()
            .overflow_y_scroll()
            .px(px(pad))
            .pt(px(if compact { 14. } else { 20. }))
            .pb(px(20.))
            .child(main)
    }

    pub(super) fn sessions(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let settings = self.shared.settings.borrow();
        let favorite = self.page == Page::Favorites;
        let items = if favorite { &settings.favorites } else { &settings.recent };
        let count = items.len();
        let (id, label) = if favorite {
            ("clear-favorites", tr!("home.clear_favorites"))
        } else {
            ("clear-history", tr!("home.clear_history"))
        };
        let mut body = v()
            .id("sessions")
            .h_full()
            .flex_1()
            .px(px(22.))
            .py(px(16.))
            .gap(px(7.))
            .overflow_y_scroll()
            .child(
                h().child(strong(
                    if favorite { tr!("nav.favorites") } else { tr!("nav.recent") },
                    20.,
                    p.text,
                ))
                .child(flex())
                .when(count > 0, |b| {
                    b.child(btn(id, "trash", label, Tone::Border, p).on_click(cx.listener(
                        move |s, _, w, cx| {
                            let detail = if favorite {
                                tr!("home.clear_favorites_detail", count)
                            } else {
                                tr!("home.clear_history_detail", count)
                            };
                            s.confirm(label, detail, label, w, cx, move |s, _, cx| {
                                let mut cfg = s.shared.config();
                                if favorite {
                                    cfg.favorites.clear();
                                } else {
                                    cfg.recent.clear();
                                }
                                match cfg.save() {
                                    Ok(()) => {
                                        *s.shared.settings.borrow_mut() = cfg;
                                        s.message = None;
                                    }
                                    Err(e) => s.message = Some(tr!("home.clear_failed", label, e)),
                                }
                                cx.notify();
                            });
                        },
                    )))
                }),
            );
        if items.is_empty() {
            body = body.child(empty(
                if favorite { "star" } else { "clock" },
                if favorite { tr!("home.no_favorites") } else { tr!("home.no_history") },
                if favorite { tr!("home.no_favorites_hint") } else { tr!("home.no_history_hint") },
                p,
            ));
        }
        for (index, session) in items.iter().enumerate() {
            let session = session.clone();
            let edit = session.clone();
            let saved = settings.favorites.iter().any(|item| item.same_setup(&session));
            body = body.child(
                h().id(("open-session", index))
                    .px(px(8.))
                    .py(px(6.))
                    .gap(px(12.))
                    .rounded(px(6.))
                    .hover(move |s| s.bg(p.subtle))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .child(art(session.mode, 24.))
                    .child(
                        v().flex_1()
                            .gap(px(4.))
                            .child(cut(session.label(), 13., p.text).font_weight(FontWeight::SEMIBOLD))
                            .child(cut(session.paths[0].clone(), 12.5, p.muted))
                            .when(!session.paths[1].is_empty(), |s| {
                                s.child(cut(session.paths[1].clone(), 12.5, p.muted))
                            }),
                    )
                    .child(text(session.mode.label(), 13., p.faint))
                    .child(
                        btn(
                            ("title", index),
                            if saved { "pencil" } else { "star" },
                            if saved { tr!("home.rename_favorite") } else { tr!("home.favorite") },
                            Tone::Border,
                            p,
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.edit_favorite(edit.clone(), w, cx);
                        })),
                    )
                    .child(btn(("forget", index), "x", tr!("common.remove"), Tone::Ghost, p).on_click(
                        cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            let mut cfg = s.shared.settings.borrow_mut();
                            if favorite {
                                cfg.favorites.remove(index);
                            } else {
                                cfg.recent.remove(index);
                            }
                            drop(cfg);
                            s.save(cx);
                        }),
                    ))
                    .on_click(cx.listener(move |s, _, w, cx| s.open(session.clone(), true, w, cx))),
            );
        }
        body
    }

    pub(super) fn guide(&self, p: Palette, _: &mut Context<Self>) -> Stateful<Div> {
        let mut body = v()
            .id("guide")
            .h_full()
            .flex_1()
            .px(px(22.))
            .py(px(16.))
            .gap(px(7.))
            .overflow_y_scroll()
            .child(h().gap(px(7.)).child(logo(25.)).child(strong(tr!("home.guide_title"), 20., p.text)));
        for (title, desc) in [
            (tr!("guide.quick_compare"), tr!("guide.quick_compare_body")),
            (tr!("guide.packages"), tr!("guide.packages_body")),
            (tr!("guide.colors"), tr!("guide.colors_body")),
            (tr!("guide.copy_other_side"), tr!("guide.copy_other_side_body")),
            (tr!("guide.autoscroll"), tr!("guide.autoscroll_body")),
            (tr!("guide.font_size"), tr!("guide.font_size_body")),
            (tr!("guide.transfer"), tr!("guide.transfer_body")),
            (tr!("guide.sync"), tr!("guide.sync_body")),
            (tr!("guide.remote"), tr!("guide.remote_body")),
            (tr!("guide.merge"), tr!("guide.merge_body")),
            (tr!("guide.same"), tr!("guide.same_body")),
            (tr!("guide.filter_find"), tr!("guide.filter_find_body")),
            (tr!("guide.tables_images"), tr!("guide.tables_images_body")),
            (tr!("guide.hex_edit"), tr!("guide.hex_edit_body")),
            (tr!("guide.tabs"), tr!("guide.tabs_body")),
            (tr!("guide.keys"), tr!("guide.keys_body")),
            (tr!("guide.about"), tr!("guide.about_body")),
        ] {
            body = body.child(
                v().flex_shrink_0()
                    .py(px(9.))
                    .gap(px(5.))
                    .border_b_1()
                    .border_color(p.line)
                    .bg(p.panel)
                    .child(strong(title, 15., p.text))
                    .child(text(desc, 13., p.muted).line_height(px(21.))),
            );
        }
        body
    }
}

impl Shell {
    fn edit_favorite(&mut self, session: Session, w: &mut Window, cx: &mut Context<Self>) {
        let existing =
            self.shared.settings.borrow().favorites.iter().find(|item| item.same_setup(&session)).cloned();
        let session = existing.unwrap_or(session);
        let name = field(&session.title, tr!("home.favorite_name_example"), w, cx);
        cx.subscribe_in(&name, w, |s, _, event: &gpui::component::input::InputEvent, w, cx| {
            if matches!(event, gpui::component::input::InputEvent::PressEnter { .. }) {
                s.save_favorite(w, cx);
            }
        })
        .detach();
        name.update(cx, |e, cx| e.focus(w, cx));
        self.editing_favorite = Some((session, name));
        cx.notify();
    }

    fn save_favorite(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((mut session, f)) = self.editing_favorite.take() else {
            return;
        };
        let name = value(&f, cx).trim().to_string();
        if name.chars().count() > 80
            || name.chars().any(char::is_control)
            || name.contains("://")
            || !session.safe_to_save()
        {
            self.message = Some(tr!("home.favorite_name_invalid").into());
            cx.notify();
            return;
        }
        session.title = name.clone();
        let mut cfg = self.shared.config();
        if let Some(found) = cfg.favorites.iter_mut().find(|s| s.same_setup(&session)) {
            found.title = name.clone();
        } else {
            cfg.favorites.insert(0, session.clone());
        }
        for item in cfg.recent.iter_mut().chain(&mut cfg.workspace) {
            if item.same_setup(&session) {
                item.title = name.clone();
            }
        }
        if let Err(error) = cfg.save() {
            self.message = Some(tr!("home.favorite_save_failed", error));
            cx.notify();
            return;
        }
        *self.shared.settings.borrow_mut() = cfg;
        for tab in &self.tabs {
            if tab.read(cx).session(cx).same_setup(&session) {
                tab.update(cx, |s, cx| s.change_label(name.clone(), cx));
            }
        }
        self.message = Some(tr!("home.favorite_saved", session.label()));
        self.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn favorite_name(
        &self,
        session: &Session,
        f: &Field,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let body = v()
            .gap(px(9.))
            .child(input(tr!("home.favorite_name"), f, p))
            .child(text(tr!("home.favorite_hint"), 12.5, p.muted))
            .child(cut(session.paths[0].clone(), 13., p.blue))
            .child(cut(session.paths[1].clone(), 13., p.green));
        modal(
            540.,
            tr!("nav.favorites"),
            p,
            body,
            h().gap(px(9.))
                .child(btn("cancel-name", "", tr!("common.cancel"), Tone::Border, p).on_click(cx.listener(
                    |s, _, w, cx| {
                        s.editing_favorite = None;
                        s.focus.focus(w, cx);
                        cx.notify();
                    },
                )))
                .child(
                    btn("save-name", "star", tr!("home.save_favorite"), Tone::Primary, p)
                        .on_click(cx.listener(|s, _, w, cx| s.save_favorite(w, cx))),
                ),
        )
    }
}
