mod appearance;
mod search;
use super::*;
use appearance::{Guides, Marks};
use bucolic::tr;
use bucolic::{
    compare::{Status, Summary, canonical},
    i18n::Language,
    job::workers,
    merge::Decision,
    model::{Kind, format_time, parent},
    storage::pack_zip,
    sync::Action,
};
pub(super) use search::FindForm;
use std::collections::{HashMap, HashSet};

#[derive(Default, Clone, Copy, PartialEq)]
enum Filter {
    #[default]
    All,
    Diff,
    Left,
    Right,
    Changed,
    Same,
    Issues,
}
#[derive(Clone, Copy, PartialEq, Default)]
enum Sort {
    #[default]
    Tree,
    Name,
    Size(Side),
    Time(Side),
    Merge,
}

pub(super) struct Receipt {
    summary: String,
    lines: Vec<(String, ReceiptLine)>,
    retry: Option<Plan>,
}

#[derive(Clone, Copy)]
enum ReceiptLine {
    Failed,
    Skipped,
    Done,
}
struct FoldBand {
    rows: Vec<usize>,
    closed: [f32; 2],
    open: [f32; 2],
}

struct Fold {
    start: Instant,
    expanding: bool,
    bands: Vec<FoldBand>,
}

impl Fold {
    fn viewport(items: &[usize], offset: f32, view: f32, height: f32) -> (&[usize], f32) {
        let first = ((-offset / height).floor() as usize).min(items.len());
        let end = (((view - offset) / height).ceil() as usize).min(items.len());
        (&items[first..end], (f64::from(offset) + first as f64 * f64::from(height)) as f32)
    }

    // 只处理前后两屏能看见的行。把连续的公共行、子项各组成一段，
    // 相邻段共用一条边界，过渡时只改变可见高度，文字保持原有行距。
    fn new(old: &[usize], new: &[usize], start: f32, end: f32, view: f32, height: f32) -> Self {
        let expanding = new.len() > old.len();
        let before = Self::viewport(old, start, view, height);
        let after = Self::viewport(new, end, view, height);
        let ((short, mut top), (long, mut full_top)) =
            if expanding { (before, after) } else { (after, before) };
        let short_ids: HashSet<_> = short.iter().copied().collect();
        let long_ids: HashSet<_> = long.iter().copied().collect();
        let mut bands = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < short.len() || j < long.len() {
            let (a, b) = (i, j);
            // 优先展开新增的子项，原本在底部的行会被推到屏幕外。
            if j < long.len() && !short_ids.contains(&long[j]) {
                while j < long.len() && !short_ids.contains(&long[j]) {
                    j += 1;
                }
            } else if i < short.len() && !long_ids.contains(&short[i]) {
                while i < short.len() && !long_ids.contains(&short[i]) {
                    i += 1;
                }
            } else {
                // 两个列表来自同一棵树，公共行顺序一致。
                let common = short[i..].iter().zip(&long[j..]).take_while(|(x, y)| x == y).count();
                if common == 0 {
                    break;
                }
                i += common;
                j += common;
            }
            let bottom = (top + (i - a) as f32 * height).min(view);
            let full_bottom = (full_top + (j - b) as f32 * height).min(view);
            let rows = if j > b { &long[b..j] } else { &short[a..i] };
            bands.push(FoldBand {
                rows: rows.to_vec(),
                closed: [top, bottom],
                open: [full_top, full_bottom],
            });
            top = bottom;
            full_top = full_bottom;
        }
        Self { start: Instant::now(), expanding, bands }
    }
}

#[derive(Default)]
pub(super) struct FolderUi {
    fold: Option<Fold>,
    pub cmp: Option<Arc<Comparison>>,
    merge: Option<FolderMerge>,
    pub receipt: Option<Arc<Receipt>>,
    pub unwritten: bool,
    visible: Vec<usize>,
    tree: Vec<usize>,
    branches: HashSet<String>,
    counts: Summary,
    marks: Vec<[Marks; 2]>,
    guides: Vec<Guides>,
    // 仅用于展示路径的上级目录，不属于筛选结果。
    ancestors: HashSet<usize>,
    pub selected: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    filter: Filter,
    sort: Sort,
    reverse: bool,
    collapsed: HashSet<String>,
    before_search: Option<HashSet<String>>,
    ignored: HashSet<String>,
    changed_in_tabs: HashSet<String>,
    query: String,
}

impl FolderUi {
    // 只带上刷新后要保留的显示选项，新列表在后台排好顺序再整体换入。
    pub(super) fn for_reload(&self) -> Self {
        Self {
            cmp: self.cmp.clone(),
            filter: self.filter,
            sort: self.sort,
            reverse: self.reverse,
            collapsed: self.collapsed.clone(),
            before_search: self.before_search.clone(),
            ignored: self.ignored.clone(),
            query: self.query.clone(),
            ..Default::default()
        }
    }

    fn collapse_all(&mut self) {
        let Some(cmp) = &self.cmp else { return };
        self.collapsed = cmp
            .rows
            .iter()
            .filter(|r| r.is_dir())
            .map(|r| canonical(&r.path, cmp.options.match_case))
            .collect();
    }

    fn same_roots(&self, cmp: &Comparison) -> bool {
        self.cmp.as_ref().is_some_and(|old| {
            old.stores.iter().zip(&cmp.stores).all(|(a, b)| a.location == b.location)
                && old.options.match_case == cmp.options.match_case
                && old.options.recursive == cmp.options.recursive
        })
    }

    pub fn set(&mut self, cmp: Comparison, merge: Option<FolderMerge>, query: &str) {
        // 同一组位置刷新时保留手动展开的目录。首次打开或更换位置时从顶层开始。
        let reset = !self.same_roots(&cmp);
        self.cmp = Some(Arc::new(cmp));
        if reset {
            self.filter = Filter::All;
            self.sort = Sort::Tree;
            self.reverse = false;
            self.before_search = None;
            self.ignored.clear();
            self.collapse_all();
        }
        self.merge = merge;
        self.rebuild(query);
    }
    fn filtered(&self) -> bool {
        self.filter != Filter::All || !self.query.is_empty() || !self.ignored.is_empty()
    }
    fn order(&self) -> &[usize] {
        if self.sort == Sort::Tree { &self.tree } else { &self.visible }
    }
    fn matches(&self) -> impl Iterator<Item = usize> + '_ {
        self.order().iter().copied().filter(|i| !self.ancestors.contains(i))
    }
    pub fn rebuild(&mut self, query: &str) {
        self.fold = None;
        let query = query.trim().to_lowercase();
        let Some(cmp) = &self.cmp else { return };
        // 查找文件名时展开结果，清空搜索框后恢复之前的折叠状态。
        if query.is_empty() {
            if let Some(saved) = self.before_search.take() {
                self.collapsed = saved;
            }
        } else if self.before_search.is_none() {
            self.before_search = Some(std::mem::take(&mut self.collapsed));
        } else if self.query != query {
            self.collapsed.clear();
        }
        self.query = query;
        self.visible.clear();
        self.tree.clear();
        self.branches.clear();
        self.ancestors.clear();
        self.counts = Summary { changed: 0, ..cmp.summary.clone() };
        self.marks.clear();
        self.marks.resize(cmp.rows.len(), Default::default());
        self.guides.clear();
        let mut children = HashMap::<String, [Marks; 2]>::new();
        // 比较结果中父目录排在子项之前，倒序遍历可逐层补齐匹配项的路径。
        for (idx, row) in cmp.rows.iter().enumerate().rev() {
            // 两边都有的目录只汇总子项，避免一个独有文件让沿途目录都被计入“不同”。
            let key = row.is_dir().then(|| canonical(&row.path, cmp.options.match_case));
            let nested = key.as_ref().and_then(|k| children.remove(k));
            let inherited = key.is_some() && row.status == Status::Changed;
            self.counts.changed += usize::from(row.status == Status::Changed && !inherited);
            // 按差异筛选时，保留确实含有匹配项的目录，平铺和树形使用同一批结果。
            let matches_children = !inherited || nested.is_some();
            let keep = match self.filter {
                Filter::All => true,
                Filter::Diff => row.status.different() && matches_children,
                Filter::Left => row.status == Status::LeftOnly,
                Filter::Right => row.status == Status::RightOnly,
                Filter::Changed => row.status == Status::Changed && matches_children,
                Filter::Same => row.status == Status::Same,
                Filter::Issues => {
                    matches!(row.status, Status::Conflict | Status::Error)
                        || self
                            .merge
                            .as_ref()
                            .is_some_and(|m| matches!(m.choices[idx], Decision::Conflict(_)))
                }
            } && !self.ignored.contains(&row.path)
                && (self.query.is_empty()
                    || row.items.iter().flatten().any(|it| it.path.to_lowercase().contains(&self.query)));
            if !keep && nested.is_none() {
                continue;
            }
            if self.sort == Sort::Tree
                && nested.is_some()
                && let Some(key) = key
            {
                self.branches.insert(key);
            }
            let mut marks = nested.unwrap_or_default();
            if keep && !inherited {
                for side in Side::BOTH {
                    if row.item(side).is_some() {
                        marks[side.index()].include(row.status);
                    }
                }
            } else if !keep && self.sort == Sort::Tree {
                self.ancestors.insert(idx);
            }
            let dir = parent(&row.path);
            if !dir.is_empty() {
                let up = children.entry(canonical(dir, cmp.options.match_case)).or_default();
                for (parent, child) in up.iter_mut().zip(marks) {
                    parent.combine(child);
                }
            }
            if keep || self.sort == Sort::Tree {
                self.marks[idx] = marks;
                self.visible.push(idx);
            }
        }
        self.visible.reverse();
        match self.sort {
            Sort::Tree => self.visible.sort_by_cached_key(|&i| {
                let r = &cmp.rows[i];
                let p = canonical(&r.path, cmp.options.match_case);
                let parts: Vec<_> = p.split('/').collect();
                parts
                    .iter()
                    .enumerate()
                    .map(|(pos, s)| (pos + 1 == parts.len() && !r.is_dir(), s.to_string()))
                    .collect::<Vec<_>>()
            }),
            Sort::Name => self.visible.sort_by_cached_key(|&i| leaf(&cmp.rows[i].path).to_lowercase()),
            Sort::Size(side) => self.visible.sort_by_key(|&i| cmp.rows[i].stamp(side).map(|t| t.size)),
            Sort::Time(side) => self.visible.sort_by_key(|&i| cmp.rows[i].stamp(side).map(|t| t.modified)),
            Sort::Merge => self.visible.sort_by_key(|&i| self.merge.as_ref().map(|m| m.choices[i].label())),
        }
        if self.sort == Sort::Tree {
            std::mem::swap(&mut self.tree, &mut self.visible);
            Guides::build(&mut self.guides, &self.tree, cmp);
            self.apply_folds();
        } else if self.reverse {
            self.visible.reverse();
        }
        self.selected.clear();
        self.anchor = None;
        self.cursor = None;
    }

    // 只在比较、筛选或排序变化时整理树形顺序，点击箭头时直接跳过收起的分支。
    fn apply_folds(&mut self) {
        let Some(cmp) = &self.cmp else { return };
        self.visible.clear();
        if self.collapsed.is_empty() {
            self.visible.extend_from_slice(&self.tree);
            return;
        }
        let case = cmp.options.match_case;
        let mut pos = 0;
        while let Some(&index) = self.tree.get(pos) {
            self.visible.push(index);
            pos += 1;
            let row = &cmp.rows[index];
            if row.is_dir() {
                let mut key = canonical(&row.path, case);
                if self.collapsed.contains(&key) {
                    key.push('/');
                    pos += self.tree[pos..]
                        .partition_point(|&n| canonical(&cmp.rows[n].path, case).starts_with(&key));
                }
            }
        }
    }
    // 跳转差异和选中搜索结果时，只打开通往目标的目录。
    fn reveal(&mut self, indices: impl IntoIterator<Item = usize>) {
        if self.tree.is_empty() || self.collapsed.is_empty() {
            return;
        }
        let Some(cmp) = &self.cmp else { return };
        let mut changed = false;
        for index in indices {
            let path = &cmp.rows[index].path;
            for (end, _) in path.match_indices('/') {
                changed |= self.collapsed.remove(&canonical(&path[..end], cmp.options.match_case));
            }
        }
        if changed {
            self.fold = None;
            self.apply_folds();
        }
    }

    pub fn selection_label(&self) -> String {
        if self.cmp.is_none() {
            return String::new();
        }
        tr!("folders.visible", self.visible.len(), self.selected.len())
    }
    pub fn summary(&self) -> String {
        let Some(cmp) = &self.cmp else { return String::new() };
        let s = &self.counts;
        if cmp.stores.iter().any(|s| s.location.is_empty()) {
            return tr!("folders.summary", s.files, s.folders, s.errors, s.cached);
        }
        tr!("folders.summary_cached", s.describe(), s.elapsed_ms as f64 / 1000., s.cached)
    }
    fn select(&mut self, pos: usize, shift: bool, control: bool) {
        let Some(&i) = self.visible.get(pos) else { return };
        if !control {
            self.selected.clear();
        }
        if shift {
            let from = self.anchor.unwrap_or(pos).min(self.visible.len() - 1);
            self.selected.extend(&self.visible[from.min(pos)..=from.max(pos)]);
        } else {
            if !self.selected.remove(&i) {
                self.selected.insert(i);
            }
            self.anchor = Some(pos);
        }
        self.cursor = Some(pos);
    }
    fn selected_items(&self, only_matches: bool) -> BTreeSet<usize> {
        let Some(cmp) = &self.cmp else {
            return BTreeSet::new();
        };
        let case = cmp.options.match_case;
        let dirs: HashSet<_> = self
            .selected
            .iter()
            .filter_map(|&i| cmp.rows.get(i))
            .filter(|r| r.is_dir())
            .map(|r| canonical(&r.path, case))
            .collect();
        if dirs.is_empty() {
            return self.selected.clone();
        }
        let keep = |&i: &usize| {
            self.selected.contains(&i)
                || cmp.rows[i]
                    .path
                    .match_indices('/')
                    .any(|(pos, _)| dirs.contains(&canonical(&cmp.rows[i].path[..pos], case)))
        };
        if only_matches {
            self.matches().filter(keep).collect()
        } else {
            (0..cmp.rows.len()).filter(keep).collect()
        }
    }

    fn ignore_selected(&mut self) {
        if let Some(cmp) = &self.cmp {
            let only_matches = self.selected.iter().any(|i| self.ancestors.contains(i));
            for i in self.selected_items(only_matches) {
                self.ignored.insert(cmp.rows[i].path.clone());
            }
        }
    }

    fn scope(&self) -> BTreeSet<usize> {
        if !self.filtered() {
            self.selected.clone()
        } else if self.selected.is_empty() {
            self.matches().collect()
        } else {
            self.selected_items(true)
        }
    }
}

impl Tab {
    pub(super) fn install_folders(
        &mut self,
        mut folders: FolderUi,
        work: Work,
        w: &mut Window,
        cx: &mut Context<Self>,
        complete: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let old = &self.folders;
        let same = folders.cmp.as_ref().is_some_and(|cmp| old.same_roots(cmp));
        let query = if same { old.query.clone() } else { value(&self.search, cx).trim().to_lowercase() };
        // 读写期间仍能筛选、排序和展开目录。只重新整理已有数据，不再访问设备。
        if folders.query != query
            || same
                && (folders.filter != old.filter
                    || folders.sort != old.sort
                    || folders.reverse != old.reverse
                    || folders.collapsed != old.collapsed
                    || folders.before_search != old.before_search
                    || folders.ignored != old.ignored)
        {
            if same {
                folders = FolderUi { cmp: folders.cmp, merge: folders.merge, ..old.for_reload() };
            }
            self.run_task(
                work,
                tr!("folders.applying"),
                w,
                cx,
                move |_, _, _| {
                    folders.rebuild(&query);
                    Ok(folders)
                },
                move |s, folders, w, cx| s.install_folders(folders, work, w, cx, complete),
            );
            return;
        }
        if same {
            folders.changed_in_tabs = std::mem::take(&mut self.folders.changed_in_tabs);
            if let (Some(before), Some(after)) = (&self.folders.cmp, &folders.cmp)
                && !self.folders.selected.is_empty()
            {
                // 删除或新增会改变行号，只按仍然可见的路径恢复选中项。
                let selected: HashSet<_> =
                    self.folders.selected.iter().map(|&i| &before.rows[i].path).collect();
                for (pos, &i) in folders.visible.iter().enumerate() {
                    if selected.contains(&after.rows[i].path) {
                        folders.selected.insert(i);
                        folders.cursor = Some(pos);
                    }
                }
                folders.anchor = folders.cursor;
            }
        } else {
            self.scroll = UniformListScrollHandle::new();
        }
        let old = std::mem::replace(&mut self.folders, folders);
        // 释放旧的大目录也要逐个回收文件名，不能挤占界面刷新时间。
        if old.cmp.is_some() {
            cx.background_spawn(async move { drop(old) }).detach();
        }
        complete(self, cx);
    }

    fn verify_selected(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        if self.stale(cx) {
            self.fail(tr!("folders.compare_again_first"), cx);
            return;
        }
        let Some(cmp) = self.folders.cmp.clone() else { return };
        let selection = if self.folders.filtered() {
            self.folders.selected_items(true)
        } else {
            self.folders.selected.clone()
        };
        if selection.is_empty() {
            self.fail(tr!("folders.pick_verify"), cx);
            return;
        }
        let expand = !self.folders.filtered();
        self.run_task(
            Work::Read,
            tr!("folders.verifying"),
            w,
            cx,
            move |_, cfg, job| {
                let mut cmp = cmp;
                let updates = workers(cfg.workers)?.install(|| cmp.verify_rows(&selection, expand, &job))?;
                job.check()?;
                let n = updates.len();
                let different = updates.iter().filter(|(_, r)| r.status.different()).count();
                let errors = updates
                    .iter()
                    .filter(|(_, r)| r.status == Status::Error)
                    .map(|(_, r)| format!("{}    {}", r.path, r.detail))
                    .collect::<Vec<_>>();
                Arc::make_mut(&mut cmp).update_verified(updates);
                Ok((cmp, n, different, errors))
            },
            |s, (cmp, n, different, errors), _, cx| {
                s.folders.cmp = Some(cmp);
                let selected = std::mem::take(&mut s.folders.selected);
                s.folders.rebuild(&value(&s.search, cx));
                s.folders.selected =
                    s.folders.visible.iter().filter(|v| selected.contains(v)).copied().collect();
                s.info(tr!("folders.verified", n, different), cx);
                if !errors.is_empty() {
                    s.show(Dialog::Details(tr!("folders.unverified").into(), errors), cx);
                }
            },
        );
    }
    fn set_filter(&mut self, f: Filter, cx: &mut Context<Self>) {
        self.folders.filter = f;
        self.folders.rebuild(&value(&self.search, cx));
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn stale(&self, cx: &App) -> bool {
        let current = self.session(cx);
        self.loaded.as_ref().is_none_or(|s| {
            s.paths != current.paths || s.options != current.options || s.base != current.base
        })
    }

    fn propose(&mut self, strategy: Strategy, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if !self.can_start(cx) {
            return;
        }
        if self.single.is_some() || self.issues.iter().any(Option::is_some) {
            self.fail(tr!("folders.open_both"), cx);
            return;
        }
        if self.mode == Mode::FolderMerge {
            self.fail(tr!("folders.merge_keeps_inputs"), cx);
            return;
        }
        if self.stale(cx) {
            self.fail(tr!("folders.setup_changed"), cx);
            return;
        }
        let Some(cmp) = self.folders.cmp.as_ref() else { return };
        if matches!(strategy, Strategy::Remove(_) | Strategy::Move(_) | Strategy::Force(_))
            && self.folders.selected.is_empty()
        {
            self.fail(tr!("folders.pick_first"), cx);
            return;
        }
        let selection = self.folders.scope();
        let result = if self.folders.filtered() {
            Plan::filtered(cmp, strategy, &selection)
        } else {
            Plan::build(cmp, strategy, &selection)
        };
        match result {
            Ok(plan) if plan.operations.is_empty() => {
                if plan.skipped.is_empty() {
                    self.info(tr!("folders.nothing_in_direction"), cx);
                } else {
                    let entries =
                        plan.skipped.iter().map(|(i, r)| format!("{}    {r}", cmp.rows[*i].path)).collect();
                    self.show(Dialog::Details(tr!("folders.need_separate").into(), entries), cx);
                }
            }
            Ok(plan) => self.show(Dialog::Plan(Box::new(Review::new(plan, cmp))), cx),
            Err(e) => self.fail(format!("{e:#}"), cx),
        }
    }

    fn execute_plan(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.stale(cx) {
            self.dismiss(w, cx);
            self.fail(tr!("folders.location_changed"), cx);
            return;
        }
        let Some(Dialog::Plan(review)) = self.modal.take() else { return };
        let plan = match review.finish() {
            Ok(plan) => plan,
            Err(e) => {
                self.fail(e.to_string(), cx);
                return;
            }
        };
        let Some(cmp) = self.folders.cmp.clone() else { return };
        let mut folders = self.folders.for_reload();
        let query = value(&self.search, cx);
        self.run_task(
            Work::Save,
            tr!("folders.syncing"),
            w,
            cx,
            move |_, settings, job| {
                let mut cmp = cmp;
                let result = plan.run(&cmp, &settings, &job)?;
                let summary = result.summary();
                let mut lines: Vec<_> = result
                    .errors
                    .iter()
                    .map(|(_, msg)| (tr!("receipt.failed", msg), ReceiptLine::Failed))
                    .collect();
                lines.extend(
                    plan.skipped.iter().map(|(i, msg)| {
                        (tr!("receipt.skipped", cmp.rows[*i].path, msg), ReceiptLine::Skipped)
                    }),
                );
                lines.extend(result.updates.iter().map(|u| {
                    let label = if u.moved {
                        tr!("folders.moved_in")
                    } else if u.stamp.is_none() {
                        tr!("folders.deleted")
                    } else if u.stamp.as_ref().is_some_and(|v| v.is_dir()) {
                        tr!("folders.mkdir")
                    } else {
                        tr!("folders.write")
                    };
                    (tr!("receipt.done", label, u.dest, u.path), ReceiptLine::Done)
                }));
                let retry = result.apply_plan(Arc::make_mut(&mut cmp), plan);
                let failed = result.cancelled || !result.errors.is_empty();
                folders.cmp = Some(cmp);
                folders.rebuild(&query);
                Ok((folders, Receipt { summary, lines, retry }, failed))
            },
            |s, (folders, receipt, failed), w, cx| {
                s.install_folders(folders, Work::Save, w, cx, move |s, cx| {
                    let receipt = Arc::new(receipt);
                    s.folders.receipt = Some(receipt.clone());
                    if failed {
                        s.fail(receipt.summary.clone(), cx);
                        if s.modal.is_none() {
                            s.show(Dialog::Receipt(receipt), cx);
                        }
                    } else {
                        s.info(receipt.summary.clone(), cx);
                    }
                });
            },
        );
    }

    pub(super) fn receipt_dialog(
        &self,
        receipt: &Arc<Receipt>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let data = receipt.clone();
        let list = uniform_list(
            "receipt",
            data.lines.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                range
                    .filter_map(|i| data.lines.get(i))
                    .map(|(line, kind)| {
                        let color = match kind {
                            ReceiptLine::Failed => p.red,
                            ReceiptLine::Skipped => p.amber,
                            ReceiptLine::Done => p.text,
                        };
                        h().h(px(32.)).border_b_1().border_color(p.line).px(px(8.)).child(cut(
                            line.clone(),
                            13.,
                            color,
                        ))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.preview_scroll)
        .size_full();
        let body = v()
            .gap(px(10.))
            .flex_shrink_0()
            .child(strong(receipt.summary.clone(), 14., p.text))
            .child(
                v().relative()
                    .h(px(287.))
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(5.))
                    .child(list)
                    .child(self.preview_motion.list(&self.preview_scroll, cx))
                    .child(Scrollbar::vertical(&self.preview_scroll)),
            )
            .when(receipt.retry.is_some(), |b| b.child(text(tr!("folders.retry_hint"), 12., p.muted)));
        let copy = receipt.clone();
        let mut footer = h()
            .gap(px(8.))
            .child(btn("copy-receipt", "copy", tr!("common.copy_all"), Tone::Border, p).on_click(
                move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        copy.lines.iter().map(|(line, _)| line.as_str()).collect::<Vec<_>>().join("\r\n"),
                    ))
                },
            ))
            .child(self.cancel(tr!("common.close"), p, cx));
        if let Some(plan) = &receipt.retry {
            footer = footer.child(
                btn(
                    "retry",
                    "rotate-cw",
                    tr!("folders.preview_retry", plan.operations.len()),
                    Tone::Primary,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| {
                    if s.stale(cx) {
                        s.dismiss(w, cx);
                        s.fail(tr!("folders.setup_changed_now"), cx);
                        return;
                    }
                    if let (Some(Dialog::Receipt(r)), Some(cmp)) = (&s.modal, &s.folders.cmp)
                        && let Some(plan) = r.retry.clone()
                    {
                        s.show(Dialog::Plan(Box::new(Review::new(plan, cmp))), cx);
                    }
                })),
            );
        }
        modal(770., tr!("folders.sync_log"), p, body, footer)
    }

    fn choose_merge(&mut self, choice: Decision, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        let selected = self.folders.selected_items(true);
        if self
            .folders
            .merge
            .as_ref()
            .is_some_and(|merge| selected.iter().any(|&i| matches!(merge.choices[i], Decision::Edited(_))))
        {
            self.confirm(
                tr!("folders.replace_manual"),
                tr!("folders.replace_manual_detail"),
                tr!("common.replace"),
                w,
                cx,
                move |s, _, cx| s.apply_choice(choice, &selected, cx),
            );
            return;
        }
        self.apply_choice(choice, &selected, cx);
    }

    fn apply_choice(&mut self, choice: Decision, selected: &BTreeSet<usize>, cx: &mut Context<Self>) {
        if let (Some(merge), Some(cmp)) = (&mut self.folders.merge, &self.folders.cmp) {
            if selected.is_empty() {
                self.fail(tr!("folders.pick_conflict"), cx);
                return;
            }
            merge.choose(cmp, selected, choice);
            self.folders.unwritten &= merge.choices.iter().any(|d| matches!(d, Decision::Edited(_)));
            let n = merge.conflicts();
            self.folders.rebuild(&value(&self.search, cx));
            cx.emit(TabEvent::Refresh);
            self.info(tr!("folders.conflicts_left", n), cx);
        }
    }

    fn merge_propose(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        if self.stale(cx) {
            self.fail(tr!("folders.compare_current_paths"), cx);
            return;
        }
        let (Some(cmp), Some(merge)) = (self.folders.cmp.clone(), self.folders.merge.clone()) else { return };
        if merge.conflicts() > 0 {
            self.set_filter(Filter::Issues, cx);
            self.fail(tr!("folders.resolve_remaining"), cx);
            return;
        }
        if value(&self.output, cx).is_empty() {
            self.choose_location(Picker::Folder, "", "", w, cx, |s, path, w, cx| {
                set_input(&s.output, path, w, cx);
                s.merge_propose(w, cx);
            });
            return;
        }
        let path = value(&self.output, cx);
        if path.is_empty() {
            return;
        }
        self.run_task(
            Work::Read,
            tr!("merge.checking_output"),
            w,
            cx,
            move |hub, settings, job| merge.plan(&cmp, hub.folder(&path, &settings)?, &job),
            |s, plan, _, cx| {
                s.info(plan.summary(), cx);
                s.show(Dialog::MergePlan(Arc::new(plan)), cx);
            },
        );
    }

    fn execute_merge(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::MergePlan(plan)) = self.modal.take() else { return };
        let Some(cmp) = self.folders.cmp.clone() else { return };
        self.run(
            tr!("folders.merging"),
            w,
            cx,
            move |_, settings, job| plan.run(&cmp, &settings, &job),
            |s, errors, _, cx| {
                if errors.is_empty() {
                    s.folders.unwritten = false;
                    s.info(tr!("folders.merge_done"), cx);
                } else {
                    s.fail(tr!("folders.merge_failed_count", errors.len()), cx);
                    s.show(Dialog::Details(tr!("folders.unfinished").into(), errors), cx);
                }
            },
        );
    }

    fn open_row(&mut self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(cmp) = self.folders.cmp.as_ref() else { return };
        let r = &cmp.rows[idx];
        if r.is_dir() && cmp.options.recursive && self.folders.sort == Sort::Tree {
            let key = canonical(&r.path, cmp.options.match_case);
            if self.folders.branches.contains(&key) {
                if !self.folders.collapsed.remove(&key) {
                    self.folders.collapsed.insert(key);
                }
                self.animate_fold(Some(idx), w, cx);
                return;
            }
        }
        if matches!(r.status, Status::Skipped | Status::Conflict)
            || r.status == Status::Error && !r.items.iter().flatten().any(|i| i.stamp.issue.is_none())
        {
            self.show(Dialog::Details(r.path.clone(), vec![r.detail.clone()]), cx);
            return;
        }
        if r.is_dir() {
            if !cmp.options.recursive || self.folders.sort != Sort::Tree {
                let paths = Side::BOTH.map(|side| {
                    r.item(side)
                        .filter(|i| i.stamp.issue.is_none())
                        .map_or_else(String::new, |i| cmp.stores[side.index()].path(&i.path))
                });
                cx.emit(TabEvent::Open(Session {
                    mode: Mode::Folders,
                    paths,
                    options: self.options.clone(),
                    ..Default::default()
                }));
            }
            return;
        }
        let paths = Side::BOTH.map(|s| {
            r.item(s)
                .filter(|i| i.stamp.issue.is_none())
                .map_or_else(String::new, |i| cmp.stores[s.index()].path(&i.path))
        });
        let mut mode = Mode::for_path(&r.path);
        let mut base = String::new();
        if paths.iter().all(|p| !p.is_empty())
            && let Some(merge) = &self.folders.merge
            && mode == Mode::Text
            && bucolic::model::extension(&r.path) != "class"
        {
            mode = Mode::Merge;
            if let Some(store) = &merge.base
                && let Some(file) = merge.base_files.get(&canonical(&r.path, cmp.options.match_case))
            {
                base = store.path(&file.path);
            }
        }
        let _ = w;
        let session = Session { mode, paths, base, options: self.options.clone(), ..Default::default() };
        if mode == Mode::Merge {
            let previous = self.folders.merge.as_ref().and_then(|m| match &m.choices[idx] {
                Decision::Edited(bytes) => Some(bytes.clone()),
                _ => None,
            });
            let link = MergeLink {
                owner: cx.entity().downgrade(),
                comparison: Arc::downgrade(cmp),
                index: idx,
                previous,
                paths: session.paths.clone(),
                base: session.base.clone(),
            };
            cx.emit(TabEvent::MergeText(session, Box::new(link)));
        } else {
            cx.emit(TabEvent::Open(session));
        }
    }

    fn activate_row(
        &mut self,
        pos: usize,
        side: Side,
        e: &ClickEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(w, cx);
        self.side = side;
        let m = e.modifiers();
        self.folders.select(pos, m.shift, m.control || m.platform);
        if e.click_count() >= 2
            && let Some(&idx) = self.folders.visible.get(pos)
        {
            self.open_row(idx, w, cx);
        }
        cx.notify();
    }

    pub(super) fn folder_next(&mut self, prev: bool, w: &mut Window, cx: &mut Context<Self>) {
        let f = &mut self.folders;
        let Some(cmp) = &f.cmp else { return };
        let order = f.order();
        let n = order.len();
        if n == 0 {
            return;
        }
        let start = f
            .cursor
            .and_then(|pos| f.visible.get(pos))
            .and_then(|current| order.iter().position(|i| i == current))
            .unwrap_or(if prev { 0 } else { n - 1 });
        for offset in 1..=n {
            let pos = if prev { (start + n - offset) % n } else { (start + offset) % n };
            let index = order[pos];
            let row = &cmp.rows[index];
            if !f.ancestors.contains(&index)
                && (row.status == Status::Error || !row.is_dir() && row.status.different())
            {
                f.reveal([index]);
                let Some(pos) = f.visible.iter().position(|&i| i == index) else { return };
                f.select(pos, false, false);
                self.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                self.focus.focus(w, cx);
                cx.notify();
                return;
            }
        }
        self.info(tr!("folders.no_more_differences"), cx);
    }

    pub(super) fn folder_key(&mut self, k: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        let f = &mut self.folders;
        let n = f.visible.len();
        if n == 0 {
            return;
        }
        let ctrl = k.modifiers.control || k.modifiers.platform;
        match (ctrl, k.key.as_str()) {
            (true, "a") => f.selected.extend(f.visible.iter().copied()),
            (true, "right") => self.propose(Strategy::Copy(Side::Left), w, cx),
            (true, "left") => self.propose(Strategy::Copy(Side::Right), w, cx),
            (false, "up" | "down" | "home" | "end" | "pageup" | "pagedown") => {
                let page = page_rows(&self.scroll, self.shared.settings.borrow().font_size as f32);
                let pos = match k.key.as_str() {
                    "home" => 0,
                    "end" => n - 1,
                    "up" => f.cursor.unwrap_or(0).saturating_sub(1),
                    "pageup" => f.cursor.unwrap_or(0).saturating_sub(page),
                    "pagedown" => (f.cursor.unwrap_or(0) + page).min(n - 1),
                    _ => f.cursor.map_or(0, |i| (i + 1).min(n - 1)),
                };
                f.select(pos, k.modifiers.shift, false);
                self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            (false, "left" | "right") if f.sort == Sort::Tree && self.options.recursive => {
                if let (Some(pos), Some(cmp)) = (f.cursor, &f.cmp) {
                    let index = f.visible[pos];
                    let row = &cmp.rows[index];
                    let folded = f.collapsed.contains(&canonical(&row.path, cmp.options.match_case));
                    if row.is_dir() && folded == (k.key == "right") {
                        self.open_row(index, w, cx);
                    }
                }
            }
            (false, "enter") => {
                if let Some(pos) = f.cursor {
                    let idx = f.visible[pos];
                    self.open_row(idx, w, cx);
                }
            }
            (false, "delete") => self.propose(Strategy::Remove(self.side), w, cx),
            (false, "f2") => self.rename_current(w, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

const MERGE_WIDTH: f32 = 88.;

fn pane_divider(p: Palette) -> Div {
    div().w_px().h_full().flex_shrink_0().bg(p.line)
}

fn sortable(
    id: &'static str,
    label: &'static str,
    width: f32,
    sort: Sort,
    folders: &FolderUi,
    p: Palette,
    cx: &mut Context<Tab>,
) -> Stateful<Div> {
    let (current, reverse) = (folders.sort, folders.reverse);
    h().id(id)
        .gap(px(3.))
        .h_full()
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .when(width > 0., |s| s.w(px(width)).flex_shrink_0())
        .when(width == 0., |s| s.flex_1())
        .when(matches!(sort, Sort::Size(_)), |s| s.justify_end())
        .child(text(label, 12., if current == sort { p.text } else { p.muted }))
        .when(sort == current, |s| {
            s.child(icon(if reverse { "chevron-down" } else { "chevron-up" }, 13., p.accent))
        })
        .on_click(cx.listener(move |s, _, _, cx| {
            if s.folders.sort == sort {
                s.folders.reverse = !s.folders.reverse;
            } else {
                s.folders.sort = sort;
                s.folders.reverse = false;
            }
            s.folders.rebuild(&value(&s.search, cx));
            cx.notify();
        }))
}

impl Tab {
    fn has_folder_list(&self) -> bool {
        self.folders.cmp.is_some() && (self.single.is_some() || self.issues.iter().all(Option::is_none))
    }

    pub(super) fn folder_actions_inline(&self, w: &Window) -> bool {
        // 英文按钮更宽，需要更大的窗口才放得下。
        let least = if bucolic::i18n::language() == Language::En { 1500. } else { 1280. };
        self.has_folder_list() && w.viewport_size().width >= px(least)
    }

    pub(super) fn folder_toolbar(&self, p: Palette, narrow: bool, cx: &mut Context<Self>) -> Div {
        let mut bar = h().gap(px(2.)).h(px(28.));
        if let Some(side) = self.single {
            return bar
                .child(strong(tr!("folders.side_preview", side), 13., p.accent))
                .child(
                    btn("add-other", "folder-open", tr!("folders.open_other", side.other()), Tone::Ghost, p)
                        .on_click(cx.listener(move |s, _, w, cx| s.pick(Slot::Path(side.other()), w, cx))),
                )
                .child(
                    btn("more", "ellipsis", tr!("folders.more"), Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, _, cx| s.show(Dialog::More, cx))),
                )
                .child(flex());
        }
        if self.mode == Mode::FolderMerge {
            let n = self.folders.merge.as_ref().map_or(0, FolderMerge::conflicts);
            bar = bar
                .child(
                    btn("take-left", "arrow-left", tr!("merge.take_left"), Tone::Ghost, p).on_click(
                        cx.listener(|s, _, w, cx| s.choose_merge(Decision::Use(Side::Left), w, cx)),
                    ),
                )
                .child(
                    btn("take-right", "arrow-right", tr!("merge.take_right"), Tone::Ghost, p).on_click(
                        cx.listener(|s, _, w, cx| s.choose_merge(Decision::Use(Side::Right), w, cx)),
                    ),
                )
                .child(
                    btn("skip-choice", "minus", tr!("common.ignore"), Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.choose_merge(Decision::Skip, w, cx))),
                )
                .child(
                    btn(
                        "conflicts",
                        "triangle-alert",
                        tr!("folders.pending", n),
                        if n == 0 { Tone::Ghost } else { Tone::Danger },
                        p,
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.set_filter(Filter::Issues, cx))),
                )
                .child(
                    btn("do-merge", "git-merge", tr!("folders.merge_preview"), Tone::Primary, p)
                        .on_click(cx.listener(|s, _, w, cx| s.merge_propose(w, cx))),
                );
        } else {
            bar = bar
                .child(
                    btn("copy-l", "arrow-left", tr!("folders.copy_left"), Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.propose(Strategy::Copy(Side::Right), w, cx))),
                )
                .child(
                    btn("copy-r", "arrow-right", tr!("folders.copy_right"), Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.propose(Strategy::Copy(Side::Left), w, cx))),
                )
                .child(
                    btn(
                        "sync",
                        "refresh-cw",
                        if narrow { tr!("folders.both_ways") } else { tr!("strategy.newer") },
                        if self.mode == Mode::Sync { Tone::Primary } else { Tone::Ghost },
                        p,
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.propose(Strategy::Newer, w, cx))),
                );
        }
        bar.child(sep(p))
            .when(self.mode != Mode::FolderMerge, |b| {
                b.child(
                    btn("verify", "scan-search", tr!("folders.verify_selected"), Tone::Ghost, p)
                        .on_click(cx.listener(|s, _, w, cx| s.verify_selected(w, cx))),
                )
            })
            .child(
                btn(
                    "more",
                    "ellipsis",
                    if narrow { tr!("common.more") } else { tr!("folders.more") },
                    Tone::Ghost,
                    p,
                )
                .on_click(cx.listener(|s, _, _, cx| s.show(Dialog::More, cx))),
            )
            .child(flex())
            .child(
                btn(
                    "prev-diff",
                    "chevron-up",
                    if narrow { "" } else { tr!("common.previous") },
                    Tone::Ghost,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.folder_next(true, w, cx))),
            )
            .child(
                btn(
                    "next-diff",
                    "chevron-down",
                    if narrow { "" } else { tr!("common.next") },
                    Tone::Ghost,
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.folder_next(false, w, cx))),
            )
    }

    fn filters(&self, p: Palette, narrow: bool, cx: &mut Context<Self>) -> Div {
        let f = &self.folders;
        let mut bar = h().gap(px(2.)).h(px(32.)).px(px(7.)).flex_shrink_0().bg(p.panel);
        if let Some(cmp) = &f.cmp {
            let r = &f.counts;
            for (i, (filter, label, n)) in [
                (Filter::All, tr!("common.all"), cmp.rows.len()),
                (Filter::Diff, tr!("common.difference"), r.different()),
                (Filter::Left, tr!("status.left_only"), r.left),
                (Filter::Right, tr!("status.right_only"), r.right),
                (Filter::Changed, tr!("status.different"), r.changed),
                (Filter::Same, tr!("status.same"), r.same),
                (Filter::Issues, tr!("folders.issues"), r.errors + r.conflicts),
            ]
            .into_iter()
            .enumerate()
            {
                if self.single.is_some() && !matches!(filter, Filter::All | Filter::Issues) {
                    continue;
                }
                if filter == Filter::Issues && n == 0 && self.mode != Mode::FolderMerge {
                    continue;
                }
                let value = if narrow || self.mode == Mode::FolderMerge && filter == Filter::Issues {
                    label.to_string()
                } else {
                    format!("{label}  {n}")
                };
                let tint = match filter {
                    Filter::Left => Some(Status::LeftOnly),
                    Filter::Right => Some(Status::RightOnly),
                    Filter::Changed => Some(Status::Changed),
                    Filter::Same => Some(Status::Same),
                    Filter::Issues => Some(Status::Error),
                    _ => None,
                };
                bar = bar.child(
                    chip(("filter", i), value, f.filter == filter, p)
                        .when_some(tint, |b, status| b.text_color(p.status(status)))
                        .on_click(cx.listener(move |s, _, _, cx| s.set_filter(filter, cx))),
                );
            }
            let flat = f.sort != Sort::Tree;
            let collapsed = f.tree.len() > f.visible.len();
            bar = bar
                .child(flex())
                .child(div().w(px(if narrow { 168. } else { 238. })).child(
                    compact_input(&self.search, p).prefix(icon("search", 14., p.muted)).cleanable(true),
                ))
                .child(sep(p))
                .child(
                    chip(
                        "tree-mode",
                        if flat { tr!("folders.tree_view") } else { tr!("folders.flat_view") },
                        flat,
                        p,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.folders.sort = if flat { Sort::Tree } else { Sort::Name };
                        s.folders.reverse = false;
                        s.folders.rebuild(&value(&s.search, cx));
                        cx.notify();
                    })),
                )
                .when(!f.branches.is_empty() && self.options.recursive, |b| {
                    b.child(
                        btn(
                            "toggle-all",
                            if collapsed { "chevrons-down-up" } else { "chevrons-up-down" },
                            if collapsed { tr!("folders.expand_all") } else { tr!("folders.collapse_all") },
                            Tone::Ghost,
                            p,
                        )
                        .h(px(24.))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let f = &mut s.folders;
                            if collapsed {
                                f.collapsed.retain(|key| !f.branches.contains(key));
                            } else {
                                f.collapsed.extend(f.branches.iter().cloned());
                            }
                            s.animate_fold(None, w, cx);
                        })),
                    )
                });
        }
        bar
    }

    fn columns(&self, p: Palette, narrow: bool, cx: &mut Context<Self>) -> Div {
        let f = &self.folders;
        let side = |s: Side, cx: &mut Context<Self>| {
            let left = s == Side::Left;
            h().flex_1()
                .h_full()
                .pl(px(10.))
                .pr(px(10.))
                .gap(px(12.))
                .border_b_1()
                .border_color(if s == self.side { p.accent } else { p.line })
                .when(s == self.side, |b| b.bg(p.pane))
                .child(sortable(
                    if left { "ln" } else { "rn" },
                    if left { tr!("folders.left_name") } else { tr!("folders.right_name") },
                    0.,
                    Sort::Name,
                    f,
                    p,
                    cx,
                ))
                .child(sortable(
                    if left { "ls" } else { "rs" },
                    tr!("common.size"),
                    74.,
                    Sort::Size(s),
                    f,
                    p,
                    cx,
                ))
                .child(sortable(
                    if left { "lt" } else { "rt" },
                    tr!("common.modified"),
                    if narrow { 80. } else { 138. },
                    Sort::Time(s),
                    f,
                    p,
                    cx,
                ))
        };
        let header = h().bg(p.panel).border_t_1().border_color(p.line).h(px(24.)).flex_shrink_0();
        if let Some(active) = self.single {
            return header.child(side(active, cx));
        }
        let middle = if f.merge.is_some() {
            sortable("merge-method", tr!("folders.merge_method"), MERGE_WIDTH, Sort::Merge, f, p, cx)
                .justify_center()
                .bg(p.subtle)
                .border_b_1()
                .border_x_1()
                .border_color(p.line)
                .into_any_element()
        } else {
            pane_divider(p).into_any_element()
        };
        header.child(side(Side::Left, cx)).child(middle).child(side(Side::Right, cx))
    }

    // 系统缩放后，列表会把每一行对齐到实际像素。开合动画使用同一高度，避免越往下误差越大。
    fn folder_row_height(&self, w: &Window) -> f32 {
        let font = self.shared.settings.borrow().font_size as f32;
        w.pixel_snap(px(row_height(font))).into()
    }

    fn folder_row(
        &self,
        index: usize,
        pos: usize,
        height: f32,
        p: Palette,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let f = &self.folders;
        let cmp = f.cmp.as_ref().unwrap();
        let row = &cmp.rows[index];
        let selected = f.selected.contains(&index);
        let flat = f.sort != Sort::Tree;
        let guides = f.guides.get(index).copied().unwrap_or_default();
        let size = self.shared.settings.borrow().font_size as f32;
        let detail_size = size.min(12.);
        let ancestor = f.ancestors.contains(&index);
        let issue = !ancestor && row.status == Status::Error;
        let dir = row.is_dir().then(|| canonical(&row.path, cmp.options.match_case));
        let branch = dir.as_ref().is_some_and(|key| f.branches.contains(key));
        let collapsed = dir.as_ref().is_some_and(|key| f.collapsed.contains(key));
        let cell = |side: Side| {
            let item = row.item(side);
            let toggle = branch && item.is_some_and(|it| it.stamp.is_dir());
            let mut line = h()
                .id(if side == Side::Left { "left-cell" } else { "right-cell" })
                .relative()
                .h_full()
                .flex_1()
                .gap(px(12.))
                .pl(px(4.))
                .pr(px(10.))
                .border_l_2()
                .border_color(transparent_black())
                .cursor_pointer()
                .overflow_hidden()
                .when(selected && self.side == side, |s| s.border_color(p.accent))
                .when(guides.indent() > px(0.), |s| s.child(guides.paint(side, item.is_some(), toggle, p)))
                .on_click(cx.listener(move |s, e, w, cx| s.activate_row(pos, side, e, w, cx)));
            if let Some(item) = item {
                let is_dir = item.stamp.is_dir();
                let name = if flat { item.path.as_str() } else { leaf(&item.path) };
                let mut title = h().flex_1().h_full().gap(px(4.)).pl(guides.indent()).overflow_hidden();
                if toggle {
                    title = title.child(
                        h().id(if side == Side::Left { "toggle-l" } else { "toggle-r" })
                            .w(px(15.))
                            .h_full()
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(4.))
                            .hover(move |s| s.bg(p.hover))
                            .child(icon(
                                if collapsed { "chevron-right" } else { "chevron-down" },
                                13.,
                                p.muted,
                            ))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                cx.stop_propagation();
                                s.open_row(index, w, cx);
                            })),
                    );
                } else if !flat {
                    title = title.child(div().w(px(15.)).flex_shrink_0());
                }
                let (glyph, ink) = if is_dir && self.single.is_none() {
                    f.marks[index][side.index()].folder(size, p)
                } else {
                    let status = (self.single.is_none() || issue).then_some(row.status);
                    (
                        file_icon(item.stamp.kind, name, size, p, status),
                        status.map_or(p.text, |s| p.status(s)),
                    )
                };
                title = title.child(glyph).child(cut(name.to_owned(), size, ink));
                if issue
                    && (self.single.is_some()
                        || item.stamp.issue.is_some()
                        || row.detail.starts_with(side.label())
                        || side == Side::Left && !row.detail.starts_with(Side::Right.label()))
                {
                    let message = item.stamp.issue.as_ref().unwrap_or(&row.detail);
                    return line.child(title).child(
                        h().id("read-error")
                            .gap(px(4.))
                            .child(icon("circle-alert", 14., p.status(Status::Error)))
                            .child(cut(
                                tr!("folders.unreadable", message),
                                detail_size,
                                p.status(Status::Error),
                            ))
                            .w(px(if narrow { 160. } else { 230. }))
                            .flex_shrink_0()
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(row) = s.folders.cmp.as_ref().and_then(|c| c.rows.get(index)) {
                                    s.show(Dialog::Details(row.path.clone(), vec![row.detail.clone()]), cx);
                                }
                            })),
                    );
                }
                let mut time = format_time(item.stamp.modified);
                if narrow {
                    time.truncate(time.len().min(10));
                }
                line = line
                    .child(title)
                    .child(
                        cut(
                            if is_dir { String::new() } else { item.stamp.size_label() },
                            detail_size,
                            p.muted,
                        )
                        .text_right()
                        .w(px(74.))
                        .flex_shrink_0(),
                    )
                    .child(
                        cut(
                            time,
                            detail_size,
                            if !is_dir && row.newer() == Some(side) && row.status == Status::Changed {
                                p.status(Status::Changed)
                            } else {
                                p.muted
                            },
                        )
                        .w(px(if narrow { 80. } else { 138. }))
                        .flex_shrink_0(),
                    );
            } else if issue {
                line = line
                    .child(cut(row.detail.clone(), detail_size, p.status(Status::Error)).pl(guides.indent()));
            }
            line
        };
        h().id(("row", index))
            .h(px(height))
            .w_full()
            .border_b_1()
            .border_color(p.line.opacity(0.55))
            .when(selected, |s| s.bg(p.active))
            .hover(move |s| s.bg(if selected { p.active } else { p.hover }))
            .child(cell(self.single.unwrap_or(Side::Left)))
            .when(self.single.is_none(), |line| {
                let Some(merge) = &f.merge else {
                    return line.child(pane_divider(p)).child(cell(Side::Right));
                };
                let choice = &merge.choices[index];
                let label = if ancestor {
                    ""
                } else if issue {
                    tr!("status.read_failed")
                } else {
                    choice.label()
                };
                let ink = if matches!(choice, Decision::Conflict(_)) {
                    p.status(Status::Conflict)
                } else {
                    p.status(row.status)
                };
                line.child(
                    h().id("row-merge-method")
                        .w(px(MERGE_WIDTH))
                        .flex_shrink_0()
                        .h_full()
                        .justify_center()
                        .border_x_1()
                        .border_color(p.line)
                        .cursor_pointer()
                        .child(text(label, detail_size, ink).whitespace_nowrap())
                        .on_click(cx.listener(move |s, e, w, cx| {
                            if issue {
                                if let Some(row) = s.folders.cmp.as_ref().and_then(|c| c.rows.get(index)) {
                                    s.show(Dialog::Details(row.path.clone(), vec![row.detail.clone()]), cx);
                                }
                            } else {
                                s.activate_row(pos, s.side, e, w, cx);
                            }
                        })),
                )
                .child(cell(Side::Right))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                    s.side = s.single.unwrap_or(if e.position.x < w.viewport_size().width / 2. {
                        Side::Left
                    } else {
                        Side::Right
                    });
                    if !s.folders.selected.contains(&index) {
                        s.folders.select(pos, false, false);
                    }
                    s.show(Dialog::More, cx);
                }),
            )
    }

    fn animate_fold(&mut self, anchor: Option<usize>, w: &Window, cx: &mut Context<Self>) {
        self.motion.stop();
        let height = self.folder_row_height(w);
        let f = &mut self.folders;
        let old = std::mem::take(&mut f.visible);
        f.apply_folds();
        f.fold = None;
        f.selected.clear();
        f.anchor = None;
        f.cursor = None;
        if let Some(pos) = anchor.and_then(|i| f.visible.iter().position(|v| *v == i)) {
            f.select(pos, false, false);
        }
        cx.notify();
        let scroll = self.scroll.0.borrow();
        let view = f32::from(scroll.base_handle.bounds().size.height);
        if old.len() == f.visible.len() || view <= 0. || cx.reduce_motion() {
            return;
        }
        let offset = scroll.base_handle.offset();
        let start = f32::from(offset.y);
        let end = start.max((view - height * f.visible.len() as f32).min(0.));
        scroll.base_handle.set_offset(point(offset.x, px(end)));
        // 和静止列表一样，先计算所点文件夹在窗口中的位置，再对齐像素。
        let origin = scroll.base_handle.bounds().origin.y;
        let align = |offset: f32| {
            let y = (f.cursor.unwrap_or(0) as f64 * f64::from(height) + f64::from(offset)) as f32;
            let absolute = origin + px(y);
            offset + f32::from(w.pixel_snap(absolute) - absolute)
        };
        f.fold = Some(Fold::new(&old, &f.visible, align(start), align(end), view, height));
    }

    pub(super) fn folder_view(&mut self, p: Palette, w: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = w.viewport_size().width < px(1150.);
        let mut root = v().flex_1().size_full().overflow_hidden().bg(p.panel);
        if !self.has_folder_list() {
            let mut row = h().flex_1().items_stretch().min_h_0();
            for side in Side::BOTH {
                let left = side == Side::Left;
                let path = value(&self.paths[side.index()], cx);
                let shown = !path.is_empty();
                let color = if left { p.blue } else { p.green };
                if !left {
                    row = row.child(div().w_px().bg(p.line));
                }
                row = row.child(
                    v().id(("folder-pane", side.index()))
                        .flex_1()
                        .justify_center()
                        .items_center()
                        .gap(px(12.))
                        .px(px(18.))
                        .pb(px(35.))
                        .child(h().size(px(40.)).justify_center().child(icon(
                            if shown { "folder-check" } else { "folder-open" },
                            31.,
                            color,
                        )))
                        .child(strong(
                            if shown { compact_path(&path, 36) } else { tr!("folders.choose_side", side) },
                            17.,
                            p.text,
                        ))
                        .child(text(
                            if self.issues[side.index()].is_some() {
                                tr!("folders.check_access")
                            } else if shown {
                                tr!("folders.selected_ready")
                            } else {
                                tr!("folders.drop_hint")
                            },
                            13.,
                            p.muted,
                        ))
                        .child(
                            h().gap(px(9.))
                                .mt(px(6.))
                                .child(
                                    btn(
                                        ("pick-folder", side.index()),
                                        "folder-open",
                                        if shown {
                                            tr!("folders.change_folder")
                                        } else {
                                            tr!("common.choose_folder")
                                        },
                                        Tone::Border,
                                        p,
                                    )
                                    .on_click(
                                        cx.listener(move |s, _, w, cx| s.pick(Slot::Path(side), w, cx)),
                                    ),
                                )
                                .child(
                                    btn(
                                        ("pick-cloud", side.index()),
                                        "cloud",
                                        tr!("nav.remote"),
                                        Tone::Border,
                                        p,
                                    )
                                    .on_click(
                                        cx.listener(move |s, _, w, cx| s.remote(Slot::Path(side), w, cx)),
                                    ),
                                ),
                        )
                        .on_drop(cx.listener(move |s, paths: &ExternalPaths, w, cx| {
                            cx.stop_propagation();
                            s.dropped(paths, Some(side), w, cx);
                        })),
                );
            }
            return root.child(row);
        }
        if !self.folder_actions_inline(w) {
            root = root.child(self.folder_toolbar(p, narrow, cx).px(px(7.)).flex_shrink_0());
        }
        root = root.child(self.filters(p, narrow, cx)).child(self.columns(p, narrow, cx));
        if self.folders.visible.is_empty() {
            return root.child(empty("list-filter", tr!("browser.no_matches"), tr!("folders.empty"), p));
        }
        // 底色延伸到列表末尾，短目录和展开动画都能看清当前一侧。
        let mut area = v().relative().flex_1().overflow_hidden();
        if self.single.is_none() {
            let pane = |side| flex().h_full().when(self.side == side, |s| s.bg(p.pane));
            let middle = if self.folders.merge.is_some() {
                div().w(px(MERGE_WIDTH)).h_full().border_x_1().border_color(p.line).bg(p.subtle)
            } else {
                pane_divider(p)
            };
            area = area.child(
                h().absolute().inset_0().child(pane(Side::Left)).child(middle).child(pane(Side::Right)),
            );
        }
        let height = self.folder_row_height(w);
        if let Some(fold) = &self.folders.fold {
            let t = (fold.start.elapsed().as_secs_f32() / 0.195).min(1.);
            if t < 1. {
                w.request_animation_frame();
                let t = t * t * (3. - 2. * t);
                let progress = if fold.expanding { t } else { 1. - t };
                for band in &fold.bands {
                    let edge = |i: usize| band.closed[i] + (band.open[i] - band.closed[i]) * progress;
                    let (top, bottom) = (edge(0), edge(1));
                    if bottom <= top || bottom <= 0. {
                        continue;
                    }
                    let first = (-top / height).floor().max(0.) as usize;
                    let limit = ((bottom - top) / height).ceil() as usize;
                    let mut strip =
                        div().absolute().w_full().top(px(top)).h(px(bottom - top)).overflow_hidden();
                    for (i, &index) in band.rows.iter().enumerate().take(limit).skip(first) {
                        strip = strip.child(
                            self.folder_row(index, 0, height, p, narrow, cx)
                                .absolute()
                                .top(px(i as f32 * height)),
                        );
                    }
                    area = area.child(strip);
                }
                // 过渡中的旧行只用于绘制，避免按旧下标误操作新列表。
                return root.child(
                    area.child(Scrollbar::vertical(&self.scroll)).child(div().absolute().inset_0().occlude()),
                );
            }
            self.folders.fold = None;
        }
        let list = uniform_list(
            "folder-list",
            self.folders.visible.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter(|&i| i < s.folders.visible.len())
                    .map(|i| s.folder_row(s.folders.visible[i], i, height, p, narrow, cx))
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        root.child(
            area.child(list)
                .child(self.motion.list(&self.scroll, cx))
                .child(Scrollbar::vertical(&self.scroll)),
        )
    }
}

impl Tab {
    pub(super) fn preview(&self, review: &Review, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let dangerous = review.dangerous();
        let backed = self.shared.settings.borrow().backup;
        let plan = review.plan.clone();
        let list = uniform_list(
            "operations",
            plan.operations.len() + plan.skipped.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let mut row = h()
                            .id(("operation", i))
                            .w_full()
                            .h(px(34.))
                            .border_b_1()
                            .border_color(p.subtle)
                            .px(px(8.))
                            .gap(px(9.));
                        if let Some(op) = plan.operations.get(i) {
                            let enabled = matches!(&s.modal,Some(Dialog::Plan(r)) if r.enabled(i));
                            let color = if !enabled {
                                p.faint
                            } else if op.removes() {
                                p.red
                            } else if op.overwrite() {
                                p.amber
                            } else {
                                p.accent
                            };
                            row = row
                                .cursor_pointer()
                                .hover(move |h| h.bg(p.hover))
                                .child(check(("include", i), "", enabled, p))
                                .child(strong(op.action.label(), 12.5, color).w(px(78.)))
                                .child(
                                    text(
                                        if op.overwrite() {
                                            tr!("common.overwrite")
                                        } else if op.removes() {
                                            tr!("common.remove")
                                        } else {
                                            tr!("common.add_new")
                                        },
                                        12.,
                                        color,
                                    )
                                    .w(px(40.)),
                                )
                                .child(
                                    cut(op.key.clone(), 13., if enabled { p.text } else { p.faint }).flex_1(),
                                )
                                .child(text(
                                    if matches!(op.action, Action::Mkdir(_))
                                        || op.old.as_ref().is_some_and(|t| t.is_dir())
                                    {
                                        tr!("common.folder").into()
                                    } else {
                                        format_size(op.source.as_ref().map_or_else(
                                            || op.old.as_ref().map_or(0, |s| s.size),
                                            |i| i.stamp.size,
                                        ))
                                    },
                                    12.,
                                    p.muted,
                                ))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(Dialog::Plan(r)) = &mut s.modal {
                                        r.toggle(i);
                                        cx.notify();
                                    }
                                }));
                        } else if let Some((idx, reason)) = plan.skipped.get(i - plan.operations.len()) {
                            let path = s
                                .folders
                                .cmp
                                .as_ref()
                                .and_then(|cmp| cmp.rows.get(*idx))
                                .map_or("", |r| r.path.as_str());
                            row = row
                                .child(text(tr!("folders.skip"), 12., p.amber))
                                .child(cut(format!("{path}    {reason}"), 12., p.muted).flex_1());
                        }
                        row
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.preview_scroll)
        .size_full();
        let mut controls = h().gap(px(8.)).child(
            check("all-operations", tr!("common.select_all"), review.all(), p).on_click(cx.listener(
                |s, _, _, cx| {
                    if let Some(Dialog::Plan(r)) = &mut s.modal {
                        r.select_all(!r.all());
                        cx.notify();
                    }
                },
            )),
        );
        if !matches!(review.plan.strategy, Strategy::Move(_) | Strategy::Remove(_)) {
            controls = controls.child(
                btn("only-new", "file-plus", tr!("folders.only_new"), Tone::Border, p).on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(Dialog::Plan(r)) = &mut s.modal {
                            r.new_files_only();
                            cx.notify();
                        }
                    },
                )),
            );
            if matches!(review.plan.strategy, Strategy::Mirror(_)) {
                controls = controls.child(
                    btn("no-deletes", "shield", tr!("folders.no_deletes"), Tone::Border, p).on_click(
                        cx.listener(|s, _, _, cx| {
                            if let Some(Dialog::Plan(r)) = &mut s.modal {
                                r.no_removals();
                                cx.notify();
                            }
                        }),
                    ),
                );
            }
        }
        let body = v()
            .gap(px(10.))
            .flex_shrink_0()
            .child(strong(review.summary(), 13., p.text))
            .child(controls.child(flex()).child(text(
                if backed { tr!("folders.backup_on") } else { tr!("folders.backup_off") },
                12.5,
                if backed { p.muted } else { p.red },
            )))
            .child(
                v().h(px(286.))
                    .relative()
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(6.))
                    .child(list)
                    .child(self.preview_motion.list(&self.preview_scroll, cx))
                    .child(Scrollbar::vertical(&self.preview_scroll)),
            )
            .child(text(tr!("folders.review_hint"), 12., p.muted));
        let mut footer = h().gap(px(10.)).child(self.cancel(tr!("common.cancel"), p, cx));
        if review.any() {
            footer = footer.child(
                btn(
                    "commit",
                    "check",
                    if dangerous { tr!("folders.run_with_delete") } else { tr!("folders.run") },
                    if dangerous { Tone::Destructive } else { Tone::Primary },
                    p,
                )
                .on_click(cx.listener(|s, _, w, cx| s.execute_plan(w, cx))),
            );
        }
        modal(800., &tr!("folders.sync_preview", review.plan.strategy.label()), p, body, footer)
    }

    pub(super) fn merge_preview(
        &self,
        plan: &Arc<MergePlan>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let list_plan = plan.clone();
        let list = uniform_list(
            "merged-files",
            plan.files.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                range
                    .map(|i| {
                        let f = &list_plan.files[i];
                        h().w_full()
                            .h(px(31.))
                            .gap(px(10.))
                            .px(px(9.))
                            .border_b_1()
                            .border_color(p.line)
                            .child(text(f.decision.label(), 12., p.accent).w(px(70.)))
                            .child(cut(f.key.clone(), 13., p.text).flex_1())
                            .child(text(
                                if f.old.is_some() { tr!("common.overwrite") } else { tr!("common.add_new") },
                                12.,
                                if f.old.is_some() { p.amber } else { p.green },
                            ))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.preview_scroll)
        .size_full();
        modal(
            715.,
            tr!("folders.merge_preview"),
            p,
            v().gap(px(12.))
                .child(text(tr!("folders.output_to", plan.target.location), 13., p.muted))
                .child(strong(plan.summary(), 14., p.text))
                .child(
                    v().h(px(260.))
                        .flex_shrink_0()
                        .relative()
                        .child(list)
                        .child(self.preview_motion.list(&self.preview_scroll, cx))
                        .child(Scrollbar::vertical(&self.preview_scroll)),
                ),
            h().gap(px(9.)).child(self.cancel(tr!("common.cancel"), p, cx)).child(
                btn("merge", "git-merge", tr!("folders.confirm_merge"), Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.execute_merge(w, cx))),
            ),
        )
    }

    fn export(&mut self, kind: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if !self.can_start(cx) {
            return;
        }
        let Some(cmp) = self.folders.cmp.clone() else { return };
        let side = self.side;
        let (label, name, ext) = match kind {
            0 => (tr!("actions.export_report"), tr!("folders.report_html_name"), "html"),
            1 => (tr!("folders.export_table"), tr!("folders.report_csv_name"), "csv"),
            2 => (tr!("folders.save_snapshot"), tr!("folders.snapshot_name"), "bcsnap"),
            3 => (tr!("folders.pack_zip"), tr!("folders.zip_name"), "zip"),
            _ => (tr!("folders.export_results"), tr!("folders.report_json_name"), "json"),
        };
        picker(
            rfd::AsyncFileDialog::new().set_title(label).set_file_name(name).add_filter(label, &[ext]),
            Picker::Save,
            w,
            cx,
            move |s, path, w, cx| {
                s.run(
                    tr!("folders.exporting"),
                    w,
                    cx,
                    move |_, _, job| {
                        match kind {
                            2 => cmp.snapshot(side).save(&path)?,
                            3 => pack_zip(&path, &cmp.stores[side.index()], &cmp.snapshot(side).files)?,
                            _ => bucolic::report::folders(&cmp, false).save(&path, &job)?,
                        }
                        Ok(path)
                    },
                    |s, path, _, cx| s.info(tr!("actions.saved_to", path.display()), cx),
                );
            },
        );
    }

    fn find_duplicates(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(cmp) = self.folders.cmp.clone() else { return };
        self.dismiss(w, cx);
        self.run_task(
            Work::Read,
            tr!("folders.finding_duplicates"),
            w,
            cx,
            move |_, cfg, job| workers(cfg.workers)?.install(|| cmp.duplicates(&job)),
            |s, groups, _, cx| {
                let n = groups.len();
                s.info(tr!("folders.duplicates_found", n), cx);
                if n > 0 {
                    let lines = groups
                        .iter()
                        .enumerate()
                        .map(|(i, g)| {
                            let names =
                                g.iter().map(|(side, path)| format!("{side}    {path}")).collect::<Vec<_>>();
                            tr!("folders.duplicate_group", i + 1, names.join("\n"))
                        })
                        .collect();
                    s.show(Dialog::Details(tr!("folders.duplicates_title").into(), lines), cx);
                }
            },
        );
    }

    fn rename_current(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        if !self.can_start(cx) {
            return;
        }
        if self.mode == Mode::FolderMerge {
            self.fail(tr!("folders.rename_in_compare"), cx);
            return;
        }
        if self.folders.selected.len() != 1 {
            self.fail(tr!("folders.pick_one"), cx);
            return;
        }
        let Some(cmp) = &self.folders.cmp else { return };
        let idx = *self.folders.selected.first().unwrap();
        if self.folders.ancestors.contains(&idx) {
            self.fail(tr!("folders.clear_filter_parent"), cx);
            return;
        }
        if cmp.rows[idx].status == Status::Error {
            self.fail(tr!("folders.cannot_rename"), cx);
            return;
        }
        let Some(item) = cmp.rows[idx].item(self.side) else {
            self.fail(tr!("folders.no_file_side"), cx);
            return;
        };
        let f = field(leaf(&item.path), tr!("folders.new_name"), w, cx);
        f.update(cx, |f, cx| f.focus(w, cx));
        self.show(Dialog::Rename(self.side, idx, f), cx);
    }

    pub(super) fn rename_dialog(
        &self,
        side: Side,
        i: usize,
        f: &Field,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let field = f.clone();
        modal(
            490.,
            &tr!("folders.rename_side", side),
            p,
            input(tr!("folders.new_name"), f, p),
            h().gap(px(8.)).child(self.cancel(tr!("common.cancel"), p, cx)).child(
                btn("do-rename", "check", tr!("common.rename"), Tone::Primary, p).on_click(cx.listener(
                    move |s, _, w, cx| {
                        let name = value(&field, cx);
                        s.dismiss(w, cx);
                        let Some(cmp) = s.folders.cmp.clone() else { return };
                        if s.stale(cx) {
                            s.fail(tr!("folders.refresh_first"), cx);
                            return;
                        }
                        s.run(
                            tr!("folders.renaming"),
                            w,
                            cx,
                            move |_, _, _| {
                                let item = cmp.rows[i].item(side).unwrap();
                                cmp.stores[side.index()].rename(&item.path, &name, &item.stamp)
                            },
                            |s, _, w, cx| s.load(true, w, cx),
                        );
                    },
                )),
            ),
        )
    }

    pub(super) fn folder_menu(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let side = self.side;
        let mut body = v().flex_shrink_0().gap(px(10.));
        let editing = self.mode != Mode::FolderMerge
            && self.single.is_none()
            && self.issues.iter().all(Option::is_none);
        if editing {
            body = body.child(strong(tr!("folders.sync_direction"), 14., p.text));
            let mut index = 0usize;
            for pair in [
                [Strategy::Force(Side::Left), Strategy::Force(Side::Right)],
                [Strategy::Missing(Side::Left), Strategy::Missing(Side::Right)],
                [Strategy::Newer, Strategy::FillBoth],
                [Strategy::Mirror(Side::Left), Strategy::Mirror(Side::Right)],
            ] {
                let mut row = h().gap(px(10.));
                for strategy in pair {
                    let mirror = matches!(strategy, Strategy::Mirror(_));
                    row = row.child(
                        btn(
                            ("method", index),
                            if mirror { "copy-check" } else { "arrow-right-left" },
                            strategy.label(),
                            if mirror { Tone::Danger } else { Tone::Border },
                            p,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |s, _, w, cx| s.propose(strategy, w, cx))),
                    );
                    index += 1;
                }
                body = body.child(row);
            }
            body = body.child(text(tr!("folders.mirror_warning"), 12.5, p.amber)).child(rule(p));
        }
        body = body
            .child(strong(tr!("actions.file_tools_title", side), 14., p.text))
            .child(
                h().gap(px(8.))
                    .when(editing, |b| {
                        b.child(
                            btn(
                                "copy-other",
                                if side == Side::Left { "arrow-right" } else { "arrow-left" },
                                tr!("folders.copy_to", side.other()),
                                Tone::Border,
                                p,
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if s.folders.selected.is_empty() {
                                    s.dismiss(w, cx);
                                    s.fail(tr!("folders.pick_copy"), cx);
                                    return;
                                }
                                s.propose(Strategy::Copy(side), w, cx);
                            })),
                        )
                        .child(
                            btn("move", "folder-input", Strategy::Move(side).label(), Tone::Border, p)
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.propose(Strategy::Move(side), w, cx)),
                                ),
                        )
                        .child(
                            btn("rename", "pencil", tr!("common.rename"), Tone::Border, p)
                                .on_click(cx.listener(|s, _, w, cx| s.rename_current(w, cx))),
                        )
                        .child(
                            btn("delete", "trash", Strategy::Remove(side).label(), Tone::Danger, p).on_click(
                                cx.listener(move |s, _, w, cx| s.propose(Strategy::Remove(side), w, cx)),
                            ),
                        )
                    })
                    .child(btn("copy-path", "copy", tr!("folders.copy_path"), Tone::Border, p).on_click(
                        cx.listener(move |s, _, w, cx| {
                            if let Some(cmp) = &s.folders.cmp {
                                let paths = s
                                    .folders
                                    .selected
                                    .iter()
                                    .filter_map(|&i| cmp.rows[i].item(side))
                                    .map(|it| cmp.stores[side.index()].path(&it.path))
                                    .collect::<Vec<_>>();
                                if !paths.is_empty() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\r\n")));
                                }
                            }
                            s.dismiss(w, cx);
                        }),
                    )),
            )
            .child(
                h().gap(px(8.))
                    .child(btn("ignore", "eye-off", tr!("folders.hide_selected"), Tone::Border, p).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.folders.ignore_selected();
                            s.folders.rebuild(&value(&s.search, cx));
                            s.dismiss(w, cx);
                        }),
                    ))
                    .child(btn("unignore", "eye", tr!("folders.show_hidden"), Tone::Border, p).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.folders.ignored.clear();
                            s.folders.rebuild(&value(&s.search, cx));
                            s.dismiss(w, cx);
                        }),
                    ))
                    .child(
                        btn("duplicates", "scan-search", tr!("folders.duplicates_check"), Tone::Border, p)
                            .on_click(cx.listener(|s, _, w, cx| s.find_duplicates(w, cx))),
                    ),
            )
            .child(
                h().gap(px(8.))
                    .child(
                        btn("find-in-files", "search", tr!("search.find_in_files"), Tone::Border, p)
                            .on_click(cx.listener(|s, _, w, cx| s.find_form(w, cx))),
                    )
                    .child(
                        btn("different-dirs", "file-search", tr!("folders.same_names"), Tone::Border, p)
                            .on_click(cx.listener(|s, _, _, cx| s.show_moved(cx))),
                    )
                    .child(
                        btn("compare-chosen", "columns-2", tr!("folders.compare_two"), Tone::Border, p)
                            .on_click(cx.listener(|s, _, w, cx| s.pair_selection(w, cx))),
                    ),
            )
            .child(rule(p))
            .child(strong(tr!("folders.reports_backups"), 14., p.text));
        for group in [
            [
                (0, "file-text", tr!("actions.html_report")),
                (1, "sheet", tr!("folders.csv_table")),
                (4, "braces", tr!("actions.json_data")),
            ],
            [
                (2, "camera", tr!("folders.snapshot_side")),
                (3, "archive", tr!("folders.zip_side")),
                (5, "list", tr!("folders.selected_details")),
            ],
        ] {
            let mut row = h().gap(px(9.));
            for (id, ico, title) in group {
                row = row.child(btn(("export", id), ico, title, Tone::Border, p).flex_1().on_click(
                    cx.listener(move |s, _, w, cx| {
                        if id != 5 {
                            s.export(id, w, cx);
                            return;
                        }
                        if let Some(cmp) = &s.folders.cmp {
                            let details = s
                                .folders
                                .selected
                                .iter()
                                .map(|&i| {
                                    let row = &cmp.rows[i];
                                    let reason = s
                                        .folders
                                        .merge
                                        .as_ref()
                                        .and_then(|m| match &m.choices[i] {
                                            Decision::Conflict(msg) => Some(msg.as_str()),
                                            _ => None,
                                        })
                                        .unwrap_or(&row.detail);
                                    format!("{}    {}    {}", row.display_path(), row.status_label(), reason)
                                })
                                .collect();
                            s.show(Dialog::Details(tr!("folders.item_details").into(), details), cx);
                        }
                    }),
                ));
            }
            body = body.child(row);
        }
        modal(644., tr!("folders.more"), p, body, self.cancel(tr!("common.close"), p, cx))
    }
}

impl Tab {
    // 单侧预览只读文件清单。用户实际打开文件时才发现的错误，也要回填到原来的行。
    pub(in crate::ui) fn mark_unreadable(&mut self, path: &str, reason: &str, cx: &mut Context<Self>) {
        if self.working() || self.modal.is_some() || self.folders.merge.is_some() {
            return;
        }
        let Some(cmp) = &mut self.folders.cmp else {
            return;
        };
        let mut found = Vec::new();
        for side in Side::BOTH {
            let store = &cmp.stores[side.index()];
            if store.location.is_empty() || !path.starts_with(&store.location) {
                continue;
            }
            if let Some(index) = cmp.rows.iter().position(|row| {
                row.item(side).is_some_and(|item| {
                    item.stamp.file()
                        && (store.location.contains("://") || leaf(&item.path) == leaf(path))
                        && store.path(&item.path) == path
                })
            }) {
                found.push((index, side));
            }
        }
        if found.is_empty() {
            return;
        }
        let cmp = Arc::make_mut(cmp);
        for (index, side) in found {
            let row = &mut cmp.rows[index];
            row.status = Status::Error;
            row.detail = tr!("folders.side_unreadable", side, reason);
        }
        cmp.summarize();
        self.folders.receipt = None;
        self.folders.rebuild(&value(&self.search, cx));
        self.info(self.folders.summary(), cx);
    }

    pub(in crate::ui) fn mark_written(&mut self, file: &bucolic::storage::FileRef) {
        if !matches!(self.mode, Mode::Folders | Mode::Sync) {
            return;
        }
        if let Some(cmp) = &self.folders.cmp {
            self.folders.changed_in_tabs.extend(cmp.affected_paths(file));
        }
    }

    pub(in crate::ui) fn refresh_written(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.folders.changed_in_tabs.is_empty() || self.working() || self.stale(cx) {
            return;
        }
        let Some(mut cmp) = self.folders.cmp.clone() else {
            return;
        };
        let indices: BTreeSet<_> = cmp
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| self.folders.changed_in_tabs.contains(&r.path).then_some(i))
            .collect();
        self.folders.changed_in_tabs.clear();
        if indices.is_empty() {
            return;
        }
        // 旧预览里的版本不再有效，待检查完本次保存后再由用户选择方向。
        self.modal = None;
        self.folders.receipt = None;
        self.run(
            tr!("folders.updating_saved"),
            w,
            cx,
            move |hub, settings, job| {
                let comparison = Arc::make_mut(&mut cmp);
                for store in &mut comparison.stores {
                    if !store.remote && store.local_root.is_none() && store.writable() {
                        *store = hub.folder(&store.location, &settings)?;
                    }
                }
                let updates = workers(settings.workers)?
                    .install(|| comparison.refresh_rows(&indices, false, false, &job))?;
                let failures: Vec<_> = updates
                    .iter()
                    .filter(|(_, r)| r.status == Status::Error)
                    .map(|(_, r)| format!("{}  {}", r.path, r.detail))
                    .collect();
                comparison.update_verified(updates);
                Ok((cmp, indices, failures))
            },
            |s, (cmp, indices, failures), w, cx| {
                s.folders.cmp = Some(cmp);
                let previous = s.folders.selected.clone();
                s.folders.rebuild(&value(&s.search, cx));
                s.folders.selected =
                    s.folders.visible.iter().filter(|i| previous.contains(i)).copied().collect();
                if let Some(pos) = s.folders.visible.iter().position(|i| indices.contains(i)) {
                    s.folders.cursor = Some(pos);
                    s.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                }
                if failures.is_empty() {
                    s.info(tr!("folders.updated", indices.len(), s.folders.summary()), cx);
                    if !s.folders.changed_in_tabs.is_empty() {
                        s.refresh_written(w, cx);
                    }
                } else {
                    s.fail(tr!("folders.reverify_failed"), cx);
                    s.show(Dialog::Details(tr!("folders.update_failed").into(), failures), cx);
                }
            },
        );
    }
}

impl Tab {
    pub(super) fn receive_edit(
        &mut self,
        link: &MergeLink,
        bytes: Arc<[u8]>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        anyhow::ensure!(!self.working() && !self.stale(cx), tr!("folders.task_running"));
        let Some(cmp) = &self.folders.cmp else {
            return Err(anyhow!(tr!("folders.compare_closed")));
        };
        anyhow::ensure!(link.comparison.ptr_eq(&Arc::downgrade(cmp)), tr!("folders.save_edits_first"));
        let Some(merge) = &mut self.folders.merge else {
            return Err(anyhow!(tr!("folders.merge_closed")));
        };
        let current = merge.choices.get_mut(link.index).ok_or_else(|| anyhow!(tr!("folders.file_gone")))?;
        let unchanged = match (&current, &link.previous) {
            (Decision::Edited(old), Some(previous)) => Arc::ptr_eq(old, previous),
            (Decision::Edited(_), None) | (_, Some(_)) => false,
            _ => true,
        };
        anyhow::ensure!(unchanged, tr!("folders.choice_changed"));
        *current = Decision::Edited(bytes);
        self.folders.unwritten = true;
        self.modal = None;
        let remaining = merge.conflicts();
        let name = cmp.rows[link.index].path.clone();
        self.folders.rebuild(&value(&self.search, cx));
        self.info(tr!("folders.manual_accepted", name, remaining), cx);
        cx.emit(TabEvent::Refresh);
        Ok(())
    }
}
