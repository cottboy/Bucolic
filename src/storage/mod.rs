mod archive;
mod cache;
mod cloud;
mod dav;
mod ftps;
mod guard;
pub(crate) use guard::Reservation;
#[cfg(not(windows))]
#[path = "portable/unix.rs"]
mod devices;
mod local;
#[cfg(not(windows))]
pub use devices::device_list;
#[cfg(windows)]
mod portable;
#[cfg(not(windows))]
mod smb;
#[cfg(windows)]
pub use portable::{save_location, shell_location};

use crate::tr;
use crate::{
    config::{Profile, Protocol, Settings},
    model::{Kind, Stamp, combine, digest, extension, leaf, parent, validate_key, validate_name},
};
use anyhow::{Context, Result, bail, ensure};
pub use archive::{Snapshot, pack_zip};
pub use cache::CacheStats;
use cache::ListCache;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub const DEVICE_ROOT: &str = "mtp://";

pub fn device_key(location: &str) -> Result<String> {
    let raw = location.strip_prefix(DEVICE_ROOT).context(tr!("storage.device_prefix"))?.trim_end_matches('/');
    if raw.is_empty() {
        return Ok(String::new());
    }
    ensure!(raw.len() <= 3 * 32768 && !raw.contains(['?', '#']), tr!("storage.bad_device_address"));
    let mut parts = Vec::new();
    for segment in raw.split('/') {
        let name = percent_encoding::percent_decode_str(segment).decode_utf8()?;
        validate_name(&name)?;
        parts.push(name);
    }
    let path = parts.join("/");
    validate_key(&path)?;
    Ok(path)
}

fn escape_device_path(path: &str) -> String {
    path.replace('%', "%25").replace('#', "%23").replace('?', "%3F").replace(' ', "%20").replace('@', "%40")
}

pub fn device_address(path: &str) -> String {
    format!("{DEVICE_ROOT}{}", escape_device_path(path))
}

pub(crate) fn file_url(input: &str) -> Result<PathBuf> {
    let url = url::Url::parse(input)?;
    ensure!(
        url.scheme() == "file" && url.query().is_none() && url.fragment().is_none(),
        tr!("storage.bad_file_address")
    );
    let path = url.to_file_path().map_err(|_| anyhow::anyhow!(tr!("storage.bad_disk_address")))?;
    ensure!(path.is_absolute(), tr!("storage.full_disk_path"));
    Ok(path)
}

pub type Reader = Box<dyn Read + Send>;
pub type Listing = BTreeMap<String, Stamp>;

/// 对无法安全作为路径使用的名称，仅生成一条错误说明，绝不将原名称交给文件操作。
fn listing_issue(out: &mut Listing, reason: String) {
    let label = tr!("storage.unreadable_item", &digest(&reason)[..12]);
    out.insert(label, Stamp::unavailable(false, reason));
}

/// 每个存储只接收已检查的相对路径。列目录必须同时带上大小和时间。
trait Backend: Send + Sync {
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing>;
    fn list_tree(&self, _key: &str, _job: &crate::job::Job) -> Result<Listing> {
        bail!(tr!("storage.no_bulk_list"))
    }
    fn stat(&self, key: &str) -> Result<Option<Stamp>>;
    fn read(&self, key: &str) -> Result<Reader>;
    fn read_from(&self, key: &str, _offset: u64, _stamp: &Stamp) -> Result<(Reader, u64)> {
        Ok((self.read(key)?, 0))
    }
    fn write(&self, _key: &str, _data: Reader, _source: &Stamp, _expected: Option<&Stamp>) -> Result<()> {
        bail!(tr!("storage.readonly"))
    }
    fn mkdir(&self, _key: &str) -> Result<()> {
        bail!(tr!("storage.readonly"))
    }
    fn delete(&self, _key: &str, _old: &Stamp) -> Result<()> {
        bail!(tr!("storage.readonly"))
    }
    fn rename(&self, _key: &str, _dest: &str, _old: &Stamp) -> Result<()> {
        bail!(tr!("storage.no_rename"))
    }
    fn staged(&self) -> Option<Arc<dyn Backend>> {
        None
    }
    fn commit(&self) -> Result<()> {
        Ok(())
    }
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        true
    }
    fn virtual_dirs(&self) -> bool {
        false
    }
    fn case_sensitive(&self) -> bool {
        true
    }
}

pub(crate) fn check_expected(expected: Option<&Stamp>, actual: Option<&Stamp>) -> Result<()> {
    let unchanged = match (expected, actual) {
        (None, None) => true,
        (Some(a), Some(b)) => a.matches(b) && b.kind != Kind::Link,
        _ => false,
    };
    ensure!(unchanged, tr!("storage.changed_since_compare"));
    Ok(())
}

#[derive(Default)]
pub struct Hub {
    connections: Mutex<HashMap<String, Arc<dyn Backend>>>,
    cache: Arc<ListCache>,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn clear_cache(&self) -> Result<()> {
        self.connections.lock().unwrap().clear();
        self.cache.clear()
    }

    pub fn disconnect(&self) {
        self.connections.lock().unwrap().clear();
        self.cache.clear_memory();
    }

    /// 单栏浏览的空位永远不能读写，不指向磁盘上的任何真实目录。
    pub(crate) fn vacant(&self) -> Store {
        Store {
            backend: Arc::new(Snapshot { created: 0, files: Default::default() }),
            location: String::new(),
            prefix: String::new(),
            id: "empty".into(),
            identity: PathBuf::from("empty"),
            local_root: None,
            remote: false,
            cache: self.cache.clone(),
            ttl: Duration::ZERO,
            disk: false,
        }
    }

    pub fn folder(&self, location: &str, settings: &Settings) -> Result<Store> {
        let location = location.trim().trim_matches('"');
        ensure!(!location.is_empty(), tr!("storage.pick_folder_first"));
        if location.starts_with("file://") {
            let path = file_url(location)?;
            return self.folder(path.to_str().context(tr!("storage.bad_disk_path"))?, settings);
        }
        if location.starts_with(DEVICE_ROOT) {
            let path = device_key(location)?;
            ensure!(!path.is_empty(), tr!("storage.pick_device_folder"));
            #[cfg(windows)]
            let (backend, id, prefix) = {
                let (backend, id) = portable::Portable::new(&path)?;
                (Arc::new(backend), id, path.clone())
            };
            #[cfg(not(windows))]
            let (backend, id, prefix) = devices::open(self, &path)?;
            return Ok(Store {
                backend,
                location: device_address(&path),
                identity: PathBuf::from(&id).join(&prefix),
                id,
                prefix,
                local_root: None,
                remote: true,
                cache: self.cache.clone(),
                ttl: Duration::ZERO,
                disk: false,
            });
        }
        if let Some(raw) = location.strip_prefix('@') {
            let (name, prefix) = raw.split_once('/').unwrap_or((raw, ""));
            let profile = settings
                .profiles
                .iter()
                .find(|p| p.name == name)
                .with_context(|| tr!("storage.connection_missing", name))?;
            return self.connect(profile, prefix.trim_end_matches('/'), settings);
        }
        #[cfg(not(windows))]
        if location.starts_with(r"\\") {
            return self.folder(&smb::address(location)?, settings);
        }
        if location.contains("://") && !Path::new(location).is_absolute() {
            let u = url::Url::parse(location).context(tr!("storage.check_address"))?;
            let protocol = match u.scheme() {
                "http" | "https" => Protocol::WebDav,
                "ftps" => Protocol::Ftps,
                "smb" => Protocol::Smb,
                _ => bail!(tr!("storage.unsupported_address")),
            };
            let profile = Profile {
                name: tr!("storage.direct").into(),
                address: location.to_owned(),
                protocol,
                ..Default::default()
            };
            let mut store = self.connect(&profile, "", settings)?;
            store.location = location.to_owned();
            return Ok(store);
        }
        let (root, inner) = location.split_once("!/").unwrap_or((location, ""));
        if !inner.is_empty() {
            validate_key(inner)?;
        }
        let mut prefix = inner;
        let path = fs::canonicalize(root).with_context(|| tr!("storage.cannot_open", root))?;
        let remote = local::is_network(&path);
        let (backend, local_root): (Arc<dyn Backend>, _) = if path.is_dir() {
            ensure!(inner.is_empty(), tr!("storage.no_separator"));
            (Arc::new(local::Local::new(&path)?), Some(path.clone()))
        } else {
            match extension(root).as_str() {
                "bcsnap" => (Arc::new(archive::Snapshot::open(&path)?), None),
                ext => (archive::open(&path, ext, &mut prefix)?, None),
            }
        };
        let id = digest(path.to_string_lossy().as_bytes());
        // 内层包属于存储地址，包里的目录才是文件前缀。逐层打开和直接输入应得到同一位置。
        let package = inner.strip_suffix(prefix).unwrap().trim_end_matches("!/");
        let id = combine(&id, package);
        let identity = PathBuf::from(&id).join(prefix);
        let location = if local_root.is_some() {
            std::path::absolute(root)?.display().to_string()
        } else {
            location.into()
        };
        let remote = remote && local_root.is_some();
        Ok(Store {
            backend,
            prefix: prefix.into(),
            id,
            identity,
            location,
            local_root,
            remote,
            cache: self.cache.clone(),
            ttl: Duration::from_secs(settings.cache_seconds),
            disk: settings.disk_cache,
        })
    }

    pub fn connect(&self, profile: &Profile, prefix: &str, settings: &Settings) -> Result<Store> {
        profile.check()?;
        if !prefix.is_empty() {
            validate_key(prefix)?;
        }
        let id = profile.id();
        let key = digest(format!("{id}\0{}\0{}", profile.trust_first, profile.password()));
        #[cfg(windows)]
        let smb = if profile.protocol == Protocol::Smb {
            Some(fs::canonicalize(local::smb_root(profile)?)?)
        } else {
            None
        };
        #[cfg(windows)]
        let local_root = smb.as_ref().map(|root| root.join(prefix));
        #[cfg(not(windows))]
        let local_root = None;
        let identity = if profile.protocol == Protocol::Smb {
            #[cfg(windows)]
            {
                PathBuf::from(&id).join(prefix)
            }
            #[cfg(not(windows))]
            {
                smb::identity(&profile.address)?.join(prefix)
            }
        } else {
            let url = url::Url::parse(&profile.address)?;
            let endpoint = format!(
                "{}://{}:{}/{}",
                url.scheme(),
                url.host_str().unwrap_or(""),
                url.port_or_known_default().unwrap_or(match profile.protocol {
                    Protocol::Sftp => 22,
                    Protocol::Ftps => 21,
                    _ => 0,
                }),
                profile.bucket
            );
            let root = percent_encoding::percent_decode_str(url.path()).decode_utf8()?;
            PathBuf::from(digest(endpoint)).join(root.trim_matches('/')).join(prefix)
        };
        let existing = self.connections.lock().unwrap().get(&key).cloned();
        let backend: Arc<dyn Backend> = if let Some(existing) = existing {
            existing
        } else {
            let created: Arc<dyn Backend> = match profile.protocol {
                Protocol::WebDav => Arc::new(dav::Dav::new(profile)?),
                Protocol::Ftps => Arc::new(ftps::Ftps::new(profile)?),
                #[cfg(windows)]
                Protocol::Smb => {
                    Arc::new(local::Local::new(smb.as_ref().context(tr!("storage.empty_share"))?)?)
                }
                #[cfg(not(windows))]
                Protocol::Smb => Arc::new(smb::Smb::connect(profile)?),
                Protocol::S3 | Protocol::Sftp => Arc::new(cloud::Cloud::new(profile)?),
            };
            self.connections.lock().unwrap().entry(key).or_insert(created).clone()
        };
        Ok(Store {
            backend,
            prefix: prefix.to_owned(),
            id,
            identity,
            location: combine(&profile.location(), prefix),
            local_root,
            remote: true,
            cache: self.cache.clone(),
            ttl: Duration::from_secs(settings.cache_seconds),
            disk: settings.disk_cache,
        })
    }

    pub fn file(&self, input: &str, settings: &Settings) -> Result<FileRef> {
        let input = input.trim().trim_matches('"');
        ensure!(!input.is_empty(), tr!("files.pick_file_first"));
        if input.starts_with("file://") {
            let path = file_url(input)?;
            return self.file(path.to_str().context(tr!("storage.bad_disk_path"))?, settings);
        }
        #[cfg(not(windows))]
        if input.starts_with(r"\\") {
            return self.file(&smb::address(input)?, settings);
        }
        if input.starts_with(DEVICE_ROOT) {
            let path = device_key(input)?;
            ensure!(path.contains('/') && !input.ends_with('/'), tr!("storage.pick_device_file"));
            let store = self.folder(&device_address(parent(&path)), settings)?;
            return Ok(FileRef { store, key: leaf(&path).to_owned() });
        }
        let (dir, name) = if input.starts_with('@') || input.contains("://") || input.contains("!/") {
            let (dir, name) = input.rsplit_once('/').context(tr!("storage.need_file_name"))?;
            let dir = if !input.starts_with('@') && !input.contains("://") {
                dir.strip_suffix('!').unwrap_or(dir)
            } else {
                dir
            };
            let name = if input.contains("://") {
                let u = url::Url::parse(input)?;
                ensure!(u.query().is_none() && u.fragment().is_none(), tr!("storage.special_chars"));
                percent_encoding::percent_decode_str(name).decode_utf8()?.into_owned()
            } else {
                name.to_owned()
            };
            (dir.to_owned(), name)
        } else {
            let p = Path::new(input);
            let dir = p.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            (
                dir.to_string_lossy().into_owned(),
                p.file_name().and_then(|n| n.to_str()).context(tr!("storage.invalid_name"))?.to_owned(),
            )
        };
        validate_name(&name)?;
        Ok(FileRef { store: self.folder(&dir, settings)?, key: name })
    }
}

#[derive(Clone)]
pub struct Store {
    backend: Arc<dyn Backend>,
    prefix: String,
    id: String,
    identity: PathBuf,
    pub location: String,
    pub local_root: Option<PathBuf>,
    pub remote: bool,
    cache: Arc<ListCache>,
    ttl: Duration,
    disk: bool,
}

impl Store {
    pub(crate) fn case_sensitive(&self) -> bool {
        !self.location.starts_with(DEVICE_ROOT) && self.backend.case_sensitive()
    }
    pub(crate) fn staged(&self) -> Option<Self> {
        self.backend.staged().map(|backend| Self { backend, ..self.clone() })
    }
    pub(crate) fn commit(&self) -> Result<()> {
        self.backend.commit()
    }
    pub fn readable(&self) -> bool {
        self.backend.readable()
    }
    pub fn writable(&self) -> bool {
        self.backend.writable()
    }
    pub fn virtual_dirs(&self) -> bool {
        self.backend.virtual_dirs()
    }
    pub fn id(&self) -> String {
        combine(&self.id, &self.prefix)
    }

    fn key(&self, key: &str) -> Result<String> {
        validate_key(key)?;
        Ok(combine(&self.prefix, key))
    }

    pub fn path(&self, key: &str) -> String {
        if self.location.starts_with(DEVICE_ROOT) {
            combine(&self.location, &escape_device_path(key))
        } else if self.location.contains("://")
            && let Ok(mut url) = url::Url::parse(&self.location)
        {
            if !key.is_empty()
                && let Ok(mut segments) = url.path_segments_mut()
            {
                segments.pop_if_empty().extend(key.split('/'));
            }
            url.into()
        } else if self.location.starts_with('@') || self.location.contains("!/") && !self.prefix.is_empty() {
            combine(self.location.trim_end_matches('/'), key)
        } else if self.local_root.is_none() {
            format!("{}!/{key}", self.location.trim_end_matches("!/"))
        } else {
            Path::new(&self.location)
                .join(key.replace('/', std::path::MAIN_SEPARATOR_STR))
                .to_string_lossy()
                .into_owned()
        }
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        let a = self.identity_path("");
        let b = other.identity_path("");
        a.starts_with(&b) || b.starts_with(&a)
    }

    pub fn list(&self, dir: &str, refresh: bool, stats: &CacheStats) -> Result<Arc<Listing>> {
        self.list_with_progress(dir, refresh, stats, None)
    }

    pub fn list_with_progress(
        &self,
        dir: &str,
        refresh: bool,
        stats: &CacheStats,
        job: Option<&crate::job::Job>,
    ) -> Result<Arc<Listing>> {
        let key = if dir.is_empty() { self.prefix.clone() } else { self.key(dir)? };
        let fetch = || {
            let mut result = self.backend.list(&key, job)?;
            let invalid: Vec<_> = result
                .keys()
                .filter_map(|name| validate_name(name).err().map(|e| (name.clone(), e.to_string())))
                .collect();
            for (name, reason) in invalid {
                result.remove(&name);
                listing_issue(&mut result, reason);
            }
            Ok(result)
        };
        if self.remote && !self.ttl.is_zero() {
            self.cache.get(&self.id, &key, self.ttl, self.disk, refresh, stats, fetch)
        } else {
            stats.fetched();
            Ok(Arc::new(fetch()?))
        }
    }

    /// 对象存储可按前缀分页读取整棵目录树，避免每个虚拟目录单独请求。
    pub(crate) fn list_tree(
        &self,
        refresh: bool,
        stats: &CacheStats,
        job: &crate::job::Job,
    ) -> Result<Arc<Listing>> {
        let fetch = || self.backend.list_tree(&self.prefix, job);
        if !self.ttl.is_zero() {
            self.cache.get(
                &format!("{}:tree", self.id),
                &self.prefix,
                self.ttl,
                self.disk,
                refresh,
                stats,
                fetch,
            )
        } else {
            stats.fetched();
            Ok(Arc::new(fetch()?))
        }
    }

    pub fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        self.backend.stat(&self.key(key)?)
    }

    pub fn checked(&self, key: &str, expected: Option<&Stamp>) -> Result<()> {
        check_expected(expected, self.stat(key)?.as_ref()).with_context(|| self.path(key))
    }

    pub fn read(&self, key: &str) -> Result<Reader> {
        self.backend.read(&self.key(key)?)
    }

    pub(crate) fn read_from(&self, key: &str, offset: u64, stamp: &Stamp) -> Result<(Reader, u64)> {
        self.backend.read_from(&self.key(key)?, offset, stamp)
    }

    pub fn read_bytes(&self, key: &str, limit: u64) -> Result<Vec<u8>> {
        let mut result = Vec::new();
        self.read(key)?.take(limit + 1).read_to_end(&mut result)?;
        ensure!(
            result.len() as u64 <= limit,
            tr!("storage.too_large_for_viewer", crate::model::format_size(limit))
        );
        Ok(result)
    }

    fn changed(&self, path: &str, stamp: Option<&Stamp>) {
        if self.remote {
            self.cache.patch(&self.id, parent(path), leaf(path), stamp, self.disk, self.ttl);
            if self.virtual_dirs() && !self.ttl.is_zero() {
                let tree = format!("{}:tree", self.id);
                let mut dir = parent(path);
                loop {
                    let relative = path[dir.len()..].trim_start_matches('/');
                    self.cache.patch(&tree, dir, relative, stamp, self.disk, self.ttl);
                    if dir.is_empty() {
                        break;
                    }
                    // 目录由对象路径推导，增删最后一个对象时父目录也可能变化。
                    self.cache.invalidate(&self.id, parent(dir));
                    dir = parent(dir);
                }
            }
        }
    }

    pub(crate) fn write(
        &self,
        key: &str,
        data: Reader,
        source: &Stamp,
        expected: Option<&Stamp>,
    ) -> Result<Stamp> {
        ensure!(source.file() && expected.is_none_or(Stamp::file), tr!("storage.cannot_overwrite"));
        let full = self.key(key)?;
        let result = self.backend.write(&full, data, source, expected).and_then(|_| {
            let fresh = self.backend.stat(&full)?.context(tr!("storage.missing_after_write"))?;
            ensure!(fresh.file() && source.size == fresh.size, tr!("storage.size_after_write"));
            Ok(fresh)
        });
        match result {
            Ok(stamp) => {
                self.changed(&full, Some(&stamp));
                Ok(stamp)
            }
            Err(e) => {
                self.cache.invalidate(&self.id, parent(&full));
                Err(e)
            }
        }
    }

    pub fn create_directory(&self, key: &str) -> Result<()> {
        ensure!(self.writable(), tr!("storage.readonly"));
        ensure!(!self.virtual_dirs(), tr!("storage.virtual_dirs"));
        let _reservation = Reservation::take([(self, key)])?;
        self.checked(key, None)?;
        self.mkdir(key)
    }

    pub(crate) fn mkdir(&self, key: &str) -> Result<()> {
        let full = self.key(key)?;
        self.backend.mkdir(&full)?;
        self.changed(&full, Some(&Stamp::dir()));
        Ok(())
    }

    pub(crate) fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        ensure!(old.kind != Kind::Link, tr!("storage.keep_links"));
        let full = self.key(key)?;
        self.backend.delete(&full, old)?;
        self.changed(&full, None);
        if old.is_dir() {
            self.cache.invalidate(&self.id, &full);
        }
        Ok(())
    }

    pub fn rename(&self, key: &str, name: &str, old: &Stamp) -> Result<String> {
        validate_name(name)?;
        let target = combine(parent(key), name);
        let _reservation = Reservation::take([(self, key), (self, target.as_str())])?;
        self.checked(key, Some(old))?;
        self.checked(&target, None)?;
        let (from, to) = (self.key(key)?, self.key(&target)?);
        self.backend.rename(&from, &to, old)?;
        self.changed(&from, None);
        self.changed(&to, Some(old));
        if old.is_dir() {
            self.cache.clear_memory();
        }
        Ok(target)
    }

    pub fn flush(&self) {
        if self.disk {
            self.cache.flush();
        }
    }
}

#[derive(Clone)]
pub struct FileRef {
    pub store: Store,
    pub key: String,
}

impl FileRef {
    /// 已保存文件与当前对比根目录可能来自不同层级的连接。
    pub fn relative_to(&self, root: &Store) -> Option<String> {
        let location = self.store.identity_path(&self.key);
        let relative = location.strip_prefix(root.identity_path("")).ok()?;
        let path = relative.to_str()?.replace('\\', "/");
        validate_key(&path).ok()?;
        Some(path)
    }

    pub fn same_as(&self, other: &Self) -> bool {
        self.store.identity_path(&self.key) == other.store.identity_path(&other.key)
    }
    pub fn stat(&self) -> Result<Option<Stamp>> {
        self.store.stat(&self.key)
    }
    pub fn path(&self) -> String {
        self.store.path(&self.key)
    }
    pub fn read(&self, limit: u64) -> Result<Vec<u8>> {
        let stamp = self.stat()?.context(tr!("archive.file_not_exist"))?;
        ensure!(stamp.file(), tr!("files.pick_regular"));
        ensure!(stamp.size <= limit, tr!("storage.too_large_hint", crate::model::format_size(limit)));
        self.store.read_bytes(&self.key, limit)
    }

    pub(crate) fn put(&self, data: Vec<u8>, old: Option<&Stamp>, job: &crate::job::Job) -> Result<Stamp> {
        let new = Stamp::new(Kind::File, data.len() as u64, 0);
        let reader = crate::job::Metered::new(Cursor::new(data), job);
        self.store.write(&self.key, Box::new(reader), &new, old)
    }
}
