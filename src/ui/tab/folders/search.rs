use super::*;
use bucolic::compare::search::{Found, Query};

pub(in crate::ui::tab) struct FindForm {
    term: Field,
    case: bool,
    regex: bool,
    side: Option<Side>,
    warning: String,
}

impl Tab {
    pub(in crate::ui::tab) fn find_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if !self.can_start(cx) {
            return;
        }
        if self.stale(cx) || self.folders.cmp.is_none() {
            self.fail("请先比较两个文件夹", cx);
            return;
        }
        let term = field("", "输入要查找的文字", w, cx);
        cx.subscribe_in(&term, w, |s, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                s.search_content(w, cx);
            }
        })
        .detach();
        term.update(cx, |f, cx| f.focus(w, cx));
        self.show(
            Dialog::Find(FindForm { term, case: false, regex: false, side: None, warning: String::new() }),
            cx,
        );
    }
    fn search_content(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Find(f)) = &mut self.modal else {
            return;
        };
        let query = match Query::new(&value(&f.term, cx), f.regex, f.case, f.side) {
            Ok(q) => q,
            Err(e) => {
                f.warning = format!("{e:#}");
                cx.notify();
                return;
            }
        };
        let Some(cmp) = self.folders.cmp.clone() else {
            return;
        };
        let scope = self.folders.scope();
        let expand = !self.folders.filtered();
        if scope.is_empty() && !expand {
            f.warning = "当前筛选下没有可搜索的项目".into();
            cx.notify();
            return;
        }
        self.dismiss(w, cx);
        self.run_task(
            Work::Read,
            "正在查找文件内容",
            w,
            cx,
            move |_, cfg, job| workers(cfg.workers)?.install(|| cmp.search(&scope, expand, &query, &job)),
            |s, found, _, cx| {
                s.info(found.summary(), cx);
                s.show(Dialog::Found(Arc::new(found)), cx);
            },
        );
    }

    pub(in crate::ui::tab) fn find_dialog(
        &self,
        f: &FindForm,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let scope = if !self.folders.selected.is_empty() {
            "搜索所选项目"
        } else if self.folders.filtered() {
            "搜索当前筛选结果"
        } else {
            "搜索全部文件"
        };
        let mut sides = h().gap(px(9.));
        for (i, side) in [None, Some(Side::Left), Some(Side::Right)].into_iter().enumerate() {
            sides = sides.child(
                chip(("find-side", i), side.map_or("两侧", Side::label), side == f.side, p).on_click(
                    cx.listener(move |s, _, _, cx| {
                        if let Some(Dialog::Find(f)) = &mut s.modal {
                            f.side = side;
                            cx.notify();
                        }
                    }),
                ),
            );
        }
        let body = v()
            .gap(px(12.))
            .child(input(scope, &f.term, p))
            .child(sides)
            .child(
                h().gap(px(14.))
                    .child(check("find-case", "区分大小写", f.case, p).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(Dialog::Find(f)) = &mut s.modal {
                                f.case = !f.case;
                                cx.notify();
                            }
                        },
                    )))
                    .child(check("find-expr", "使用正则表达式", f.regex, p).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(Dialog::Find(f)) = &mut s.modal {
                                f.regex = !f.regex;
                                cx.notify();
                            }
                        },
                    ))),
            )
            .child(text("只查找 16 MB 以内的文本文件。搜索远端会读取文件内容并产生流量。", 12.5, p.muted))
            .when(!f.warning.is_empty(), |b| b.child(text(f.warning.clone(), 13., p.red)));
        modal(
            540.,
            "查找文件内容",
            p,
            body,
            h().gap(px(8.)).child(self.cancel("取消", p, cx)).child(
                btn("do-find", "search", "查找", Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.search_content(w, cx))),
            ),
        )
    }

    fn open_hit(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Found(found)) = &self.modal else {
            return;
        };
        let Some(cmp) = &self.folders.cmp else {
            return;
        };
        let Some(hit) = found.hits.get(index) else {
            return;
        };
        let row = &cmp.rows[hit.row];
        let paths = Side::BOTH.map(|s| {
            row.item(s)
                .filter(|v| v.stamp.file())
                .map_or_else(String::new, |it| cmp.stores[s.index()].path(&it.path))
        });
        let (mode, paths, side) = if paths.iter().any(|v| v.is_empty()) {
            (Mode::Edit, [paths[hit.side.index()].clone(), String::new()], Side::Left)
        } else {
            (Mode::Text, paths, hit.side)
        };
        let mut options = self.options.clone();
        options.text.pretty = false;
        let session = Session { mode, paths, options, ..Default::default() };
        let (line, col) = (hit.line, hit.column);
        self.dismiss(w, cx);
        cx.emit(TabEvent::OpenText(session, side, line, col));
    }

    pub(in crate::ui::tab) fn found_dialog(
        &self,
        data: &Arc<Found>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let list_data = data.clone();
        let list = uniform_list(
            "hits",
            data.hits.len() + data.problems.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let line = v()
                            .id(("hit", i))
                            .gap(px(3.))
                            .h(px(56.))
                            .px(px(10.))
                            .justify_center()
                            .border_b_1()
                            .border_color(p.line);
                        if let Some(hit) = list_data.hits.get(i) {
                            let path = s
                                .folders
                                .cmp
                                .as_ref()
                                .and_then(|c| c.rows[hit.row].item(hit.side))
                                .map_or("", |it| &it.path);
                            line.cursor_pointer()
                                .hover(move |b| b.bg(p.hover))
                                .child(cut(
                                    format!("{}  ·  第 {} 行    {}", hit.side, hit.line + 1, path),
                                    13.,
                                    p.accent,
                                ))
                                .child(cut(hit.preview.clone(), 12.5, p.text).font_family(mono()))
                                .on_click(cx.listener(move |s, _, w, cx| s.open_hit(i, w, cx)))
                        } else {
                            line.child(cut(list_data.problems[i - list_data.hits.len()].clone(), 13., p.red))
                        }
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.preview_scroll)
        .size_full();
        let body = v()
            .gap(px(11.))
            .flex_shrink_0()
            .child(strong(data.summary(), 14., p.text))
            .child(text(
                "点击结果跳到首次匹配的位置。选择全部匹配项后，可在比较窗口批量操作。",
                12.5,
                p.muted,
            ))
            .child(
                v().relative()
                    .h(px(315.))
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(6.))
                    .child(list)
                    .child(self.preview_motion.list(&self.preview_scroll, cx))
                    .child(Scrollbar::vertical(&self.preview_scroll)),
            );
        let mut footer = h().gap(px(8.)).child(self.cancel("关闭", p, cx));
        if !data.hits.is_empty() {
            footer = footer.child(
                btn("select-found", "list-checks", "选中全部匹配项", Tone::Primary, p).on_click(cx.listener(
                    |s, _, w, cx| {
                        if let Some(Dialog::Found(results)) = &s.modal {
                            let matches: BTreeSet<_> = results.hits.iter().map(|hit| hit.row).collect();
                            s.folders.reveal(matches.iter().copied());
                            s.folders.selected = matches;
                            s.folders.cursor =
                                s.folders.visible.iter().position(|i| s.folders.selected.contains(i));
                            s.folders.anchor = s.folders.cursor;
                            if let Some(i) = s.folders.cursor {
                                s.scroll.scroll_to_item(i, ScrollStrategy::Center);
                            }
                        }
                        s.dismiss(w, cx);
                        cx.notify();
                    },
                )),
            );
        }
        modal(760., "内容搜索结果", p, body, footer)
    }

    pub(super) fn pair_selection(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        let mut rows = self.folders.selected.iter().copied();
        if let (Some(a), Some(b), None) = (rows.next(), rows.next(), rows.next()) {
            let Some(cmp) = &self.folders.cmp else {
                return;
            };
            let (i, j) = if cmp.rows[a].items[0].is_some() && cmp.rows[b].items[1].is_some() {
                (a, b)
            } else {
                (b, a)
            };
            self.open_names([i, j], w, cx);
        } else {
            self.fail("请按住 Ctrl 选中两行，一行取左侧，另一行取右侧", cx);
        }
    }

    fn open_names(&mut self, indices: [usize; 2], w: &mut Window, cx: &mut Context<Self>) {
        let Some(cmp) = &self.folders.cmp else {
            return;
        };
        let [Some(l), Some(r)] = [0, 1].map(|i| cmp.rows.get(indices[i])?.items[i].as_ref()) else {
            self.dismiss(w, cx);
            self.fail("需要左右两侧各有一个可打开的项目", cx);
            return;
        };
        if l.stamp.kind != r.stamp.kind || l.stamp.kind == Kind::Link {
            self.dismiss(w, cx);
            self.fail("请选择两个文件或两个文件夹", cx);
            return;
        }
        let mode = if l.stamp.is_dir() { Mode::Folders } else { Mode::for_path(&l.path) };
        let paths = [cmp.stores[0].path(&l.path), cmp.stores[1].path(&r.path)];
        self.dismiss(w, cx);
        cx.emit(TabEvent::Open(Session { mode, paths, options: self.options.clone(), ..Default::default() }));
    }

    pub(super) fn show_moved(&mut self, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        let Some(cmp) = &self.folders.cmp else {
            return;
        };
        let (pairs, multiple) = cmp.moved_names();
        self.show(Dialog::Moved(Arc::new(pairs), multiple), cx);
    }

    pub(in crate::ui::tab) fn moved_dialog(
        &self,
        pairs: &Arc<Vec<[usize; 2]>>,
        multiple: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let data = pairs.clone();
        let list = uniform_list(
            "moved",
            pairs.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let indices = data[i];
                        let mut row = h()
                            .id(("moved-item", i))
                            .w_full()
                            .h(px(38.))
                            .gap(px(10.))
                            .border_b_1()
                            .border_color(p.line)
                            .cursor_pointer()
                            .hover(move |h| h.bg(p.hover));
                        if let Some(cmp) = &s.folders.cmp {
                            row = row
                                .child(cut(cmp.rows[indices[0]].path.clone(), 13., p.blue).flex_1())
                                .child(icon("arrow-right", 14., p.muted))
                                .child(cut(cmp.rows[indices[1]].path.clone(), 13., p.green).flex_1());
                        }
                        row.on_click(cx.listener(move |s, _, w, cx| s.open_names(indices, w, cx)))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.preview_scroll)
        .size_full();
        let body = v()
            .gap(px(10.))
            .flex_shrink_0()
            .child(strong(
                format!("发现 {} 对同名文件，{} 组有多个候选项", pairs.len(), multiple),
                14.,
                p.text,
            ))
            .child(text(
                "只检查两侧独有的文件。点击一对路径打开比较，有多份时可按 Ctrl 选中两行后手动比较。",
                12.5,
                p.muted,
            ))
            .when(!pairs.is_empty(), |b| {
                b.child(
                    v().relative()
                        .h(px(285.))
                        .child(list)
                        .child(self.preview_motion.list(&self.preview_scroll, cx))
                        .child(Scrollbar::vertical(&self.preview_scroll)),
                )
            });
        modal(754., "跨目录查找同名文件", p, body, self.cancel("关闭", p, cx))
    }
}
