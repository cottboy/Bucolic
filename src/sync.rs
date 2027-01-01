mod download;
use crate::tr;
use crate::{
    compare::{Basis, Comparison, Item, Since, Status, canonical, hash},
    config::{Settings, app_dir, atomic_file},
    job::{Job, Metered, workers},
    model::{Side, Stamp, digest, format_size, millis, parent},
    storage::{FileRef, Hub, Reader, Reservation, Store},
};
use anyhow::{Context, Result, ensure};
pub use download::clear as clear_downloads;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::PathBuf,
    sync::atomic::Ordering::Relaxed,
    time::{Instant, SystemTime},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Strategy {
    Copy(Side),
    Force(Side),
    Missing(Side),
    Mirror(Side),
    Newer,
    FillBoth,
    Remove(Side),
    Move(Side),
}

impl Strategy {
    pub fn label(self) -> &'static str {
        use Side::{Left, Right};
        match self {
            Self::Copy(Left) => tr!("strategy.copy_right"),
            Self::Copy(Right) => tr!("strategy.copy_left"),
            Self::Force(Left) => tr!("strategy.force_right"),
            Self::Force(Right) => tr!("strategy.force_left"),
            Self::Missing(Left) => tr!("strategy.fill_right"),
            Self::Missing(Right) => tr!("strategy.fill_left"),
            Self::Mirror(Left) => tr!("strategy.mirror_right"),
            Self::Mirror(Right) => tr!("strategy.mirror_left"),
            Self::Newer => tr!("strategy.newer"),
            Self::FillBoth => tr!("strategy.fill_both"),
            Self::Remove(Left) => tr!("strategy.remove_left"),
            Self::Remove(Right) => tr!("strategy.remove_right"),
            Self::Move(Left) => tr!("strategy.move_right"),
            Self::Move(Right) => tr!("strategy.move_left"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Action {
    Copy(Side),
    Mkdir(Side),
    Delete(Side),
    Move(Side),
}
impl Action {
    pub fn destination(self) -> Side {
        match self {
            Self::Copy(s) | Self::Move(s) => s.other(),
            Self::Mkdir(s) | Self::Delete(s) => s,
        }
    }
    pub fn label(self) -> &'static str {
        use Side::{Left, Right};
        match self {
            Self::Copy(Left) => tr!("strategy.short_copy_right"),
            Self::Copy(Right) => tr!("strategy.short_copy_left"),
            Self::Move(Left) => tr!("strategy.short_move_right"),
            Self::Move(Right) => tr!("strategy.short_move_left"),
            Self::Mkdir(Left) => tr!("strategy.short_mkdir_left"),
            Self::Mkdir(Right) => tr!("strategy.short_mkdir_right"),
            Self::Delete(Left) => tr!("strategy.short_delete_left"),
            Self::Delete(Right) => tr!("strategy.short_delete_right"),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Operation {
    pub row: usize,
    pub action: Action,
    pub key: String,
    pub source: Option<Item>,
    pub old: Option<Stamp>,
}

impl Operation {
    pub fn size(&self) -> u64 {
        self.source.as_ref().map_or(0, |i| i.stamp.size)
    }
    pub fn overwrite(&self) -> bool {
        matches!(self.action, Action::Copy(_) | Action::Move(_)) && self.old.is_some()
    }
    pub fn removes(&self) -> bool {
        matches!(self.action, Action::Delete(_) | Action::Move(_))
    }
    pub fn description(&self) -> String {
        let reason = if self.overwrite() {
            tr!("common.overwrite")
        } else if matches!(self.action, Action::Copy(_)) {
            tr!("common.add_new")
        } else {
            ""
        };
        format!("{}  {reason}    {}", self.action.label(), self.key)
    }
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub strategy: Strategy,
    pub operations: Vec<Operation>,
    pub skipped: Vec<(usize, String)>,
}

impl Plan {
    pub fn build(cmp: &Comparison, strategy: Strategy, selection: &BTreeSet<usize>) -> Result<Self> {
        Self::scope(cmp, strategy, selection, true)
    }
    pub fn filtered(cmp: &Comparison, strategy: Strategy, selection: &BTreeSet<usize>) -> Result<Self> {
        ensure!(!selection.is_empty(), tr!("sync.nothing_in_filter"));
        Self::scope(cmp, strategy, selection, false)
    }
    fn scope(
        cmp: &Comparison,
        strategy: Strategy,
        selection: &BTreeSet<usize>,
        expand: bool,
    ) -> Result<Self> {
        ensure!(cmp.stores.iter().all(Store::readable), tr!("sync.snapshot_readonly"));
        ensure!(!cmp.stores[0].overlaps(&cmp.stores[1]), tr!("sync.same_folder"));
        if matches!(strategy, Strategy::Remove(_) | Strategy::Move(_) | Strategy::Force(_)) {
            ensure!(!selection.is_empty(), tr!("sync.pick_first"));
        }
        if matches!(strategy, Strategy::Mirror(_)) {
            ensure!(cmp.summary.errors == 0 && cmp.summary.conflicts == 0, tr!("sync.resolve_first"));
            ensure!(cmp.options.recursive, tr!("sync.mirror_recursive"));
        }
        let case = cmp.options.match_case;
        let mut plan = Self { strategy, operations: vec![], skipped: vec![] };
        let mut dirs = HashMap::new();
        let mut chosen_dirs = HashSet::new();
        let mut scheduled = HashSet::new();
        let mut targets = HashSet::new();
        let mut destination_dirs = HashMap::<(Side, usize), String>::new();
        for (i, row) in cmp.rows.iter().enumerate() {
            if row.is_dir() {
                let key = canonical(&row.path, case);
                if expand && selection.contains(&i) {
                    chosen_dirs.insert(key.clone());
                }
                dirs.insert(key, i);
            }
        }
        for (index, row) in cmp.rows.iter().enumerate() {
            if !selection.is_empty() && !selection.contains(&index) {
                let mut upper = parent(&row.path);
                let mut selected = false;
                while !upper.is_empty() {
                    if chosen_dirs.contains(&canonical(upper, case)) {
                        selected = true;
                        break;
                    }
                    upper = parent(upper);
                }
                if !selected {
                    continue;
                }
            }
            if matches!(row.status, Status::Conflict | Status::Error | Status::Skipped) {
                plan.skipped.push((index, row.detail.clone()));
                continue;
            }
            let action = match strategy {
                Strategy::Remove(s) => row.item(s).map(|_| Action::Delete(s)),
                Strategy::Move(s) => row.item(s).map(|_| Action::Move(s)),
                Strategy::Force(s) => row.item(s).map(|_| Action::Copy(s)),
                _ if row.status == Status::Same => None,
                Strategy::Copy(s) => row.item(s).map(|_| Action::Copy(s)),
                Strategy::Missing(s) => row.status.single().filter(|v| *v == s).map(Action::Copy),
                Strategy::Mirror(s) => {
                    Some(if row.item(s).is_some() { Action::Copy(s) } else { Action::Delete(s.other()) })
                }
                Strategy::FillBoth => row.status.single().map(Action::Copy),
                Strategy::Newer => {
                    if row.since == Since::Both {
                        plan.skipped.push((index, tr!("sync.changed_both").into()));
                        continue;
                    }
                    let from = row.status.single().or_else(|| match row.since {
                        Since::One(s) => Some(s),
                        _ => row.newer(),
                    });
                    if from.is_none() && !row.is_dir() {
                        plan.skipped.push((index, tr!("sync.newer_unknown").into()));
                    }
                    from.map(Action::Copy)
                }
            };
            let Some(action) = action else { continue };
            let dest = action.destination();
            ensure!(cmp.stores[dest.index()].writable(), tr!("sync.dest_readonly", dest));
            let old = row.stamp(dest).cloned();
            let mut key = row.item(dest).map_or_else(|| row.path.clone(), |i| i.path.clone());
            let mut source = None;
            let mut actual = action;
            let mut upper = parent(&row.path);
            let mut pending = vec![];
            let mut blocked = false;
            while !upper.is_empty() {
                if let Some(&idx) = dirs.get(&canonical(upper, case)) {
                    let dir = &cmp.rows[idx];
                    if matches!(dir.status, Status::Conflict | Status::Error | Status::Skipped) {
                        blocked = true;
                        break;
                    }
                    if dir.item(dest).is_none() {
                        pending.push(idx);
                    }
                } else {
                    blocked = true;
                    break;
                }
                upper = parent(upper);
            }
            if blocked {
                plan.skipped.push((index, tr!("sync.parent_conflict").into()));
                continue;
            }
            if let Action::Copy(from) | Action::Move(from) = action {
                if matches!(action, Action::Move(_)) {
                    ensure!(cmp.stores[from.index()].writable(), tr!("sync.source_readonly"));
                }
                let item = row.item(from).context(tr!("sync.source_missing"))?;
                if old.is_none() {
                    // 目标上级目录可能与来源大小写不同，沿用目标一侧的实际名称。
                    let mut upper = parent(&item.path);
                    while !upper.is_empty() {
                        if let Some(&dir) = dirs.get(&canonical(upper, case))
                            && let Some(existing) = cmp.rows[dir].item(dest)
                        {
                            key = format!("{}{}", existing.path, &item.path[upper.len()..]);
                            break;
                        }
                        upper = parent(upper);
                    }
                }
                if item.stamp.is_dir() {
                    destination_dirs.insert((dest, index), key.clone());
                    if matches!(action, Action::Move(_))
                        && expand
                        && cmp.options.recursive
                        && !cmp.stores[from.index()].virtual_dirs()
                        && !cmp.stores[dest.index()].virtual_dirs()
                    {
                        // 文件全部核对并移走后，只删除空的来源目录。保留未选择的内容。
                        plan.operations.push(Operation {
                            row: index,
                            action: Action::Delete(from),
                            key: item.path.clone(),
                            source: None,
                            old: Some(item.stamp.clone()),
                        });
                    }
                    if old.is_some()
                        || cmp.stores[dest.index()].virtual_dirs()
                        || !scheduled.insert((dest, index))
                    {
                        continue;
                    }
                    actual = Action::Mkdir(dest);
                } else {
                    source = Some(item.clone());
                }
                for idx in pending.into_iter().rev() {
                    if !cmp.stores[dest.index()].virtual_dirs() && scheduled.insert((dest, idx)) {
                        let dir = &cmp.rows[idx];
                        let levels = dir.path.matches('/').count() + 1;
                        let path = destination_dirs
                            .get(&(dest, idx))
                            .cloned()
                            .unwrap_or_else(|| key.split('/').take(levels).collect::<Vec<_>>().join("/"));
                        plan.operations.push(Operation {
                            row: idx,
                            action: Action::Mkdir(dest),
                            key: path,
                            source: None,
                            old: None,
                        });
                    }
                }
            } else if row.is_dir() && (!cmp.options.recursive || cmp.stores[dest.index()].virtual_dirs()) {
                plan.skipped.push((index, tr!("sync.folder_not_deleted").into()));
                continue;
            }
            let guard = canonical(&key, cmp.stores[dest.index()].case_sensitive());
            ensure!(targets.insert((dest, guard)), tr!("sync.duplicate_target"));
            plan.operations.push(Operation { row: index, action: actual, key, source, old });
        }
        plan.operations.sort_by_key(|op| {
            let depth = op.key.matches('/').count();
            match op.action {
                Action::Mkdir(_) => (0, depth),
                Action::Copy(_) | Action::Move(_) => (1, 0),
                Action::Delete(_) if op.old.as_ref().is_some_and(Stamp::is_dir) => (3, usize::MAX - depth),
                Action::Delete(_) => (2, 0),
            }
        });
        Ok(plan)
    }

    pub fn total_bytes(&self) -> u64 {
        self.operations.iter().map(Operation::size).fold(0, u64::saturating_add)
    }
    pub fn summary(&self) -> String {
        self.summary_if(|_| true)
    }

    pub fn summary_if(&self, include: impl Fn(usize) -> bool) -> String {
        let (mut copied, mut dirs, mut removed, mut overwritten, mut omitted) =
            (0, 0, 0, 0, self.skipped.len());
        let mut size = 0u64;
        for (i, op) in self.operations.iter().enumerate() {
            if !include(i) {
                omitted += 1;
                continue;
            }
            if op.removes() {
                removed += 1;
            }
            if op.overwrite() {
                overwritten += 1;
            }
            if matches!(op.action, Action::Mkdir(_)) {
                dirs += 1;
            }
            if op.source.is_some() {
                copied += 1;
                size = size.saturating_add(op.size());
            }
        }
        tr!("sync.summary", copied, format_size(size), overwritten, removed, dirs, omitted)
    }

    pub fn run(&self, cmp: &Comparison, settings: &Settings, job: &Job) -> Result<Outcome> {
        let start = Instant::now();
        let affected = self.operations.iter().flat_map(|op| {
            let dest = (&cmp.stores[op.action.destination().index()], op.key.as_str());
            let source = match (op.action, &op.source) {
                (Action::Move(s), Some(item)) => Some((&cmp.stores[s.index()], item.path.as_str())),
                _ => None,
            };
            std::iter::once(dest).chain(source)
        });
        let _reservation = Reservation::take(affected)?;
        let pool = workers(settings.workers)?;
        job.start(self.operations.len(), self.strategy.label());
        let backup = Backup::new(settings.backup)?;
        let drafts = Side::BOTH.map(|side| {
            if matches!(self.strategy, Strategy::Move(_))
                || !self.operations.iter().any(|op| op.action.destination() == side)
            {
                None
            } else {
                cmp.stores[side.index()].staged()
            }
        });
        let stores = Side::BOTH.map(|s| drafts[s.index()].as_ref().unwrap_or(&cmp.stores[s.index()]));
        let mut out = Outcome::default();
        let mut blocked_deletes = false;
        let mut index = 0;
        while index < self.operations.len() {
            if job.cancelled.load(Relaxed) {
                out.cancelled = true;
                break;
            }
            let first = &self.operations[index];
            let category = |op: &Operation| match op.action {
                Action::Mkdir(_) => (0, op.key.matches('/').count()),
                Action::Copy(_) | Action::Move(_) => (1, 0),
                Action::Delete(_) if op.old.as_ref().is_some_and(Stamp::is_dir) => {
                    (3, op.key.matches('/').count())
                }
                Action::Delete(_) => (2, 0),
            };
            let group = category(first);
            if group.0 >= 2 && blocked_deletes {
                out.errors.push((first.row, tr!("sync.deletions_stopped").into()));
                break;
            }
            let end = index + self.operations[index..].iter().take_while(|o| category(o) == group).count();
            let results = pool.install(|| {
                self.operations[index..end]
                    .par_iter()
                    .map(|op| {
                        if job.cancelled.load(Relaxed) {
                            return None;
                        }
                        let action = execute(op, cmp, &stores, settings, &backup, job, self.strategy);
                        job.advance();
                        if action.is_err() {
                            job.failed.fetch_add(1, Relaxed);
                        }
                        Some((op, action))
                    })
                    .collect::<Vec<_>>()
            });
            for (op, result) in results.into_iter().flatten() {
                match result {
                    Ok(stamp) => {
                        out.updates.push(Update {
                            row: op.row,
                            dest: op.action.destination(),
                            path: op.key.clone(),
                            stamp,
                            moved: matches!(op.action, Action::Move(_)),
                        });
                    }
                    Err(e) => {
                        blocked_deletes = true;
                        out.errors.push((op.row, tr!("merge.failed_file", op.key, e)));
                    }
                }
            }
            index = end;
        }
        out.cancelled = job.cancelled.load(Relaxed);
        for side in Side::BOTH {
            if let Some(draft) = &drafts[side.index()] {
                let result = if out.cancelled || !out.errors.is_empty() {
                    Err(anyhow::anyhow!(tr!("sync.archive_kept")))
                } else {
                    draft.commit()
                };
                if let Err(e) = result {
                    out.updates.retain(|u| u.dest != side);
                    out.errors.push((0, tr!("sync.archive_failed", side, e)));
                } else {
                    for update in out.updates.iter_mut().filter(|u| u.dest == side && u.stamp.is_some()) {
                        update.stamp = draft.stat(&update.path)?;
                    }
                }
            }
        }
        out.bytes = out.updates.iter().filter_map(|u| u.stamp.as_ref()).map(|v| v.size).sum();
        cmp.stores[0].flush();
        out.elapsed_ms = start.elapsed().as_millis();
        Ok(out)
    }
}

fn execute(
    op: &Operation,
    cmp: &Comparison,
    stores: &[&Store; 2],
    settings: &Settings,
    backup: &Backup,
    job: &Job,
    strategy: Strategy,
) -> Result<Option<Stamp>> {
    job.check()?;
    let d = op.action.destination();
    let target = stores[d.index()];
    let old = op.old.as_ref();
    match op.action {
        Action::Mkdir(_) => {
            if let Some(found) = target.stat(&op.key)? {
                ensure!(found.is_dir(), tr!("sync.dest_is_file"));
                return Ok(Some(found));
            }
            target.mkdir(&op.key)?;
            Ok(Some(Stamp::dir()))
        }
        Action::Delete(_) => {
            let old = old.context(tr!("sync.file_gone"))?;
            target.checked(&op.key, Some(old))?;
            backup.preserve(target, &op.key, old, job)?;
            job.check()?;
            if matches!(strategy, Strategy::Mirror(_))
                && matches!(cmp.rows[op.row].status, Status::LeftOnly | Status::RightOnly)
            {
                let other = stores[d.other().index()];
                other.checked(&op.key, None)?;
            }
            if target.remote {
                target.checked(&op.key, Some(old))?;
            }
            target.delete(&op.key, old)?;
            Ok(None)
        }
        Action::Copy(s) | Action::Move(s) => {
            let source = stores[s.index()];
            let item = op.source.as_ref().context(tr!("sync.no_source"))?;
            let transfer = Transfer {
                from: FileRef { store: source.clone(), key: item.path.clone() },
                to: FileRef { store: target.clone(), key: op.key.clone() },
                source: item.stamp.clone(),
                old: old.cloned(),
            };
            let stamp = transfer.copy(
                backup,
                settings.verify || matches!(op.action, Action::Move(_)),
                settings.resume,
                false,
                job,
            )?;
            if matches!(op.action, Action::Move(_)) {
                source.checked(&item.path, Some(&item.stamp))?;
                backup.preserve(source, &item.path, &item.stamp, job)?;
                job.check()?;
                target.checked(&op.key, Some(&stamp))?;
                if source.remote {
                    source.checked(&item.path, Some(&item.stamp))?;
                }
                source.delete(&item.path, &item.stamp)?;
            }
            Ok(Some(stamp))
        }
    }
}

pub struct Update {
    pub row: usize,
    pub dest: Side,
    pub path: String,
    pub stamp: Option<Stamp>,
    pub moved: bool,
}

#[derive(Default)]
pub struct Outcome {
    pub updates: Vec<Update>,
    pub errors: Vec<(usize, String)>,
    pub cancelled: bool,
    pub elapsed_ms: u128,
    pub bytes: u64,
}

impl Outcome {
    pub fn summary(&self) -> String {
        tr!(
            "sync.result_summary",
            if self.cancelled {
                tr!("sync.stopped")
            } else if self.errors.is_empty() {
                tr!("sync.finished")
            } else {
                tr!("sync.partially_finished")
            },
            self.updates.len(),
            format_size(self.bytes),
            self.errors.len(),
            self.elapsed_ms as f64 / 1000.
        )
    }

    /// 取消或失败后仅保留未完成的操作。保留预览时的文件状态，重试时也要重新确认。
    pub fn apply_plan(&self, cmp: &mut Comparison, mut plan: Plan) -> Option<Plan> {
        if !self.cancelled && self.errors.is_empty() {
            self.apply(cmp);
            return None;
        }
        let done: HashSet<_> = self.updates.iter().map(|u| (u.row, u.dest)).collect();
        plan.operations.retain(|op| !done.contains(&(op.row, op.action.destination())));
        plan.skipped.clear();
        let names: HashMap<_, _> =
            plan.operations.iter().map(|op| (op.row, cmp.rows[op.row].path.clone())).collect();
        self.apply(cmp);
        let indices: HashMap<_, _> = cmp.rows.iter().enumerate().map(|(i, r)| (r.path.as_str(), i)).collect();
        plan.operations.retain_mut(|op| {
            if let Some(&i) = indices.get(names[&op.row].as_str()) {
                op.row = i;
                true
            } else {
                false
            }
        });
        (!plan.operations.is_empty()).then_some(plan)
    }

    /// 只更新实际成功的行，避免为了同步一个小文件再次获取整棵目录树。
    pub fn apply(&self, cmp: &mut Comparison) {
        for u in &self.updates {
            let row = &mut cmp.rows[u.row];
            row.items[u.dest.index()] = u.stamp.clone().map(|stamp| Item { path: u.path.clone(), stamp });
            if u.moved {
                row.items[u.dest.other().index()] = None;
            }
            row.status = match row.items {
                [Some(_), Some(_)] => Status::Same,
                [None, Some(_)] => Status::RightOnly,
                [Some(_), None] => Status::LeftOnly,
                _ => continue,
            };
            row.detail = tr!("status.synced").into();
            row.basis = Basis::Synced;
            row.since = Since::Unchanged;
            if row.status == Status::Same {
                cmp.history.remember(row);
            }
        }
        // S3 的上级目录由文件路径推导，写入首个文件后立即在另一侧显示。
        for side in Side::BOTH {
            if !cmp.stores[side.index()].virtual_dirs() {
                continue;
            }
            let mut added = HashMap::new();
            for u in self.updates.iter().filter(|u| u.dest == side && u.stamp.is_some()) {
                let mut dir = parent(&u.path);
                while !dir.is_empty() {
                    if added.insert(canonical(dir, cmp.options.match_case), dir.to_owned()).is_some() {
                        break;
                    }
                    dir = parent(dir);
                }
            }
            if !added.is_empty() {
                for row in cmp.rows.iter_mut().filter(|row| row.is_dir() && row.item(side).is_none()) {
                    if let Some(path) = added.remove(&canonical(&row.path, cmp.options.match_case)) {
                        row.items[side.index()] = Some(Item { path, stamp: Stamp::dir() });
                        row.status = Status::Same;
                        row.detail = tr!("common.folder").into();
                    }
                }
            }
        }
        cmp.rows.retain(|r| r.items.iter().any(Option::is_some));
        cmp.summarize();
        cmp.history.save();
    }
}

pub struct Backup {
    folder: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct BackupRecord {
    pub original: String,
    pub relative: String,
    pub location: String,
    pub checksum: String,
    pub stamp: Stamp,
    pub created: i64,
    #[serde(skip)]
    pub file: PathBuf,
}

pub fn backups_dir() -> Result<PathBuf> {
    Ok(app_dir()?.join("backups"))
}

fn is_backup_directory(path: &std::path::Path) -> Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Ok(false);
        }
    }
    Ok(meta.is_dir())
}

impl Backup {
    pub fn new(enabled: bool) -> Result<Self> {
        let folder = if enabled {
            Some(backups_dir()?.join(format!(
                "{}-{}",
                chrono::Local::now().format("%Y%m%d-%H%M%S"),
                &uuid::Uuid::new_v4().to_string()[..8]
            )))
        } else {
            None
        };
        Ok(Self { folder })
    }

    pub fn preserve(&self, store: &Store, key: &str, old: &Stamp, job: &Job) -> Result<()> {
        let Some(folder) = &self.folder else { return Ok(()) };
        if !old.file() {
            return Ok(());
        }
        job.check()?;
        fs::create_dir_all(folder)?;
        let original = store.path(key);
        let id = digest(format!("{}:{key}", store.id()));
        let path = folder.join(format!("{id}.bak"));
        let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
        let mut reader = Metered::new(store.read(key)?, job);
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; old.size.clamp(1, 256 * 1024) as usize];
        let mut bytes = 0u64;
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            ensure!(bytes <= old.size, tr!("sync.source_changed_backup"));
            hasher.update(&buffer[..n]);
            tmp.write_all(&buffer[..n])?;
        }
        ensure!(bytes == old.size, tr!("sync.source_changed_cancel"));
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&path)?;
        let record = BackupRecord {
            original,
            relative: key.to_owned(),
            location: digest(store.id()),
            checksum: hasher.finalize().to_hex().to_string(),
            stamp: old.clone(),
            created: millis(SystemTime::now()),
            file: path,
        };
        atomic_file(&folder.join(format!("{id}.json")), &serde_json::to_vec(&record)?)?;
        Ok(())
    }

    pub fn list() -> Result<Vec<BackupRecord>> {
        let dir = backups_dir()?;
        let mut entries = vec![];
        if !dir.try_exists()? {
            return Ok(entries);
        }
        ensure!(is_backup_directory(&dir)?, tr!("sync.backup_not_link"));
        for group in fs::read_dir(dir)? {
            let group = group?;
            if !is_backup_directory(&group.path())? {
                continue;
            }
            for f in fs::read_dir(group.path())? {
                let f = f?;
                if !f.file_type()?.is_file()
                    || f.path().extension().is_none_or(|e| e != "json")
                    || f.metadata()?.len() > 1024 * 1024
                {
                    continue;
                }
                if let Ok(mut record) = serde_json::from_reader::<_, BackupRecord>(File::open(f.path())?) {
                    record.file = f.path().with_extension("bak");
                    if crate::model::validate_key(&record.relative).is_ok()
                        && record.stamp.file()
                        && fs::symlink_metadata(&record.file).is_ok_and(|m| m.is_file())
                    {
                        entries.push(record);
                    }
                }
            }
        }
        entries.sort_by_key(|b| std::cmp::Reverse(b.created));
        Ok(entries)
    }
}

pub fn save_file(
    file: &FileRef,
    data: Vec<u8>,
    old: Option<&Stamp>,
    settings: &Settings,
    job: &Job,
) -> Result<Stamp> {
    let _reservation = Reservation::take([(&file.store, file.key.as_str())])?;
    file.store.checked(&file.key, old)?;
    if let Some(old) = old
        && settings.backup
    {
        job.start_bytes(old.size, tr!("sync.backing_up"));
        Backup::new(settings.backup)?.preserve(&file.store, &file.key, old, job)?;
    }
    job.check()?;
    job.start_bytes(data.len() as u64, tr!("sync.writing"));
    let stamp = file.put(data, old, job)?;
    file.store.flush();
    Ok(stamp)
}

pub fn restore_file(record: &BackupRecord, dest: &FileRef, old: Option<&Stamp>, job: &Job) -> Result<Stamp> {
    let _reservation = Reservation::take([(&dest.store, dest.key.as_str())])?;
    let file = record.verified(job)?;
    dest.store.checked(&dest.key, old)?;
    if let Some(v) = old {
        Backup::new(true)?.preserve(&dest.store, &dest.key, v, job)?;
    }
    job.check()?;
    let stamp = dest.store.write(&dest.key, Box::new(Metered::new(file, job)), &record.stamp, old)?;
    dest.store.flush();
    Ok(stamp)
}

#[derive(Clone)]
pub struct Transfer {
    pub from: FileRef,
    pub to: FileRef,
    pub source: Stamp,
    pub old: Option<Stamp>,
}

impl Transfer {
    /// 直接查询两个路径，避免获取同目录下成千上万个无关文件的列表。
    pub fn prepare(hub: &Hub, settings: &Settings, source: &str, folder: &str, name: &str) -> Result<Self> {
        let from = hub.file(source, settings)?;
        let store = hub.folder(folder, settings)?;
        let key = if name.is_empty() { from.key.clone() } else { name.to_owned() };
        crate::model::validate_name(&key)?;
        let to = FileRef { store, key };
        ensure!(!from.same_as(&to), tr!("sync.same_file"));
        ensure!(to.store.writable(), tr!("sync.target_readonly"));
        let (source, old) = rayon::join(|| from.stat(), || to.stat());
        let source = source?.context(tr!("sync.source_not_exist"))?;
        let old = old?;
        ensure!(source.file() && old.as_ref().is_none_or(Stamp::file), tr!("sync.regular_only"));
        Ok(Self { from, to, source, old })
    }

    fn copy(&self, backup: &Backup, verify: bool, resume: bool, single: bool, job: &Job) -> Result<Stamp> {
        job.check()?;
        ensure!(!self.from.same_as(&self.to), tr!("sync.same_file_short"));
        let (source, target) = (&self.from.store, &self.to.store);
        let (src, dst) = (self.from.key.as_str(), self.to.key.as_str());
        source.checked(src, Some(&self.source))?;
        target.checked(dst, self.old.as_ref())?;
        let mut partial = if resume
            && source.remote
            && !target.remote
            && target.local_root.is_some()
            && self.source.size >= download::THRESHOLD
            && (!self.source.tag.is_empty() || self.source.modified != 0)
        {
            Some(download::Download::open(&self.from, &self.source, job)?)
        } else {
            None
        };
        let ready = if let Some(part) = &mut partial {
            if single {
                job.start(0, tr!("sync.downloading"));
            }
            Some(part.finish(&self.from, &self.source, job)?)
        } else {
            None
        };
        if let Some(old) = &self.old {
            if single && backup.folder.is_some() {
                job.start_bytes(old.size, tr!("sync.backing_up"));
            }
            backup.preserve(target, dst, old, job)?;
        }
        job.check()?;
        // 批量同步沿用整批文件的进度，单个文件按各阶段的实际工作量显示。
        if single {
            if ready.is_some() {
                job.start(0, tr!("sync.writing_downloaded"));
            } else {
                job.start_bytes(self.source.size, tr!("sync.transferring"));
            }
        }
        let data = if let Some(data) = ready { data } else { checked_input(&self.from, &self.source, job)? };
        let stamp = target.write(dst, data, &self.source, self.old.as_ref())?;
        if let Some(part) = partial {
            part.complete();
        }
        if verify {
            if single {
                job.start_bytes(self.source.size.saturating_mul(2), tr!("sync.verifying_sides"));
            }
            let (a, b) = rayon::join(|| hash(source, src, job), || hash(target, dst, job));
            ensure!(a? == b?, tr!("sync.verify_failed"));
        }
        Ok(stamp)
    }

    pub fn run(&self, settings: &Settings, job: &Job) -> Result<Stamp> {
        job.start(0, tr!("sync.checking_pair"));
        let _reservation = Reservation::take([(&self.to.store, self.to.key.as_str())])?;
        let stamp = self.copy(&Backup::new(settings.backup)?, settings.verify, settings.resume, true, job)?;
        self.to.store.flush();
        Ok(stamp)
    }
}

/// 预览里的选择保留原有的操作顺序，目录和子项目始终一起检查。
pub struct Review {
    pub plan: std::sync::Arc<Plan>,
    enabled: Vec<bool>,
    keys: Vec<String>,
}
impl Review {
    pub fn new(plan: Plan, cmp: &Comparison) -> Self {
        let keys = plan
            .operations
            .iter()
            .map(|op| canonical(&cmp.rows[op.row].path, cmp.options.match_case))
            .collect();
        Self { enabled: vec![true; plan.operations.len()], plan: plan.into(), keys }
    }
    pub fn enabled(&self, index: usize) -> bool {
        self.enabled.get(index).copied().unwrap_or(false)
    }
    pub fn any(&self) -> bool {
        self.enabled.contains(&true)
    }
    pub fn all(&self) -> bool {
        !self.enabled.contains(&false)
    }
    pub fn select_all(&mut self, selected: bool) {
        self.enabled.fill(selected);
    }
    pub fn no_removals(&mut self) {
        for (op, include) in self.plan.operations.iter().zip(&mut self.enabled) {
            if op.removes() {
                *include = false;
            }
        }
    }
    pub fn new_files_only(&mut self) {
        for (op, include) in self.plan.operations.iter().zip(&mut self.enabled) {
            *include = !op.overwrite() && !op.removes();
        }
    }
    pub fn dangerous(&self) -> bool {
        self.plan.operations.iter().enumerate().any(|(i, op)| self.enabled(i) && op.removes())
    }
    pub fn summary(&self) -> String {
        self.plan.summary_if(|i| self.enabled(i))
    }
    pub fn toggle(&mut self, i: usize) {
        let Some(op) = self.plan.operations.get(i) else { return };
        let selected = !self.enabled[i];
        let dir = matches!(op.action, Action::Mkdir(_)) || op.old.as_ref().is_some_and(Stamp::is_dir);
        let key = &self.keys[i];
        let under = |name: &str, dir: &str| name.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'));
        for (j, other) in self.plan.operations.iter().enumerate() {
            let path = &self.keys[j];
            let dependent = if selected {
                matches!(other.action, Action::Mkdir(_))
            } else {
                matches!(other.action, Action::Delete(_))
            };
            if i == j || dir && (key == path || under(path, key)) || dependent && under(key, path) {
                self.enabled[j] = selected;
            }
        }
    }
    pub fn finish(self) -> Result<Plan> {
        ensure!(self.any(), tr!("sync.pick_operation"));
        let mut plan = std::sync::Arc::unwrap_or_clone(self.plan);
        let mut index = 0;
        plan.operations.retain(|_| {
            let keep = self.enabled[index];
            index += 1;
            keep
        });
        Ok(plan)
    }
}

impl BackupRecord {
    pub fn remove(&self) -> Result<()> {
        // 只删除本机备份列表里的副本和说明文件，不使用记录中保存的原文件地址。
        let root = backups_dir()?;
        let group = self.file.parent().context(tr!("sync.backup_path_invalid"))?;
        let info = self.file.with_extension("json");
        ensure!(
            group.parent() == Some(root.as_path())
                && group.file_name().is_some()
                && self.file.extension().is_some_and(|ext| ext == "bak")
                && is_backup_directory(&root)?
                && is_backup_directory(group)?
                && fs::symlink_metadata(&self.file)?.is_file()
                && fs::symlink_metadata(&info)?.is_file(),
            tr!("sync.backup_moved")
        );
        fs::remove_file(&self.file)?;
        fs::remove_file(info)?;
        // 同一批次可能还有其他备份，只尝试移除空目录。
        let _ = fs::remove_dir(group);
        Ok(())
    }

    fn verified(&self, job: &Job) -> Result<File> {
        ensure!(fs::symlink_metadata(&self.file)?.is_file(), tr!("sync.backup_replaced"));
        let mut file = File::open(&self.file)?;
        ensure!(file.metadata()?.len() == self.stamp.size, tr!("sync.backup_length_changed"));
        let mut hash = blake3::Hasher::new();
        hash.update_reader(&mut Metered::new(&mut file, job))?;
        ensure!(hash.finalize().to_hex().as_str() == self.checksum, tr!("sync.backup_corrupt"));
        file.rewind()?;
        Ok(file)
    }

    pub fn same_group(&self, other: &Self) -> bool {
        self.file.parent() == other.file.parent()
    }
}

/// 只在用户指定的新目录中还原整批文件，保留相对层级，不覆盖现有版本。
pub fn restore_group(records: &[BackupRecord], dest: &std::path::Path, job: &Job) -> Result<PathBuf> {
    let first = records.first().context(tr!("sync.no_backup_selected"))?;
    ensure!(records.iter().all(|r| first.same_group(r)), tr!("sync.same_batch"));
    let root = fs::canonicalize(dest)?;
    ensure!(root.is_dir(), tr!("sync.pick_restore_folder"));
    let temporary = tempfile::Builder::new().prefix(".bucolic-restore-").tempdir_in(&root)?;
    let locations: BTreeSet<_> = records.iter().map(|r| &r.location).collect();
    job.start(records.len(), tr!("sync.restoring_batch"));
    for record in records {
        job.check()?;
        crate::model::validate_key(&record.relative)?;
        let mut base = temporary.path().to_owned();
        if locations.len() > 1 {
            let pos = locations.iter().position(|v| **v == record.location).unwrap();
            base.push(tr!("sync.position", pos + 1));
        }
        let path = base.join(&record.relative);
        let mut input = record.verified(job).with_context(|| record.original.clone())?;
        fs::create_dir_all(path.parent().context(tr!("sync.backup_path_invalid"))?)?;
        let mut out = File::create_new(&path)?;
        let n = io::copy(&mut Metered::new(&mut input, job), &mut out)?;
        ensure!(n == record.stamp.size, tr!("sync.backup_length_mismatch"));
        if record.stamp.modified != 0
            && let Some(time) = chrono::DateTime::from_timestamp_millis(record.stamp.modified)
        {
            out.set_modified(time.into())?;
        }
        out.sync_all()?;
        job.advance();
    }
    job.check()?;
    let name = tr!(
        "sync.restore_folder_name",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..6]
    );
    let path = root.join(name);
    fs::rename(temporary.path(), &path)?;
    Ok(path)
}

/// 在交出最后一块数据之前确认来源没有变化。写入方可以在此时保留原件并丢弃临时文件。
struct CheckedInput {
    reader: Metered<Reader>,
    from: FileRef,
    expected: Stamp,
    left: u64,
    finished: bool,
}

pub(crate) fn checked_input(from: &FileRef, stamp: &Stamp, job: &Job) -> Result<Reader> {
    Ok(Box::new(CheckedInput {
        reader: Metered::new(from.store.read(&from.key)?, job),
        from: from.clone(),
        expected: stamp.clone(),
        left: stamp.size,
        finished: false,
    }))
}

impl Read for CheckedInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.finished {
            return Ok(0);
        }
        let n = self.reader.read(buf)?;
        if n as u64 > self.left || (n == 0 && self.left != 0) {
            return Err(io::Error::other(tr!("sync.source_changed_transfer")));
        }
        self.left -= n as u64;
        if self.left == 0 {
            if n > 0 && self.reader.read(&mut [0])? != 0 {
                return Err(io::Error::other(tr!("sync.source_grew")));
            }
            self.from
                .store
                .checked(&self.from.key, Some(&self.expected))
                .context(tr!("sync.source_changed"))
                .map_err(io::Error::other)?;
            self.finished = true;
        }
        Ok(n)
    }
}
