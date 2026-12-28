use super::*;

use anyhow::{Context as _, bail, ensure};

impl Tab {
    pub(in crate::ui::tab) fn paste_text(&mut self, side: Side, w: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = cx.read_from_clipboard().and_then(|v| v.text()) else {
            self.fail("剪贴板中没有文字", cx);
            return;
        };
        if content.len() as u64 > text::MAX_TEXT {
            self.fail("剪贴板内容过长", cx);
            return;
        }
        if self.file.dirty[side.index()] {
            self.confirm(
                "替换当前文字",
                "将整侧内容换成剪贴板文字，确认继续吗？",
                "替换",
                w,
                cx,
                move |s, w, cx| s.use_clipboard(side, content, w, cx),
            );
            return;
        }
        self.use_clipboard(side, content, w, cx);
    }
    fn use_clipboard(&mut self, side: Side, content: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.file.loaded.is_none() {
            let docs = [Document::new(""), Document::new("")];
            let pair = TextPair { docs, diff: Default::default(), base: None };
            self.install(
                Loaded { sources: Default::default(), data: Data::Text(pair), mode: self.mode },
                w,
                cx,
            );
        }
        self.side = side;
        self.file.set_editor(side.index(), content, w, cx);
        self.file.dirty[side.index()] = true;
        self.recompare_text(w, cx);
    }

    pub(in crate::ui::tab) fn edit_current(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let side = self.side;
        let idx = self.file.cursor.unwrap_or(0);
        match self.file.data() {
            Some(Data::Text(t)) => {
                let pos = t.diff.rows.get(idx).and_then(|r| r.lines[side.index()]).unwrap_or(0);
                if self.mode == Mode::Merge && self.single.is_none() {
                    self.file.editors[2].update(cx, |e, cx| e.focus(w, cx));
                    return;
                }
                self.file.editing = true;
                self.file.live.master = side.index();
                self.file.live.cursor = [None, None];
                self.file.live.width = w.viewport_size().width;
                self.mark_editors(cx);
                if self.file.wrap {
                    cx.on_next_frame(w, |s, _, cx| s.mark_editors(cx));
                }
                self.file.editors[side.index()].update(cx, |e, cx| {
                    e.set_cursor_position(gpui::component::input::Position::new(pos as u32, 0), w, cx);
                    e.focus(w, cx);
                });
                cx.notify();
            }
            Some(Data::Table(t)) => {
                let col = self.file.col;
                let f = field(t.cell(side, idx, col).unwrap_or(""), "输入单元格内容", w, cx);
                f.update(cx, |f, cx| f.focus(w, cx));
                self.show(Dialog::EditData(EditData::Cell(side, idx, col, f)), cx);
            }
            Some(Data::Properties(props)) => {
                if let Some(row) = props.get(idx) {
                    self.show(
                        Dialog::Details(
                            row.key.clone(),
                            Side::BOTH
                                .map(|s| {
                                    format!(
                                        "{}    {}",
                                        s,
                                        row.values[s.index()].as_deref().unwrap_or("未找到")
                                    )
                                })
                                .to_vec(),
                        ),
                        cx,
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn merge_choice(&mut self, choice: Choice, w: &mut Window, cx: &mut Context<Self>) {
        let current = self.file.editor_text(2, cx);
        let hunk = self.file.hunk();
        if self.file.pair().is_some_and(|t| t.base.is_some()) {
            match text::resolve_conflicts(&current, choice, 1) {
                Ok(next) => {
                    self.file.conflicts = next.lines().filter(|s| s.starts_with("<<<<<<< ")).count();
                    self.file.editors[2].update(cx, |e, cx| e.replace_all(next, w, cx));
                    self.file.dirty[2] = true;
                    self.info(format!("还剩 {} 处冲突", self.file.conflicts), cx);
                }
                Err(e) => self.fail(e.to_string(), cx),
            }
            return;
        }
        let Some(i) = hunk else {
            self.fail("请先选中一处差异", cx);
            return;
        };
        let old = self.file.pair().unwrap().diff.combine(&self.file.pair().unwrap().docs, &self.file.choices);
        if text::normalize_eol(&old, "\n") != text::normalize_eol(&current, "\n") {
            self.confirm(
                "重新组合输出",
                "输出区有手动修改。重新组合将替换手动修改，仍要继续吗？",
                "重新组合",
                w,
                cx,
                move |s, w, cx| s.combine_choices(i, choice, w, cx),
            );
            return;
        }
        self.combine_choices(i, choice, w, cx);
    }
    fn combine_choices(&mut self, i: usize, choice: Choice, w: &mut Window, cx: &mut Context<Self>) {
        self.file.choices[i] = choice;
        let pair = self.file.pair().unwrap();
        let merged = pair.diff.combine(&pair.docs, &self.file.choices);
        self.file.editors[2].update(cx, |e, cx| e.replace_all(merged, w, cx));
        self.file.dirty[2] = true;
        self.info(format!("已更新第 {} 处差异的合并结果", i + 1), cx);
    }

    pub(in crate::ui::tab) fn take_side(&mut self, from: Side, w: &mut Window, cx: &mut Context<Self>) {
        if self.single.is_some() {
            return;
        }
        if matches!(self.file.data(), Some(Data::Hex(_))) {
            self.hex_copy_side(from, cx);
            return;
        }
        if self.file.live.pending {
            self.info("正在核对刚刚的修改，请稍候", cx);
            return;
        }
        if self.mode == Mode::Merge && self.single.is_none() {
            self.merge_choice(if from == Side::Left { Choice::Left } else { Choice::Right }, w, cx);
            return;
        }
        let Some(i) = self.file.cursor else {
            self.fail("先选择一行差异", cx);
            return;
        };
        let dest = from.other();
        let Some(loaded) = &mut self.file.loaded else { return };
        match &mut loaded.data {
            Data::Text(t) => {
                let Some(hunk) = t.diff.rows.get(i).and_then(|r| r.hunk) else {
                    self.fail("所选行没有差异", cx);
                    return;
                };
                match t.diff.take(&t.docs, hunk, from) {
                    Ok(doc) => {
                        self.file.editors[dest.index()]
                            .update(cx, |e, cx| e.replace_all(doc.text.to_string(), w, cx));
                        self.file.dirty[dest.index()] = true;
                        self.side = dest;
                        if !self.file.editing {
                            self.recompare_text(w, cx);
                        }
                    }
                    Err(e) => self.fail(e.to_string(), cx),
                }
                return;
            }
            Data::Table(t) => {
                if let Err(e) = t.copy_row(from, i) {
                    self.fail(e.to_string(), cx);
                    return;
                }
            }
            _ => return,
        }
        self.file.dirty[dest.index()] = true;
        self.side = dest;
        self.file.reset_rows();
        self.file.cursor = Some(i);
        self.info(format!("已复制到{dest}，保存后写入文件"), cx);
        cx.emit(TabEvent::Refresh);
    }

    pub(super) fn data_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        let Some(loaded) = &mut self.file.loaded else {
            return;
        };
        let result = match &mut loaded.data {
            Data::Table(t) => t.history(redo),
            Data::Hex(_) => {
                self.hex_history(redo, cx);
                return;
            }
            _ => return,
        };
        match result {
            Ok(side) => {
                self.side = side;
                self.file.dirty[side.index()] = true;
                let previous = self.file.cursor;
                self.file.reset_rows();
                self.file.cursor = previous.filter(|row| self.file.rows.binary_search(row).is_ok());
                self.info(if redo { "已重做" } else { "已撤销" }, cx);
                cx.emit(TabEvent::Refresh);
            }
            Err(e) => self.fail(e.to_string(), cx),
        }
    }

    pub(super) fn copy_cell(&mut self, from: Side, cx: &mut Context<Self>) {
        if self.single.is_some() {
            return;
        }
        let Some(row) = self.file.cursor else {
            self.fail("请先选中一个单元格", cx);
            return;
        };
        let col = self.file.col;
        let Some(Loaded { data: Data::Table(grid), .. }) = &mut self.file.loaded else {
            return;
        };
        let Some(value) = grid.cell(from, row, col).map(str::to_owned) else {
            self.fail("这一侧没有对应的数据", cx);
            return;
        };
        if let Err(e) = grid.set_cell(from.other(), row, col, value) {
            self.fail(e.to_string(), cx);
            return;
        }
        self.file.dirty[from.other().index()] = true;
        self.side = from.other();
        self.file.reset_rows();
        if self.file.rows.binary_search(&row).is_ok() {
            self.file.cursor = Some(row);
        }
        self.info(format!("已复制单元格到{}，保存后生效", from.other()), cx);
        cx.emit(TabEvent::Refresh);
    }

    fn file_bytes(&self, index: usize, cx: &App) -> Result<Vec<u8>> {
        let loaded = self.file.loaded.as_ref().context("请先打开文件")?;
        match &loaded.data {
            Data::Text(t) => {
                let doc = &t.docs[if index == 2 { 0 } else { index }];
                let value = self.file.editor_text(index, cx);
                if index == 2 {
                    ensure!(
                        !value.lines().any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ")),
                        "合并区仍有未解决的冲突，请先处理标记行"
                    );
                }
                if !self.file.dirty[index] && index < 2 {
                    return doc.encoded();
                }
                doc.codec.encode(&text::normalize_eol(&value, doc.eol))
            }
            Data::Hex(h) => Ok(h.bytes[index].as_ref().clone()),
            Data::Table(t) => t.export(Side::BOTH[index], t.books[index].delimiter),
            Data::Image(p) => p.png(),
            _ => bail!("这里可以导出报告"),
        }
    }

    pub(in crate::ui::tab) fn save_current(&mut self, save_as: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        let Some(loaded) = &self.file.loaded else { return };
        if self.hex_pending() {
            self.fail("请输完当前字节的第二位，或按 Esc 取消这一位", cx);
            return;
        }
        if matches!(loaded.data, Data::Properties(_)) {
            self.export_report(w, cx);
            return;
        }
        let index = if self.mode == Mode::Merge && self.single.is_none() {
            2
        } else if self.mode == Mode::Edit {
            0
        } else {
            self.side.index()
        };
        let source = loaded.sources.get(index);
        let original = source.map(Source::path).unwrap_or_default();
        let converted =
            source.is_some_and(|s| s.converted || s.file.as_ref().is_some_and(|f| !f.store.writable()));
        let sheet = self.mode == Mode::Table;
        let image = self.mode == Mode::Image;
        let bytes = if sheet {
            vec![]
        } else {
            match self.file_bytes(index, cx) {
                Ok(d) => d,
                Err(e) => {
                    self.fail(format!("{e:#}"), cx);
                    return;
                }
            }
        };
        let path = if index == 2 { value(&self.output, cx).trim().to_owned() } else { original.clone() };
        let must_choose = save_as
            || path.is_empty()
            || converted
            || image
            || sheet && !matches!(extension(&original).as_str(), "csv" | "tsv");
        if must_choose {
            let default_name = if image {
                if self.single.is_some() { "图片.png" } else { "图片差异.png" }
            } else if sheet {
                match extension(&original).as_str() {
                    "csv" => "表格.csv",
                    "tsv" => "表格.tsv",
                    _ => "工作簿数据副本.xlsx",
                }
            } else if converted {
                "提取文字.txt"
            } else if !path.is_empty() {
                leaf(&path)
            } else if index == 2 {
                "合并结果.txt"
            } else if self.mode == Mode::Hex {
                "内容.bin"
            } else {
                "未命名.txt"
            };
            picker(
                rfd::AsyncFileDialog::new().set_title("另存为").set_file_name(default_name),
                Picker::Save,
                w,
                cx,
                move |s, dest, w, cx| {
                    s.prepare_save(dest.display().to_string(), bytes, index, w, cx);
                },
            );
            return;
        }
        self.prepare_save(path, bytes, index, w, cx);
    }

    fn prepare_save(
        &mut self,
        path: String,
        bytes: Vec<u8>,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(loaded) = &self.file.loaded else { return };
        let source = loaded.sources.get(index);
        let original = source.map(Source::path).unwrap_or_default();
        let converted =
            source.is_some_and(|s| s.converted || s.file.as_ref().is_some_and(|f| !f.store.writable()));
        let sheet = self.mode == Mode::Table;
        let image = self.mode == Mode::Image;
        let ext = extension(&path);
        if image && ext != "png" {
            self.fail("图片请使用 .png 文件名", cx);
            return;
        }
        let bytes = if let Data::Table(grid) = &loaded.data {
            let book = &grid.books[index];
            let result = match ext.as_str() {
                "xlsx" => book.xlsx(),
                "csv" | "tsv" if book.sheets.len() > 1 => {
                    self.fail("这份工作簿有多张表，请另存为 .xlsx 以保留所有表格", cx);
                    return;
                }
                "csv" | "tsv" => {
                    let delim = if ext == "tsv" {
                        b'\t'
                    } else if extension(&original) == "csv" {
                        book.delimiter
                    } else {
                        b','
                    };
                    grid.export(Side::BOTH[index], delim)
                }
                _ => {
                    self.fail("表格请另存为 .xlsx、.csv 或 .tsv", cx);
                    return;
                }
            };
            match result {
                Ok(v) => v,
                Err(e) => {
                    self.fail(format!("无法导出表格，{e:#}"), cx);
                    return;
                }
            }
        } else {
            bytes
        };
        let inputs = loaded.sources.clone();
        let protected = converted || image || index == 2 || sheet && ext == "xlsx";
        let original_base = self.loaded.as_ref().map(|v| v.base.clone()).unwrap_or_default();
        let expected = source.and_then(|s| s.stamp.clone());
        self.run(
            "正在检查保存位置",
            w,
            cx,
            move |hub, settings, _| {
                let target = hub.file(&path, &settings)?;
                let same = index < 2 && inputs[index].file.as_ref().is_some_and(|f| f.same_as(&target));
                if index == 2 && !original_base.is_empty() {
                    ensure!(
                        !hub.file(&original_base, &settings)?.same_as(&target),
                        "合并结果不能覆盖共同原稿"
                    );
                }
                ensure!(
                    !(protected && inputs.iter().filter_map(|s| s.file.as_ref()).any(|f| f.same_as(&target))),
                    "请另选保存位置，避免覆盖原始文件"
                );
                let old = if same { expected } else { target.stat()? };
                ensure!(old.as_ref().is_none_or(|s| s.file()), "不能覆盖目录或链接");
                Ok(SaveAs { target, old, bytes: Arc::new(bytes), index })
            },
            |s, data, w, cx| {
                if data.old.is_some() {
                    s.show(Dialog::SaveAs(data), cx);
                } else {
                    s.commit_save(data, w, cx);
                }
            },
        );
    }

    fn commit_save(&mut self, data: SaveAs, w: &mut Window, cx: &mut Context<Self>) {
        let index = data.index;
        let file = data.target.clone();
        self.run(
            "正在保存文件",
            w,
            cx,
            move |_, cfg, job| {
                let bytes = Arc::unwrap_or_clone(data.bytes);
                bucolic::sync::save_file(&data.target, bytes, data.old.as_ref(), &cfg, &job)
            },
            move |s, stamp, w, cx| {
                let path = file.path();
                cx.emit(TabEvent::Written(Arc::new(file.clone())));
                if index == 2 {
                    set_input(&s.output, &path, w, cx);
                } else if s.mode != Mode::Image
                    && let Some(loaded) = &mut s.file.loaded
                {
                    loaded.sources[index] = Source { file: Some(file), stamp: Some(stamp), converted: false };
                    set_input(&s.paths[index], &path, w, cx);
                    if let Data::Hex(h) = &mut loaded.data {
                        h.mark_saved(Side::BOTH[index]);
                    }
                    if let Data::Text(t) = &mut loaded.data {
                        let old = &t.docs[index];
                        t.docs[index] = old
                            .with_text(text::normalize_eol(&s.file.editors[index].read(cx).value(), old.eol));
                    }
                }
                s.file.dirty[index] = false;
                let notice = if s.mode == Mode::Table && extension(&path) == "xlsx" {
                    "已保存所有工作表的文本数据，不含原格式和公式"
                } else {
                    "已保存"
                };
                s.info(format!("{notice}  ·  {path}"), cx);
                cx.emit(TabEvent::Recent(s.session(cx)));
            },
        );
    }

    pub(in crate::ui::tab) fn save_dialog(
        &self,
        s: &SaveAs,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let backup = self.shared.settings.borrow().backup;
        let body = v()
            .gap(px(11.))
            .child(text(s.target.path(), 14., p.text))
            .child(text(
                format!(
                    "现有文件 {}，保存后 {}",
                    format_size(s.old.as_ref().map_or(0, |v| v.size)),
                    format_size(s.bytes.len() as u64)
                ),
                13.,
                p.muted,
            ))
            .child(text(
                if backup {
                    "已开启备份，覆盖前会将旧文件保存在本机。"
                } else {
                    "已关闭备份，本次覆盖无法撤销。"
                },
                13.,
                if backup { p.accent } else { p.red },
            ));
        modal(
            555.,
            "确认覆盖文件",
            p,
            body,
            h().gap(px(9.)).child(self.cancel("取消", p, cx)).child(
                btn("overwrite", "save", "确认保存", Tone::Primary, p).on_click(cx.listener(
                    |s, _, w, cx| {
                        if let Some(Dialog::SaveAs(data)) = s.modal.take() {
                            s.commit_save(data, w, cx);
                        }
                    },
                )),
            ),
        )
    }

    pub(super) fn export_report(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if self.file.live.pending {
            self.info("请稍候，正在核对刚刚的修改", cx);
            return;
        }
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("保存比较报告")
            .set_file_name("比较报告.html")
            .add_filter("网页报告", &["html"])
            .add_filter("表格报告", &["csv"])
            .add_filter("JSON 数据", &["json"]);
        picker(dialog, Picker::Save, w, cx, move |s, path, w, cx| {
            let Some(loaded) = s.file.loaded.clone() else {
                return;
            };
            let only_diff = s.file.only_diff;
            s.run(
                "正在导出报告",
                w,
                cx,
                move |_, _, job| {
                    bucolic::report::files(&loaded, only_diff).save(&path, &job)?;
                    Ok(path)
                },
                |s, path, _, cx| s.info(format!("已保存到 {}", path.display()), cx),
            );
        });
    }

    pub(in crate::ui::tab) fn prepare_replace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let finder = field(&value(&self.search, cx), "查找内容", w, cx);
        let replacement = field("", "替换为", w, cx);
        finder.update(cx, |f, cx| f.focus(w, cx));
        self.show(Dialog::EditData(EditData::Replace(finder, replacement, false, true)), cx);
    }

    pub(super) fn table_options(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Data::Table(t)) = self.file.data() else { return };
        let opts = t.opts;
        let key =
            field(&opts.key.map(|n| (n + 1).to_string()).unwrap_or_default(), "留空按顺序，首列填 1", w, cx);
        let tolerance = field(&opts.tolerance.to_string(), "数值之间允许的差", w, cx);
        let days = field(&opts.date_days.to_string(), "允许相差天数", w, cx);
        self.show(Dialog::EditData(EditData::Table(key, tolerance, days, opts.headers, opts.sorted)), cx);
    }

    fn apply_changes(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let Some(Dialog::EditData(form)) = &self.modal else { return Ok(()) };
        let mut modified = None;
        let Some(loaded) = &mut self.file.loaded else { return Ok(()) };
        match (form, &mut loaded.data) {
            (EditData::Cell(side, row, col, f), Data::Table(t)) => {
                t.set_cell(*side, *row, *col, value(f, cx))?;
                modified = Some(*side);
            }
            (EditData::Table(k, t, d, headers, sorted), Data::Table(grid)) => {
                let raw = value(k, cx);
                let key = if raw.trim().is_empty() {
                    None
                } else {
                    Some(raw.trim().parse::<usize>()?.checked_sub(1).context("列号从 1 开始")?)
                };
                let opts = GridOptions {
                    key,
                    tolerance: value(t, cx).parse()?,
                    date_days: value(d, cx).parse()?,
                    headers: *headers,
                    sorted: *sorted,
                };
                let old = grid.opts;
                grid.opts = opts;
                if let Err(e) = grid.rebuild() {
                    grid.opts = old;
                    return Err(e);
                }
            }
            (EditData::Replace(find, replacement, regular, case), Data::Text(_)) => {
                let index =
                    if self.mode == Mode::Merge && self.single.is_none() { 2 } else { self.side.index() };
                let (new, n) = text::replace(
                    &self.file.editor_text(index, cx),
                    &value(find, cx),
                    &value(replacement, cx),
                    *regular,
                    *case,
                )?;
                self.dismiss(w, cx);
                if n > 0 {
                    self.file.editors[index].update(cx, |e, cx| e.replace_all(new, w, cx));
                    self.file.dirty[index] = true;
                    if self.mode == Mode::Text && !self.file.editing {
                        self.recompare_text(w, cx);
                    }
                }
                self.info(format!("已替换 {n} 处"), cx);
                return Ok(());
            }
            _ => return Ok(()),
        }
        if let Some(side) = modified {
            self.file.dirty[side.index()] = true;
            cx.emit(TabEvent::Refresh);
        }
        self.file.reset_rows();
        self.dismiss(w, cx);
        self.info(self.file.summary(), cx);
        Ok(())
    }

    pub(in crate::ui::tab) fn edit_data_dialog(
        &self,
        d: &EditData,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (title, body) = match d {
            EditData::Cell(side, row, col, f) => (
                format!("{side}    第 {} 行，第 {} 列", row + 1, col + 1),
                v().child(input("单元格内容", f, p)),
            ),
            EditData::Replace(find, sub, regular, case) => (
                format!(
                    "{}    查找和替换",
                    if self.mode == Mode::Merge && self.single.is_none() {
                        "合并结果"
                    } else {
                        self.side.label()
                    }
                ),
                v().gap(px(12.)).child(input("查找", find, p)).child(input("替换为", sub, p)).child(
                    h().gap(px(16.))
                        .child(check("regex", "正则表达式", *regular, p).on_click(cx.listener(
                            |s, _, _, cx| {
                                if let Some(Dialog::EditData(EditData::Replace(_, _, v, _))) = &mut s.modal {
                                    *v = !*v;
                                    cx.notify();
                                }
                            },
                        )))
                        .child(check("sensitive", "区分大小写", *case, p).on_click(cx.listener(
                            |s, _, _, cx| {
                                if let Some(Dialog::EditData(EditData::Replace(_, _, _, v))) = &mut s.modal {
                                    *v = !*v;
                                    cx.notify();
                                }
                            },
                        ))),
                ),
            ),
            EditData::Table(key, tolerance, days, headers, sort) => (
                "表格比较规则".into(),
                v().gap(px(12.))
                    .child(input("关键列编号", key, p))
                    .child(h().gap(px(12.)).child(input("数值误差", tolerance, p)).child(input(
                        "日期误差（天）",
                        days,
                        p,
                    )))
                    .child(check("headers", "按首行的列名对齐列", *headers, p).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(Dialog::EditData(EditData::Table(_, _, _, v, _))) = &mut s.modal {
                                *v = !*v;
                                cx.notify();
                            }
                        },
                    )))
                    .child(check("sorted", "按关键列排序", *sort, p).on_click(cx.listener(|s, _, _, cx| {
                        if let Some(Dialog::EditData(EditData::Table(_, _, _, _, v))) = &mut s.modal {
                            *v = !*v;
                            cx.notify();
                        }
                    }))),
            ),
        };
        let body = body.when(self.error, |b| b.child(text(self.status.clone(), 13., p.red)));
        modal(
            515.,
            &title,
            p,
            body,
            h().gap(px(9.)).child(self.cancel("取消", p, cx)).child(
                btn(
                    "apply",
                    "check",
                    if matches!(d, EditData::Replace(..)) { "全部替换" } else { "应用" },
                    Tone::Primary,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| {
                    if let Err(e) = s.apply_changes(w, cx) {
                        s.fail(format!("请检查输入，{e:#}"), cx);
                    }
                })),
            ),
        )
    }
}

impl Tab {
    pub(super) fn picture_change(
        &mut self,
        transform: impl FnOnce(&mut Pictures) -> Result<()> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Data::Image(pic)) = self.file.data() else { return };
        let mut pic = pic.clone();
        self.run(
            "正在计算像素变化",
            w,
            cx,
            move |_, _, _| {
                transform(&mut pic)?;
                let images = FileUi::picture_data(&pic);
                Ok((pic, images))
            },
            |s, (pic, images), _, cx| {
                s.file.pictures = images;
                if let Some(l) = &mut s.file.loaded {
                    l.data = Data::Image(pic);
                }
                s.info(s.file.summary(), cx);
            },
        );
    }

    pub(super) fn change_sheet(&mut self, side: Side, cx: &mut Context<Self>) {
        if let Some(Loaded { data: Data::Table(grid), .. }) = &mut self.file.loaded {
            let i = side.index();
            let next = (grid.sheets[i] + 1) % grid.books[i].sheets.len();
            if let Err(e) = grid.change_sheet(side, next) {
                self.fail(e.to_string(), cx);
                return;
            }
            self.file.col = 0;
            self.file.reset_rows();
            self.info(self.file.summary(), cx);
        }
    }

    fn export_patch(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        let Some(pair) = self.file.pair() else { return };
        let a = pair.docs[0].text.clone();
        let b = pair.docs[1].text.clone();
        picker(
            rfd::AsyncFileDialog::new().set_title("生成文本补丁").set_file_name("修改.patch"),
            Picker::Save,
            w,
            cx,
            move |s, path, w, cx| {
                s.run(
                    "正在生成补丁",
                    w,
                    cx,
                    move |_, _, _| {
                        bucolic::config::atomic_file(&path, text::make_patch(&a, &b).as_bytes())?;
                        Ok(path)
                    },
                    |s, path, _, cx| s.info(format!("已生成补丁 {}", path.display()), cx),
                );
            },
        );
    }

    fn file_action(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        match index {
            0 => self.export_report(w, cx),
            1 => self.save_current(true, w, cx),
            2 => self.prepare_replace(w, cx),
            3 => self.export_patch(w, cx),
            4 | 5 => self.paste_text(Side::BOTH[index - 4], w, cx),
            6 => {
                if let Some(i) = self.file.cursor {
                    if !self.file.marked.remove(&i) {
                        self.file.marked.insert(i);
                    }
                    self.info(format!("已标记 {} 行", self.file.marked.len()), cx);
                } else {
                    self.fail("请先选中一行", cx);
                }
            }
            7 => {
                let next = self
                    .file
                    .marked
                    .iter()
                    .find(|&&i| self.file.cursor.is_none_or(|c| i > c))
                    .or_else(|| self.file.marked.first())
                    .copied();
                if let Some(i) = next {
                    self.file.only_diff = false;
                    self.file.reset_rows();
                    self.file.cursor = Some(i);
                    if self.mode == Mode::Hex {
                        self.hex_bookmark(i, cx);
                    } else {
                        self.scroll.scroll_to_item(i, ScrollStrategy::Center);
                    }
                } else {
                    self.info("没有标记行", cx);
                }
            }
            8 => {
                let mut session = self.session(cx);
                session.mode = if session.mode == Mode::Hex { Mode::Text } else { Mode::Hex };
                cx.emit(TabEvent::Open(session));
            }
            9 | 10 => {
                let side = Side::BOTH[index - 9];
                self.side = side;
                self.save_current(false, w, cx);
            }
            11 => {
                let Some(i) = self.file.cursor else {
                    self.fail("请先选择一行", cx);
                    return;
                };
                let text = match self.file.data() {
                    Some(Data::Text(t)) => t.diff.rows[i].lines[self.side.index()]
                        .map(|n| t.docs[self.side.index()].line(n))
                        .unwrap_or_default()
                        .to_owned(),
                    Some(Data::Hex(h)) => hex_text(h.row(self.side, i)),
                    Some(Data::Properties(props)) => {
                        props[i].values[self.side.index()].clone().unwrap_or_default()
                    }
                    Some(Data::Table(t)) => (0..t.columns.len())
                        .map(|col| t.cell(self.side, i, col).unwrap_or(""))
                        .collect::<Vec<_>>()
                        .join("\t"),
                    _ => return,
                };
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.info("已复制所选行", cx);
            }
            12 => self.table_options(w, cx),
            13 => {
                let i = self.file.col;
                if let Some(Loaded { data: Data::Table(g), .. }) = &mut self.file.loaded {
                    if !g.ignored.remove(&i) {
                        g.ignored.insert(i);
                    }
                    if let Err(e) = g.rebuild() {
                        self.fail(e.to_string(), cx);
                        return;
                    }
                    self.file.reset_rows();
                    self.info(self.file.summary(), cx);
                }
            }
            14 => {
                let idx = if self.mode == Mode::Edit { 0 } else { self.side.index() };
                if let Some(Loaded { data: Data::Text(t), .. }) = &mut self.file.loaded {
                    t.docs[idx].codec = Codec::default();
                    self.file.dirty[idx] = true;
                    self.info("已选择 UTF-8，保存时生效", cx);
                }
            }
            15 => {
                if let Some(Loaded { data: Data::Text(t), .. }) = &mut self.file.loaded {
                    let idx = self.side.index();
                    t.docs[idx].eol = if t.docs[idx].eol == "\n" { "\r\n" } else { "\n" };
                    self.file.dirty[idx] = true;
                    self.info("已切换换行格式，保存时生效", cx);
                }
            }
            19 | 20 => self.data_history(index == 20, cx),
            17 | 18 => self.copy_cell(Side::BOTH[index - 17], cx),
            16 => {
                let mut session = self.session(cx);
                session.mode = Mode::Merge;
                cx.emit(TabEvent::Open(session));
            }
            _ => {}
        }
    }

    pub(in crate::ui::tab) fn file_tools(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut items = Vec::new();
        if self.mode != Mode::Edit {
            items.push((0, "file-text", "导出比较报告"));
        }
        if matches!(self.file.data(), Some(Data::Text(_) | Data::Table(_) | Data::Hex(_) | Data::Image(_))) {
            items.push((1, "save", "另存为…"));
        }
        if self.file.pair().is_some() {
            items.push((2, "replace", "查找替换"));
            if self.mode != Mode::Edit {
                items.push((3, "file-diff", "生成补丁"));
            }
            if self.mode == Mode::Text {
                items.extend([
                    (4, "clipboard-paste", "粘贴到左侧"),
                    (5, "clipboard-paste", "粘贴到右侧"),
                    (16, "git-merge", "打开文本合并"),
                ]);
            }
            if self.mode != Mode::Merge {
                items.extend([(14, "languages", "以 UTF-8 保存"), (15, "text-wrap", "切换 LF / CRLF")]);
            }
        }
        if !matches!(self.mode, Mode::Edit | Mode::Image) {
            items.extend([
                (6, "bookmark", "标记或取消标记"),
                (7, "bookmark-check", "下一处标记"),
                (11, "copy", "复制当前行"),
                (8, "binary", if self.mode == Mode::Hex { "用文本查看" } else { "用十六进制查看" }),
            ]);
        }
        if matches!(self.mode, Mode::Table | Mode::Hex) {
            items.extend([(19, "undo-2", "撤销   Ctrl+Z"), (20, "redo-2", "重做   Ctrl+Y")]);
        }
        if self.mode == Mode::Table {
            items.extend([
                (12, "sliders-horizontal", "表格对齐规则"),
                (13, "columns-2", "忽略或恢复当前列"),
                (17, "arrow-right", "向右复制单元格"),
                (18, "arrow-left", "向左复制单元格"),
            ]);
        }
        if matches!(self.mode, Mode::Text | Mode::Hex | Mode::Table) {
            items.extend([(9, "save", "保存左侧"), (10, "save", "保存右侧")]);
        }
        if self.single.is_some() {
            items.retain(|(i, _, _)| {
                matches!(i, 1 | 2 | 8 | 14 | 15 | 19 | 20)
                    || self.mode == Mode::Hex && matches!(i, 6 | 7 | 11)
            });
        }
        let mut body = v().gap(px(9.)).flex_shrink_0();
        if self.mode != Mode::Merge
            && self.single.is_none()
            && self.file.loaded.as_ref().is_some_and(|pair| pair.sources.iter().all(|s| s.file.is_some()))
        {
            let mut row = h().gap(px(9.));
            for side in [Side::Right, Side::Left] {
                let arrow = if side == Side::Left { "arrow-right" } else { "arrow-left" };
                row = row.child(
                    btn(
                        ("copy-file", side.index()),
                        arrow,
                        format!("整份文件复制到{}", side.other()),
                        Tone::Border,
                        p,
                    )
                    .h(px(36.))
                    .flex_1()
                    .on_click(cx.listener(move |s, _, w, cx| s.preview_file_copy(side, w, cx))),
                );
            }
            body = body.child(row);
        }
        for group in items.chunks(2) {
            let mut row = h().gap(px(9.));
            for &(index, ico, label) in group {
                row = row.child(
                    btn(("file-action", index), ico, label, Tone::Border, p)
                        .h(px(36.))
                        .flex_1()
                        .on_click(cx.listener(move |s, _, w, cx| s.file_action(index, w, cx))),
                );
            }
            if group.len() == 1 {
                row = row.child(flex());
            }
            body = body.child(row);
        }
        modal(515., &format!("文件操作    ·    当前为{}", self.side), p, body, self.cancel("关闭", p, cx))
    }
}

impl Tab {
    pub(super) fn return_merge(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            let link = self.merge_link.clone().context("没有关联的文件夹合并任务")?;
            ensure!(!self.working(), "请等待当前任务完成");
            let loaded = self.file.loaded.as_ref().context("请先打开两份文件")?;
            let session = self.loaded.as_ref().context("尚未完成读取")?;
            ensure!(session.paths == link.paths && session.base == link.base, "位置已经变化，请单独保存");
            ensure!(
                !loaded.sources.iter().any(|s| s.converted),
                "提取或格式化后的文字请单独保存，以免覆盖原格式"
            );
            let data: Arc<[u8]> = self.file_bytes(2, cx)?.into();
            let parent = link.owner.upgrade().context("原来的合并窗口已关闭，请单独保存")?;
            parent.update(cx, |s, cx| s.receive_edit(&link, data.clone(), cx))?;
            if let Some(stored) = &mut self.merge_link {
                stored.previous = Some(data);
            }
            self.file.dirty[2] = false;
            cx.emit(TabEvent::Activate(link.owner));
            Ok(())
        })();
        match result {
            Ok(()) => self.info("已交给文件夹合并，等待写入输出目录", cx),
            Err(e) => self.fail(format!("{e:#}"), cx),
        }
    }
}
