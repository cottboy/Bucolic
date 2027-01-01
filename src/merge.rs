use crate::tr;
use crate::{
    compare::{Comparison, Item, Row, Status, canonical, hash, single_tree},
    config::{Session, Settings},
    job::{Job, workers},
    model::{Kind, Side, Stamp, parent},
    storage::{FileRef, Hub, Reservation, Store},
    sync::Backup,
    text::{Document, auto_merge},
};
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering::Relaxed},
};

const MERGE_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub enum Decision {
    Use(Side),
    Merged(Arc<[u8]>),
    Edited(Arc<[u8]>),
    Skip,
    Conflict(String),
}

impl Decision {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Use(Side::Left) => tr!("merge.take_left"),
            Self::Use(Side::Right) => tr!("merge.take_right"),
            Self::Merged(_) => tr!("merge.automatic"),
            Self::Edited(_) => tr!("merge.manual"),
            Self::Skip => tr!("common.ignore"),
            Self::Conflict(_) => tr!("merge.pending"),
        }
    }
}

#[derive(Clone)]
pub struct FolderMerge {
    pub choices: Vec<Decision>,
    pub base: Option<Store>,
    pub base_files: BTreeMap<String, Item>,
}

impl FolderMerge {
    pub fn prepare(
        cmp: &Comparison,
        session: &Session,
        hub: &Hub,
        settings: &Settings,
        job: &Job,
    ) -> Result<Self> {
        let base =
            if session.base.trim().is_empty() { None } else { Some(hub.folder(&session.base, settings)?) };
        let pool = workers(settings.workers)?;
        let base_files = if let Some(store) = &base {
            job.start(0, tr!("merge.reading_base"));
            pool.install(|| single_tree(store, &cmp.options, true, job))?
        } else {
            BTreeMap::new()
        };
        job.start(cmp.rows.len(), tr!("merge.deciding"));
        let excluded: BTreeSet<_> = cmp
            .rows
            .iter()
            .filter(|r| r.is_dir() && matches!(r.status, Status::Skipped | Status::Error | Status::Conflict))
            .map(|r| canonical(&r.path, cmp.options.match_case))
            .collect();
        let choices = pool.install(|| {
            cmp.rows
                .par_iter()
                .map(|row| {
                    let key = canonical(&row.path, cmp.options.match_case);
                    if key.match_indices('/').any(|(pos, _)| excluded.contains(&key[..pos])) {
                        job.advance();
                        return Decision::Skip;
                    }
                    let old = base.as_ref().zip(base_files.get(&key));
                    let choice = decide(row, &cmp.stores, old, job)
                        .unwrap_or_else(|e| Decision::Conflict(format!("{e:#}")));
                    job.advance();
                    choice
                })
                .collect()
        });
        job.check()?;
        Ok(Self { choices, base, base_files })
    }

    pub fn conflicts(&self) -> usize {
        self.choices.iter().filter(|c| matches!(c, Decision::Conflict(_))).count()
    }

    // 列表已按当前筛选条件选好目录下的项目，这里只处理这些项目。
    pub fn choose(&mut self, cmp: &Comparison, indices: &BTreeSet<usize>, choice: Decision) {
        for &index in indices {
            let row = &cmp.rows[index];
            if matches!(row.status, Status::Skipped | Status::Error | Status::Conflict)
                && !matches!(choice, Decision::Skip)
            {
                continue;
            }
            self.choices[index] = match choice {
                Decision::Use(s) if row.item(s).is_none() => Decision::Skip,
                _ => choice.clone(),
            };
        }
    }

    pub fn plan(&self, cmp: &Comparison, target: Store, job: &Job) -> Result<MergePlan> {
        ensure!(self.conflicts() == 0, tr!("merge.conflicts_left", self.conflicts()));
        ensure!(target.writable(), tr!("merge.output_readonly"));
        ensure!(
            !cmp.stores.iter().chain(self.base.iter()).any(|s| s.overlaps(&target)),
            tr!("merge.separate_output")
        );
        job.start(0, tr!("merge.checking_output"));
        let existing = single_tree(
            &target,
            &crate::config::Options { match_case: cmp.options.match_case, ..Default::default() },
            true,
            job,
        )?;
        let mut dirs = BTreeSet::new();
        let mut files = vec![];
        let blocked: BTreeSet<_> = cmp
            .rows
            .iter()
            .filter(|r| r.is_dir() && matches!(r.status, Status::Skipped | Status::Error | Status::Conflict))
            .map(|r| canonical(&r.path, cmp.options.match_case))
            .collect();
        let mut output_names = BTreeSet::new();
        for (i, choice) in self.choices.iter().enumerate() {
            if matches!(choice, Decision::Skip) {
                continue;
            }
            let row = &cmp.rows[i];
            let key = &row.path;
            let normalized = canonical(key, cmp.options.match_case);
            ensure!(
                !normalized.match_indices('/').any(|(pos, _)| blocked.contains(&normalized[..pos])),
                tr!("merge.parent_conflict", key)
            );
            ensure!(
                output_names.insert(canonical(key, target.case_sensitive())),
                tr!("merge.same_target", key)
            );
            let mut up = parent(key);
            while !up.is_empty() {
                dirs.insert(up.to_owned());
                up = parent(up);
            }
            if row.is_dir() {
                dirs.insert(key.clone());
                continue;
            }
            let old = existing.get(&canonical(key, cmp.options.match_case));
            ensure!(old.is_none_or(|i| i.stamp.file()), tr!("merge.output_has_folder", key));
            files.push(Output {
                key: old.map_or_else(|| key.clone(), |v| v.path.clone()),
                row: i,
                old: old.map(|v| v.stamp.clone()),
                decision: choice.clone(),
            });
        }
        let mut make = vec![];
        for key in dirs {
            if let Some(old) = existing.get(&canonical(&key, cmp.options.match_case)) {
                ensure!(old.stamp.is_dir(), tr!("merge.output_path_taken", key));
            } else if !target.virtual_dirs() {
                make.push(key);
            }
        }
        Ok(MergePlan { target, dirs: make, files })
    }
}

fn decide(row: &Row, stores: &[Store; 2], old: Option<(&Store, &Item)>, job: &Job) -> Result<Decision> {
    job.check()?;
    if row.status == Status::Conflict {
        return Ok(Decision::Conflict(row.detail.clone()));
    }
    if matches!(row.status, Status::Error | Status::Skipped) {
        return Ok(Decision::Skip);
    }
    if row.is_dir() {
        return Ok(Decision::Use(if row.items[0].is_some() { Side::Left } else { Side::Right }));
    }
    if let Some(side) = row.status.single() {
        if let Some((base, item)) = old {
            let present = row.item(side).unwrap();
            if same(&stores[side.index()], present, base, item, job)? {
                return Ok(Decision::Skip);
            }
            return Ok(Decision::Conflict(tr!("merge.deleted_vs_changed").into()));
        }
        return Ok(Decision::Use(side));
    }
    let l = row.item(Side::Left).context(tr!("merge.left_missing"))?;
    let r = row.item(Side::Right).context(tr!("merge.right_missing"))?;
    if row.basis == crate::compare::Basis::Bytes && row.status == Status::Same
        || same(&stores[0], l, &stores[1], r, job)?
    {
        return Ok(Decision::Use(Side::Left));
    }
    if let Some((base, item)) = old {
        if same(&stores[0], l, base, item, job)? {
            return Ok(Decision::Use(Side::Right));
        }
        if same(&stores[1], r, base, item, job)? {
            return Ok(Decision::Use(Side::Left));
        }
        if [l, r, item].iter().all(|v| v.stamp.file() && v.stamp.size <= MERGE_LIMIT) {
            let doc = |s: &Store, v: &Item| Document::parse(&s.read_bytes(&v.path, MERGE_LIMIT)?);
            if let (Ok(a), Ok(b), Ok(c)) = (doc(&stores[0], l), doc(&stores[1], r), doc(base, item)) {
                let (merged, count) = auto_merge(&c.text, &a.text, &b.text);
                if count == 0 {
                    return Ok(Decision::Merged(a.codec.encode(&merged)?.into()));
                }
                return Ok(Decision::Conflict(tr!("merge.same_lines_changed", count)));
            }
        }
    }
    Ok(Decision::Conflict(tr!("merge.both_differ").into()))
}

fn same(a: &Store, x: &Item, b: &Store, y: &Item, job: &Job) -> Result<bool> {
    if x.stamp.size != y.stamp.size || !x.stamp.file() || !y.stamp.file() {
        return Ok(false);
    }
    Ok(hash(a, &x.path, job)? == hash(b, &y.path, job)?)
}

#[derive(Clone)]
pub struct Output {
    pub key: String,
    pub row: usize,
    pub old: Option<Stamp>,
    pub decision: Decision,
}

#[derive(Clone)]
pub struct MergePlan {
    pub target: Store,
    pub dirs: Vec<String>,
    pub files: Vec<Output>,
}

impl MergePlan {
    pub fn summary(&self) -> String {
        tr!(
            "merge.summary",
            self.files.len(),
            self.files.iter().filter(|v| v.old.is_some()).count(),
            self.dirs.len()
        )
    }

    pub fn run(&self, cmp: &Comparison, settings: &Settings, job: &Job) -> Result<Vec<String>> {
        let _reservation = Reservation::take(
            self.dirs.iter().chain(self.files.iter().map(|f| &f.key)).map(|key| (&self.target, key.as_str())),
        )?;
        let pool = workers(settings.workers)?;
        let backup = Backup::new(settings.backup)?;
        job.start(self.dirs.len() + self.files.len(), tr!("merge.writing"));
        for dir in &self.dirs {
            job.check()?;
            self.target.mkdir(dir)?;
            job.advance();
        }
        let errors = pool.install(|| {
            self.files
                .par_iter()
                .filter_map(|file| {
                    if job.cancelled.load(Relaxed) {
                        return None;
                    }
                    let result = (|| -> Result<()> {
                        job.check()?;
                        let row = &cmp.rows[file.row];
                        let dest = FileRef { store: self.target.clone(), key: file.key.clone() };
                        dest.store.checked(&file.key, file.old.as_ref())?;
                        if let Some(old) = &file.old {
                            backup.preserve(&self.target, &file.key, old, job)?;
                        }
                        match &file.decision {
                            Decision::Merged(data) | Decision::Edited(data) => {
                                for s in Side::BOTH {
                                    let item = row.item(s).context(tr!("merge.input_missing"))?;
                                    cmp.stores[s.index()].checked(&item.path, Some(&item.stamp))?;
                                }
                                dest.put(data.to_vec(), file.old.as_ref(), job)?;
                            }
                            Decision::Use(side) => {
                                let item = row.item(*side).context(tr!("merge.version_gone"))?;
                                ensure!(item.stamp.kind == Kind::File, tr!("merge.skip_links"));
                                let src = &cmp.stores[side.index()];
                                src.checked(&item.path, Some(&item.stamp))?;
                                let data = crate::sync::checked_input(
                                    &FileRef { store: src.clone(), key: item.path.clone() },
                                    &item.stamp,
                                    job,
                                )?;
                                dest.store.write(&file.key, data, &item.stamp, file.old.as_ref())?;
                            }
                            _ => bail!(tr!("merge.no_choice")),
                        }
                        Ok(())
                    })();
                    job.advance();
                    result.err().map(|e| tr!("merge.failed_file", file.key, e))
                })
                .collect()
        });
        self.target.flush();
        job.check()?;
        Ok(errors)
    }
}
