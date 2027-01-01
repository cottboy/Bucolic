pub mod search;
use crate::tr;
use crate::{
    config::{CompareBy, Options, Session, Settings, app_dir, atomic_file},
    job::{Job, Metered, workers},
    model::{Kind, Side, Stamp, combine, digest, leaf, millis, parent},
    storage::{CacheStats, Hub, Snapshot, Store},
    text::{Document, MAX_TEXT, Normalizer},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Local, NaiveDate, TimeZone};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Read,
    path::PathBuf,
    sync::atomic::Ordering::Relaxed,
    time::{Instant, SystemTime},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, Hash)]
pub enum Status {
    Same,
    Changed,
    LeftOnly,
    RightOnly,
    Conflict,
    Skipped,
    Error,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Same => tr!("status.same"),
            Self::Changed => tr!("status.different"),
            Self::LeftOnly => tr!("status.left_only"),
            Self::RightOnly => tr!("status.right_only"),
            Self::Conflict => tr!("status.conflict"),
            Self::Skipped => tr!("status.skipped"),
            Self::Error => tr!("status.read_failed"),
        }
    }
    pub fn different(self) -> bool {
        !matches!(self, Self::Same | Self::Skipped)
    }
    pub fn single(self) -> Option<Side> {
        match self {
            Self::LeftOnly => Some(Side::Left),
            Self::RightOnly => Some(Side::Right),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub path: String,
    pub stamp: Stamp,
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Basis {
    #[default]
    Other,
    Bytes,
    Checksum,
    Size,
    Time,
    Text,
    Previous,
    Synced,
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Since {
    #[default]
    Unknown,
    Unchanged,
    One(Side),
    Both,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    pub path: String,
    pub items: [Option<Item>; 2],
    pub status: Status,
    pub detail: String,
    pub basis: Basis,
    pub since: Since,
    pub tolerance: u64,
}

impl Row {
    pub fn item(&self, side: Side) -> Option<&Item> {
        self.items[side.index()].as_ref()
    }
    pub fn stamp(&self, side: Side) -> Option<&Stamp> {
        self.item(side).map(|v| &v.stamp)
    }
    pub fn name(&self, side: Side) -> &str {
        self.item(side).map_or("", |v| leaf(&v.path))
    }
    pub fn display_path(&self) -> String {
        if let [Some(a), Some(b)] = &self.items
            && a.path != b.path
        {
            return format!("{} ↔ {}", a.path, b.path);
        }
        self.path.clone()
    }
    pub fn is_dir(&self) -> bool {
        self.items.iter().flatten().any(|it| it.stamp.is_dir())
    }
    pub fn newer(&self) -> Option<Side> {
        let a = self.stamp(Side::Left)?.modified;
        let b = self.stamp(Side::Right)?.modified;
        if a.abs_diff(b) <= self.tolerance || a == 0 || b == 0 {
            None
        } else if a > b {
            Some(Side::Left)
        } else {
            Some(Side::Right)
        }
    }
    /// 导出 HTML 报告时这一行用的底色类别。
    pub fn report_class(&self) -> &'static str {
        match self.status {
            Status::Same => "",
            Status::Changed if !self.is_dir() && self.since == Since::Both => "x",
            Status::Changed => "d",
            Status::LeftOnly => "l",
            Status::RightOnly => "r",
            Status::Conflict | Status::Error => "x",
            Status::Skipped => "d",
        }
    }
    pub fn status_label(&self) -> &'static str {
        if !self.is_dir() {
            match self.status {
                Status::Same => {
                    return match self.basis {
                        Basis::Time => tr!("status.same_time_size"),
                        Basis::Size => tr!("status.same_size"),
                        Basis::Text => tr!("status.same_rules"),
                        Basis::Bytes => tr!("status.same_content"),
                        Basis::Checksum => tr!("status.same_checksum"),
                        Basis::Previous => tr!("status.previously_verified"),
                        Basis::Synced => tr!("status.synced"),
                        _ => tr!("status.same"),
                    };
                }
                Status::Changed => {
                    return match self.since {
                        Since::Both => tr!("status.changed_both"),
                        Since::One(Side::Left) => tr!("status.changed_left"),
                        Since::One(Side::Right) => tr!("status.changed_right"),
                        _ => match self.newer() {
                            Some(Side::Left) => tr!("status.left_newer"),
                            Some(Side::Right) => tr!("status.right_newer"),
                            None => tr!("status.different"),
                        },
                    };
                }
                _ => {}
            }
        }
        self.status.label()
    }
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Summary {
    pub files: usize,
    pub folders: usize,
    pub same: usize,
    pub changed: usize,
    pub left: usize,
    pub right: usize,
    pub conflicts: usize,
    pub errors: usize,
    pub skipped: usize,
    pub sizes: [u64; 2],
    pub fetched: usize,
    pub cached: usize,
    pub elapsed_ms: u128,
    pub estimated: usize,
}

impl Summary {
    pub fn different(&self) -> usize {
        self.changed + self.left + self.right + self.conflicts + self.errors
    }
    pub fn describe(&self) -> String {
        tr!(
            "compare.summary",
            self.files,
            self.folders,
            self.same,
            self.changed,
            self.left,
            self.right,
            self.conflicts,
            self.errors,
            self.skipped
        )
    }
}

#[derive(Clone)]
pub struct Comparison {
    pub stores: [Store; 2],
    pub rows: Vec<Row>,
    pub summary: Summary,
    pub options: Options,
    pub history: History,
}

impl Comparison {
    pub fn snapshot(&self, side: Side) -> Snapshot {
        Snapshot {
            created: millis(SystemTime::now()),
            files: self
                .rows
                .iter()
                .filter_map(|r| r.item(side))
                .map(|i| (i.path.clone(), i.stamp.clone()))
                .collect(),
        }
    }

    pub fn summarize(&mut self) {
        let mut s = Summary {
            fetched: self.summary.fetched,
            cached: self.summary.cached,
            elapsed_ms: self.summary.elapsed_ms,
            ..Default::default()
        };
        let mut changed_dirs = BTreeSet::new();
        for row in self.rows.iter_mut().rev() {
            let dir = row.is_dir();
            if dir
                && row.items.iter().all(|i| i.as_ref().is_some_and(|i| i.stamp.is_dir()))
                && matches!(row.status, Status::Changed | Status::Same)
            {
                row.status = if changed_dirs.contains(&canonical(&row.path, self.options.match_case)) {
                    Status::Changed
                } else {
                    Status::Same
                };
            }
            if row.status.different() && !parent(&row.path).is_empty() {
                changed_dirs.insert(canonical(parent(&row.path), self.options.match_case));
            }
            if dir {
                s.folders += 1;
            } else {
                s.files += 1;
            }
            for (i, item) in row.items.iter().enumerate() {
                if let Some(v) = item {
                    s.sizes[i] = s.sizes[i].saturating_add(v.stamp.size);
                }
            }
            if matches!(row.basis, Basis::Time | Basis::Size | Basis::Checksum)
                && row.status == Status::Same
                && !dir
            {
                s.estimated += 1;
            }
            match row.status {
                Status::Same => s.same += 1,
                Status::Changed => s.changed += 1,
                Status::LeftOnly => s.left += 1,
                Status::RightOnly => s.right += 1,
                Status::Conflict => s.conflicts += 1,
                Status::Skipped => s.skipped += 1,
                Status::Error => s.errors += 1,
            }
        }
        self.summary = s;
    }

    /// 分栏预览允许只选一侧。连不上另一侧时保留能读到的内容，并禁止把空位当作同步目标。
    pub fn preview_paths(
        hub: &Hub,
        session: &Session,
        settings: &Settings,
        refresh: bool,
        job: &Job,
    ) -> Result<(Self, [Option<String>; 2])> {
        let started = Instant::now();
        let pool = workers(settings.workers)?;
        let filters = Filters::new(&session.options)?;
        let stats = CacheStats::default();
        job.start(0, tr!("compare.reading_lists"));
        pool.install(|| {
            let read = |i: usize| -> Result<_> {
                job.check()?;
                if session.paths[i].is_empty() {
                    return Ok((hub.vacant(), BTreeMap::new()));
                }
                let store = hub.folder(&session.paths[i], settings)?;
                let tree = scan_tree(&store, &filters, refresh, &stats, job)?;
                Ok((store, tree))
            };
            let (l, r) = rayon::join(|| read(0), || read(1));
            job.check()?;
            let [left, right] = [l, r].map(|result| match result {
                Ok((store, tree)) => (store, tree, None),
                Err(e) => (hub.vacant(), BTreeMap::new(), Some(format!("{e:#}"))),
            });
            let remember = settings.disk_cache && !left.0.location.is_empty() && !right.0.location.is_empty();
            let cmp =
                Self::pairs([left.0, right.0], [left.1, right.1], &filters, remember, stats, started, job)?;
            Ok((cmp, [left.2, right.2]))
        })
    }

    pub fn compare_paths(
        hub: &Hub,
        session: &Session,
        settings: &Settings,
        refresh: bool,
        job: &Job,
    ) -> Result<Self> {
        job.start(0, tr!("compare.connecting"));
        let pool = workers(settings.workers)?;
        let (l, r) = pool.install(|| {
            rayon::join(
                || hub.folder(&session.paths[0], settings),
                || hub.folder(&session.paths[1], settings),
            )
        });
        let stores =
            [l.context(tr!("compare.cannot_open_left"))?, r.context(tr!("compare.cannot_open_right"))?];
        pool.install(|| Self::scan(stores, &session.options, settings.disk_cache, refresh, job))
    }

    pub fn scan(
        stores: [Store; 2],
        opts: &Options,
        remember: bool,
        refresh: bool,
        job: &Job,
    ) -> Result<Self> {
        let started = Instant::now();
        let filters = Filters::new(opts)?;
        let stats = CacheStats::default();
        job.start(0, tr!("compare.reading_lists"));
        let (l, r) = rayon::join(
            || scan_tree(&stores[0], &filters, refresh, &stats, job),
            || scan_tree(&stores[1], &filters, refresh, &stats, job),
        );
        let trees =
            [l.context(tr!("compare.read_left_failed"))?, r.context(tr!("compare.read_right_failed"))?];
        Self::pairs(stores, trees, &filters, remember, stats, started, job)
    }

    /// 少量指定文件直接查各自的状态，只在需要展开文件夹或核实大小写时列目录。
    pub fn selected_paths(
        hub: &Hub,
        session: &Session,
        settings: &Settings,
        refresh: bool,
        paths: &[String],
        job: &Job,
    ) -> Result<Self> {
        if paths.is_empty() || paths.len() > 128 || !session.options.pairing[0].is_empty() {
            return Self::compare_paths(hub, session, settings, refresh, job);
        }
        let opts = &session.options;
        let started = Instant::now();
        let filters = Filters::new(opts)?;
        let mut keys = BTreeSet::new();
        let mut selected = BTreeSet::new();
        for path in paths {
            let path = path.replace('\\', "/");
            crate::model::validate_key(&path)?;
            ensure!(opts.recursive || !path.contains('/'), tr!("compare.not_recursive", path));
            let mut part = path.as_str();
            while !part.is_empty() {
                ensure!(!filters.excluded(leaf(part), part), tr!("compare.excluded_item", part));
                keys.insert(part.to_owned());
                part = parent(part);
            }
            selected.insert(path);
        }
        let pool = workers(settings.workers)?;
        let (a, b) = pool.install(|| {
            rayon::join(
                || hub.folder(&session.paths[0], settings),
                || hub.folder(&session.paths[1], settings),
            )
        });
        let stores =
            [a.context(tr!("compare.cannot_open_left"))?, b.context(tr!("compare.cannot_open_right"))?];
        job.start(keys.len(), tr!("compare.querying_selected"));
        pool.install(|| {
            let candidates = keys
                .par_iter()
                .map(|path| -> Result<_> {
                    job.check()?;
                    let fetch = |i: usize| stores[i].stat(path);
                    let (l, r) = rayon::join(|| fetch(0), || fetch(1));
                    job.advance();
                    Ok((path, [l?, r?]))
                })
                .collect::<Result<Vec<_>>>()?;
            let mut trees: [BTreeMap<String, Item>; 2] = Default::default();
            for (path, pair) in candidates {
                if pair.iter().all(Option::is_none)
                    || selected.contains(path) && pair.iter().flatten().any(Stamp::is_dir)
                    || pair
                        .iter()
                        .enumerate()
                        .any(|(i, v)| v.is_none() && stores[i].remote && !opts.match_case)
                {
                    return Self::scan(stores, opts, settings.disk_cache, refresh, job);
                }
                for (i, stamp) in pair.into_iter().enumerate() {
                    if let Some(stamp) = stamp {
                        let key = canonical(path, opts.match_case);
                        ensure!(
                            trees[i].insert(key, Item { path: path.clone(), stamp }).is_none(),
                            tr!("compare.duplicate_selection")
                        );
                    }
                }
            }
            Self::pairs(stores, trees, &filters, settings.disk_cache, CacheStats::default(), started, job)
        })
    }

    fn pairs(
        stores: [Store; 2],
        trees: [BTreeMap<String, Item>; 2],
        filters: &Filters<'_>,
        remember: bool,
        stats: CacheStats,
        started: Instant,
        job: &Job,
    ) -> Result<Self> {
        let [mut l, mut r] = trees;
        let opts = filters.opts;
        let normalizer = Normalizer::new(&opts.text)?;
        job.check()?;
        if let Some(rule) = Pairing::new(opts)? {
            rule.apply(&l, &mut r, opts.match_case)?;
        }
        let keys: BTreeSet<_> = l.keys().chain(r.keys()).cloned().collect();
        let mut pairs = Vec::with_capacity(keys.len());
        // 对面目录无法读取时，不能把它下面的文件误判为缺失。
        let mut blocked = BTreeMap::new();
        for key in keys {
            let items = [l.remove(&key), r.remove(&key)];
            let path = items.iter().flatten().next().unwrap().path.clone();
            let mut issues = vec![];
            for side in Side::BOTH {
                if let Some(issue) = items[side.index()].as_ref().and_then(|it| it.stamp.issue.as_ref()) {
                    issues.push(format!("{side} · {issue}"));
                }
            }
            if let Some(side) = blocked.get(parent(&key)).copied() {
                issues.push(tr!("compare.parent_unreadable", side));
                blocked.insert(key.clone(), side);
            } else if let Some(side) = Side::BOTH
                .into_iter()
                .find(|s| items[s.index()].as_ref().is_some_and(|it| it.stamp.issue.is_some()))
            {
                blocked.insert(key.clone(), side);
            }
            if issues.is_empty() && !filters.keep(&items) {
                continue;
            }
            pairs.push(Row {
                path,
                items,
                status: if issues.is_empty() { Status::Same } else { Status::Error },
                detail: issues.join(" · "),
                basis: Basis::Other,
                since: Since::Unknown,
                tolerance: opts.time_slop.saturating_mul(1000),
            });
        }
        let history = History::open(&stores, remember);
        job.start(pairs.len(), tr!("compare.verifying_files"));
        pairs.par_iter_mut().try_for_each(|row| -> Result<()> {
            job.check()?;
            if row.status == Status::Error {
                job.advance();
                return Ok(());
            }
            row.since = history.since(row);
            match compare_row(row, &stores, opts, &normalizer, job) {
                Ok((status, detail)) => {
                    row.status = status;
                    row.detail = detail.to_string();
                }
                Err(e) => {
                    row.status = Status::Error;
                    row.detail = format!("{e:#}");
                }
            }
            job.advance();
            Ok(())
        })?;
        job.check()?;
        if opts.compare == CompareBy::Content || opts.compare == CompareBy::Smart {
            let mut history = history;
            for row in &pairs {
                if row.status == Status::Same && row.basis == Basis::Bytes {
                    history.remember(row);
                }
            }
            return Self::finish(stores, pairs, history, stats, opts, started);
        }
        Self::finish(stores, pairs, history, stats, opts, started)
    }

    fn finish(
        stores: [Store; 2],
        rows: Vec<Row>,
        history: History,
        stats: CacheStats,
        opts: &Options,
        started: Instant,
    ) -> Result<Self> {
        let (cached, fetched) = stats.counts();
        let mut result = Self {
            stores,
            rows,
            summary: Summary { cached, fetched, ..Default::default() },
            options: opts.clone(),
            history,
        };
        result.summarize();
        result.stores[0].flush();
        result.history.save();
        result.summary.elapsed_ms = started.elapsed().as_millis();
        Ok(result)
    }

    pub fn duplicates(&self, job: &Job) -> Result<Vec<Vec<(Side, String)>>> {
        let mut sizes: BTreeMap<u64, Vec<(Side, &Item)>> = BTreeMap::new();
        for row in &self.rows {
            for side in Side::BOTH {
                if let Some(i) = row.item(side)
                    && i.stamp.file()
                    && i.stamp.size > 0
                {
                    sizes.entry(i.stamp.size).or_default().push((side, i));
                }
            }
        }
        let candidates: Vec<_> = sizes.into_values().filter(|v| v.len() > 1).flatten().collect();
        job.start(candidates.len(), tr!("compare.verifying_duplicates"));
        let hashed = candidates
            .par_iter()
            .map(|(side, item)| -> Result<_> {
                let code = hash(&self.stores[side.index()], &item.path, job)?;
                job.advance();
                Ok((code, (*side, item.path.clone())))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut groups: BTreeMap<String, Vec<(Side, String)>> = BTreeMap::new();
        for (h, v) in hashed {
            groups.entry(h).or_default().push(v);
        }
        Ok(groups
            .into_values()
            .filter(|g| {
                g.len() > 1
                    && g.iter().skip(1).any(|(_, path)| {
                        canonical(path, self.options.match_case)
                            != canonical(&g[0].1, self.options.match_case)
                    })
            })
            .collect())
    }
}

pub fn canonical(path: &str, case: bool) -> String {
    if case { path.into() } else { path.to_lowercase() }
}

fn masks(input: &str, case: bool) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in input.split([';', '\n', '；']).map(str::trim).filter(|p| !p.is_empty()) {
        let pattern = pattern.replace('\\', "/");
        builder.add(
            GlobBuilder::new(pattern.trim_end_matches('/'))
                .case_insensitive(!case)
                .build()
                .with_context(|| tr!("compare.bad_filter", pattern))?,
        );
    }
    Ok(builder.build()?)
}

fn date(input: &str, end: bool) -> Result<i64> {
    if input.is_empty() {
        return Ok(if end { i64::MAX } else { i64::MIN });
    }
    let d = NaiveDate::parse_from_str(input, "%Y-%m-%d").context(tr!("compare.date_format"))?;
    let d = if end { d.succ_opt().context(tr!("compare.date_out_of_range"))? } else { d };
    Ok(Local
        .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .context(tr!("compare.date_invalid"))?
        .timestamp_millis())
}

struct Filters<'a> {
    opts: &'a Options,
    include: GlobSet,
    exclude: GlobSet,
    since: i64,
    until: i64,
}

impl<'a> Filters<'a> {
    fn new(opts: &'a Options) -> Result<Self> {
        ensure!(opts.max_size == 0 || opts.min_size <= opts.max_size, tr!("compare.size_range"));
        let since = date(&opts.since, false)?;
        let until = date(&opts.until, true)?;
        ensure!(since < until, tr!("compare.date_order"));
        Ok(Self {
            opts,
            include: masks(&opts.include, opts.match_case)?,
            exclude: masks(&opts.exclude, opts.match_case)?,
            since,
            until,
        })
    }
    fn excluded(&self, name: &str, path: &str) -> bool {
        self.exclude.is_match(name)
            || self.exclude.is_match(path)
            || (self.opts.skip_hidden && name.starts_with('.'))
    }
    fn keep(&self, items: &[Option<Item>; 2]) -> bool {
        let mut any = false;
        for item in items.iter().flatten() {
            if self.opts.skip_hidden && item.stamp.attributes & 2 != 0 {
                return false;
            }
            if item.stamp.is_dir() {
                any = true;
                continue;
            }
            if !self.include.is_empty()
                && !self.include.is_match(&item.path)
                && !self.include.is_match(leaf(&item.path))
            {
                return false;
            }
            if item.stamp.size < self.opts.min_size
                || self.opts.max_size > 0 && item.stamp.size > self.opts.max_size
            {
                return false;
            }
            if item.stamp.modified < self.since || item.stamp.modified >= self.until {
                return false;
            }
            any = true;
        }
        any
    }
}

pub fn single_tree(
    store: &Store,
    opts: &Options,
    refresh: bool,
    job: &Job,
) -> Result<BTreeMap<String, Item>> {
    let f = Filters::new(opts)?;
    let mut tree = scan_tree(store, &f, refresh, &CacheStats::default(), job)?;
    for item in tree.values() {
        if let Some(issue) = &item.stamp.issue {
            bail!(tr!("compare.cannot_read_fully", item.path, issue));
        }
    }
    tree.retain(|_, v| f.keep(&[Some(v.clone()), None]));
    Ok(tree)
}

fn scan_tree(
    store: &Store,
    filters: &Filters<'_>,
    refresh: bool,
    stats: &CacheStats,
    job: &Job,
) -> Result<BTreeMap<String, Item>> {
    let mut tree = BTreeMap::new();
    if filters.opts.recursive && store.virtual_dirs() {
        let objects = store.list_tree(refresh, stats, job)?;
        job.scanned.fetch_add(objects.len(), Relaxed);
        for (path, stamp) in objects.iter() {
            job.check()?;
            if path.matches('/').count() >= 256 {
                let top = path.split('/').take(256).collect::<Vec<_>>().join("/");
                tree.insert(
                    canonical(&top, filters.opts.match_case),
                    Item { path: top, stamp: Stamp::unavailable(true, tr!("compare.bucket_too_deep")) },
                );
                continue;
            }
            let mut skip = false;
            for (pos, _) in path.match_indices('/') {
                let dir = &path[..pos];
                if filters.excluded(leaf(dir), dir) {
                    skip = true;
                    break;
                }
                let key = canonical(dir, filters.opts.match_case);
                let existing =
                    tree.entry(key).or_insert_with(|| Item { path: dir.into(), stamp: Stamp::dir() });
                if !existing.stamp.is_dir() || existing.path != dir {
                    existing.stamp.issue = Some(tr!("compare.name_clash", dir));
                    skip = true;
                    break;
                }
            }
            if skip || filters.excluded(leaf(path), path) {
                continue;
            }
            let key = canonical(path, filters.opts.match_case);
            if let Some(before) = tree.get_mut(&key) {
                if before.path != *path || !before.stamp.is_dir() || !stamp.is_dir() {
                    before.stamp.issue = Some(tr!("compare.case_clash", path));
                }
            } else {
                tree.insert(key, Item { path: path.clone(), stamp: stamp.clone() });
            }
        }
        return Ok(tree);
    }
    let mut dirs = vec![String::new()];
    let mut depth = 0;
    while !dirs.is_empty() {
        job.check()?;
        ensure!(depth < 256, tr!("compare.too_deep"));
        depth += 1;
        let pages = dirs
            .par_iter()
            .map(|dir| {
                job.check()?;
                let page = store.list_with_progress(dir, refresh, stats, Some(job))?;
                job.scanned.fetch_add(page.len(), Relaxed);
                Ok(page)
            })
            .collect::<Vec<Result<_>>>();
        let mut next = vec![];
        for (dir, page) in dirs.into_iter().zip(pages) {
            job.check()?;
            let page = match page {
                Ok(list) => list,
                Err(e) => {
                    if let Some(item) = tree.get_mut(&canonical(&dir, filters.opts.match_case)) {
                        item.stamp.issue = Some(format!("{e:#}"));
                        continue;
                    }
                    return Err(e).with_context(|| tr!("compare.cannot_list", store.path(&dir)));
                }
            };
            for (name, stamp) in page.iter() {
                job.check()?;
                let path = combine(&dir, name);
                if filters.excluded(name, &path) {
                    continue;
                }
                let key = canonical(&path, filters.opts.match_case);
                if let Some(before) = tree.get_mut(&key) {
                    before.stamp.issue = Some(tr!("compare.same_name", path));
                    continue;
                }
                let mut stamp = stamp.clone();
                if stamp.is_dir() && filters.opts.recursive && stamp.issue.is_none() {
                    if depth == 256 {
                        stamp.issue = Some(tr!("compare.deep_loop").into());
                    } else {
                        next.push(path.clone());
                    }
                }
                tree.insert(key, Item { path, stamp });
            }
        }
        dirs = next;
    }
    Ok(tree)
}

pub fn hash(store: &Store, key: &str, job: &Job) -> Result<String> {
    let mut input = Metered::new(store.read(key)?, job);
    let mut h = blake3::Hasher::new();
    h.update_reader(&mut input)?;
    Ok(h.finalize().to_hex().to_string())
}

fn bytes_equal(a: &Store, left: &Item, b: &Store, right: &Item, job: &Job) -> Result<bool> {
    if left.stamp.size != right.stamp.size {
        return Ok(false);
    }
    let mut a = Metered::new(a.read(&left.path).context(tr!("compare.left_unreadable"))?, job);
    let mut b = Metered::new(b.read(&right.path).context(tr!("compare.right_unreadable"))?, job);
    let mut left_size = left.stamp.size;
    let len = left_size.clamp(1, 256 * 1024) as usize;
    let (mut va, mut vb) = (vec![0; len], vec![0; len]);
    while left_size > 0 {
        let n = left_size.min(len as u64) as usize;
        a.read_exact(&mut va[..n]).context(tr!("compare.left_read_failed"))?;
        b.read_exact(&mut vb[..n]).context(tr!("compare.right_read_failed"))?;
        if va[..n] != vb[..n] {
            return Ok(false);
        }
        left_size -= n as u64;
    }
    ensure!(a.read(&mut [0])? == 0 && b.read(&mut [0])? == 0, tr!("compare.length_changed"));
    Ok(true)
}

fn compare_row(
    row: &mut Row,
    stores: &[Store; 2],
    opts: &Options,
    norm: &Normalizer,
    job: &Job,
) -> Result<(Status, &'static str)> {
    if row.items.iter().flatten().any(|v| v.stamp.kind == Kind::Link) {
        return Ok((Status::Skipped, tr!("compare.link_skipped")));
    }
    let (a, b) = match &row.items {
        [Some(a), Some(b)] => (a, b),
        [Some(_), None] => return Ok((Status::LeftOnly, tr!("compare.found_left"))),
        [None, Some(_)] => return Ok((Status::RightOnly, tr!("compare.found_right"))),
        _ => unreachable!(),
    };
    let (x, y) = (&a.stamp, &b.stamp);
    if x.kind != y.kind {
        return Ok((Status::Conflict, tr!("compare.file_folder_clash")));
    }
    if x.is_dir() {
        return Ok((Status::Same, tr!("common.folder")));
    }
    if opts.attributes && x.attributes != y.attributes {
        return Ok((Status::Changed, tr!("compare.attributes_differ")));
    }
    if opts.compare == CompareBy::Text {
        let read = |i: usize, item: &Item| -> Result<Document> {
            ensure!(item.stamp.size <= MAX_TEXT, tr!("compare.file_too_large"));
            Ok(Document::parse(&stores[i].read_bytes(&item.path, MAX_TEXT)?)?
                .with_language(&crate::model::extension(&item.path)))
        };
        if let (Ok(l), Ok(r)) = (read(0, a), read(1, b)) {
            row.basis = Basis::Text;
            return Ok(if norm.equal(&l, &r) {
                (Status::Same, tr!("compare.same_by_text"))
            } else {
                (Status::Changed, tr!("compare.text_differs"))
            });
        }
    }
    if x.size != y.size {
        return Ok((Status::Changed, tr!("compare.size_differs")));
    }
    let smart = opts.compare == CompareBy::Smart;
    if smart
        && x.tag.starts_with("zip-")
        && y.tag.starts_with("zip-")
        && (x.tag != y.tag || x.size > 8 * 1024 * 1024 || stores.iter().any(|s| !s.writable()))
    {
        row.basis = Basis::Checksum;
        return Ok(if x.tag == y.tag {
            (Status::Same, tr!("compare.same_in_package"))
        } else {
            (Status::Changed, tr!("compare.checksum_differs"))
        });
    }
    if opts.compare == CompareBy::Size {
        row.basis = Basis::Size;
        return Ok((Status::Same, tr!("compare.same_size_unverified")));
    }
    if smart && row.since == Since::Unchanged && (stores.iter().any(|s| s.remote) || x.size > 8 * 1024 * 1024)
    {
        row.basis = Basis::Previous;
        return Ok((Status::Same, tr!("compare.same_as_record")));
    }
    if matches!(opts.compare, CompareBy::Text | CompareBy::Content)
        || (smart && x.size <= 8 * 1024 * 1024 && stores.iter().all(|s| !s.remote && s.readable()))
    {
        row.basis = Basis::Bytes;
        return Ok(if bytes_equal(&stores[0], a, &stores[1], b, job)? {
            (Status::Same, tr!("compare.same_bytes"))
        } else {
            (Status::Changed, tr!("compare.bytes_differ"))
        });
    }
    if smart && matches!(row.since, Since::One(_) | Since::Both) {
        return Ok((Status::Changed, tr!("compare.changed_since_sync")));
    }
    if x.modified == 0 || y.modified == 0 {
        return Ok((Status::Changed, tr!("compare.no_modified_time")));
    }
    row.basis = Basis::Time;
    if x.modified.abs_diff(y.modified) <= opts.time_slop.saturating_mul(1000) {
        Ok((Status::Same, tr!("compare.same_time_size_unverified")))
    } else {
        Ok((Status::Changed, tr!("compare.time_differs")))
    }
}

#[derive(Clone, Default)]
pub struct History {
    path: Option<PathBuf>,
    pairs: HashMap<String, [String; 2]>,
    pending: BTreeSet<String>,
    reversed: bool,
}

impl History {
    fn open(stores: &[Store; 2], remember: bool) -> Self {
        if !remember {
            return Self::default();
        }
        let mut sides = [stores[0].id(), stores[1].id()];
        let reversed = sides[0] > sides[1];
        if reversed {
            sides.swap(0, 1);
        }
        let file = digest(sides.join("\0"));
        let path = app_dir().ok().map(|p| p.join("pairs").join(format!("{file}.json")));
        let pairs = path.as_ref().and_then(Self::read).unwrap_or_default();
        Self { path, pairs, pending: BTreeSet::new(), reversed }
    }

    fn read(path: &PathBuf) -> Option<HashMap<String, [String; 2]>> {
        if fs::metadata(path).ok()?.len() > 128 * 1024 * 1024 {
            return None;
        }
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    fn proof(&self, row: &Row) -> Option<[String; 2]> {
        let [Some(l), Some(r)] = &row.items else { return None };
        if [l, r].iter().any(|i| !i.stamp.file() || (i.stamp.modified == 0 && i.stamp.tag.is_empty())) {
            return None;
        }
        let mut proof = [digest(serde_json::to_vec(l).ok()?), digest(serde_json::to_vec(r).ok()?)];
        if self.reversed {
            proof.swap(0, 1);
        }
        Some(proof)
    }

    fn key(&self, row: &Row) -> String {
        digest(
            row.item(if self.reversed { Side::Right } else { Side::Left })
                .map_or(row.path.as_str(), |i| i.path.as_str()),
        )
    }

    fn since(&self, row: &Row) -> Since {
        if self.pairs.is_empty() {
            return Since::Unknown;
        }
        let Some(before) = self.pairs.get(&self.key(row)) else { return Since::Unknown };
        let Some(now) = self.proof(row) else { return Since::Unknown };
        let l = usize::from(self.reversed);
        match [before[l] != now[l], before[1 - l] != now[1 - l]] {
            [true, true] => Since::Both,
            [true, false] => Since::One(Side::Left),
            [false, true] => Since::One(Side::Right),
            _ => Since::Unchanged,
        }
    }
    pub fn remember(&mut self, row: &Row) {
        if self.path.is_some()
            && let Some(proof) = self.proof(row)
        {
            let key = self.key(row);
            if self.pairs.get(&key) == Some(&proof) {
                return;
            }
            self.pairs.insert(key.clone(), proof);
            self.pending.insert(key);
        }
    }

    /// 只合入本次实际核对过的项目，避免不同标签或命令行任务相互覆盖。
    pub fn save(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let Some(path) = &self.path else { return };
        let update = || -> Result<()> {
            fs::create_dir_all(path.parent().context(tr!("compare.record_path_invalid"))?)?;
            let lock = fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .read(true)
                .open(path.with_extension("lock"))?;
            lock.lock()?;
            let mut pairs = Self::read(path).unwrap_or_default();
            for key in &self.pending {
                if let Some(pair) = self.pairs.get(key) {
                    pairs.insert(key.clone(), pair.clone());
                }
            }
            atomic_file(path, &serde_json::to_vec(&pairs)?)
        };
        if update().is_ok() {
            self.pending.clear();
        }
    }
}

impl Comparison {
    pub fn affected_paths(&self, file: &crate::storage::FileRef) -> Vec<String> {
        let mut affected = vec![];
        for side in Side::BOTH {
            let store = &self.stores[side.index()];
            let Some(name) = file.relative_to(store) else { continue };
            let case = self.options.match_case && store.case_sensitive();
            let name = canonical(&name, case);
            let same = |key: &str| if case { key == name } else { key.to_lowercase() == name };
            for row in &self.rows {
                if row.is_dir()
                    || row.status == Status::Skipped
                    || row.items.iter().flatten().any(|it| it.stamp.issue.is_some())
                {
                    continue;
                }
                if same(row.item(side).map_or(&row.path, |i| &i.path)) {
                    affected.push(row.path.clone());
                    break;
                }
            }
        }
        affected
    }

    /// 只刷新并核对所选项目。目录展开基于比较结果，不重新列远程目录。
    pub fn verify_rows(
        &self,
        selection: &BTreeSet<usize>,
        expand: bool,
        job: &Job,
    ) -> Result<Vec<(usize, Row)>> {
        self.refresh_rows(selection, expand, true, job)
    }

    pub fn refresh_rows(
        &self,
        selection: &BTreeSet<usize>,
        expand: bool,
        force: bool,
        job: &Job,
    ) -> Result<Vec<(usize, Row)>> {
        ensure!(!selection.is_empty(), tr!("compare.pick_verify"));
        let dirs: BTreeSet<_> = selection
            .iter()
            .filter_map(|&i| self.rows.get(i))
            .filter(|r| r.is_dir())
            .map(|r| canonical(&r.path, self.options.match_case))
            .collect();
        let indices: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                if row.is_dir()
                    || row.status == Status::Skipped
                    || row.items.iter().flatten().any(|it| it.stamp.issue.is_some())
                {
                    return None;
                }
                let chosen = selection.contains(&index)
                    || expand
                        && row.path.match_indices('/').any(|(pos, _)| {
                            dirs.contains(&canonical(&row.path[..pos], self.options.match_case))
                        });
                chosen.then_some(index)
            })
            .collect();
        ensure!(!indices.is_empty(), tr!("compare.nothing_to_verify"));
        job.start(
            indices.len(),
            if force { tr!("compare.verifying_bytes") } else { tr!("compare.updating_saved") },
        );
        let mut opts = self.options.clone();
        opts.compare = CompareBy::Content;
        let normalizer = Normalizer::new(&opts.text)?;
        let rows = indices
            .par_iter()
            .map(|&index| -> Result<_> {
                job.check()?;
                let mut row = self.rows[index].clone();
                row.basis = Basis::Other;
                let result = (|| -> Result<_> {
                    for side in Side::BOTH {
                        let i = side.index();
                        let path = row.item(side).map_or_else(|| row.path.clone(), |it| it.path.clone());
                        if !self.stores[i].location.is_empty() {
                            row.items[i] = self.stores[i]
                                .stat(&path)
                                .with_context(|| tr!("compare.side_unreadable", side))?
                                .map(|stamp| Item { path, stamp });
                        }
                    }
                    ensure!(row.items.iter().any(Option::is_some), tr!("compare.both_gone"));
                    ensure!(!row.is_dir(), tr!("compare.became_folder"));
                    row.since = self.history.since(&row);
                    let small_auto = self.options.compare == CompareBy::Smart
                        && row.items.iter().flatten().all(|i| i.stamp.size <= 8 * 1024 * 1024);
                    let rules = if force || small_auto { &opts } else { &self.options };
                    compare_row(&mut row, &self.stores, rules, &normalizer, job)
                })();
                match result {
                    Ok((status, detail)) => {
                        row.status = status;
                        row.detail = detail.into();
                    }
                    Err(e) => {
                        row = self.rows[index].clone();
                        row.status = Status::Error;
                        row.detail = format!("{e:#}");
                    }
                }
                job.advance();
                Ok((index, row))
            })
            .collect::<Result<Vec<_>>>()?;
        job.check()?;
        Ok(rows)
    }

    pub fn update_verified(&mut self, updated: Vec<(usize, Row)>) {
        for (i, row) in updated {
            if row.status == Status::Same && row.basis == Basis::Bytes {
                self.history.remember(&row);
            }
            self.rows[i] = row;
        }
        self.summarize();
        self.history.save();
    }
}

/// 在同一目录中先配对实际同名的项目，再尝试用户指定的名称变换。只配对现有文件。
pub struct Pairing {
    matcher: regex::Regex,
    replacement: String,
}
impl Pairing {
    pub fn new(opts: &Options) -> Result<Option<Self>> {
        let [a, b] = &opts.pairing;
        if a.is_empty() && b.is_empty() {
            return Ok(None);
        }
        for pattern in [a, b] {
            ensure!(!pattern.is_empty() && pattern.len() <= 512, tr!("compare.pairing_both"));
            crate::model::validate_name(&pattern.replace('*', tr!("compare.sample")))?;
            ensure!(pattern.matches('*').count() <= 1, tr!("compare.one_star"));
        }
        ensure!(a.contains('*') == b.contains('*'), tr!("compare.star_both_sides"));
        let (before, after) = a.split_once('*').unwrap_or((a.as_str(), ""));
        let capture = if a.contains('*') { "(.*)" } else { "()" };
        let pattern = format!(r"\A{}{capture}{}\z", regex::escape(before), regex::escape(after));
        let matcher = regex::RegexBuilder::new(&pattern).case_insensitive(!opts.match_case).build()?;
        Ok(Some(Self { matcher, replacement: b.clone() }))
    }
    fn apply(
        &self,
        left: &BTreeMap<String, Item>,
        right: &mut BTreeMap<String, Item>,
        case: bool,
    ) -> Result<()> {
        let mut moves = vec![];
        let mut used = BTreeSet::new();
        for (key, it) in left {
            if right.contains_key(key) || !it.stamp.file() {
                continue;
            }
            let Some(parts) = self.matcher.captures(leaf(&it.path)) else { continue };
            let filename = self.replacement.replace('*', &parts[1]);
            let candidate = canonical(&combine(parent(&it.path), &filename), case);
            if left.contains_key(&candidate) || !right.get(&candidate).is_some_and(|item| item.stamp.file()) {
                continue;
            }
            ensure!(used.insert(candidate.clone()), tr!("compare.pairing_ambiguous"));
            moves.push((key.clone(), candidate));
        }
        for (key, previous) in moves {
            if let Some(item) = right.remove(&previous) {
                right.insert(key, item);
            }
        }
        Ok(())
    }
}
