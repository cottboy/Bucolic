//! Windows 便携设备。仅申请读取权限，设备对象和文件流始终留在创建它们的线程。
use super::{Backend, Listing, Reader, listing_issue};
use crate::model::{Kind, Stamp, combine, digest, leaf, parent, validate_name};
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Read},
    sync::mpsc,
    thread,
};
use windows::{
    Win32::{
        Devices::PortableDevices::*,
        Foundation::{GENERIC_READ, PROPERTYKEY},
        System::{
            Com::{StructuredStorage::PropVariantToFileTime, *},
            Variant::PSTF_UTC,
        },
        UI::Shell::{
            FOLDERID_ComputerFolder, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
            PropertiesSystem::PSGetPropertyKeyFromName, SHGetKnownFolderItem, SICHINT_CANONICAL, SIGDN,
            SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
            SIGDN_PARENTRELATIVEEDITING,
        },
    },
    core::{HSTRING, Interface, PWSTR, w},
};

const UNLOCK: &str = "请解锁手机，允许传输文件或照片，并在手机上信任这台电脑";
const DISCONNECTED: &str = "设备连接已断开，请重新连接后刷新";

// 设备管理器、目录枚举和属性读取返回的字符串均由调用方释放，出错时也要释放整批。
fn take_strings(values: &[PWSTR]) -> Result<Vec<String>> {
    let mut strings = Vec::new();
    for &value in values {
        if !value.is_null() {
            unsafe {
                strings.push(value.to_string());
                CoTaskMemFree(Some(value.as_ptr().cast()));
            }
        }
    }
    strings.into_iter().collect::<std::result::Result<_, _>>().context("设备返回了无法识别的名称")
}

fn shell_name(item: &IShellItem, kind: SIGDN) -> Result<String> {
    let raw = unsafe { item.GetDisplayName(kind)? };
    take_strings(&[raw])?.pop().filter(|name| !name.is_empty()).context("没有找到文件名")
}

fn object_name(item: &IShellItem, filename: &PROPERTYKEY) -> Result<String> {
    // 系统可能隐藏扩展名，优先采用设备提供的完整文件名。
    if let Ok(properties) = item.cast::<IShellItem2>() {
        for key in [&WPD_OBJECT_ORIGINAL_FILE_NAME, filename, &WPD_OBJECT_NAME] {
            if let Ok(value) = unsafe { properties.GetString(key) }
                && let Some(name) = take_strings(&[value])?.pop().filter(|name| !name.is_empty())
            {
                return Ok(name);
            }
        }
    }
    shell_name(item, SIGDN_PARENTRELATIVEEDITING).or_else(|_| shell_name(item, SIGDN_NORMALDISPLAY))
}

/// 将同一个系统选择框返回的磁盘路径或便携设备项目转换为应用地址。
pub fn shell_location(mut item: IShellItem) -> Result<String> {
    if let Ok(path) = shell_name(&item, SIGDN_FILESYSPATH) {
        ensure!(std::path::Path::new(&path).is_absolute(), "请选择完整的磁盘路径");
        return Ok(path);
    }

    // 从所选项目逐层回到“此电脑”，避免依赖不同系统语言下的显示文字。
    let computer: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None)? };
    let mut filename = PROPERTYKEY::default();
    unsafe { PSGetPropertyKeyFromName(w!("System.FileName"), &mut filename)? };
    let mut parts = Vec::new();
    let mut length = 0;
    loop {
        let parent = unsafe { item.GetParent() }.context("请选择磁盘或已连接设备中的文件或文件夹")?;
        if unsafe { parent.Compare(&computer, SICHINT_CANONICAL.0 as u32)? } == 0 {
            break;
        }
        let name = object_name(&item, &filename)?;
        validate_name(&name)?;
        length += name.len() + 1;
        ensure!(length <= 32768 && parts.len() < 256, "所选目录层级过多或路径过长");
        parts.push(name);
        item = parent;
    }
    ensure!(!parts.is_empty(), "请打开设备并选择其中的存储空间、文件夹或文件");
    let names = devices()?;
    let parsing = shell_name(&item, SIGDN_DESKTOPABSOLUTEPARSING).unwrap_or_default().to_ascii_lowercase();
    let label = names
        .iter()
        .find(|(_, id)| parsing.ends_with(&id.to_ascii_lowercase()))
        .map(|(name, _)| name.clone())
        .or_else(|| shell_name(&item, SIGDN_NORMALDISPLAY).ok().filter(|name| names.contains_key(name)))
        .with_context(|| format!("无法识别所选设备。{UNLOCK}"))?;
    parts.push(label);
    parts.reverse();
    let key = parts.join("/");
    crate::model::validate_key(&key)?;
    Ok(super::phone_address(&key))
}

fn devices() -> Result<BTreeMap<String, String>> {
    let manager: IPortableDeviceManager =
        unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER)? };
    let mut count = 0;
    unsafe { manager.GetDevices(std::ptr::null_mut(), &mut count)? };
    let mut result = BTreeMap::new();
    if count == 0 {
        return Ok(BTreeMap::new());
    }
    let mut ids = vec![PWSTR::null(); count as usize];
    let status = unsafe { manager.GetDevices(ids.as_mut_ptr(), &mut count) };
    let ids = take_strings(&ids)?;
    status.context("设备列表发生变化，请刷新")?;
    for id in ids {
        let key = HSTRING::from(&id);
        let mut size = 0;
        let mut label = String::new();
        unsafe {
            if manager.GetDeviceFriendlyName(&key, PWSTR::null(), &mut size).is_ok()
                && (1..=32768).contains(&size)
            {
                let mut buf = vec![0u16; size as usize];
                manager.GetDeviceFriendlyName(&key, PWSTR(buf.as_mut_ptr()), &mut size)?;
                let end = buf.iter().position(|&v| v == 0).unwrap_or(buf.len());
                label = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
            }
        }
        if validate_name(&label).is_err() {
            label = format!("便携设备-{}", &digest(&id)[..8]);
        }
        result.entry(label).or_insert_with(Vec::new).push(id);
    }
    // 同名设备都加上固定后缀，避免接入顺序改变后选错手机。
    let mut named = BTreeMap::new();
    for (label, ids) in result {
        let duplicate = ids.len() > 1;
        for id in ids {
            let name = if duplicate { format!("{label}-{}", &digest(&id)[..8]) } else { label.clone() };
            ensure!(named.insert(name, id).is_none(), "设备名称重复，请更改设备名称后刷新");
        }
    }
    Ok(named)
}

fn string(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    let value = unsafe { values.GetStringValue(key).ok()? };
    take_strings(&[value]).ok()?.pop().filter(|v| !v.is_empty())
}

fn modified(values: &IPortableDeviceValues) -> Option<i64> {
    let raw = unsafe { values.GetValue(&WPD_OBJECT_DATE_MODIFIED).ok()? };
    let time = unsafe { PropVariantToFileTime(&raw, PSTF_UTC).ok()? };
    let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    (ticks != 0).then_some((ticks / 10_000) as i64 - 11_644_473_600_000)
}

struct Device {
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    keys: IPortableDeviceKeyCollection,
    // 对象编号仅在当前连接内复用。扫描子目录时不用反复从手机根目录开始查找。
    ids: HashMap<String, (String, Kind)>,
    _device: IPortableDevice,
}

impl Device {
    fn open(id: &str) -> Result<Self> {
        unsafe {
            let device: IPortableDevice = CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)?;
            let client: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
            client.SetStringValue(&WPD_CLIENT_NAME, w!("Bucolic"))?;
            client.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, GENERIC_READ.0)?;
            device.Open(&HSTRING::from(id), &client).context(UNLOCK)?;
            let content = device.Content()?;
            let properties = content.Properties()?;
            let keys: IPortableDeviceKeyCollection =
                CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)?;
            for key in [
                WPD_OBJECT_NAME,
                WPD_OBJECT_ORIGINAL_FILE_NAME,
                WPD_OBJECT_CONTENT_TYPE,
                WPD_OBJECT_SIZE,
                WPD_OBJECT_DATE_MODIFIED,
                WPD_FUNCTIONAL_OBJECT_CATEGORY,
                WPD_OBJECT_PARENT_ID,
            ] {
                keys.Add(&key)?;
            }
            Ok(Self { content, properties, keys, ids: HashMap::new(), _device: device })
        }
    }

    fn entry(&self, id: &str, parent_id: &str) -> Result<Option<(String, Stamp)>> {
        let values = unsafe { self.properties.GetValues(&HSTRING::from(id), &self.keys)? };
        if let Some(actual) = string(&values, &WPD_OBJECT_PARENT_ID) {
            ensure!(actual == parent_id, "设备上的项目已移动，请刷新");
        }
        let kind = unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE)? };
        let functional = kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
        if functional
            && unsafe { values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY) }
                .is_ok_and(|category| category != WPD_FUNCTIONAL_CATEGORY_STORAGE)
        {
            return Ok(None);
        }
        let name = string(&values, &WPD_OBJECT_ORIGINAL_FILE_NAME)
            .or_else(|| string(&values, &WPD_OBJECT_NAME))
            .context("设备未提供文件名")?;
        validate_name(&name)?;
        let stamp = if functional || kind == WPD_CONTENT_TYPE_FOLDER {
            Stamp::dir()
        } else if let Ok(size) = unsafe { values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) } {
            Stamp::new(Kind::File, size, modified(&values).unwrap_or_default())
        } else {
            Stamp::unavailable(false, "设备未提供文件大小，请检查手机授权")
        };
        Ok(Some((name, stamp)))
    }

    fn children(&mut self, path: &str, id: &str) -> Result<Listing> {
        let objects = unsafe { self.content.EnumObjects(0, &HSTRING::from(id), None) }.context(UNLOCK)?;
        let mut out = Listing::new();
        loop {
            let mut batch = [PWSTR::null(); 64];
            let mut count = 0;
            let status = unsafe { objects.Next(&mut batch, &mut count) };
            let ids = take_strings(&batch)?;
            status.ok().context(DISCONNECTED)?;
            ensure!(ids.len() == count as usize, "手机返回的目录不完整，请重新连接");
            if count == 0 {
                break;
            }
            for child in ids {
                match self.entry(&child, id) {
                    Ok(Some((name, stamp))) => {
                        let key = combine(path, &name);
                        match out.entry(name) {
                            std::collections::btree_map::Entry::Occupied(mut entry) => {
                                self.ids.remove(&key);
                                entry.insert(Stamp::unavailable(false, "设备中有同名项目，无法区分"));
                            }
                            std::collections::btree_map::Entry::Vacant(entry) => {
                                self.ids.insert(key, (child, stamp.kind));
                                entry.insert(stamp);
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(e) => listing_issue(&mut out, format!("无法读取手机项目 · {e:#}")),
                }
            }
        }
        ensure!(!path.is_empty() || !out.is_empty(), "设备未开放存储空间。{UNLOCK}");
        Ok(out)
    }

    fn resolve(&mut self, path: &str, directory: bool) -> Result<String> {
        let mut id = "DEVICE".to_owned();
        let mut dir = String::new();
        for name in path.split('/').filter(|s| !s.is_empty()) {
            let key = combine(&dir, name);
            if !self.ids.contains_key(&key) {
                let list = self.children(&dir, &id)?;
                let item = list.get(name).with_context(|| format!("设备中找不到「{name}」，请重新选择"))?;
                if let Some(issue) = &item.issue {
                    anyhow::bail!("{issue}");
                }
            }
            let (child, kind) = self.ids.get(&key).context("设备项目不可用")?;
            if directory || key != path {
                ensure!(*kind == Kind::Folder, "「{name}」是文件，请选择文件夹");
            }
            id = child.clone();
            dir = key;
        }
        Ok(id)
    }

    fn stat(&mut self, path: &str) -> Result<(String, Stamp)> {
        let id = self.resolve(path, false)?;
        let parent_id = self.resolve(parent(path), true)?;
        let (name, stamp) = self.entry(&id, &parent_id)?.context("设备项目不可用")?;
        ensure!(name == leaf(path), "手机上的文件已改名，请刷新");
        Ok((id, stamp))
    }

    fn stream(&mut self, path: &str) -> Result<IStream> {
        let (id, stamp) = self.stat(path)?;
        ensure!(stamp.file(), "请选择可读取的手机文件");
        let mut stream = None;
        let mut size = 0;
        unsafe {
            self.content
                .Transfer()?
                .GetStream(&HSTRING::from(id), &WPD_RESOURCE_DEFAULT, STGM_READ.0, &mut size, &mut stream)
                .context(UNLOCK)?;
        }
        stream.context("手机未提供文件内容")
    }
}

#[derive(Default)]
struct Session {
    opened: HashMap<String, Device>,
    streams: HashMap<u64, IStream>,
    next: u64,
}

impl Session {
    fn device<'a>(&mut self, key: &'a str) -> Result<(&mut Device, &'a str)> {
        let (name, path) = key.split_once('/').unwrap_or((key, ""));
        let device = match self.opened.entry(name.to_owned()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let id =
                    devices()?.remove(name).with_context(|| format!("找不到设备「{name}」。{UNLOCK}"))?;
                entry.insert(Device::open(&id)?)
            }
        };
        Ok((device, path))
    }
}

type Request = Box<dyn FnOnce(&mut Session) + Send>;

#[derive(Clone)]
pub(super) struct Portable(mpsc::Sender<Request>);

impl Portable {
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Request>();
        let (ready, init) = mpsc::channel();
        thread::Builder::new().name("Bucolic 便携设备".into()).spawn(move || {
            let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let _ = ready.send(status.ok());
            if status.is_ok() {
                let mut session = Session::default();
                for request in rx {
                    request(&mut session);
                }
                drop(session);
                unsafe { CoUninitialize() };
            }
        })?;
        init.recv()??;
        Ok(Self(tx))
    }

    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.0
            .send(Box::new(move |session| {
                let _ = tx.send(f(session));
            }))
            .map_err(|_| anyhow!(DISCONNECTED))?;
        rx.recv().context(DISCONNECTED)?
    }
}

impl Backend for Portable {
    fn writable(&self) -> bool {
        false
    }

    fn list(&self, key: &str) -> Result<Listing> {
        let key = key.to_owned();
        self.call(move |session| {
            let (device, path) = session.device(&key)?;
            let id = device.resolve(path, true)?;
            device.children(path, &id)
        })
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        let key = key.to_owned();
        self.call(move |session| {
            let (device, path) = session.device(&key)?;
            if path.is_empty() {
                return Ok(Some(Stamp::dir()));
            }
            Ok(Some(device.stat(path)?.1))
        })
    }

    fn read(&self, key: &str) -> Result<Reader> {
        let key = key.to_owned();
        let id = self.call(move |session| {
            let (device, path) = session.device(&key)?;
            let stream = device.stream(path)?;
            session.next += 1;
            session.streams.insert(session.next, stream);
            Ok(session.next)
        })?;
        Ok(Box::new(io::BufReader::with_capacity(128 * 1024, MobileFile { connection: self.clone(), id })))
    }
}

struct MobileFile {
    connection: Portable,
    id: u64,
}

impl Read for MobileFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let id = self.id;
        let length = buf.len().min(256 * 1024);
        if length == 0 {
            return Ok(0);
        }
        let data = self
            .connection
            .call(move |session| {
                let stream = session.streams.get(&id).context(DISCONNECTED)?;
                let mut data = vec![0u8; length];
                let mut read = 0;
                unsafe {
                    stream
                        .Read(data.as_mut_ptr().cast(), length as u32, Some(&mut read))
                        .ok()
                        .context(DISCONNECTED)?;
                }
                ensure!(read as usize <= length, "手机返回的文件长度异常");
                data.truncate(read as usize);
                Ok(data)
            })
            .map_err(io::Error::other)?;
        buf[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
}

impl Drop for MobileFile {
    fn drop(&mut self) {
        let id = self.id;
        let _ = self.connection.0.send(Box::new(move |session| {
            session.streams.remove(&id);
        }));
    }
}
