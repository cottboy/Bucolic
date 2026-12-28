use super::*;

impl Tab {
    pub(super) fn file_toolbar(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let f = &self.file;
        let narrow = w.viewport_size().width < px(1130.);
        let mut bar =
            h().gap(px(5.)).h(px(47.)).px(px(12.)).flex_shrink_0().border_b_1().border_color(p.line);
        if let Some(Data::Image(pic)) = f.data() {
            return self.picture_bar(bar, pic, p, narrow, cx);
        }
        if f.editing {
            if self.mode != Mode::Edit {
                bar = bar
                    .child(
                        btn("compare-again", "columns-2", "返回比较", Tone::Primary, p)
                            .on_click(cx.listener(|s, _, w, cx| s.recompare_text(w, cx))),
                    )
                    .child(
                        btn(
                            "link-scroll",
                            "link-2",
                            if narrow { "" } else { "联动滚动" },
                            if f.live.linked { Tone::On } else { Tone::Ghost },
                            p,
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.file.live.linked = !s.file.live.linked;
                            cx.notify();
                        })),
                    )
                    .child(
                        btn("edit-prev", "chevron-up", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.file_next(true, false, w, cx))),
                    )
                    .child(
                        btn("edit-next", "chevron-down", "", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.file_next(false, false, w, cx))),
                    )
                    .child(
                        btn("edit-left", "arrow-left", "向左", Tone::Border, p)
                            .on_click(cx.listener(|s, _, w, cx| s.take_side(Side::Right, w, cx))),
                    )
                    .child(
                        btn("edit-right", "arrow-right", "向右", Tone::Border, p)
                            .on_click(cx.listener(|s, _, w, cx| s.take_side(Side::Left, w, cx))),
                    );
            }
            bar = bar
                .child(
                    btn("wrap", "text-wrap", "自动换行", if f.wrap { Tone::On } else { Tone::Ghost }, p)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.file.wrap = !s.file.wrap;
                            for e in &s.file.editors {
                                e.update(cx, |e, cx| e.set_soft_wrap(s.file.wrap, w, cx));
                            }
                            cx.on_next_frame(w, |s, _, cx| s.mark_editors(cx));
                            cx.notify();
                        })),
                )
                .child(
                    btn("replace", "replace", "查找替换", Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.prepare_replace(w, cx))),
                )
                .child(flex());
        } else {
            bar = bar
                .child(chip("show-all", "全部", !f.only_diff, p).on_click(cx.listener(|s, _, _, cx| {
                    s.file.only_diff = false;
                    s.file.reset_rows();
                    cx.notify();
                })))
                .child(chip("show-diff", "仅差异", f.only_diff, p).on_click(cx.listener(|s, _, _, cx| {
                    s.file.only_diff = true;
                    s.file.reset_rows();
                    cx.notify();
                })))
                .child(sep(p))
                .child(
                    btn("prev", "chevron-up", if narrow { "" } else { "上一处" }, Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.file_next(true, false, w, cx))),
                )
                .child(
                    btn("next", "chevron-down", if narrow { "" } else { "下一处" }, Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.file_next(false, false, w, cx))),
                );
            if matches!(self.mode, Mode::Text | Mode::Hex | Mode::Table) {
                bar = bar
                    .child(sep(p))
                    .child(
                        btn(
                            "to-left",
                            "arrow-left",
                            if self.mode == Mode::Table { "向左整行" } else { "向左" },
                            Tone::Border,
                            p,
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.take_side(Side::Right, w, cx))),
                    )
                    .child(
                        btn(
                            "to-right",
                            "arrow-right",
                            if self.mode == Mode::Table { "向右整行" } else { "向右" },
                            Tone::Border,
                            p,
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.take_side(Side::Left, w, cx))),
                    )
                    .child(
                        btn("edit", "pencil", "编辑", Tone::Ghost, p)
                            .on_click(cx.listener(|s, _, w, cx| s.edit_current(w, cx))),
                    );
            }
            if self.mode == Mode::Table {
                bar = bar.child(
                    btn(
                        "table-options",
                        "sliders-horizontal",
                        if narrow { "" } else { "对齐规则" },
                        Tone::Ghost,
                        p,
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.table_options(w, cx))),
                );
            }
            bar = bar.child(flex()).child(
                div()
                    .w(px(if narrow { 135. } else { 180. }))
                    .child(Input::new(&self.search).prefix(icon("search", 14., p.muted)).cleanable(true)),
            );
        }
        if !matches!(self.file.data(), Some(Data::Properties(_))) {
            let save = match self.mode {
                Mode::Merge => "保存合并",
                Mode::Edit => "保存",
                _ if self.side == Side::Left => "保存左侧",
                _ => "保存右侧",
            };
            bar = bar.child(
                btn("save", "save", save, Tone::Border, p)
                    .on_click(cx.listener(|s, _, w, cx| s.save_current(false, w, cx))),
            );
        } else {
            bar = bar.child(
                btn("report", "file-text", "导出报告", Tone::Border, p)
                    .on_click(cx.listener(|s, _, w, cx| s.export_report(w, cx))),
            );
        }
        bar.child(
            btn("file-tools", "ellipsis", if narrow { "" } else { "更多" }, Tone::Ghost, p)
                .on_click(cx.listener(|s, _, _, cx| s.show(Dialog::FileTools, cx))),
        )
    }

    pub(super) fn file_columns(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut header = h().h(px(35.)).bg(p.subtle).border_b_1().border_color(p.line).flex_shrink_0();
        let f = &self.file;
        if matches!(f.data(), Some(Data::Properties(_))) {
            header = header.child(strong("比较项目", 12.5, p.muted).w(px(232.)).pl(px(16.)).flex_shrink_0());
        }
        for side in Side::BOTH {
            let i = side.index();
            let color = if i == 0 { p.blue } else { p.green };
            let tag = match f.data() {
                Some(Data::Text(t)) => format!(
                    "{}    {}    {} 行",
                    t.docs[i].codec.label(),
                    t.docs[i].eol_label(),
                    t.docs[i].count()
                ),
                Some(Data::Hex(bytes)) => format!("{} 字节", bytes.bytes[i].len()),
                Some(Data::Table(t)) => {
                    format!("{}   ·   {} 行", t.sheet(side).name, t.sheet(side).rows.len())
                }
                _ => String::new(),
            };
            let mut cell = h()
                .flex_1()
                .h_full()
                .gap(px(10.))
                .px(px(12.))
                .when(i == 1 || matches!(f.data(), Some(Data::Properties(_))), |b| {
                    b.border_l_1().border_color(p.line)
                })
                .child(strong(side.label(), 12., color))
                .child(cut(tag, 12., p.muted))
                .when(f.dirty[i], |b| b.child(text("未保存", 12., p.amber)));
            if let Some(Data::Table(t)) = f.data() {
                cell = cell.child(flex());
                if t.books[i].sheets.len() > 1 {
                    cell = cell.child(
                        btn(("sheet", i), "sheet", "换工作表", Tone::Ghost, p)
                            .h(px(26.))
                            .on_click(cx.listener(move |s, _, _, cx| s.change_sheet(side, cx))),
                    );
                }
                cell = cell
                    .child(btn(("col-prev", i), "chevron-left", "", Tone::Ghost, p).h(px(26.)).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.file.set_column(s.file.col.saturating_sub(1), w, cx);
                            cx.notify();
                        }),
                    ))
                    .child(text(
                        format!("{} / {} 列", (f.col + 1).min(t.columns.len()), t.columns.len()),
                        12.,
                        p.muted,
                    ))
                    .child(btn(("col-next", i), "chevron-right", "", Tone::Ghost, p).h(px(26.)).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.file.set_column(s.file.col + 1, w, cx);
                            cx.notify();
                        }),
                    ));
            }
            header = header.child(cell);
        }
        header
    }

    pub(super) fn file_line(
        &self,
        pos: usize,
        p: Palette,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let f = &self.file;
        let i = f.rows[pos];
        let selected = f.cursor == Some(i);
        let changed = f.changed(i);
        let marked = f.marked.contains(&i);
        let size = self.shared.settings.borrow().font_size as f32;
        let mut line = h()
            .id(("line", i))
            .h(px((size + 13.).max(27.)))
            .w_full()
            .bg(if selected { p.active } else { p.panel })
            .when(marked, |b| b.border_l_2().border_color(p.amber))
            .when(selected, |b| b.border_y_1().border_color(p.accent))
            .hover(move |s| s.bg(if selected { p.active } else { p.subtle }));
        if let Some(Data::Properties(props)) = f.data() {
            line = line.child(
                cut(props[i].key.clone(), 13., if changed { p.amber } else { p.muted })
                    .pl(px(15.))
                    .w(px(232.))
                    .flex_shrink_0(),
            );
        }
        let mut values = Default::default();
        let mut ranges = Default::default();
        if let Some(Data::Text(t)) = f.data() {
            values = Side::BOTH.map(|side| {
                let index = side.index();
                let s = t.diff.rows[i].lines[index].map(|n| t.docs[index].line(n)).unwrap_or_default();
                s.chars().skip(f.col).take(1200).collect::<String>().replace('\t', "    ")
            });
            if changed {
                ranges = text::inline(&values[0], &values[1]);
            }
        }
        for side in Side::BOTH {
            let n = side.index();
            let (fg, bg, emphasis) = if n == 0 {
                (p.red, p.red_bg, if p.dark { rgb(0x73363e) } else { rgb(0xffc9c5) })
            } else {
                (p.green, p.green_bg, if p.dark { rgb(0x1a5f43) } else { rgb(0xa9ecc6) })
            };
            let mut cell = h()
                .id(if n == 0 { "file-left" } else { "file-right" })
                .flex_1()
                .h_full()
                .overflow_hidden()
                .cursor_pointer()
                .when(n == 1 || matches!(f.data(), Some(Data::Properties(_))), |b| {
                    b.border_l_1().border_color(p.line)
                })
                .when(changed && !selected && !matches!(f.data(), Some(Data::Table(_))), |b| b.bg(bg))
                .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                    s.side = side;
                    s.file.cursor = Some(i);
                    s.focus.focus(w, cx);
                    if e.click_count() >= 2 {
                        s.edit_current(w, cx);
                    }
                    cx.notify();
                }));
            let number = |value: String| {
                h().h_full()
                    .w(px(52.))
                    .flex_shrink_0()
                    .pr(px(10.))
                    .justify_end()
                    .border_r_1()
                    .border_color(p.line)
                    .child(text(value, 12.5, if changed { fg } else { p.faint }).font_family(mono()))
            };
            match f.data() {
                Some(Data::Text(t)) => {
                    let r = &t.diff.rows[i];
                    let source = r.lines[n];
                    let highlights: Vec<_> = ranges[n]
                        .iter()
                        .cloned()
                        .map(|span| {
                            (
                                span,
                                HighlightStyle {
                                    background_color: Some(emphasis.into()),
                                    color: Some(p.text),
                                    ..Default::default()
                                },
                            )
                        })
                        .collect();
                    let styled = StyledText::new(values[n].clone()).with_highlights(highlights);
                    cell = cell
                        .child(number(source.map_or(String::new(), |a| (a + 1).to_string())))
                        .when(source.is_none(), |b| b.bg(p.subtle))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .px(px(10.))
                                .text_size(px(size))
                                .font_family(mono())
                                .text_color(if r.ignored { p.faint } else { p.text })
                                .child(styled),
                        );
                    if self.mode == Mode::Merge
                        && n == 0
                        && let Some(h) = r.hunk
                        && t.base.is_none()
                        && t.diff.hunks[h].rows.start == i
                    {
                        let name = match f.choices[h] {
                            Choice::Left => "左",
                            Choice::Right => "右",
                            Choice::Both => "合",
                            Choice::Skip => "略",
                        };
                        cell = cell.child(strong(name, 11., p.accent).px(px(5.)));
                    }
                }
                Some(Data::Hex(hex)) => {
                    let row = hex.row(side, i);
                    let other = hex.row(side.other(), i);
                    let marks = row.iter().enumerate().filter_map(|(k, v)| {
                        (other.get(k) != Some(v)).then_some((
                            3 * k..3 * k + 2,
                            HighlightStyle { background_color: Some(emphasis.into()), ..Default::default() },
                        ))
                    });
                    let ascii: String = row
                        .iter()
                        .map(|b| if b.is_ascii_graphic() || *b == b' ' { *b as char } else { '·' })
                        .collect();
                    let font = if w.viewport_size().width < px(1125.) { 12.5 } else { 14. };
                    cell = cell
                        .child(
                            text(format!("{:08X}", 16 * i), 12., p.faint)
                                .font_family(mono())
                                .px(px(8.))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .font_family(mono())
                                .text_size(px(font))
                                .whitespace_nowrap()
                                .child(StyledText::new(hex_text(row)).with_highlights(marks)),
                        )
                        .when(w.viewport_size().width >= px(1270.), |c| {
                            c.child(flex()).child(text(ascii, 13., p.muted).font_family(mono()).pr(px(10.)))
                        });
                }
                Some(Data::Table(t)) => {
                    let r = &t.rows[i];
                    let visible = if w.viewport_size().width < px(1100.) { 3 } else { 4 };
                    let start = (f.col / visible) * visible;
                    cell = cell.child(number(r.indices[n].map_or(String::new(), |a| (a + 1).to_string())));
                    for col in start..(start + visible).min(t.columns.len()) {
                        let diff = r.changed.contains(&col);
                        let ignored = t.ignored.contains(&col);
                        let val = t.cell(side, i, col);
                        cell = cell.child(
                            h().id(("cell", col))
                                .flex_1()
                                .h_full()
                                .px(px(7.))
                                .border_r_1()
                                .border_color(p.line)
                                .when(diff, |s| s.bg(bg))
                                .when(selected && col == f.col, |s| {
                                    s.bg(p.active).border_1().border_color(if side == self.side {
                                        p.accent
                                    } else {
                                        p.faint
                                    })
                                })
                                .child(cut(
                                    val.unwrap_or("—").to_owned(),
                                    size - 1.,
                                    if ignored {
                                        p.faint
                                    } else if diff {
                                        fg
                                    } else {
                                        p.text
                                    },
                                ))
                                .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                                    cx.stop_propagation();
                                    s.side = side;
                                    s.file.set_column(col, w, cx);
                                    s.file.cursor = Some(i);
                                    s.focus.focus(w, cx);
                                    if e.click_count() >= 2 {
                                        s.edit_current(w, cx);
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                }
                Some(Data::Properties(props)) => {
                    cell = cell.child(
                        cut(
                            props[i].values[n].as_deref().unwrap_or("—").to_string(),
                            size - 1.,
                            if changed { fg } else { p.text },
                        )
                        .px(px(10.)),
                    );
                }
                _ => {}
            }
            line = line.child(cell);
        }
        line
    }

    pub(super) fn output_view(&self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let three = self.file.pair().is_some_and(|t| t.base.is_some());
        let label = if three {
            format!("合并结果  ·  {} 处冲突", self.file.conflicts)
        } else {
            "合并结果".into()
        };
        let mut bar = h()
            .px(px(12.))
            .h(px(41.))
            .bg(p.subtle)
            .gap(px(6.))
            .flex_shrink_0()
            .child(strong(label, 13., p.text))
            .child(text(if three { "处理首处冲突" } else { "处理所选差异" }, 12., p.muted));
        for (i, (name, choice)) in [
            ("取左侧", Choice::Left),
            ("取右侧", Choice::Right),
            ("两边都取", Choice::Both),
            ("都不取", Choice::Skip),
        ]
        .into_iter()
        .enumerate()
        {
            bar = bar.child(
                btn(("choose", i), "", name, Tone::Border, p)
                    .h(px(27.))
                    .on_click(cx.listener(move |s, _, w, cx| s.merge_choice(choice, w, cx))),
            );
        }
        bar =
            bar.child(flex()).child(btn("reset-output", "rotate-ccw", "重置结果", Tone::Ghost, p).on_click(
                cx.listener(|s, _, w, cx| {
                    if let Some(original) = s.file.original_merge.clone() {
                        s.confirm(
                            "重置合并结果",
                            "将还原最初的合并结果，当前修改会丢失。确认继续吗？",
                            "重置结果",
                            w,
                            cx,
                            move |s, w, cx| {
                                s.file.conflicts =
                                    original.lines().filter(|l| l.starts_with("<<<<<<< ")).count();
                                s.file.set_editor(2, original, w, cx);
                                s.file.dirty[2] = true;
                                s.file.choices.fill(Choice::Left);
                                cx.notify();
                                cx.emit(TabEvent::Refresh);
                            },
                        );
                    }
                }),
            ));
        if self.merge_link.is_some() {
            bar = bar.child(
                btn("apply-folder-merge", "folder-check", "交回文件夹合并", Tone::Primary, p)
                    .h(px(28.))
                    .on_click(cx.listener(|s, _, _, cx| s.return_merge(cx))),
            );
        }
        v().h((w.viewport_size().height * 0.31).max(px(155.)))
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.line)
            .child(bar)
            .child(
                v().flex_1().child(
                    Editor::new(&self.file.editors[2])
                        .h(relative(1.))
                        .bordered(false)
                        .readonly(self.working() || self.modal.is_some() || self.confirm.is_some()),
                ),
            )
    }
}

impl Tab {
    fn picture_bar(
        &self,
        mut bar: Div,
        pic: &Pictures,
        p: Palette,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        for (i, (title, view)) in
            [("并排", View::Pair), ("差异", View::Difference), ("叠加", View::Blend), ("划分", View::Wipe)]
                .into_iter()
                .enumerate()
        {
            bar = bar.child(chip(("pic-view", i), title, view == pic.mode, p).on_click(cx.listener(
                move |s, _, w, cx| {
                    s.picture_change(
                        move |pic| {
                            pic.mode = view;
                            pic.process()
                        },
                        w,
                        cx,
                    )
                },
            )));
        }
        let alpha = matches!(pic.mode, View::Blend | View::Wipe);
        bar = bar.child(sep(p));
        for (i, sign) in [-1, 1].into_iter().enumerate() {
            if i == 1 {
                bar = bar.child(text(
                    if alpha {
                        format!("比例 {}%", pic.alpha)
                    } else {
                        format!("容差 {}", pic.tolerance)
                    },
                    13.,
                    p.muted,
                ));
            }
            bar = bar.child(
                btn(("tolerance", i), if sign < 0 { "minus" } else { "plus" }, "", Tone::Border, p)
                    .h(px(27.))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.picture_change(
                            move |pic| {
                                if alpha {
                                    pic.alpha = (pic.alpha as i32 + sign * 10).clamp(0, 100) as u8;
                                } else {
                                    pic.tolerance = (pic.tolerance as i32 + sign * 5).clamp(0, 255) as u8;
                                }
                                pic.process()
                            },
                            w,
                            cx,
                        )
                    })),
            );
        }
        bar = bar
            .child(sep(p))
            .child(btn("zoom-out", "zoom-out", "", Tone::Ghost, p).on_click(cx.listener(|s, _, _, cx| {
                s.file.zoom = if s.file.zoom == 0. { 0.5 } else { (s.file.zoom / 1.5).max(0.05) };
                cx.notify();
            })))
            .child(
                btn(
                    "fit",
                    "",
                    if self.file.zoom == 0. {
                        "适应".to_owned()
                    } else {
                        format!("{}%", (self.file.zoom * 100.) as u32)
                    },
                    Tone::Border,
                    p,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.file.zoom = if s.file.zoom == 0. { 1. } else { 0. };
                    cx.notify();
                })),
            )
            .child(btn("zoom-plus", "zoom-in", "", Tone::Ghost, p).on_click(cx.listener(|s, _, _, cx| {
                s.file.zoom = if s.file.zoom == 0. { 1. } else { (s.file.zoom * 1.5).min(16.) };
                cx.notify();
            })))
            .child(flex());
        for (i, (ico, transform)) in [
            ("rotate-cw", Transform::Rotate),
            ("flip-horizontal-2", Transform::FlipX),
            ("flip-vertical-2", Transform::FlipY),
            ("maximize", Transform::Match),
        ]
        .into_iter()
        .enumerate()
        {
            bar = bar.child(btn(("transform", i), ico, "", Tone::Ghost, p).on_click(cx.listener(
                move |s, _, w, cx| {
                    let side = s.side;
                    s.picture_change(move |pic| pic.transform(side, transform), w, cx);
                },
            )));
        }
        bar.child(
            btn("save-png", "download", if narrow { "" } else { "导出图片" }, Tone::Border, p)
                .on_click(cx.listener(|s, _, w, cx| s.save_current(true, w, cx))),
        )
        .child(
            btn("tools", "ellipsis", "", Tone::Ghost, p)
                .on_click(cx.listener(|s, _, _, cx| s.show(Dialog::FileTools, cx))),
        )
    }
}
