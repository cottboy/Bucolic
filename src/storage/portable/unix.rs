//! 从系统已连接的设备中选择，实际的目录和文件仍走统一存储入口。
#[path = "apple.rs"]
mod apple;
#[path = "mtp.rs"]
mod mtp;

use super::{Backend, Hub, Listing, Reader, check_expected, cloud::runtime, listing_issue};
use crate::tr;
use crate::{
    job::Job,
    model::{Kind, Stamp, combine, digest, leaf, parent, validate_name},
};
use anyhow::{Context, Result, bail, ensure};
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice};
use mtp_rs::{MtpDevice, MtpDeviceInfo};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    sync::{Arc, Mutex},
};

enum Attached {
    Mtp(MtpDeviceInfo),
    Apple(UsbmuxdDevice),
}

fn attached() -> Result<BTreeMap<String, Attached>> {
    let mut devices = BTreeMap::new();
    let usb = MtpDevice::list_devices();
    let apple = runtime().block_on(async { UsbmuxdAddr::default().connect(1).await?.get_devices().await });
    if let Ok(items) = apple {
        for item in items {
            if item.connection_type != Connection::Usb || item.udid.is_empty() {
                continue;
            }
            let label = format!("Apple-{}", &digest(&item.udid)[..12]);
            ensure!(devices.insert(label, Attached::Apple(item)).is_none(), tr!("unix.apple_duplicate"));
        }
    }
    if usb.is_err() && !devices.is_empty() {
        return Ok(devices);
    }
    for item in usb.context(tr!("unix.cannot_list_devices"))? {
        // 苹果的相机接口只显示部分照片，统一使用其已授权的文件共享。
        if item.vendor_id == 0x05ac {
            continue;
        }
        let name = item.product.as_deref().filter(|s| validate_name(s).is_ok()).unwrap_or(tr!("unix.device"));
        let serial = item
            .serial_number
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| item.location_id.to_string());
        let id = digest(format!("{}:{}:{serial}", item.vendor_id, item.product_id));
        let label = format!("{name}-{}", &id[..12]);
        ensure!(devices.insert(label, Attached::Mtp(item)).is_none(), tr!("unix.duplicate_device"));
    }
    ensure!(!devices.is_empty(), tr!("unix.no_devices"));
    Ok(devices)
}

pub fn device_list() -> Result<Listing> {
    Ok(attached()?.into_keys().map(|name| (name, Stamp::dir())).collect())
}

pub(super) fn open(hub: &Hub, path: &str) -> Result<(Arc<dyn Backend>, String, String)> {
    let (label, prefix) = path.split_once('/').unwrap_or((path, ""));
    let id = digest(format!("mtp://{label}"));
    // 同一设备只能打开一次。等待初始化时不能占用其他远端连接的锁。
    static OPEN: Mutex<()> = Mutex::new(());
    let _guard = OPEN.lock().unwrap();
    if let Some(saved) = hub.connections.lock().unwrap().get(&id).cloned() {
        return Ok((saved, id, prefix.into()));
    }
    let backend: Arc<dyn Backend> = match attached()?.remove(label).context(tr!("unix.disconnected"))? {
        Attached::Mtp(info) => Arc::new(mtp::Mtp::connect(info)?),
        Attached::Apple(info) => Arc::new(apple::Apple::connect(info)?),
    };
    hub.connections.lock().unwrap().insert(id.clone(), backend.clone());
    Ok((backend, id, prefix.into()))
}

fn temporary(key: &str) -> String {
    let ext = leaf(key).rsplit_once('.').map_or("", |(_, s)| s);
    let mut name = format!("bucolic-{}", uuid::Uuid::new_v4().simple());
    if !ext.is_empty() && ext.len() <= 16 {
        name.push('.');
        name.push_str(ext);
    }
    combine(parent(key), &name)
}

/// 设备无法保证直接覆盖的安全性。先核对临时文件，再保留旧文件，最后才替换。
fn replace(
    device: &dyn Backend,
    key: &str,
    size: u64,
    old: Option<&Stamp>,
    upload: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    check_expected(old, device.stat(key)?.as_ref())?;
    let temp = temporary(key);
    check_expected(None, device.stat(&temp)?.as_ref())?;
    upload(&temp).with_context(|| tr!("unix.write_failed", temp))?;
    let new = device.stat(&temp)?.context(tr!("unix.written_missing"))?;
    ensure!(new.file() && new.size == size, tr!("unix.size_mismatch", temp));
    let backup = temporary(key);
    if let Some(old) = old {
        device.rename(key, &backup, old).with_context(|| tr!("unix.keep_failed", backup, temp))?;
    }
    if let Err(error) = device.rename(&temp, key, &new) {
        if let Some(old) = old {
            device
                .rename(&backup, key, old)
                .with_context(|| tr!("unix.replace_failed", backup, temp, error))?;
        }
        device.delete(&temp, &new).with_context(|| tr!("unix.check_temp", temp, error))?;
        return Err(error).context(tr!("unix.not_replaced"));
    }
    let saved = device.stat(key)?.context(tr!("unix.new_unconfirmed"))?;
    ensure!(saved.file() && saved.size == size, tr!("unix.check_result", backup));
    if let Some(old) = old {
        device.delete(&backup, old).with_context(|| tr!("unix.new_written", backup))?;
    }
    Ok(())
}
