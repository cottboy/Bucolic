//! macOS 和 Linux 直接访问共享目录，无需管理员挂载，也不把密码交给命令行。
use super::{Backend, Listing, Reader, check_expected, cloud::runtime};
use crate::tr;
use crate::{
    config::Profile,
    job::Job,
    model::{Kind, Stamp, combine, digest, millis, parent, validate_key},
};
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use smb::{
    Client, Credentials, DirectoryOpenOptions, FileOpenOptions, MetadataOpenOptions, MetadataUpdate,
    Resource, Share, SharePath, ShareTarget,
};
use std::{
    io::{self, Read},
    path::PathBuf,
    time::SystemTime,
};

pub(super) fn address(raw: &str) -> Result<String> {
    let path = raw.replace('\\', "/");
    let path = path.strip_prefix("//").context(tr!("local.share_host_required"))?.trim_end_matches('/');
    validate_key(path)?;
    let (host, tail) = path.split_once('/').context(tr!("config.share_required"))?;
    ensure!(!host.contains(['@', '?', '#', '%', ' ']), tr!("smb.bad_host"));
    let mut url = url::Url::parse(&format!("smb://{host}"))?;
    url.path_segments_mut().map_err(|_| anyhow::anyhow!(tr!("smb.bad_address")))?.extend(tail.split('/'));
    Ok(url.into())
}

fn parts(raw: &str) -> Result<(String, String, String)> {
    let location = if raw.starts_with("smb://") { raw.to_owned() } else { address(raw)? };
    let url = url::Url::parse(&location)?;
    let host =
        percent_encoding::percent_decode_str(url.host_str().context(tr!("smb.no_host"))?).decode_utf8()?;
    let tail = percent_encoding::percent_decode_str(url.path()).decode_utf8()?;
    let tail = tail.trim_matches('/');
    validate_key(&host)?;
    ensure!(!host.contains(['/', '@', '?', '#']), tr!("smb.bad_host"));
    validate_key(tail)?;
    let (share, root) = tail.split_once('/').unwrap_or((tail, ""));
    ensure!(!share.eq_ignore_ascii_case("IPC$"), tr!("smb.disk_share"));
    Ok((host.into_owned(), share.to_owned(), root.to_owned()))
}

pub(super) fn identity(raw: &str) -> Result<PathBuf> {
    let (host, share, root) = parts(raw)?;
    Ok(PathBuf::from(digest(format!("smb://{host}/{share}").to_lowercase())).join(root))
}

pub(super) struct Smb {
    share: Share,
    root: String,
    _client: Client,
}

fn stamp(dir: bool, link: bool, len: u64, written: SystemTime, readonly: bool) -> Stamp {
    let kind = if link {
        Kind::Link
    } else if dir {
        Kind::Folder
    } else {
        Kind::File
    };
    let mut stamp = Stamp::new(kind, len, millis(written));
    stamp.attributes = u32::from(readonly);
    if let Ok(time) = written.duration_since(SystemTime::UNIX_EPOCH) {
        stamp.tag = time.as_nanos().to_string();
    }
    stamp
}

impl Smb {
    pub(super) fn connect(profile: &Profile) -> Result<Self> {
        let (host, name, root) = parts(&profile.address)?;
        let target = ShareTarget::new(host, name)?;
        let auth = Credentials::ntlm(&profile.user, profile.password());
        let client = Client::new();
        let share =
            runtime().block_on(client.connect_share(&target, auth)).context(tr!("smb.connect_failed"))?;
        Ok(Self { share, root, _client: client })
    }

    fn path(&self, key: &str) -> Result<SharePath> {
        let name = combine(&self.root, key);
        // 不沿父目录中的链接离开用户选定的共享位置。
        for (end, _) in name.match_indices('/') {
            ensure!(
                self.info(&SharePath::new(&name[..end])?)?.is_some_and(|s| s.is_dir()),
                tr!("apple.share_invalid")
            );
        }
        Ok(SharePath::new(if name.is_empty() { "." } else { &name })?)
    }

    fn info(&self, path: &SharePath) -> Result<Option<Stamp>> {
        let open = self.share.open_metadata(path, MetadataOpenOptions::default().with_background_cleanup());
        let resource = match runtime().block_on(open) {
            Ok(item) => item,
            // 只有“文件不存在”和“路径不存在”才表示缺失，权限或网络错误必须中止。
            Err(
                smb::Error::ReceivedErrorMessage(0xc0000034 | 0xc000003a, _)
                | smb::Error::UnexpectedMessageStatus(0xc0000034 | 0xc000003a),
            ) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let m = resource.opened_metadata()?;
        let dir = matches!(resource, Resource::Directory(_));
        match resource {
            Resource::File(f) => {
                runtime().block_on(f.close())?;
            }
            Resource::Directory(d) => {
                runtime().block_on(d.close())?;
            }
            Resource::Pipe(_) => bail!(tr!("smb.not_regular")),
        }
        Ok(Some(stamp(dir, m.is_reparse_point(), m.len(), m.written(), m.is_readonly())))
    }

    fn change(&self, key: &str, old: &Stamp, dest: Option<&str>) -> Result<()> {
        let path = self.path(key)?;
        let target = dest.map(|name| self.path(name)).transpose()?;
        check_expected(Some(old), self.info(&path)?.as_ref())?;
        if old.is_dir() {
            let options = DirectoryOpenOptions::open_existing().delete(true).with_background_cleanup();
            let dir = runtime().block_on(self.share.open_directory(&path, options))?;
            if let Some(to) = target {
                runtime().block_on(dir.rename(&to))?;
            } else {
                runtime().block_on(dir.delete())?;
            }
            runtime().block_on(dir.close())?;
        } else {
            let options = FileOpenOptions::open_existing().delete(true).with_background_cleanup();
            let file = runtime().block_on(self.share.open_file(&path, options))?;
            if let Some(to) = target {
                runtime().block_on(file.rename(&to))?;
            } else {
                runtime().block_on(file.delete())?;
            }
            runtime().block_on(file.close())?;
        }
        Ok(())
    }
}

struct Stream {
    file: smb::File,
    offset: u64,
    len: u64,
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.len.saturating_sub(self.offset).min(buf.len() as u64).min(256 * 1024) as usize;
        if len == 0 {
            return Ok(0);
        }
        let n = runtime()
            .block_on(self.file.read_at_into(self.offset, &mut buf[..len]))
            .map_err(io::Error::other)?;
        if n == 0 || n > len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, tr!("smb.length_changed")));
        }
        self.offset += n as u64;
        Ok(n)
    }
}

impl Backend for Smb {
    fn case_sensitive(&self) -> bool {
        false
    }
    fn list(&self, key: &str, job: Option<&Job>) -> Result<Listing> {
        let options = DirectoryOpenOptions::open_existing().with_background_cleanup();
        let dir = runtime().block_on(self.share.open_directory(&self.path(key)?, options))?;
        let mut items = dir.entries("*");
        let mut result = Listing::new();
        while let Some(item) = runtime().block_on(items.next()) {
            if let Some(job) = job {
                job.inspect_entry()?;
            }
            let entry = item?;
            let info = stamp(
                entry.is_directory(),
                entry.is_reparse_point(),
                entry.len(),
                entry.written(),
                entry.is_readonly(),
            );
            ensure!(result.insert(entry.name().into(), info).is_none(), tr!("smb.duplicate_name"));
        }
        drop(items);
        runtime().block_on(dir.close())?;
        Ok(result)
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        self.info(&self.path(key)?)
    }

    fn read(&self, key: &str) -> Result<Reader> {
        let options = FileOpenOptions::open_existing().with_background_cleanup();
        let file = runtime().block_on(self.share.open_file(&self.path(key)?, options))?;
        let m = file.opened_metadata();
        ensure!(!m.is_reparse_point(), tr!("smb.link_skipped"));
        Ok(Box::new(Stream { file, offset: 0, len: m.len() }))
    }

    fn write(&self, key: &str, mut data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        let dest = self.path(key)?;
        let temp = self.path(&combine(parent(key), &format!(".bucolic-{}.part", uuid::Uuid::new_v4())))?;
        let options = FileOpenOptions::create_new().with_background_cleanup();
        let file = runtime().block_on(self.share.open_file(&temp, options))?;
        let send = (|| -> Result<()> {
            let mut buf = vec![0; 256 * 1024];
            let mut offset = 0;
            while offset < source.size {
                let n = (source.size - offset).min(buf.len() as u64) as usize;
                data.read_exact(&mut buf[..n])?;
                runtime().block_on(file.write_all_at(offset, bytes::Bytes::copy_from_slice(&buf[..n])))?;
                offset += n as u64;
            }
            ensure!(data.read(&mut [0])? == 0, tr!("apple.source_changed"));
            runtime().block_on(file.flush())?;
            if source.modified != 0 {
                let time =
                    chrono::DateTime::from_timestamp_millis(source.modified).context(tr!("smb.bad_time"))?;
                runtime().block_on(
                    file.set_metadata(MetadataUpdate { written: Some(time.into()), ..Default::default() }),
                )?;
            }
            check_expected(expected, self.info(&dest)?.as_ref())?;
            Ok(())
        })();
        if let Err(e) = send {
            let _ = runtime().block_on(file.delete());
            return Err(e);
        }
        // 改名请求发出后若连接断开，不能按句柄删除可能已经就位的文件。
        runtime()
            .block_on(if expected.is_some() { file.rename_replace(&dest) } else { file.rename(&dest) })
            .with_context(|| tr!("smb.write_unconfirmed", temp.as_str()))?;
        runtime().block_on(file.close())?;
        Ok(())
    }

    fn mkdir(&self, key: &str) -> Result<()> {
        let dir = runtime()
            .block_on(self.share.open_directory(&self.path(key)?, DirectoryOpenOptions::create_new()))?;
        runtime().block_on(dir.close())?;
        Ok(())
    }

    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        self.change(key, old, None)
    }
    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        self.change(key, old, Some(dest))
    }
}
