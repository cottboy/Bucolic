//! 在设备端创建、改名和删除对象。写入内容与提交分开，避免同时读写同一设备时互相等待。
use super::*;
use crate::storage::check_expected;
use windows::Win32::System::{Com::StructuredStorage::PROPVARIANT, Variant::VT_ERROR};
use windows::core::HRESULT;

fn values() -> Result<IPortableDeviceValues> {
    Ok(unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)? })
}

fn properties(parent: &str, name: &str, size: Option<u64>) -> Result<IPortableDeviceValues> {
    validate_name(name)?;
    let fields = values()?;
    let name = HSTRING::from(name);
    unsafe {
        fields.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent))?;
        fields.SetStringValue(&WPD_OBJECT_NAME, &name)?;
        fields.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name)?;
        if let Some(size) = size {
            fields.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE)?;
            fields.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED)?;
            fields.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size)?;
        } else {
            fields.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)?;
            fields.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY)?;
        }
    }
    Ok(fields)
}

impl Device {
    fn checked(&mut self, path: &str, old: &Stamp) -> Result<String> {
        let (id, stamp) = self.stat(path)?.context("设备上的项目已不存在，请刷新")?;
        check_expected(Some(old), Some(&stamp))?;
        Ok(id)
    }

    fn vacant_parent(&mut self, path: &str) -> Result<String> {
        let dir = parent(path);
        let id = self.directory(dir)?;
        let listing = self.children(dir, &id, None)?;
        let name = leaf(path).to_lowercase();
        ensure!(!listing.keys().any(|k| k.to_lowercase() == name), "设备中已存在同名项目，请刷新");
        Ok(id)
    }

    // 写入后按设备返回的编号核对实际位置，不能把自动改名或部分成功当作操作完成。
    fn confirm(&mut self, path: &str, id: String, parent_id: &str, kind: Kind, size: u64) -> Result<Stamp> {
        let (name, info) = self.entry(&id, parent_id)?.context("设备上无法找到刚写入的项目")?;
        ensure!(
            name == leaf(path) && info.issue.is_none() && info.kind == kind && info.size == size,
            "设备返回的名称、类型或大小不符，请刷新后检查"
        );
        self.ids.insert(path.to_owned(), (id, info.kind));
        Ok(info)
    }

    pub(super) fn mkdir(&mut self, path: &str) -> Result<()> {
        let parent_id = self.vacant_parent(path)?;
        let fields = properties(&parent_id, leaf(path), None)?;
        let mut id = PWSTR::null();
        unsafe { self.content.CreateObjectWithPropertiesOnly(&fields, &mut id) }
            .context("设备未能新建文件夹，请检查写入权限")?;
        let id = take_strings(&[id])?.pop().context("设备未返回新目录编号")?;
        self.confirm(path, id, &parent_id, Kind::Folder, 0)?;
        Ok(())
    }

    pub(super) fn rename(&mut self, path: &str, dest: &str, old: &Stamp) -> Result<Stamp> {
        ensure!(parent(path) == parent(dest), "只能在同一目录内改名");
        let parent_id = self.vacant_parent(dest)?;
        let id = self.checked(path, old)?;
        let key = HSTRING::from(&id);
        let current = unsafe { self.properties.GetValues(&key, &self.keys)? };
        let field = if string(&current, &WPD_OBJECT_ORIGINAL_FILE_NAME).is_some() {
            WPD_OBJECT_ORIGINAL_FILE_NAME
        } else {
            WPD_OBJECT_NAME
        };
        let updates = values()?;
        unsafe {
            updates.SetStringValue(&field, &HSTRING::from(leaf(dest)))?;
            let results = self.properties.SetValues(&key, &updates).context("设备不允许改名")?;
            if let Ok(status) = results.GetErrorValue(&field) {
                status.ok().context("设备拒绝了新名称")?;
            }
        }
        self.forget(path, old.is_dir());
        self.confirm(dest, id, &parent_id, old.kind, old.size)
    }

    fn forget(&mut self, path: &str, directory: bool) {
        self.ids.remove(path);
        if directory {
            let prefix = format!("{path}/");
            self.ids.retain(|name, _| !name.starts_with(&prefix));
        }
    }

    pub(super) fn delete(&mut self, path: &str, old: &Stamp) -> Result<()> {
        let id = self.checked(path, old)?;
        if old.is_dir() {
            ensure!(self.children(path, &id, None)?.is_empty(), "目录中仍有内容，已取消删除");
        }
        let fields = values()?;
        unsafe {
            // 设备要求对象编号使用宽字符串，且删除结果会按项目单独返回。
            fields.SetStringValue(&WPD_OBJECT_ID, &HSTRING::from(&id))?;
            let ids: IPortableDevicePropVariantCollection =
                CoCreateInstance(&PortableDevicePropVariantCollection, None, CLSCTX_INPROC_SERVER)?;
            ids.Add(&fields.GetValue(&WPD_OBJECT_ID)?)?;
            let mut results = None;
            self.content
                .Delete(PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32, &ids, &mut results)
                .context("设备不允许删除该项目")?;
            if let Some(results) = results {
                let mut value = PROPVARIANT::default();
                results.GetAt(0, std::ptr::from_mut(&mut value))?;
                ensure!(value.vt() == VT_ERROR, "无法确认设备的删除结果，请刷新");
                HRESULT(value.Anonymous.Anonymous.Anonymous.scode).ok().context("设备删除失败")?;
            }
        }
        self.forget(path, old.is_dir());
        ensure!(self.stat(path)?.is_none(), "设备上仍存在该项目，请刷新");
        Ok(())
    }

    fn begin_upload(&mut self, path: &str, size: u64) -> Result<(u64, usize)> {
        let parent_id = self.vacant_parent(path)?;
        let fields = properties(&parent_id, leaf(path), Some(size))?;
        let mut stream = None;
        let mut block = 0;
        unsafe {
            self.content
                .CreateObjectWithPropertiesAndData(&fields, &mut stream, &mut block, std::ptr::null_mut())
                .context("设备拒绝创建文件，请检查写入权限和剩余空间")?;
        }
        let id = self.keep_stream(stream.context("设备未提供写入通道")?);
        let block = if block == 0 { 64 * 1024 } else { block.min(256 * 1024) };
        Ok((id, block as usize))
    }

    fn finish_upload(&mut self, token: u64, path: &str, size: u64) -> Result<Stamp> {
        let stream = self.streams.remove(&token).context(DISCONNECTED)?;
        let object = unsafe {
            if let Err(e) = stream.Commit(STGC_DEFAULT) {
                let _ = stream.Revert();
                return Err(e).context("设备未能完成写入");
            }
            stream.cast::<IPortableDeviceDataStream>()?.GetObjectID()?
        };
        drop(stream);
        let id = take_strings(&[object])?.pop().context("设备未返回新文件编号")?;
        let parent_id = self.directory(parent(path))?;
        self.confirm(path, id, &parent_id, Kind::File, size)
    }
}

fn temporary(path: &str) -> String {
    let extension = leaf(path).rsplit_once('.').map_or("", |(_, ext)| ext);
    let mut name = format!("bucolic-{}", uuid::Uuid::new_v4().simple());
    if !extension.is_empty() && extension.len() <= 16 {
        name.push('.');
        name.push_str(extension);
    }
    combine(parent(path), &name)
}

impl Portable {
    pub(super) fn upload(&self, path: String, mut data: Reader, size: u64, old: Option<Stamp>) -> Result<()> {
        let staged = if old.is_some() { temporary(&path) } else { path.clone() };
        let name = staged.clone();
        let original = old.clone().map(|stamp| (path.clone(), stamp));
        let (token, block) = self.call(move |device| {
            if let Some((target, expected)) = original {
                device.checked(&target, &expected)?;
            }
            device.begin_upload(&name, size)
        })?;
        if let Err(error) = self.send_data(token, &mut data, size, block) {
            self.call(move |device| {
                if let Some(stream) = device.streams.remove(&token) {
                    unsafe { stream.Revert()? };
                }
                Ok(())
            })
            .with_context(|| format!("写入中断且无法撤销，请检查「{staged}」 · {error:#}"))?;
            return Err(error);
        }
        self.call(move |device| {
            let new = device
                .finish_upload(token, &staged, size)
                .with_context(|| format!("无法确认设备上的文件「{staged}」"))?;
            let Some(old) = old else { return Ok(()) };
            // 保留原件直到新文件改名并核对成功。任何一步失败都不先删除原件。
            let backup = temporary(&path);
            let saved = device
                .rename(&path, &backup, &old)
                .with_context(|| format!("设备未能保留原件，请检查「{backup}」和新文件「{staged}」"))?;
            if let Err(error) = device.rename(&staged, &path, &new) {
                device.rename(&backup, &path, &saved).with_context(|| {
                    format!("替换失败，请检查原件「{backup}」和新文件「{staged}」 · {error:#}")
                })?;
                device
                    .delete(&staged, &new)
                    .with_context(|| format!("原件已还原，请检查临时文件「{staged}」 · {error:#}"))?;
                return Err(error).context("替换失败，原件已还原");
            }
            device
                .delete(&backup, &saved)
                .with_context(|| format!("新文件已写入，请检查临时备份「{backup}」"))
        })
    }

    fn send_data(&self, token: u64, data: &mut Reader, mut left: u64, block: usize) -> Result<()> {
        let mut buffer = vec![0u8; block];
        while left != 0 {
            let len = left.min(block as u64) as usize;
            data.read_exact(&mut buffer[..len]).context("来源读取中断")?;
            buffer = self.call(move |device| {
                let stream = device.streams.get(&token).context(DISCONNECTED)?;
                let mut offset = 0;
                while offset < len {
                    let mut written = 0;
                    unsafe {
                        stream
                            .Write(
                                buffer[offset..].as_ptr().cast(),
                                (len - offset) as u32,
                                Some(&mut written),
                            )
                            .ok()
                            .context("向设备传输文件失败")?;
                    }
                    ensure!(written > 0 && written as usize <= len - offset, "设备未能写入完整数据");
                    offset += written as usize;
                }
                Ok(buffer)
            })?;
            left -= len as u64;
        }
        ensure!(data.read(&mut [0])? == 0, "来源文件长度已变化");
        Ok(())
    }
}
