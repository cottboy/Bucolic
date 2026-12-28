use super::Listing;
use crate::{
    config::{app_dir, atomic_file},
    model::{Stamp, digest, millis, validate_key, validate_name},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::BufReader,
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};

#[derive(Default)]
pub struct CacheStats {
    pub hits: AtomicUsize,
    pub misses: AtomicUsize,
}
impl CacheStats {
    pub fn fetched(&self) {
        self.misses.fetch_add(1, Relaxed);
    }
    pub fn counts(&self) -> (usize, usize) {
        (self.hits.load(Relaxed), self.misses.load(Relaxed))
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Page {
    at: i64,
    entries: Arc<Listing>,
    #[serde(skip)]
    dirty: bool,
}

impl Page {
    fn valid(&self, ttl: Duration) -> bool {
        let age = millis(SystemTime::now()).saturating_sub(self.at);
        (0..ttl.as_millis() as i64).contains(&age)
    }
}

type FetchGate = Mutex<Option<(usize, Arc<Listing>)>>;

#[derive(Default)]
pub struct ListCache {
    pages: Mutex<HashMap<String, Page>>,
    pending: Mutex<HashMap<String, Weak<FetchGate>>>,
    generation: AtomicUsize,
}

fn key(id: &str, dir: &str) -> String {
    digest(format!("{id}\0{dir}"))
}
fn folder() -> Result<PathBuf> {
    Ok(app_dir()?.join("lists"))
}
fn file(name: &str) -> Result<PathBuf> {
    Ok(folder()?.join(format!("{name}.json")))
}

fn load(name: &str, tree: bool) -> Option<Page> {
    let f = fs::File::open(file(name).ok()?).ok()?;
    if f.metadata().ok()?.len() > 96 * 1024 * 1024 {
        return None;
    }
    let page: Page = serde_json::from_reader(BufReader::new(f)).ok()?;
    if page
        .entries
        .keys()
        .any(|name| if tree { validate_key(name).is_err() } else { validate_name(name).is_err() })
    {
        return None;
    }
    Some(page)
}

impl ListCache {
    pub fn clear_memory(&self) {
        self.generation.fetch_add(1, Relaxed);
        self.pages.lock().unwrap().clear();
    }

    pub fn clear(&self) -> Result<()> {
        self.clear_memory();
        for dir in [folder()?, app_dir()?.join("pairs")] {
            if dir.try_exists()? {
                for entry in fs::read_dir(dir)? {
                    let f = entry?;
                    if f.file_type()?.is_file() && f.path().extension().is_some_and(|v| v == "json") {
                        fs::remove_file(f.path())?;
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get(
        &self,
        id: &str,
        dir: &str,
        ttl: Duration,
        disk: bool,
        refresh: bool,
        stats: &CacheStats,
        fetch: impl FnOnce() -> Result<Listing>,
    ) -> Result<Arc<Listing>> {
        let name = key(id, dir);
        // 只让第一个标签读取目录，其他标签等待同一份结果。不同目录仍可同时加载。
        let gate = {
            let mut pending = self.pending.lock().unwrap();
            if let Some(gate) = pending.get(&name).and_then(Weak::upgrade) {
                gate
            } else {
                if pending.len() >= 1024 {
                    pending.retain(|_, v| v.strong_count() > 0);
                }
                let gate = Arc::new(Mutex::new(None));
                pending.insert(name.clone(), Arc::downgrade(&gate));
                gate
            }
        };
        let mut fetched = gate.lock().unwrap();
        let generation = self.generation.load(Relaxed);
        // 强制刷新只能复用同时发出的实际读取，不能跟着另一个标签拿到旧缓存。
        if let Some((version, entries)) = &*fetched
            && *version == generation
        {
            stats.hits.fetch_add(1, Relaxed);
            return Ok(entries.clone());
        }
        if refresh {
            self.pages.lock().unwrap().remove(&name);
            if let Ok(path) = file(&name) {
                let _ = fs::remove_file(path);
            }
        } else {
            let cached = self.pages.lock().unwrap().get(&name).cloned();
            if let Some(p) = cached
                .or_else(|| disk.then(|| load(&name, id.ends_with(":tree"))).flatten())
                .filter(|p| p.valid(ttl))
            {
                stats.hits.fetch_add(1, Relaxed);
                let entries = p.entries.clone();
                let mut pages = self.pages.lock().unwrap();
                if generation == self.generation.load(Relaxed) {
                    pages.entry(name).or_insert(p);
                }
                return Ok(entries);
            }
        }
        stats.fetched();
        let entries = Arc::new(fetch()?);
        if entries.values().any(|v| v.issue.is_some()) {
            return Ok(entries);
        }
        let mut pages = self.pages.lock().unwrap();
        if generation == self.generation.load(Relaxed) {
            *fetched = Some((generation, entries.clone()));
            if pages.len() >= 8192 {
                pages.retain(|_, p| p.valid(ttl));
            }
            pages.insert(name, Page { at: millis(SystemTime::now()), entries: entries.clone(), dirty: disk });
        }
        Ok(entries)
    }

    pub fn invalidate(&self, id: &str, dir: &str) {
        let name = key(id, dir);
        self.generation.fetch_add(1, Relaxed);
        self.pages.lock().unwrap().remove(&name);
        if let Ok(path) = file(&name) {
            let _ = fs::remove_file(path);
        }
    }

    /// 同一批写入只改内存中的对应条目；记录年龄仍按上次完整列举计算。
    pub fn patch(&self, id: &str, dir: &str, child: &str, value: Option<&Stamp>, disk: bool, ttl: Duration) {
        let name = key(id, dir);
        let mut pages = self.pages.lock().unwrap();
        // 重新打开程序后直接传文件时，沿用磁盘上未过期的清单，避免下次比较重新请求整个目录。
        if disk && !ttl.is_zero() && !pages.contains_key(&name) {
            let generation = self.generation.load(Relaxed);
            drop(pages);
            let saved = load(&name, id.ends_with(":tree")).filter(|page| page.valid(ttl));
            pages = self.pages.lock().unwrap();
            if let Some(saved) = saved
                && generation == self.generation.load(Relaxed)
            {
                pages.entry(name.clone()).or_insert(saved);
            }
        }
        self.generation.fetch_add(1, Relaxed);
        if let Some(p) = pages.get_mut(&name) {
            let entries = Arc::make_mut(&mut p.entries);
            if let Some(s) = value {
                entries.insert(child.to_owned(), s.clone());
            } else {
                entries.remove(child);
            }
            if p.dirty {
                return;
            }
            p.dirty = disk;
        }
        drop(pages);
        if let Ok(path) = file(&name) {
            let _ = fs::remove_file(path);
        }
    }

    pub fn flush(&self) {
        let Ok(dir) = folder() else { return };
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        let pending: Vec<_> = self
            .pages
            .lock()
            .unwrap()
            .iter_mut()
            .filter_map(|(name, p)| std::mem::take(&mut p.dirty).then(|| (name.clone(), p.clone())))
            .collect();
        for (name, page) in pending {
            if let Ok(data) = serde_json::to_vec(&page)
                && data.len() <= 96 * 1024 * 1024
            {
                let path = dir.join(format!("{name}.json"));
                let _ = atomic_file(&path, &data);
                if self
                    .pages
                    .lock()
                    .unwrap()
                    .get(&name)
                    .is_none_or(|p| !Arc::ptr_eq(&page.entries, &p.entries))
                {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}
