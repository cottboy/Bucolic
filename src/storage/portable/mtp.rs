use super::*;
use mtp_rs::{ByteRange, ListingItem, NewObjectInfo, ObjectHandle, ObjectInfo, Storage, UtcOffset};
use std::{
    collections::HashMap,
    io::{Seek, Write},
};

pub(super) struct Mtp {
    volumes: BTreeMap<String, Arc<Storage>>,
    handles: Mutex<HashMap<String, ObjectHandle>>,
    partial: bool,
    rename: bool,
}

fn stamp(info: &ObjectInfo) -> Stamp {
    let kind = if info.is_folder() { Kind::Folder } else { Kind::File };
    let time = info.modified.and_then(|d| d.to_unix_seconds_with_fallback(UtcOffset::UTC)).unwrap_or(0);
    Stamp::new(kind, info.size, time * 1000)
}

impl Mtp {
    pub(super) fn connect(info: MtpDeviceInfo) -> Result<Self> {
        let device = futures::executor::block_on(MtpDevice::open_by_location(info.location_id))
            .context("无法打开设备，请解锁并选择传输文件。如果系统已打开设备，可以直接选择挂载目录")?;
        Self::new(device)
    }

    fn new(device: MtpDevice) -> Result<Self> {
        let mut volumes = BTreeMap::new();
        for storage in futures::executor::block_on(device.storages())? {
            let mut name = storage.info().description.clone();
            if validate_name(&name).is_err() {
                name = format!("存储空间-{}", storage.id().0);
            }
            ensure!(volumes.insert(name, Arc::new(storage)).is_none(), "设备返回了同名存储空间");
        }
        ensure!(!volumes.is_empty(), "设备未开放存储空间，请确认授权");
        Ok(Self {
            volumes,
            handles: Mutex::default(),
            partial: device.capabilities().supports_partial_download,
            rename: device.capabilities().can_rename,
        })
    }

    fn volume(&self, key: &str) -> Result<&Arc<Storage>> {
        self.volumes.get(key.split('/').next().unwrap()).context("存储空间已不可用，请重新选择")
    }

    fn children(&self, key: &str, id: Option<ObjectHandle>, job: Option<&Job>) -> Result<Listing> {
        let volume = self.volume(key)?;
        let mut entries = futures::executor::block_on(volume.list_objects_stream(id))?;
        let mut list = Listing::new();
        let mut handles = HashMap::new();
        while let Some(item) = futures::executor::block_on(entries.next()) {
            if let Some(job) = job {
                job.inspect_entry()?;
            }
            let object = match item? {
                ListingItem::Object(item) => item,
                ListingItem::Skipped(item) => bail!("设备未能返回完整目录，已停止操作 · {}", item.error),
            };
            ensure!(
                object.storage_id == volume.id() && object.parent == id.unwrap_or(ObjectHandle::ROOT),
                "设备返回了其他位置的文件"
            );
            validate_name(&object.filename)?;
            handles.insert(combine(key, &object.filename), object.handle);
            let info = stamp(&object);
            ensure!(list.insert(object.filename, info).is_none(), "设备上有同名项目，无法确定位置");
        }
        self.handles.lock().unwrap().extend(handles);
        Ok(list)
    }

    fn find(&self, key: &str) -> Result<Option<(ObjectHandle, Stamp)>> {
        let volume = self.volume(key)?;
        let mut path = key.split('/').next().unwrap().to_owned();
        let mut dir = None;
        for name in key.split('/').skip(1) {
            let child = combine(&path, name);
            // 设备可能复用编号，每次使用前重新核对名称、父目录和存储空间。
            let cached = self.handles.lock().unwrap().get(&child).copied();
            let (handle, info) = if let Some(id) = cached
                && let Ok(item) = futures::executor::block_on(volume.get_object_info(id))
                && item.storage_id == volume.id()
                && item.filename == name
                && item.parent == dir.unwrap_or(ObjectHandle::ROOT)
            {
                (id, stamp(&item))
            } else {
                let Some(info) = self.children(&path, dir, None)?.remove(name) else { return Ok(None) };
                let id = *self.handles.lock().unwrap().get(&child).context("设备目录已变化，请刷新")?;
                (id, info)
            };
            if child == key {
                return Ok(Some((handle, info)));
            }
            ensure!(info.is_dir(), "设备路径包含非目录项");
            dir = Some(handle);
            path = child;
        }
        Ok(None)
    }

    fn directory(&self, key: &str) -> Result<Option<ObjectHandle>> {
        if !key.contains('/') {
            self.volume(key)?;
            return Ok(None);
        }
        let (id, stamp) = self.find(key)?.context("设备目录不存在")?;
        ensure!(stamp.is_dir(), "请选择设备里的目录");
        Ok(Some(id))
    }

    fn vacant(&self, key: &str) -> Result<Option<ObjectHandle>> {
        ensure!(key.contains('/') && self.volume(key)?.info().is_writable, "请选择可写存储空间内的位置");
        let dir = self.directory(parent(key))?;
        let name = leaf(key).to_lowercase();
        ensure!(
            !self.children(parent(key), dir, None)?.keys().any(|s| s.to_lowercase() == name),
            "设备已有同名项目"
        );
        Ok(dir)
    }

    fn checked(&self, key: &str, old: &Stamp) -> Result<ObjectHandle> {
        let (handle, actual) = self.find(key)?.context("设备项目已不存在")?;
        check_expected(Some(old), Some(&actual))?;
        Ok(handle)
    }

    fn upload(&self, key: &str, mut file: std::fs::File, source: &Stamp) -> Result<()> {
        let dir = self.vacant(key)?;
        let volume = self.volume(key)?;
        let mut info = NewObjectInfo::file(leaf(key), source.size);
        if source.modified != 0 {
            info.modified = mtp_rs::DateTime::from_unix_seconds(source.modified / 1000, UtcOffset::UTC);
        }
        let data = futures::stream::iter(std::iter::from_fn(move || {
            let mut chunk = vec![0; 256 * 1024];
            match file.read(&mut chunk) {
                Ok(0) => None,
                Ok(n) => {
                    chunk.truncate(n);
                    Some(Ok(bytes::Bytes::from(chunk)))
                }
                Err(e) => Some(Err(e)),
            }
        }));
        let id = futures::executor::block_on(volume.upload(dir, info, data))?;
        let item = futures::executor::block_on(volume.get_object_info(id))?;
        ensure!(
            item.filename == leaf(key)
                && item.size == source.size
                && item.is_file()
                && item.storage_id == volume.id()
                && item.parent == dir.unwrap_or(ObjectHandle::ROOT),
            "设备写入的位置或大小不符，请重新核对"
        );
        self.handles.lock().unwrap().insert(key.into(), id);
        Ok(())
    }
}

struct Stream {
    volume: Arc<Storage>,
    id: ObjectHandle,
    offset: u64,
    len: u64,
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (self.len - self.offset).min(buf.len() as u64).min(512 * 1024);
        if n == 0 {
            return Ok(0);
        }
        let chunk = futures::executor::block_on(self.volume.read_range(self.id, self.offset, n as u32))
            .map_err(io::Error::other)?;
        if chunk.is_empty() || chunk.len() > n as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "设备返回的文件长度不符"));
        }
        buf[..chunk.len()].copy_from_slice(&chunk);
        self.offset += chunk.len() as u64;
        Ok(chunk.len())
    }
}

impl Backend for Mtp {
    fn list(&self, key: &str, job: Option<&Job>) -> Result<Listing> {
        if key.is_empty() {
            return Ok(self.volumes.keys().cloned().map(|name| (name, Stamp::dir())).collect());
        }
        self.children(key, self.directory(key)?, job)
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        if !key.contains('/') {
            return Ok(self.volumes.contains_key(key).then(Stamp::dir));
        }
        Ok(self.find(key)?.map(|(_, stamp)| stamp))
    }

    fn read(&self, key: &str) -> Result<Reader> {
        let (id, info) = self.find(key)?.context("设备上的文件不存在")?;
        ensure!(info.file(), "请选择设备上的文件");
        let volume = self.volume(key)?.clone();
        if self.partial && info.size <= u32::MAX as u64 {
            let stream = Stream { volume, id, offset: 0, len: info.size };
            return Ok(Box::new(io::BufReader::with_capacity(256 * 1024, stream)));
        }
        // 不支持分段读取时，一次读完并释放设备，避免比较同一台设备的两个文件时相互等待。
        let mut file = tempfile::tempfile()?;
        let mut download = futures::executor::block_on(volume.download(id, ByteRange::Full))?;
        while let Some(chunk) = futures::executor::block_on(download.next_chunk()) {
            file.write_all(&chunk?)?;
        }
        ensure!(file.stream_position()? == info.size, "设备文件长度发生变化");
        file.rewind()?;
        Ok(Box::new(file))
    }

    fn write(&self, key: &str, mut data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        // 先读出来源，再启动占用整个设备会话的写入，临时文件随操作自动释放。
        let mut file = tempfile::tempfile()?;
        let size = io::copy(&mut data.by_ref().take(source.size.saturating_add(1)), &mut file)?;
        ensure!(size == source.size, "来源文件长度已变化");
        file.rewind()?;
        if !self.rename && expected.is_none() {
            return self.upload(key, file, source);
        }
        ensure!(self.rename, "设备不支持安全替换，请另存为新文件");
        replace(self, key, size, expected, |temp| self.upload(temp, file, source))
    }

    fn mkdir(&self, key: &str) -> Result<()> {
        let parent = self.vacant(key)?;
        futures::executor::block_on(self.volume(key)?.create_folder(parent, leaf(key)))?;
        ensure!(self.stat(key)?.is_some_and(|s| s.is_dir()), "设备未确认新目录");
        Ok(())
    }

    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        let id = self.checked(key, old)?;
        if old.is_dir() {
            ensure!(self.children(key, Some(id), None)?.is_empty(), "目录中仍有内容");
        }
        futures::executor::block_on(self.volume(key)?.delete(id))?;
        self.handles.lock().unwrap().remove(key);
        ensure!(self.stat(key)?.is_none(), "设备未确认删除");
        Ok(())
    }

    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        ensure!(parent(key) == parent(dest), "只能在原目录内改名");
        self.vacant(dest)?;
        let id = self.checked(key, old)?;
        futures::executor::block_on(self.volume(key)?.rename(id, leaf(dest)))?;
        self.handles.lock().unwrap().remove(key);
        self.checked(dest, old)?;
        Ok(())
    }
}
