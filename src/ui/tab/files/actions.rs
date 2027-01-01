use super::*;
use bucolic::tr;

use anyhow::{Context as _, ensure};
use bucolic::files::SaveRequest;
use gpui::component::input::Rope;

impl Tab {
    pub(in crate::ui::tab) fn paste_text(&mut self, side: Side, w: &mut Window, cx: &mut Context<Self>) {
        self.keep_edit(cx);
        if !self.can_start(cx) {
            return;
        }
        let Some(content) = cx.read_from_clipboard().and_then(|v| v.text()) else {
            self.fail(tr!("actions.no_clipboard_text"), cx);
            return;
        };
        if content.len() as u64 > text::MAX_TEXT {
            self.fail(tr!("actions.clipboard_too_long"), cx);
            return;
        }
        if self.file.dirty[side.index()] {
            self.confirm(
                tr!("actions.replace_side"),
                tr!("actions.replace_side_detail"),
                tr!("common.replace"),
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
        self.mark_modified(side.index(), cx);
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
                let f = field(t.cell(side, idx, col).unwrap_or(""), tr!("actions.cell_hint"), w, cx);
                self.keep_edit(cx);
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
                                        row.values[s.index()]
                                            .as_deref()
                                            .unwrap_or(tr!("actions.not_found_cell"))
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
        self.keep_edit(cx);
        let current = self.file.editor_text(2, cx);
        let hunk = self.file.hunk();
        if self.file.pair().is_some_and(|t| t.base.is_some()) {
            match text::resolve_conflicts(&current, choice, 1) {
                Ok(next) => {
                    self.file.conflicts = next.lines().filter(|s| s.starts_with("<<<<<<< ")).count();
                    self.file.editors[2].update(cx, |e, cx| e.replace_all(next, w, cx));
                    self.mark_modified(2, cx);
                    self.info(tr!("actions.conflicts_left", self.file.conflicts), cx);
                }
                Err(e) => self.fail(e.to_string(), cx),
            }
            return;
        }
        let Some(i) = hunk else {
            self.fail(tr!("text.pick_difference"), cx);
            return;
        };
        let old = self.file.pair().unwrap().diff.combine(&self.file.pair().unwrap().docs, &self.file.choices);
        if text::normalize_eol(&old, "\n") != text::normalize_eol(&current, "\n") {
            self.confirm(
                tr!("actions.rebuild_output"),
                tr!("actions.rebuild_detail"),
                tr!("actions.rebuild"),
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
        self.mark_modified(2, cx);
        self.info(tr!("actions.choice_updated", i + 1), cx);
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
            self.info(tr!("actions.checking_edits"), cx);
            return;
        }
        if self.mode == Mode::Merge && self.single.is_none() {
            self.merge_choice(if from == Side::Left { Choice::Left } else { Choice::Right }, w, cx);
            return;
        }
        let Some(i) = self.file.cursor else {
            self.fail(tr!("actions.pick_difference"), cx);
            return;
        };
        let dest = from.other();
        self.keep_edit(cx);
        if !self.file.editing && self.file.pair().is_some() && !self.can_start(cx) {
            return;
        }
        let Some(loaded) = &mut self.file.loaded else { return };
        match &mut loaded.data {
            Data::Text(t) => {
                let Some(hunk) = t.diff.rows.get(i).and_then(|r| r.hunk) else {
                    self.fail(tr!("actions.row_no_difference"), cx);
                    return;
                };
                match t.diff.take(&t.docs, hunk, from) {
                    Ok(doc) => {
                        self.file.editors[dest.index()]
                            .update(cx, |e, cx| e.replace_all(doc.text.to_string(), w, cx));
                        self.mark_modified(dest.index(), cx);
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
        self.mark_modified(dest.index(), cx);
        self.side = dest;
        self.file.reset_rows();
        self.file.cursor = Some(i);
        self.info(tr!("actions.copied_side", dest), cx);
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
                self.mark_modified(side.index(), cx);
                let previous = self.file.cursor;
                self.file.reset_rows();
                self.file.cursor = previous.filter(|row| self.file.rows.binary_search(row).is_ok());
                self.info(if redo { tr!("actions.redone") } else { tr!("actions.undone") }, cx);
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
            self.fail(tr!("actions.pick_cell"), cx);
            return;
        };
        let col = self.file.col;
        let Some(Loaded { data: Data::Table(grid), .. }) = &mut self.file.loaded else {
            return;
        };
        let Some(value) = grid.cell(from, row, col).map(str::to_owned) else {
            self.fail(tr!("actions.no_data_side"), cx);
            return;
        };
        if let Err(e) = grid.set_cell(from.other(), row, col, value) {
            self.fail(e.to_string(), cx);
            return;
        }
        self.mark_modified(from.other().index(), cx);
        self.side = from.other();
        self.file.reset_rows();
        if self.file.rows.binary_search(&row).is_ok() {
            self.file.cursor = Some(row);
        }
        self.info(tr!("actions.cell_copied", from.other()), cx);
        cx.emit(TabEvent::Refresh);
    }

    fn save_request(&self, index: usize, cx: &App) -> Result<SaveRequest<Rope>> {
        let loaded = self.file.loaded.as_ref().context(tr!("actions.open_first"))?;
        let edit =
            (index == 2 || self.file.dirty[index]).then(|| self.file.editors[index].read(cx).text().clone());
        loaded.save_request(index, edit)
    }

    pub(in crate::ui::tab) fn save_current(&mut self, save_as: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        let Some(loaded) = &self.file.loaded else { return };
        if self.hex_pending() {
            self.fail(tr!("actions.finish_byte"), cx);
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
        let converted = source.is_some_and(Source::needs_copy);
        let sheet = self.mode == Mode::Table;
        let image = self.mode == Mode::Image;
        let path = if index == 2 { value(&self.output, cx).trim().to_owned() } else { original.clone() };
        let must_choose = save_as
            || path.is_empty()
            || converted
            || image
            || sheet && !matches!(extension(&original).as_str(), "csv" | "tsv");
        if must_choose {
            let default_name = if image {
                if self.single.is_some() { tr!("actions.image_png") } else { tr!("actions.image_diff_png") }
            } else if sheet {
                match extension(&original).as_str() {
                    "csv" => tr!("actions.table_csv"),
                    "tsv" => tr!("actions.table_tsv"),
                    _ => tr!("actions.workbook_copy"),
                }
            } else if let Some(lang) = source.and_then(Source::restored_language) {
                if lang == "java" { tr!("actions.decompiled_java") } else { tr!("actions.decompiled_cs") }
            } else if converted {
                tr!("actions.extracted_txt")
            } else if !path.is_empty() {
                leaf(&path)
            } else if index == 2 {
                tr!("actions.merged_txt")
            } else if self.mode == Mode::Hex {
                tr!("actions.content_bin")
            } else {
                tr!("actions.untitled_txt")
            };
            self.choose_location(Picker::Save, default_name, &path, w, cx, move |s, dest, w, cx| {
                s.prepare_save(dest, index, w, cx);
            });
            return;
        }
        self.prepare_save(path, index, w, cx);
    }

    fn prepare_save(&mut self, path: String, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let request = match self.save_request(index, cx) {
            Ok(request) => request,
            Err(error) => {
                self.fail(format!("{error:#}"), cx);
                return;
            }
        };
        let base = self.loaded.as_ref().map(|v| v.base.clone()).unwrap_or_default();
        let revision = self.file.revision(index);
        self.run_task(
            Work::Prepare,
            tr!("actions.preparing_save"),
            w,
            cx,
            move |hub, settings, job| request.prepare(&hub, &settings, &path, &base, &job),
            move |s, data, w, cx| {
                if data.old.is_some() {
                    s.show(Dialog::SaveAs(Box::new(data), revision), cx);
                } else {
                    s.commit_save(data, revision, w, cx);
                }
            },
        );
    }

    fn commit_save(&mut self, data: SaveAs, revision: u64, w: &mut Window, cx: &mut Context<Self>) {
        let index = data.index;
        let file = data.target.clone();
        self.run_task(
            Work::Save,
            tr!("actions.saving"),
            w,
            cx,
            move |_, cfg, job| data.commit(&cfg, &job),
            move |s, (stamp, document), w, cx| {
                let path = file.path();
                // 保存的是按下保存时的内容。等待期间的新修改仍然属于下一次保存。
                let changed = s.file.revision(index) != revision;
                cx.emit(TabEvent::Written(Arc::new(file.clone())));
                if index == 2 {
                    set_input(&s.output, &path, w, cx);
                    if let Some(session) = &mut s.loaded {
                        session.output.clone_from(&path);
                    }
                } else if s.mode != Mode::Image
                    && let Some(loaded) = &mut s.file.loaded
                {
                    loaded.sources[index] = Source { file: Some(file), stamp: Some(stamp), converted: false };
                    set_input(&s.paths[index], &path, w, cx);
                    if let Some(session) = &mut s.loaded {
                        session.paths[index].clone_from(&path);
                    }
                    if let Data::Hex(h) = &mut loaded.data {
                        h.mark_saved(Side::BOTH[index], revision);
                    }
                    if !changed
                        && let Data::Text(t) = &mut loaded.data
                        && let Some(doc) = document
                    {
                        t.docs[index] = doc;
                    }
                }
                s.file.dirty[index] = changed;
                let notice = if changed {
                    tr!("actions.saved_earlier")
                } else if s.mode == Mode::Table && extension(&path) == "xlsx" {
                    tr!("actions.saved_sheets")
                } else {
                    tr!("actions.saved")
                };
                s.info(format!("{notice}  ·  {path}"), cx);
                cx.emit(TabEvent::Recent(s.session(cx)));
            },
        );
    }

    pub(in crate::ui::tab) fn save_dialog(
        &self,
        s: &SaveAs,
        revision: u64,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let backup = self.shared.settings.borrow().backup;
        let body = v()
            .gap(px(11.))
            .child(text(s.target.path(), 14., p.text))
            .when(self.file.revision(s.index) != revision, |b| {
                b.child(text(tr!("actions.save_snapshot_note"), 13., p.amber))
            })
            .child(text(
                tr!(
                    "actions.size_change",
                    format_size(s.old.as_ref().map_or(0, |v| v.size)),
                    format_size(s.size())
                ),
                13.,
                p.muted,
            ))
            .child(text(
                if backup { tr!("actions.backup_on") } else { tr!("actions.backup_off") },
                13.,
                if backup { p.accent } else { p.red },
            ));
        modal(
            555.,
            tr!("actions.overwrite_title"),
            p,
            body,
            h().gap(px(9.)).child(self.cancel(tr!("common.cancel"), p, cx)).child(
                btn("overwrite", "save", tr!("actions.confirm_save"), Tone::Primary, p).on_click(
                    cx.listener(|s, _, w, cx| {
                        if let Some(Dialog::SaveAs(data, revision)) = s.modal.take() {
                            s.commit_save(*data, revision, w, cx);
                        }
                    }),
                ),
            ),
        )
    }

    pub(super) fn export_report(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if !self.can_start(cx) {
            return;
        }
        if self.file.live.pending {
            self.info(tr!("actions.wait_checking"), cx);
            return;
        }
        let dialog = rfd::AsyncFileDialog::new()
            .set_title(tr!("actions.save_report"))
            .set_file_name(tr!("actions.report_html_name"))
            .add_filter(tr!("actions.html_report"), &["html"])
            .add_filter(tr!("actions.table_report"), &["csv"])
            .add_filter(tr!("actions.json_data"), &["json"]);
        picker(dialog, Picker::Save, w, cx, move |s, path, w, cx| {
            let Some(loaded) = s.file.loaded.clone() else {
                return;
            };
            let only_diff = s.file.only_diff;
            s.run(
                tr!("actions.exporting_report"),
                w,
                cx,
                move |_, _, job| {
                    bucolic::report::files(&loaded, only_diff).save(&path, &job)?;
                    Ok(path)
                },
                |s, path, _, cx| s.info(tr!("actions.saved_to", path.display()), cx),
            );
        });
    }

    pub(in crate::ui::tab) fn prepare_replace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.file.pair().is_none() {
            return;
        }
        self.keep_edit(cx);
        if self.mode == Mode::Text && !self.file.editing && !self.can_start(cx) {
            return;
        }
        let finder = field(&value(&self.search, cx), tr!("actions.find_what"), w, cx);
        let replacement = field("", tr!("actions.replace_with"), w, cx);
        finder.update(cx, |f, cx| f.focus(w, cx));
        self.show(Dialog::EditData(EditData::Replace(finder, replacement, false, true)), cx);
    }

    pub(super) fn table_options(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.keep_edit(cx);
        let Some(Data::Table(t)) = self.file.data() else { return };
        let opts = t.opts;
        let key = field(
            &opts.key.map(|n| (n + 1).to_string()).unwrap_or_default(),
            tr!("actions.key_column_hint"),
            w,
            cx,
        );
        let tolerance = field(&opts.tolerance.to_string(), tr!("actions.number_tolerance"), w, cx);
        let days = field(&opts.date_days.to_string(), tr!("actions.date_tolerance"), w, cx);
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
                    Some(
                        raw.trim()
                            .parse::<usize>()?
                            .checked_sub(1)
                            .context(tr!("actions.column_from_one"))?,
                    )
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
                    self.mark_modified(index, cx);
                    if self.mode == Mode::Text && !self.file.editing {
                        self.recompare_text(w, cx);
                    }
                }
                self.info(tr!("actions.replaced_count", n), cx);
                return Ok(());
            }
            _ => return Ok(()),
        }
        if let Some(side) = modified {
            self.mark_modified(side.index(), cx);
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
                tr!("actions.cell_position", side, row + 1, col + 1),
                v().child(input(tr!("actions.cell_content"), f, p)),
            ),
            EditData::Replace(find, sub, regular, case) => (
                tr!(
                    "actions.find_replace_title",
                    if self.mode == Mode::Merge && self.single.is_none() {
                        tr!("common.merge_result")
                    } else {
                        self.side.label()
                    }
                ),
                v().gap(px(12.))
                    .child(input(tr!("common.find"), find, p))
                    .child(input(tr!("actions.replace_with"), sub, p))
                    .child(
                        h().gap(px(16.))
                            .child(check("regex", tr!("actions.regex"), *regular, p).on_click(cx.listener(
                                |s, _, _, cx| {
                                    if let Some(Dialog::EditData(EditData::Replace(_, _, v, _))) =
                                        &mut s.modal
                                    {
                                        *v = !*v;
                                        cx.notify();
                                    }
                                },
                            )))
                            .child(check("sensitive", tr!("actions.match_case"), *case, p).on_click(
                                cx.listener(|s, _, _, cx| {
                                    if let Some(Dialog::EditData(EditData::Replace(_, _, _, v))) =
                                        &mut s.modal
                                    {
                                        *v = !*v;
                                        cx.notify();
                                    }
                                }),
                            )),
                    ),
            ),
            EditData::Table(key, tolerance, days, headers, sort) => (
                tr!("actions.table_rules").into(),
                v().gap(px(12.))
                    .child(input(tr!("actions.key_column"), key, p))
                    .child(
                        h().gap(px(12.))
                            .child(input(tr!("actions.number_tolerance_short"), tolerance, p))
                            .child(input(tr!("actions.date_tolerance_short"), days, p)),
                    )
                    .child(check("headers", tr!("actions.align_headers"), *headers, p).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(Dialog::EditData(EditData::Table(_, _, _, v, _))) = &mut s.modal {
                                *v = !*v;
                                cx.notify();
                            }
                        },
                    )))
                    .child(check("sorted", tr!("actions.sort_by_key"), *sort, p).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(Dialog::EditData(EditData::Table(_, _, _, _, v))) = &mut s.modal {
                                *v = !*v;
                                cx.notify();
                            }
                        },
                    ))),
            ),
        };
        let body = body.when(self.error, |b| b.child(text(self.status.clone(), 13., p.red)));
        modal(
            515.,
            &title,
            p,
            body,
            h().gap(px(9.)).child(self.cancel(tr!("common.cancel"), p, cx)).child(
                btn(
                    "apply",
                    "check",
                    if matches!(d, EditData::Replace(..)) {
                        tr!("common.replace_all")
                    } else {
                        tr!("common.apply")
                    },
                    Tone::Primary,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| {
                    if let Err(e) = s.apply_changes(w, cx) {
                        s.fail(tr!("actions.check_input", e), cx);
                    }
                })),
            ),
        )
    }
}

impl Tab {
    pub(super) fn switch_picture_view(&mut self, view: View, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        let Some(Loaded { data: Data::Image(pic), .. }) = &mut self.file.loaded else { return };
        if pic.mode == view {
            return;
        }
        // 只有进入或离开叠加模式时，才需要在差异图和叠加图之间重新计算。
        if pic.mode != View::Blend && view != View::Blend {
            pic.mode = view;
            cx.notify();
            return;
        }
        self.picture_change(
            move |pic| {
                pic.mode = view;
                pic.process()
            },
            w,
            cx,
        );
    }

    pub(super) fn picture_change(
        &mut self,
        transform: impl FnOnce(&mut Pictures) -> Result<()> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Data::Image(pic)) = self.file.data() else { return };
        let mut pic = pic.clone();
        self.run(
            tr!("actions.computing_pixels"),
            w,
            cx,
            move |_, _, _| {
                transform(&mut pic)?;
                let images = FileUi::picture_data(&pic);
                Ok((pic, images))
            },
            |s, (mut pic, images), _, cx| {
                s.file.pictures = images;
                if let Some(Loaded { data: Data::Image(current), .. }) = &mut s.file.loaded {
                    // 保留旋转、翻转等操作期间新拖动的分界位置。
                    pic.split = current.split;
                    *current = pic;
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
        if !self.can_start(cx) {
            return;
        }
        let Some(pair) = self.file.pair() else { return };
        let a = pair.docs[0].text.clone();
        let b = pair.docs[1].text.clone();
        picker(
            rfd::AsyncFileDialog::new()
                .set_title(tr!("actions.make_patch"))
                .set_file_name(tr!("actions.patch_name")),
            Picker::Save,
            w,
            cx,
            move |s, path, w, cx| {
                s.run(
                    tr!("actions.generating_patch"),
                    w,
                    cx,
                    move |_, _, _| {
                        bucolic::config::atomic_file(&path, text::make_patch(&a, &b).as_bytes())?;
                        Ok(path)
                    },
                    |s, path, _, cx| s.info(tr!("actions.patch_created", path.display()), cx),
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
                    self.info(tr!("actions.marked_rows", self.file.marked.len()), cx);
                } else {
                    self.fail(tr!("actions.pick_row"), cx);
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
                    self.info(tr!("actions.no_marks"), cx);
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
                    self.fail(tr!("table.pick_row"), cx);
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
                self.info(tr!("actions.rows_copied"), cx);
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
                    self.mark_modified(idx, cx);
                    self.info(tr!("actions.utf8_selected"), cx);
                }
            }
            15 => {
                if let Some(Loaded { data: Data::Text(t), .. }) = &mut self.file.loaded {
                    let idx = self.side.index();
                    t.docs[idx].eol = if t.docs[idx].eol == "\n" { "\r\n" } else { "\n" };
                    self.mark_modified(idx, cx);
                    self.info(tr!("actions.eol_switched"), cx);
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
            items.push((0, "file-text", tr!("actions.export_report")));
        }
        if matches!(self.file.data(), Some(Data::Text(_) | Data::Table(_) | Data::Hex(_) | Data::Image(_))) {
            items.push((1, "save", tr!("actions.save_as")));
        }
        if self.file.pair().is_some() {
            items.push((2, "replace", tr!("actions.find_replace")));
            if self.mode != Mode::Edit {
                items.push((3, "file-diff", tr!("actions.create_patch")));
            }
            if self.mode == Mode::Text {
                items.extend([
                    (4, "clipboard-paste", tr!("actions.paste_left")),
                    (5, "clipboard-paste", tr!("actions.paste_right")),
                    (16, "git-merge", tr!("actions.open_text_merge")),
                ]);
            }
            if self.mode != Mode::Merge {
                items.extend([
                    (14, "languages", tr!("actions.save_utf8")),
                    (15, "text-wrap", tr!("actions.toggle_eol")),
                ]);
            }
        }
        if !matches!(self.mode, Mode::Edit | Mode::Image) {
            items.extend([
                (6, "bookmark", tr!("actions.toggle_mark")),
                (7, "bookmark-check", tr!("actions.next_mark")),
                (11, "copy", tr!("actions.copy_line")),
                (
                    8,
                    "binary",
                    if self.mode == Mode::Hex {
                        tr!("actions.view_as_text")
                    } else {
                        tr!("actions.view_as_hex")
                    },
                ),
            ]);
        }
        if matches!(self.mode, Mode::Table | Mode::Hex) {
            let (undo, redo) = if cfg!(target_os = "macos") {
                (tr!("actions.undo_mac"), tr!("actions.redo_mac"))
            } else {
                (tr!("actions.undo_win"), tr!("actions.redo_win"))
            };
            items.extend([(19, "undo-2", undo), (20, "redo-2", redo)]);
        }
        if self.mode == Mode::Table {
            items.extend([
                (12, "sliders-horizontal", tr!("actions.table_align_rules")),
                (13, "columns-2", tr!("actions.ignore_column")),
                (17, "arrow-right", tr!("actions.copy_cell_right")),
                (18, "arrow-left", tr!("actions.copy_cell_left")),
            ]);
        }
        if matches!(self.mode, Mode::Text | Mode::Hex | Mode::Table) {
            items.extend([(9, "save", tr!("actions.save_left")), (10, "save", tr!("actions.save_right"))]);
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
                        tr!("actions.copy_file_to", side.other()),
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
        modal(
            515.,
            &tr!("actions.file_tools_title", self.side),
            p,
            body,
            self.cancel(tr!("common.close"), p, cx),
        )
    }
}

impl Tab {
    pub(super) fn return_merge(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            let link = self.merge_link.clone().context(tr!("actions.no_merge_link"))?;
            ensure!(!self.working(), tr!("actions.wait_task"));
            let loaded = self.file.loaded.as_ref().context(tr!("actions.open_both_files"))?;
            let session = self.loaded.as_ref().context(tr!("actions.not_loaded"))?;
            ensure!(
                session.paths == link.paths && session.base == link.base,
                tr!("actions.location_changed")
            );
            ensure!(!loaded.sources.iter().any(|s| s.converted), tr!("actions.save_extracted_separately"));
            let data: Arc<[u8]> = self.save_request(2, cx)?.merge_bytes()?.into();
            let parent = link.owner.upgrade().context(tr!("actions.merge_window_closed"))?;
            parent.update(cx, |s, cx| s.receive_edit(&link, data.clone(), cx))?;
            if let Some(stored) = &mut self.merge_link {
                stored.previous = Some(data);
            }
            self.file.dirty[2] = false;
            cx.emit(TabEvent::Activate(link.owner));
            Ok(())
        })();
        match result {
            Ok(()) => self.info(tr!("actions.handed_to_merge"), cx),
            Err(e) => self.fail(format!("{e:#}"), cx),
        }
    }
}
