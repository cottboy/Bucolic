//! 在设备端创建、改名和删除对象。写入内容与提交分开，避免同时读写同一设备时互相等待。
use super::*;
use crate::storage::check_expected;
use crate::tr;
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
        let (id, stamp) = self.stat(path)?.context(tr!("portable.item_gone"))?;
        check_expected(Some(old), Some(&stamp))?;
        Ok(id)
    }

    fn vacant_parent(&mut self, path: &str) -> Result<String> {
        let dir = parent(path);
        let id = self.directory(dir)?;
        let listing = self.children(dir, &id, None)?;
        let name = leaf(path).to_lowercase();
        ensure!(!listing.keys().any(|k| k.to_lowercase() == name), tr!("portable.name_exists"));
        Ok(id)
    }

    // 写入后按设备返回的编号核对实际位置，不能把自动改名或部分成功当作操作完成。
    fn confirm(&mut self, path: &str, id: String, parent_id: &str, kind: Kind, size: u64) -> Result<Stamp> {
        let (name, info) = self.entry(&id, parent_id)?.context(tr!("portable.written_missing"))?;
        ensure!(
            name == leaf(path) && info.issue.is_none() && info.kind == kind && info.size == size,
            tr!("portable.mismatch")
        );
        self.ids.insert(path.to_owned(), (id, info.kind));
        Ok(info)
    }

    pub(super) fn mkdir(&mut self, path: &str) -> Result<()> {
        let parent_id = self.vacant_parent(path)?;
        let fields = properties(&parent_id, leaf(path), None)?;
        let mut id = PWSTR::null();
        unsafe { self.content.CreateObjectWithPropertiesOnly(&fields, &mut id) }
            .context(tr!("portable.mkdir_failed"))?;
        let id = take_strings(&[id])?.pop().context(tr!("portable.no_folder_id"))?;
        self.confirm(path, id, &parent_id, Kind::Folder, 0)?;
        Ok(())
    }

    pub(super) fn rename(&mut self, path: &str, dest: &str, old: &Stamp) -> Result<Stamp> {
        ensure!(parent(path) == parent(dest), tr!("portable.same_folder_rename"));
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
            let results = self.properties.SetValues(&key, &updates).context(tr!("portable.rename_denied"))?;
            if let Ok(status) = results.GetErrorValue(&field) {
                status.ok().context(tr!("portable.new_name_rejected"))?;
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
            ensure!(self.children(path, &id, None)?.is_empty(), tr!("portable.folder_not_empty"));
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
                .context(tr!("portable.delete_denied"))?;
            if let Some(results) = results {
                let mut value = PROPVARIANT::default();
                results.GetAt(0, std::ptr::from_mut(&mut value))?;
                ensure!(value.vt() == VT_ERROR, tr!("portable.delete_unconfirmed"));
                HRESULT(value.Anonymous.Anonymous.Anonymous.scode)
                    .ok()
                    .context(tr!("portable.delete_failed"))?;
            }
        }
        self.forget(path, old.is_dir());
        ensure!(self.stat(path)?.is_none(), tr!("portable.still_exists"));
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
                .context(tr!("portable.create_denied"))?;
        }
        let id = self.keep_stream(stream.context(tr!("portable.no_stream"))?);
        let block = if block == 0 { 64 * 1024 } else { block.min(256 * 1024) };
        Ok((id, block as usize))
    }

    fn finish_upload(&mut self, token: u64, path: &str, size: u64) -> Result<Stamp> {
        let stream = self.streams.remove(&token).context(disconnected())?;
        let object = unsafe {
            if let Err(e) = stream.Commit(STGC_DEFAULT) {
                let _ = stream.Revert();
                return Err(e).context(tr!("portable.write_incomplete"));
            }
            stream.cast::<IPortableDeviceDataStream>()?.GetObjectID()?
        };
        drop(stream);
        let id = take_strings(&[object])?.pop().context(tr!("portable.no_file_id"))?;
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
            .with_context(|| tr!("portable.interrupted", staged, error))?;
            return Err(error);
        }
        self.call(move |device| {
            let new = device
                .finish_upload(token, &staged, size)
                .with_context(|| tr!("portable.file_unconfirmed", staged))?;
            let Some(old) = old else { return Ok(()) };
            // 保留原件直到新文件改名并核对成功。任何一步失败都不先删除原件。
            let backup = temporary(&path);
            let saved = device
                .rename(&path, &backup, &old)
                .with_context(|| tr!("portable.original_not_kept", backup, staged))?;
            if let Err(error) = device.rename(&staged, &path, &new) {
                device
                    .rename(&backup, &path, &saved)
                    .with_context(|| tr!("unix.replace_failed", backup, staged, error))?;
                device
                    .delete(&staged, &new)
                    .with_context(|| tr!("portable.original_restored", staged, error))?;
                return Err(error).context(tr!("portable.replace_restored"));
            }
            device.delete(&backup, &saved).with_context(|| tr!("unix.new_written", backup))
        })
    }

    fn send_data(&self, token: u64, data: &mut Reader, mut left: u64, block: usize) -> Result<()> {
        let mut buffer = vec![0u8; block];
        while left != 0 {
            let len = left.min(block as u64) as usize;
            data.read_exact(&mut buffer[..len]).context(tr!("portable.read_interrupted"))?;
            buffer = self.call(move |device| {
                let stream = device.streams.get(&token).context(disconnected())?;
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
                            .context(tr!("portable.transfer_failed"))?;
                    }
                    ensure!(written > 0 && written as usize <= len - offset, tr!("portable.short_write"));
                    offset += written as usize;
                }
                Ok(buffer)
            })?;
            left -= len as u64;
        }
        ensure!(data.read(&mut [0])? == 0, tr!("apple.source_changed"));
        Ok(())
    }
}
