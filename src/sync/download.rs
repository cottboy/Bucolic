use super::*;
use crate::storage::Reader;
use crate::tr;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, SeekFrom},
    time::Duration,
};

const BUFFER: usize = 256 * 1024;
const CHECKPOINT: u64 = 16 * 1024 * 1024;
pub const THRESHOLD: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    len: u64,
    hash: String,
}

pub struct Download {
    file: File,
    path: PathBuf,
    checkpoint: PathBuf,
    hasher: blake3::Hasher,
    offset: u64,
}

fn folder() -> Result<PathBuf> {
    let dir = app_dir()?.join("downloads");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn clear() -> Result<()> {
    for f in fs::read_dir(folder()?)? {
        let f = f?;
        let path = f.path();
        if !f.file_type()?.is_file() || path.extension().is_none_or(|v| v != "part") {
            continue;
        }
        if let Ok(file) = File::options().read(true).write(true).open(&path)
            && file.try_lock().is_ok()
        {
            fs::remove_file(path.with_extension("json")).ok();
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

impl Download {
    pub fn open(from: &FileRef, stamp: &Stamp, job: &Job) -> Result<Self> {
        let id = digest(serde_json::to_vec(&(from.store.id(), &from.key, stamp))?);
        let path = folder()?.join(format!("{id}.part"));
        let checkpoint = path.with_extension("json");
        if let Ok(meta) = fs::symlink_metadata(&path) {
            ensure!(meta.is_file(), tr!("download.not_regular"));
        }
        let mut file = File::options().read(true).write(true).create(true).truncate(false).open(&path)?;
        file.try_lock().context(tr!("download.in_progress"))?;
        let mut hasher = blake3::Hasher::new();
        let saved = fs::metadata(&checkpoint)
            .ok()
            .filter(|m| m.len() <= 4096)
            .and_then(|_| fs::read(&checkpoint).ok())
            .and_then(|v| serde_json::from_slice::<Checkpoint>(&v).ok());
        let mut offset = 0;
        if let Some(saved) = saved
            && saved.len < stamp.size
            && saved.len <= file.metadata()?.len()
        {
            let mut buf = vec![0; BUFFER];
            let mut left = saved.len;
            while left > 0 {
                job.check()?;
                let n = left.min(BUFFER as u64) as usize;
                file.read_exact(&mut buf[..n])?;
                hasher.update(&buf[..n]);
                left -= n as u64;
            }
            if hasher.finalize().to_hex().as_str() == saved.hash {
                offset = saved.len;
            } else {
                hasher.reset();
            }
        }
        file.set_len(offset)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self { file, path, checkpoint, hasher, offset })
    }

    fn save(&mut self) -> Result<()> {
        self.file.sync_data()?;
        let saved = Checkpoint { len: self.offset, hash: self.hasher.finalize().to_hex().to_string() };
        atomic_file(&self.checkpoint, &serde_json::to_vec(&saved)?)
    }

    fn receive(&mut self, source: &FileRef, stamp: &Stamp, job: &Job) -> Result<u64> {
        let (mut remote, start) = source.store.read_from(&source.key, self.offset, stamp)?;
        if start != self.offset {
            ensure!(start == 0, tr!("download.bad_offset"));
            self.reset()?;
        }
        let mut checkpoint = self.offset;
        let mut buffer = vec![0; BUFFER];
        loop {
            job.check()?;
            let n = remote.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            if n as u64 > stamp.size - self.offset {
                self.reset()?;
                anyhow::bail!(tr!("dav.length_changed"));
            }
            self.file.write_all(&buffer[..n])?;
            self.hasher.update(&buffer[..n]);
            self.offset += n as u64;
            job.bytes.fetch_add(n as u64, Relaxed);
            if self.offset < stamp.size && self.offset - checkpoint >= CHECKPOINT {
                self.save()?;
                checkpoint = self.offset;
            }
        }
        ensure!(self.offset == stamp.size, tr!("download.disconnected"));
        Ok(start)
    }

    fn reset(&mut self) -> Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.hasher.reset();
        self.offset = 0;
        Ok(())
    }

    pub fn finish(&mut self, from: &FileRef, stamp: &Stamp, job: &Job) -> Result<Reader> {
        let mut resumed = 0;
        for attempt in 0..3 {
            job.check()?;
            if attempt > 0 {
                job.retries.fetch_add(1, Relaxed);
                std::thread::sleep(Duration::from_millis(220 * attempt));
                job.check()?;
                from.store.checked(&from.key, Some(stamp))?;
            }
            match self.receive(from, stamp, job) {
                Ok(start) => {
                    resumed = start;
                    break;
                }
                Err(e) => {
                    // 收到预计长度仍要等对端正常结束，不能把错误响应当作完整文件。
                    if self.offset >= stamp.size {
                        self.reset()?;
                    }
                    self.save()?;
                    job.check()?;
                    if attempt == 2 {
                        return Err(e.context(tr!("download.incomplete")));
                    }
                }
            }
        }
        from.store.checked(&from.key, Some(stamp))?;
        if resumed > 0 {
            job.resumed.fetch_add(resumed, Relaxed);
        }
        self.file.rewind()?;
        Ok(Box::new(MeteredLocal { file: self.file.try_clone()?, job: job.clone() }))
    }

    pub fn complete(self) {
        let _ = fs::remove_file(&self.checkpoint);
        let _ = fs::remove_file(&self.path);
    }
}

/// 落盘时仍然响应暂停和取消，不重复计算网络传输的字节数。
struct MeteredLocal {
    file: File,
    job: Job,
}
impl Read for MeteredLocal {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.job.check().map_err(io::Error::other)?;
        self.file.read(buf)
    }
}
