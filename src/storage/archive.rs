use super::{Backend, Listing, Reader, Store, check_expected};
use crate::tr;
use crate::{
    config::atomic_file,
    model::{Kind, OTHER_ARCHIVES, Stamp, ZIP_PACKAGES, extension, leaf, parent, validate_key},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, Local, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Cursor, Read, Seek},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub created: i64,
    pub files: BTreeMap<String, Stamp>,
}

impl Snapshot {
    pub fn open(path: &Path) -> Result<Self> {
        let f = File::open(path)?;
        ensure!(f.metadata()?.len() <= 256 * 1024 * 1024, tr!("archive.snapshot_too_large"));
        let snapshot: Self =
            serde_json::from_reader(BufReader::new(f)).context(tr!("archive.snapshot_read_failed"))?;
        for key in snapshot.files.keys() {
            validate_key(key)?;
        }
        Ok(snapshot)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        atomic_file(path, &serde_json::to_vec(self)?)
    }

    fn children(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
        let mut list = Listing::new();
        for (name, s) in self.files.range(prefix.clone()..) {
            let Some(relative) = name.strip_prefix(&prefix) else { break };
            if let Some(job) = job {
                job.inspect_entry()?;
            }
            if let Some((dir, _)) = relative.split_once('/') {
                let entry = list.entry(dir.to_string()).or_insert_with(Stamp::dir);
                ensure!(entry.is_dir(), tr!("archive.name_clash", dir));
            } else {
                list.insert(leaf(name).to_owned(), s.clone());
            }
        }
        Ok(list)
    }
}

impl Backend for Snapshot {
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        self.children(key, job)
    }
    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        Ok(self.files.get(key).cloned())
    }
    fn read(&self, _: &str) -> Result<Reader> {
        bail!(tr!("archive.snapshot_content"))
    }
    fn readable(&self) -> bool {
        false
    }
    fn writable(&self) -> bool {
        false
    }
}

type Sig = (u64, SystemTime);

fn signature(path: &Path) -> Result<Sig> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), tr!("archive.replaced"));
    Ok((meta.len(), meta.modified()?))
}

fn options(stamp: &Stamp) -> SimpleFileOptions {
    let mut options = SimpleFileOptions::default().large_file(stamp.size >= u32::MAX as u64);
    if let Some(t) = Local.timestamp_millis_opt(stamp.modified).single()
        && let Ok(d) = zip::DateTime::from_date_and_time(
            t.year() as u16,
            t.month() as u8,
            t.day() as u8,
            t.hour() as u8,
            t.minute() as u8,
            t.second() as u8,
        )
    {
        options = options.last_modified_time(d);
    }
    options
}

struct ArchiveState {
    metadata: Arc<zip::read::ZipArchiveMetadata>,
    positions: BTreeMap<String, usize>,
    index: Snapshot,
    signature: Sig,
    safe_to_edit: bool,
}

impl ArchiveState {
    fn load(path: &Path) -> Result<Self> {
        let signature = signature(path)?;
        Self::parse(BufReader::new(File::open(path)?), signature)
    }

    fn parse(file: impl Read + Seek, signature: Sig) -> Result<Self> {
        let reader = ZipArchive::new(file)?;
        ensure!(reader.len() <= 1_000_000, tr!("archive.too_many_entries"));
        let mut files = BTreeMap::new();
        let mut positions = BTreeMap::new();
        let mut safe_to_edit = reader.offset() == 0;
        for i in 0..reader.len() {
            let entry = reader.by_index_data(i)?;
            let raw = entry.name()?;
            let name = raw.trim_end_matches('/');
            validate_key(name)?;
            ensure!(entry.enclosed_name().is_some(), tr!("archive.escaping_path"));
            let kind = if entry.is_symlink() {
                Kind::Link
            } else if entry.is_dir() {
                Kind::Folder
            } else {
                Kind::File
            };
            if entry.encrypted() || kind == Kind::Link {
                safe_to_edit = false;
            }
            let modified = entry
                .last_modified()
                .and_then(|d| {
                    Local
                        .with_ymd_and_hms(
                            d.year() as i32,
                            d.month().into(),
                            d.day().into(),
                            d.hour().into(),
                            d.minute().into(),
                            d.second().into(),
                        )
                        .earliest()
                })
                .map(|d| d.timestamp_millis())
                .unwrap_or_default();
            let mut info = Stamp::new(kind, entry.size(), modified);
            info.tag = format!("zip-{:08x}", entry.crc32());
            positions.insert(name.to_owned(), i);
            ensure!(files.insert(name.to_owned(), info).is_none(), tr!("archive.duplicate_file", name));
        }
        Ok(Self {
            metadata: reader.metadata(),
            positions,
            index: Snapshot { created: 0, files },
            signature,
            safe_to_edit,
        })
    }

    fn current(&self, key: &str) -> Option<Stamp> {
        if let Some(info) = self.index.files.get(key) {
            return Some(info.clone());
        }
        let prefix = format!("{key}/");
        self.index
            .files
            .range(prefix.clone()..)
            .next()
            .and_then(|(k, _)| k.starts_with(&prefix).then(Stamp::dir))
    }
}

enum Change {
    Put(Stamp, tempfile::TempPath),
    Folder,
    Remove,
    Rename(String),
}
type Changes = BTreeMap<String, Change>;

struct ZipStore {
    path: PathBuf,
    nested: Option<Vec<u8>>,
    state: Arc<Mutex<ArchiveState>>,
    changes: Option<Mutex<Changes>>,
    original: Sig,
    editable: bool,
}

pub(super) fn open(path: &Path, ext: &str, inner: &mut &str) -> Result<Arc<dyn Backend>> {
    let original = signature(path)?;
    let mut store: Arc<dyn Backend> = if ZIP_PACKAGES.contains(&ext) {
        let state = ArchiveState::parse(BufReader::new(File::open(path)?), original)?;
        Arc::new(ZipStore::new(path, state, None))
    } else if OTHER_ARCHIVES.contains(&ext) {
        Packed::parse(
            path,
            File::open(path)?,
            original.0,
            crate::model::millis(original.1),
            8 * 1024 * 1024 * 1024,
        )?
    } else {
        bail!(tr!("archive.pick_source"));
    };
    // 只在用户打开内层包时读取它，包内名称绝不作为磁盘路径使用。
    let mut remaining = 128 * 1024 * 1024;
    let mut depth = 0;
    while !inner.is_empty() {
        let (name, rest) = inner.split_once("!/").unwrap_or((inner, ""));
        let ext = extension(name);
        if !ZIP_PACKAGES.contains(&ext.as_str()) && !OTHER_ARCHIVES.contains(&ext.as_str()) {
            break;
        }
        validate_key(name)?;
        let info = store.stat(name)?.context(tr!("archive.inner_missing"))?;
        if info.is_dir() {
            break;
        }
        ensure!(info.file(), tr!("archive.not_regular"));
        depth += 1;
        ensure!(depth <= 4, tr!("archive.too_many_layers"));
        ensure!(info.size <= remaining, tr!("archive.nested_too_large"));
        remaining -= info.size;
        let mut bytes = Vec::with_capacity(info.size as usize);
        store.read(name)?.take(info.size + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == info.size, tr!("archive.inner_incomplete"));
        let problem = || tr!("archive.cannot_open_inner", name);
        store = if ZIP_PACKAGES.contains(&ext.as_str()) {
            let state = ArchiveState::parse(Cursor::new(&bytes), original).with_context(problem)?;
            Arc::new(ZipStore::new(path, state, Some(bytes)))
        } else {
            Packed::parse(Path::new(name), Cursor::new(bytes), info.size, info.modified, 512 * 1024 * 1024)
                .with_context(problem)?
        };
        *inner = rest;
    }
    Ok(store)
}

impl ZipStore {
    fn new(path: &Path, state: ArchiveState, nested: Option<Vec<u8>>) -> Self {
        let editable = nested.is_none() && extension(&path.to_string_lossy()) == "zip" && state.safe_to_edit;
        Self {
            path: path.to_owned(),
            nested,
            original: state.signature,
            state: Arc::new(Mutex::new(state)),
            changes: None,
            editable,
        }
    }

    fn check(&self, state: &ArchiveState) -> Result<()> {
        ensure!(signature(&self.path)? == state.signature, tr!("archive.changed_externally"));
        Ok(())
    }

    fn modify(&self, key: &str, change: Change) -> Result<()> {
        ensure!(self.editable, tr!("archive.readonly_edit"));
        if let Some(edits) = &self.changes {
            edits.lock().unwrap().insert(key.into(), change);
            Ok(())
        } else {
            self.rebuild(BTreeMap::from([(key.into(), change)]))
        }
    }

    /// 未变更的压缩数据直接复制，整批更新只生成一个新压缩包。
    fn rebuild(&self, edits: Changes) -> Result<()> {
        if edits.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        self.check(&state)?;
        if self.changes.is_some() {
            ensure!(state.signature == self.original, tr!("archive.updated"));
        }
        let old_meta = fs::metadata(&self.path)?;
        ensure!(!old_meta.permissions().readonly(), tr!("archive.is_readonly"));
        let mut file =
            tempfile::NamedTempFile::new_in(self.path.parent().context(tr!("archive.folder_missing"))?)?;
        let mut writer = ZipWriter::new(&mut file);
        let mut archive = ZipArchive::new(BufReader::new(File::open(&self.path)?))?;
        writer.set_raw_comment(archive.comment().to_vec().into_boxed_slice())?;
        let moves: Vec<_> = edits
            .iter()
            .filter_map(|(src, op)| match op {
                Change::Rename(dest) => Some((src, dest)),
                _ => None,
            })
            .collect();
        for i in 0..archive.len() {
            let entry = archive.by_index_raw(i)?;
            let original = entry.name()?.into_owned();
            let key = original.trim_end_matches('/');
            if let Some((from, to)) = moves.iter().find(|(from, _)| {
                key == from.as_str() || key.strip_prefix(from.as_str()).is_some_and(|r| r.starts_with('/'))
            }) {
                let dest = format!("{}{}", to, &original[from.len()..]);
                writer.raw_copy_file_rename(entry, dest)?;
            } else if !edits.contains_key(key) {
                writer.raw_copy_file(entry)?;
            }
        }
        for (key, operation) in &edits {
            match operation {
                Change::Put(info, data) => {
                    writer.start_file(key, options(info))?;
                    let n = io::copy(&mut File::open(data)?, &mut writer)?;
                    ensure!(n == info.size, tr!("archive.length_mismatch"));
                }
                Change::Folder => writer.add_directory(format!("{key}/"), SimpleFileOptions::default())?,
                _ => {}
            }
        }
        writer.finish()?;
        drop(archive);
        file.as_file().set_permissions(old_meta.permissions())?;
        file.as_file().sync_all()?;
        let checked = ArchiveState::load(file.path())?;
        for (key, op) in &edits {
            match op {
                Change::Put(info, _) => ensure!(
                    checked.current(key).is_some_and(|v| v.file() && v.size == info.size),
                    tr!("archive.file_unverified", key)
                ),
                Change::Folder => {
                    ensure!(
                        checked.current(key).is_some_and(|v| v.is_dir()),
                        tr!("archive.dir_unverified", key)
                    )
                }
                Change::Remove => {
                    ensure!(checked.current(key).is_none(), tr!("archive.dir_not_empty"))
                }
                Change::Rename(dest) => {
                    ensure!(checked.current(dest).is_some(), tr!("archive.rename_unverified"))
                }
            }
        }
        self.check(&state)?;
        file.persist(&self.path)?;
        *state = checked;
        state.signature = signature(&self.path)?;
        Ok(())
    }
}

impl Backend for ZipStore {
    fn writable(&self) -> bool {
        self.editable
    }
    fn staged(&self) -> Option<Arc<dyn Backend>> {
        self.editable.then(|| {
            Arc::new(Self {
                path: self.path.clone(),
                nested: None,
                state: self.state.clone(),
                changes: Some(Mutex::default()),
                original: self.state.lock().unwrap().signature,
                editable: true,
            }) as Arc<dyn Backend>
        })
    }
    fn commit(&self) -> Result<()> {
        if let Some(edits) = &self.changes {
            let changes = std::mem::take(&mut *edits.lock().unwrap());
            self.rebuild(changes)?;
        }
        Ok(())
    }
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        let mut entries = {
            let state = self.state.lock().unwrap();
            self.check(&state)?;
            state.index.children(key, job)?
        };
        if let Some(edits) = &self.changes {
            for (k, op) in edits.lock().unwrap().iter().filter(|(k, _)| parent(k) == key) {
                let name = leaf(k).to_owned();
                match op {
                    Change::Put(info, _) => {
                        entries.insert(name, info.clone());
                    }
                    Change::Folder => {
                        entries.insert(name, Stamp::dir());
                    }
                    Change::Remove => {
                        entries.remove(&name);
                    }
                    _ => {}
                }
            }
        }
        Ok(entries)
    }
    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        if let Some(edits) = &self.changes
            && let Some(op) = edits.lock().unwrap().get(key)
        {
            return Ok(match op {
                Change::Put(info, _) => Some(info.clone()),
                Change::Folder => Some(Stamp::dir()),
                _ => None,
            });
        }
        let state = self.state.lock().unwrap();
        self.check(&state)?;
        Ok(state.current(key))
    }
    fn read(&self, key: &str) -> Result<Reader> {
        if let Some(edits) = &self.changes
            && let Some(Change::Put(_, path)) = edits.lock().unwrap().get(key)
        {
            return Ok(Box::new(File::open(path)?));
        }
        let (meta, index) = {
            let state = self.state.lock().unwrap();
            self.check(&state)?;
            (state.metadata.clone(), *state.positions.get(key).context(tr!("archive.entry_missing"))?)
        };
        fn extract(
            meta: &zip::read::ZipArchiveMetadata,
            index: usize,
            mut file: impl Read + Seek,
        ) -> Result<Reader> {
            let mut entry = meta.entry(index)?.with_reader(&mut file, Default::default())?;
            let size = entry.size();
            ensure!(entry.is_file() && !entry.is_symlink(), tr!("archive.cannot_read_entry"));
            ensure!(
                size <= 8 * 1024 * 1024 * 1024
                    && (size < 64 * 1024 * 1024 || size / entry.compressed_size().max(1) < 500),
                tr!("archive.too_large_expanded")
            );
            if size <= 16 * 1024 * 1024 {
                let mut data = Vec::with_capacity(size as usize);
                entry.by_ref().take(size + 1).read_to_end(&mut data)?;
                ensure!(data.len() as u64 == size, tr!("archive.corrupt"));
                Ok(Box::new(Cursor::new(data)))
            } else {
                let mut file = tempfile::tempfile()?;
                let count = io::copy(&mut entry.take(size + 1), &mut file)?;
                ensure!(count == size, tr!("archive.compressed_length"));
                file.rewind()?;
                Ok(Box::new(file))
            }
        }
        match &self.nested {
            Some(bytes) => extract(&meta, index, Cursor::new(bytes)),
            None => extract(&meta, index, BufReader::new(File::open(&self.path)?)),
        }
    }
    fn write(&self, key: &str, mut data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        let mut temporary = tempfile::NamedTempFile::new()?;
        ensure!(io::copy(&mut data, &mut temporary)? == source.size, tr!("archive.source_changed"));
        check_expected(expected, self.stat(key)?.as_ref())?;
        let mut info = source.clone();
        if info.modified == 0 {
            info.modified = crate::model::millis(SystemTime::now());
        }
        self.modify(key, Change::Put(info, temporary.into_temp_path()))
    }
    fn mkdir(&self, key: &str) -> Result<()> {
        if let Some(existing) = self.stat(key)? {
            ensure!(existing.is_dir(), tr!("archive.name_taken"));
            return Ok(());
        }
        self.modify(key, Change::Folder)
    }
    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        check_expected(Some(old), self.stat(key)?.as_ref())?;
        if old.is_dir() {
            ensure!(self.list(key, None)?.is_empty(), tr!("archive.not_empty"));
        }
        self.modify(key, Change::Remove)
    }
    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        check_expected(Some(old), self.stat(key)?.as_ref())?;
        check_expected(None, self.stat(dest)?.as_ref())?;
        self.modify(key, Change::Rename(dest.to_owned()))
    }
}

pub fn pack_zip(path: &Path, store: &Store, contents: &BTreeMap<String, Stamp>) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")),
    )?;
    let mut zip = ZipWriter::new(&mut tmp);
    for (key, stamp) in contents {
        validate_key(key)?;
        ensure!(stamp.issue.is_none(), tr!("archive.cannot_pack", key));
        if stamp.kind == Kind::Link {
            continue;
        }
        let mut options = SimpleFileOptions::default().large_file(stamp.size >= u32::MAX as u64);
        if let Some(t) = Local.timestamp_millis_opt(stamp.modified).single()
            && let Ok(d) = zip::DateTime::from_date_and_time(
                t.year() as u16,
                t.month() as u8,
                t.day() as u8,
                t.hour() as u8,
                t.minute() as u8,
                t.second() as u8,
            )
        {
            options = options.last_modified_time(d);
        }
        if stamp.is_dir() {
            zip.add_directory(format!("{key}/"), options)?;
            continue;
        }
        store.checked(key, Some(stamp))?;
        zip.start_file(key, options)?;
        let copied = io::copy(&mut store.read(key)?, &mut zip)?;
        ensure!(copied == stamp.size, tr!("archive.changed_packing", key));
    }
    zip.finish()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

/// 连续压缩的文件只展开一遍，按偏移读取，不使用压缩包内的名字创建本机文件。
struct Packed {
    index: Snapshot,
    offsets: BTreeMap<String, u64>,
    data: tempfile::TempPath,
}

struct Spool {
    index: Snapshot,
    offsets: BTreeMap<String, u64>,
    target: tempfile::NamedTempFile,
    written: u64,
    max: u64,
}

impl Spool {
    fn append(&mut self, path: &str, info: Stamp, reader: &mut dyn Read) -> Result<()> {
        let path = path.trim_end_matches('/').trim_start_matches("./");
        if matches!(path, "" | ".") && info.is_dir() {
            return Ok(());
        }
        validate_key(path)?;
        ensure!(self.index.files.len() < 500000, tr!("archive.too_many_files"));
        ensure!(!self.index.files.contains_key(path), tr!("archive.duplicate_path", path));
        if info.file() {
            ensure!(self.written.saturating_add(info.size) <= self.max, tr!("archive.too_large_total"));
            let n = io::copy(&mut reader.take(info.size.saturating_add(1)), &mut self.target)?;
            ensure!(n == info.size, tr!("archive.entry_length"));
            self.offsets.insert(path.to_owned(), self.written);
            self.written += n;
        }
        self.index.files.insert(path.to_owned(), info);
        Ok(())
    }
    fn tar(&mut self, reader: impl Read) -> Result<()> {
        let mut archive = tar::Archive::new(reader.take(self.max + 512 * 1024 * 1024));
        for entry in archive.entries()? {
            let mut entry = entry?;
            let p = entry.path()?.to_str().context(tr!("archive.unreadable_name"))?.to_owned();
            let header = entry.header();
            let ty = header.entry_type();
            let kind = if ty.is_dir() {
                Kind::Folder
            } else if ty.is_file() {
                Kind::File
            } else {
                Kind::Link
            };
            let stamp = Stamp::new(
                kind,
                entry.size(),
                i64::try_from(header.mtime().unwrap_or_default()).unwrap_or_default().saturating_mul(1000),
            );
            self.append(&p, stamp, &mut entry)?;
        }
        Ok(())
    }
}

impl Packed {
    fn parse(
        path: &Path,
        file: impl Read + Seek + Send + 'static,
        len: u64,
        modified: i64,
        limit: u64,
    ) -> Result<Arc<dyn Backend>> {
        let max = len.saturating_mul(300).clamp(64 * 1024 * 1024, limit);
        let mut spool = Spool {
            index: Snapshot { created: 0, files: BTreeMap::new() },
            offsets: BTreeMap::new(),
            target: tempfile::NamedTempFile::new()?,
            written: 0,
            max,
        };
        let name = path.file_name().context(tr!("archive.missing_name"))?.to_string_lossy().to_lowercase();
        let ext = extension(&name);
        if ext == "7z" {
            let mut archive = sevenz_rust2::ArchiveReader::new_with_memory_limit(
                BufReader::new(file),
                sevenz_rust2::Password::empty(),
                256 * 1024,
            )?;
            ensure!(archive.archive().files.len() <= 500000, tr!("archive.too_many_7z"));
            archive.for_each_entries(|entry, reader| {
                let kind = if entry.is_anti_item || entry.windows_attributes & 0x400 != 0 {
                    Kind::Link
                } else if entry.is_directory {
                    Kind::Folder
                } else {
                    Kind::File
                };
                let modified = if entry.has_last_modified_date {
                    crate::model::millis(entry.last_modified_date.into())
                } else {
                    0
                };
                let mut stamp = Stamp::new(kind, entry.size, modified);
                if entry.has_crc {
                    stamp.tag = format!("7z-{:08x}", entry.crc);
                }
                spool.append(&entry.name.replace('\\', "/"), stamp, reader).map_err(io::Error::other)?;
                Ok(true)
            })?;
        } else {
            let reader = BufReader::new(file);
            let mut data: Reader = match ext.as_str() {
                "gz" | "tgz" | "crate" => Box::new(flate2::read::MultiGzDecoder::new(reader)),
                "xz" | "txz" => Box::new(lzma_rust2::XzReader::new_mem_limit(reader, true, 256 * 1024)),
                "bz2" | "tbz2" => Box::new(bzip2::read::MultiBzDecoder::new(reader)),
                "zst" => {
                    let mut d = zstd::Decoder::with_buffer(reader)?;
                    d.window_log_max(27)?;
                    Box::new(d)
                }
                _ => Box::new(reader),
            };
            if matches!(ext.as_str(), "tar" | "tgz" | "txz" | "tbz2" | "crate" | "gem")
                || name.ends_with(&format!(".tar.{ext}"))
            {
                spool.tar(data)?;
            } else {
                let stem = path.file_stem().and_then(|v| v.to_str()).context(tr!("archive.missing_name"))?;
                validate_key(stem)?;
                let n = io::copy(&mut data.by_ref().take(max + 1), &mut spool.target)?;
                ensure!(n <= max, tr!("archive.file_too_large_expanded"));
                spool.offsets.insert(stem.to_string(), 0);
                spool.index.files.insert(stem.to_owned(), Stamp::new(Kind::File, n, modified));
            }
        }
        Ok(Arc::new(Self { index: spool.index, offsets: spool.offsets, data: spool.target.into_temp_path() }))
    }
}

impl Backend for Packed {
    fn writable(&self) -> bool {
        false
    }
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        self.index.children(key, job)
    }
    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        if let Some(v) = self.index.files.get(key) {
            return Ok(Some(v.clone()));
        }
        Ok((!self.index.children(key, None)?.is_empty()).then(Stamp::dir))
    }
    fn read(&self, key: &str) -> Result<Reader> {
        let offset = self.offsets.get(key).context(tr!("archive.file_not_exist"))?;
        let len = self.index.files[key].size;
        let mut f = File::open(&self.data)?;
        f.seek(io::SeekFrom::Start(*offset))?;
        Ok(Box::new(f.take(len)))
    }
}
