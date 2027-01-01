use super::Store;
use crate::tr;
use anyhow::{Result, ensure};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

static BUSY: LazyLock<Mutex<BTreeSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// 同一进程中允许不同文件并行写入，禁止标签页同时改动同一路径或其上级目录。
pub(crate) struct Reservation(BTreeSet<PathBuf>);

impl Store {
    pub(super) fn identity_path(&self, key: &str) -> PathBuf {
        let path = self.local_root.as_ref().unwrap_or(&self.identity).join(key);
        if self.case_sensitive() { path } else { PathBuf::from(path.to_string_lossy().to_lowercase()) }
    }
    fn write_path(&self, key: &str) -> PathBuf {
        if !self.remote && self.local_root.is_none() {
            // ZIP 每次更新都要替换整个压缩包。
            PathBuf::from(&self.id)
        } else {
            self.identity_path(key)
        }
    }
}

impl Reservation {
    pub(crate) fn take<'a>(paths: impl IntoIterator<Item = (&'a Store, &'a str)>) -> Result<Self> {
        let requested: BTreeSet<_> = paths.into_iter().map(|(store, key)| store.write_path(key)).collect();
        let mut busy = BUSY.lock().unwrap();
        for path in &requested {
            let conflict = path.ancestors().any(|p| busy.contains(p))
                || busy.range::<PathBuf, _>(path..).next().is_some_and(|p| p.starts_with(path));
            ensure!(!conflict, tr!("guard.busy"));
        }
        busy.extend(requested.iter().cloned());
        Ok(Self(requested))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap();
        for path in &self.0 {
            busy.remove(path);
        }
    }
}
