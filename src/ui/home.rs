use super::*;

fn hint(mode: Mode) -> &'static str {
    match mode {
        Mode::Folders => "找出新增、缺失和修改",
        Mode::FolderMerge => "合并两份或三份目录",
        Mode::Sync => "预览并批量同步文件",
        Mode::Text => "逐行查看文字差异",
        Mode::Merge => "选择改动，合成新版本",
        Mode::Edit => "打开或新建文本文件",
        Mode::Hex => "逐字节查看二进制内容",
        Mode::Media => "核对音视频信息和标签",
        Mode::Image => "并排查看与像素对照",
        Mode::Registry => "比较注册表项和导出文件",
        Mode::Table => "按行列比较表格数据",
        Mode::Version => "核对程序和组件版本",
        Mode::Transfer => "直接传一个文件",
    }
}

impl Shell {
    pub(super) fn sidebar(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = w.viewport_size().width < px(1120.);
        let width = if narrow { 190. } else { 226. };
        let settings = self.shared.settings.borrow();
        let nav = |page: Page, name: &'static str, label: &'static str| {
            let selected = self.page == page;
            let color = if selected { p.accent } else { p.muted };
            h().id(("nav", page as usize))
                .h(px(40.))
                .flex_shrink_0()
                .px(px(14.))
                .gap(px(12.))
                .rounded(px(8.))
                .cursor_pointer()
                .bg(if selected { p.active } else { transparent_black() })
                .hover(move |s| s.bg(if selected { p.active } else { p.hover }))
                .child(icon(name, 17., color))
                .child(text(label, 14., color).font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                }))
                .on_click(cx.listener(move |s, _, w, cx| s.page(page, w, cx)))
        };
        let mut recent = v().id("sidebar-recent").flex_1().overflow_y_scroll().gap(px(3.));
        if settings.recent.is_empty() {
            recent = recent.child(text("打开文件后会显示在这里", 12., p.faint).px(px(13.)).mt(px(3.)));
        }
        for (index, session) in settings.recent.iter().take(9).enumerate() {
            let session = session.clone();
            recent = recent.child(
                h().id(("quick", index))
                    .px(px(12.))
                    .h(px(34.))
                    .flex_shrink_0()
                    .gap(px(9.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .child(icon(icon_name(session.mode), 14., p.faint))
                    .child(cut(session.label(), 12.5, p.muted).flex_1())
                    .on_click(cx.listener(move |s, _, w, cx| s.open(session.clone(), true, w, cx))),
            );
        }
        v().w(px(width))
            .h_full()
            .flex_shrink_0()
            .bg(p.panel)
            .border_r_1()
            .border_color(p.line)
            .px(px(14.))
            .pt(px(if narrow { 17. } else { 23. }))
            .pb(px(14.))
            .gap(px(4.))
            .child(
                h().h(px(41.)).gap(px(10.)).pl(px(12.)).mb(px(21.)).flex_shrink_0().child(logo(36.)).child(
                    strong("Bucolic", 24., p.text).font_family("Segoe UI").font_weight(FontWeight::BOLD),
                ),
            )
            .child(nav(Page::Home, "layout-grid", "新建会话"))
            .child(nav(Page::Remote, "cloud", "远端连接"))
            .child(nav(Page::Favorites, "star", "收藏会话"))
            .child(nav(Page::Recent, "clock", "最近打开"))
            .child(div().h_px().bg(p.line).mx(px(10.)).my(px(14.)))
            .child(strong("最近会话", 12., p.faint).px(px(12.)).mb(px(4.)))
            .child(recent)
            .child(rule(p).mb(px(7.)))
            .child(nav(Page::Backups, "archive-restore", "本地备份"))
            .child(nav(Page::Help, "circle-question-mark", "使用指南"))
            .child(nav(Page::Settings, "settings", "设置"))
    }

    pub(super) fn welcome(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let width = f32::from(w.viewport_size().width);
        let height = f32::from(w.viewport_size().height) - if self.tabs.is_empty() { 0. } else { 47. };
        let narrow = width < 1120.;
        let compact = height < 720.;
        let pad = if narrow { 25. } else { 42. };
        let gap = if narrow || compact { 12. } else { 16. };
        let card_h = ((height - if compact { 249. } else { 322. }) / 4.).clamp(75., 112.);
        let mut main = v().w_full().max_w(px(1190.)).mx_auto().flex_shrink_0();
        let title = v()
            .gap(px(6.))
            .flex_1()
            .child(strong("新建会话", if narrow { 25. } else { 28. }, p.text))
            .child(text("选择一种比较方式，或将两个文件、文件夹拖到这里", 13.5, p.muted));
        main = main.child(
            h().gap(px(9.))
                .child(title)
                .child(
                    btn("transfer-one", "send", "快速传文件", Tone::Primary, p)
                        .h(px(35.))
                        .on_click(cx.listener(|s, _, w, cx| s.open_mode(Mode::Transfer, w, cx))),
                )
                .child(btn("sample", "play", "打开示例", Tone::Border, p).h(px(35.)).on_click(cx.listener(
                    |s, _, w, cx| {
                        s.open_mode(Mode::Text, w, cx);
                        if let Some(t) = s.tabs.last() {
                            t.update(cx, |t, cx| t.sample(w, cx));
                        }
                    },
                )))
                .child(
                    btn("theme", if p.dark { "sun" } else { "moon" }, "", Tone::Border, p)
                        .size(px(35.))
                        .on_click(cx.listener(|s, _, _, cx| s.toggle_theme(cx))),
                ),
        );
        for (group, indices) in [("文件夹", 0..3), ("文本", 3..6), ("专用比较", 6..12)] {
            main = main.child(
                h().gap(px(12.))
                    .mt(px(if compact { 17. } else { 26. }))
                    .mb(px(if compact { 8. } else { 12. }))
                    .child(strong(group, 15., p.text))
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
                        .gap(px(if narrow { 10. } else { 15. }))
                        .px(px(if narrow { 12. } else { 18. }))
                        .cursor_pointer()
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.line)
                        .rounded(px(11.))
                        .hover(move |s| {
                            s.border_color(p.accent)
                                .bg(if p.dark { p.subtle } else { rgb(0xfafffe).into() })
                                .shadow_sm()
                        })
                        .active(move |s| s.bg(p.active))
                        .child(art(mode, if compact || narrow { 42. } else { 52. }))
                        .child(
                            v().flex_1()
                                .gap(px(5.))
                                .child(
                                    strong(mode.label(), if narrow { 14.5 } else { 16. }, p.text)
                                        .whitespace_nowrap(),
                                )
                                .child(cut(hint(mode), if narrow { 12. } else { 13. }, p.muted)),
                        )
                        .when(width > 1240., |s| s.child(icon("chevron-right", 16., p.faint)))
                        .on_click(cx.listener(move |s, _, w, cx| s.open_mode(mode, w, cx)));
                    line = line.child(card);
                }
                main = main.child(line);
            }
        }
        main = main.child(
            h().mt(px(if compact { 18. } else { 27. }))
                .gap(px(8.))
                .child(icon("cloud", 16., p.faint))
                .child(text("WebDAV、FTP、SFTP、S3 和 SMB", 12.5, p.muted))
                .child(
                    btn("home-remote", "arrow-up-right", "添加远端连接", Tone::Ghost, p)
                        .text_color(p.accent)
                        .h(px(27.))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.page(Page::Remote, w, cx);
                            s.edit_profile(None, w, cx);
                        })),
                )
                .child(flex())
                .when(!narrow, |b| b.child(text("F1   使用指南", 12., p.faint))),
        );
        v().id("welcome")
            .h_full()
            .flex_1()
            .overflow_y_scroll()
            .px(px(pad))
            .pt(px(if compact { 20. } else { 34. }))
            .pb(px(20.))
            .child(main)
    }

    pub(super) fn sessions(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let settings = self.shared.settings.borrow();
        let favorite = self.page == Page::Favorites;
        let items = if favorite { &settings.favorites } else { &settings.recent };
        let mut body = v()
            .id("sessions")
            .h_full()
            .flex_1()
            .px(px(38.))
            .py(px(30.))
            .gap(px(14.))
            .overflow_y_scroll()
            .child(
                h().child(strong(if favorite { "收藏会话" } else { "最近打开" }, 25., p.text))
                    .child(flex())
                    .when(!favorite && !items.is_empty(), |b| {
                        b.child(btn("clear-history", "trash", "清空记录", Tone::Border, p).on_click(
                            cx.listener(|s, _, w, cx| {
                                s.confirm(
                                    "清空最近记录",
                                    "只会移除历史记录，文件不受影响。确定清空吗？",
                                    "清空记录",
                                    w,
                                    cx,
                                    |s, _, cx| {
                                        s.shared.settings.borrow_mut().recent.clear();
                                        s.save(cx);
                                    },
                                );
                            }),
                        ))
                    }),
            );
        if items.is_empty() {
            body = body.child(empty(
                if favorite { "star" } else { "clock" },
                if favorite { "尚未收藏会话" } else { "还没有比较记录" },
                if favorite {
                    "在比较窗口点击星形按钮，下次就能直接打开。"
                } else {
                    "最近使用的文件和文件夹会显示在这里。"
                },
                p,
            ));
        }
        for (index, session) in items.iter().enumerate() {
            let session = session.clone();
            let edit = session.clone();
            let saved = settings.favorites.iter().any(|item| item.same_setup(&session));
            body = body.child(
                h().id(("open-session", index))
                    .p(px(16.))
                    .gap(px(18.))
                    .rounded(px(9.))
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.line)
                    .hover(move |s| s.border_color(p.accent))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .child(art(session.mode, 44.))
                    .child(
                        v().flex_1()
                            .gap(px(4.))
                            .child(cut(session.label(), 15., p.text).font_weight(FontWeight::SEMIBOLD))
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
                            if saved { "改名" } else { "收藏" },
                            Tone::Border,
                            p,
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.edit_favorite(edit.clone(), w, cx);
                        })),
                    )
                    .child(btn(("forget", index), "x", "移除", Tone::Ghost, p).on_click(cx.listener(
                        move |s, _, _, cx| {
                            cx.stop_propagation();
                            let mut cfg = s.shared.settings.borrow_mut();
                            if favorite {
                                cfg.favorites.remove(index);
                            } else {
                                cfg.recent.remove(index);
                            }
                            drop(cfg);
                            s.save(cx);
                        },
                    )))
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
            .px(px(40.))
            .py(px(28.))
            .gap(px(14.))
            .overflow_y_scroll()
            .child(h().gap(px(14.)).child(logo(41.)).child(strong("Bucolic 使用指南", 24., p.text)));
        for (title, desc) in [
            (
                "快速比较",
                "直接把两个文件或两个文件夹拖进窗口。也可以新建会话，分别选择左侧与右侧，再按“开始比较”。双击目录可展开，双击文件可以查看具体差异。",
            ),
            (
                "只传一个文件",
                "首页点“快速传文件”，左边选来源文件，右边选目标文件夹。直接输入 @连接名/目录 可免去浏览清单。点击传输预览，检查覆盖信息后再确认。",
            ),
            (
                "同步与备份",
                "选中一行或多行后选择方向。没有选择时会处理全部符合条件的差异。普通复制会保留另一侧独有的文件，镜像会删除它们。确认前请检查预览。默认保留被覆盖和删除的文件，可在“本地备份”中找回。",
            ),
            (
                "连接远端",
                "先在“远端连接”里保存服务器。比较时点击地址旁的云朵，或者填写 @连接名/子目录。首次会读取目录，再次查看可以复用列表。刷新会强制重读。电脑上的映射盘和共享路径也能直接使用。",
            ),
            (
                "合并两份修改",
                "共同原稿是修改前的那份文件或文件夹。提供原稿后，Bucolic 会尝试合并两边不同位置的修改。两边修改同一处时，由你决定保留哪份。请为合并结果选择独立的输出位置。",
            ),
            (
                "如何判断相同",
                "智能比较会核对本机小文件的内容。远端和大文件优先使用大小、时间和上次同步记录。需要逐字节确认时，打开比较规则，选择“逐字节核对”。",
            ),
            (
                "筛选和查找",
                "输入文件名可筛选路径。按 Ctrl + Shift + F 搜索文件里的文字，支持只查选中的项目。右键可检查重名、改名或手动比较两行文件。顶部比较规则里还能配对不同版本的文件名。",
            ),
            (
                "表格和图片",
                "表格用 F7 / F8 跳到差异单元格。更多操作里可以只复制当前格。另存 XLSX 会写出各工作表的文字，不含原来的公式和格式。图片可用 Ctrl 加滚轮缩放，按住左键拖动，悬停查看颜色。",
            ),
            (
                "键盘操作",
                "Ctrl + N  回到主页　　Ctrl + T  新建文件夹比较　　Ctrl + Tab  切换标签　　Ctrl + W  关闭标签\nF5  重新比较　　F7 / F8  上一处 / 下一处差异　　Ctrl + F  查找　　Ctrl + S  保存　　Esc  关闭弹窗",
            ),
            (
                "关于 Bucolic",
                "免费开源，使用 GNU GPL 第 3 版许可。不会主动上传你的文件。远端操作只在你指定的连接之间进行。",
            ),
        ] {
            body = body.child(
                v().flex_shrink_0()
                    .p(px(18.))
                    .gap(px(8.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(p.line)
                    .bg(p.panel)
                    .child(strong(title, 15., p.text))
                    .child(text(desc, 14., p.muted).line_height(px(24.))),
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
        let name = field(&session.title, "例如 工作电脑与公司网盘", w, cx);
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
            self.message = Some("收藏名请用 80 个字以内的普通文字。地址不能带密码或查询参数。".into());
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
            self.message = Some(format!("未能保存收藏，{error:#}"));
            cx.notify();
            return;
        }
        *self.shared.settings.borrow_mut() = cfg;
        for tab in &self.tabs {
            if tab.read(cx).session(cx).same_setup(&session) {
                tab.update(cx, |s, cx| s.change_label(name.clone(), cx));
            }
        }
        self.message = Some(format!("已保存「{}」", session.label()));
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
            .gap(px(12.))
            .child(input("收藏名称", f, p))
            .child(text("名称留空时会使用文件或目录名。收藏只记录位置和规则。", 12.5, p.muted))
            .child(cut(session.paths[0].clone(), 13., p.blue))
            .child(cut(session.paths[1].clone(), 13., p.green));
        modal(
            540.,
            "收藏会话",
            p,
            body,
            h().gap(px(9.))
                .child(btn("cancel-name", "", "取消", Tone::Border, p).on_click(cx.listener(
                    |s, _, w, cx| {
                        s.editing_favorite = None;
                        s.focus.focus(w, cx);
                        cx.notify();
                    },
                )))
                .child(
                    btn("save-name", "star", "保存收藏", Tone::Primary, p)
                        .on_click(cx.listener(|s, _, w, cx| s.save_favorite(w, cx))),
                ),
        )
    }
}
