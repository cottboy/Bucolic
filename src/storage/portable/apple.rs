use super::*;
use crate::tr;
use idevice::{
    IdeviceError, IdeviceService,
    afc::{AfcClient, errors::AfcError, file::OwnedFileDescriptor, opcode::AfcFopenMode},
};

pub(super) struct Apple {
    device: UsbmuxdDevice,
    metadata: Mutex<AfcClient>,
}

fn session(device: &UsbmuxdDevice) -> Result<AfcClient> {
    let provider = device.to_provider(UsbmuxdAddr::default(), "Bucolic");
    runtime().block_on(AfcClient::connect(&provider)).context(tr!("apple.locked"))
}

fn info(client: &mut AfcClient, key: &str) -> Result<Option<Stamp>> {
    let item = match runtime().block_on(client.get_file_info(format!("/{key}"))) {
        Ok(item) => item,
        Err(IdeviceError::Afc(AfcError::ObjectNotFound)) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let kind = match item.st_ifmt.as_str() {
        "S_IFREG" if item.st_link_target.is_none() => Kind::File,
        "S_IFDIR" if item.st_link_target.is_none() => Kind::Folder,
        _ => Kind::Link,
    };
    let mut stamp = Stamp::new(kind, item.size as u64, item.modified.and_utc().timestamp_millis());
    stamp.tag = format!("{}:{}", item.creation, item.modified);
    Ok(Some(stamp))
}

impl Apple {
    pub(super) fn connect(device: UsbmuxdDevice) -> Result<Self> {
        let metadata = Mutex::new(session(&device)?);
        Ok(Self { device, metadata })
    }

    fn parent_checked(&self, key: &str) -> Result<std::sync::MutexGuard<'_, AfcClient>> {
        let mut client = self.metadata.lock().unwrap();
        for (end, _) in key.match_indices('/') {
            ensure!(info(&mut client, &key[..end])?.is_some_and(|s| s.is_dir()), tr!("apple.share_invalid"));
        }
        Ok(client)
    }
}

struct Stream {
    file: OwnedFileDescriptor,
    left: u64,
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.left.min(buf.len() as u64).min(256 * 1024) as usize;
        if count == 0 {
            return Ok(0);
        }
        let bytes = runtime().block_on(self.file.read_n(count)).map_err(io::Error::other)?;
        if bytes.is_empty() || bytes.len() > count {
            return Err(io::Error::new(io::ErrorKind::InvalidData, tr!("apple.size_mismatch")));
        }
        buf[..bytes.len()].copy_from_slice(&bytes);
        self.left -= bytes.len() as u64;
        Ok(bytes.len())
    }
}

impl Backend for Apple {
    fn list(&self, key: &str, job: Option<&Job>) -> Result<Listing> {
        let mut client = self.parent_checked(key)?;
        if !key.is_empty() {
            ensure!(info(&mut client, key)?.is_some_and(|s| s.is_dir()), tr!("apple.pick_share"));
        }
        let mut listing = Listing::new();
        for name in runtime().block_on(client.list_dir(format!("/{key}")))? {
            if name == "." || name == ".." {
                continue;
            }
            if let Some(job) = job {
                job.inspect_entry()?;
            }
            if let Err(error) = validate_name(&name) {
                listing_issue(&mut listing, error.to_string());
                continue;
            }
            let stamp = match info(&mut client, &combine(key, &name)) {
                Ok(Some(stamp)) => stamp,
                Ok(None) => Stamp::unavailable(false, tr!("apple.item_gone")),
                Err(e) => Stamp::unavailable(false, e.to_string()),
            };
            ensure!(listing.insert(name, stamp).is_none(), tr!("apple.duplicate_name"));
        }
        Ok(listing)
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        let mut client = self.parent_checked(key)?;
        info(&mut client, key)
    }

    fn read(&self, key: &str) -> Result<Reader> {
        let stamp = self.stat(key)?.context(tr!("apple.file_missing"))?;
        ensure!(stamp.file(), tr!("files.pick_regular"));
        // 每个打开的文件单独持有连接，结束读取时一并释放，复制时不占用目录查询连接。
        let file =
            runtime().block_on(session(&self.device)?.open_owned(format!("/{key}"), AfcFopenMode::RdOnly))?;
        Ok(Box::new(io::BufReader::with_capacity(256 * 1024, Stream { file, left: stamp.size })))
    }

    fn write(&self, key: &str, mut data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        replace(self, key, source.size, expected, |temp| {
            let mut client = session(&self.device)?;
            let mut file = runtime().block_on(client.open(format!("/{temp}"), AfcFopenMode::WrOnly))?;
            let mut left = source.size;
            let mut buffer = vec![0; 256 * 1024];
            while left > 0 {
                let n = left.min(buffer.len() as u64) as usize;
                data.read_exact(&mut buffer[..n])?;
                runtime().block_on(file.write_entire(&buffer[..n]))?;
                left -= n as u64;
            }
            runtime().block_on(file.close())?;
            ensure!(data.read(&mut [0])? == 0, tr!("apple.source_changed"));
            if source.modified > 0
                && let Some(time) = (source.modified as u64).checked_mul(1_000_000)
            {
                runtime().block_on(client.set_file_time(format!("/{temp}"), time))?;
            }
            Ok(())
        })
    }

    fn mkdir(&self, key: &str) -> Result<()> {
        let mut client = self.parent_checked(key)?;
        check_expected(None, info(&mut client, key)?.as_ref())?;
        runtime().block_on(client.mk_dir(format!("/{key}")))?;
        Ok(())
    }

    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        let mut client = self.parent_checked(key)?;
        check_expected(Some(old), info(&mut client, key)?.as_ref())?;
        // 仅删除单个文件或空目录，不调用递归删除。
        runtime().block_on(client.remove(format!("/{key}")))?;
        Ok(())
    }

    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        ensure!(parent(key) == parent(dest), tr!("apple.rename_same_folder"));
        let mut client = self.parent_checked(key)?;
        check_expected(Some(old), info(&mut client, key)?.as_ref())?;
        check_expected(None, info(&mut client, dest)?.as_ref())?;
        runtime().block_on(client.rename(format!("/{key}"), format!("/{dest}")))?;
        Ok(())
    }
}
