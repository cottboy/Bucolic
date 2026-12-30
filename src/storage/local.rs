use super::{Backend, Listing, Reader, check_expected};
use crate::{
    config::Profile,
    model::{Kind, Stamp, millis, validate_key},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, Metadata},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub struct Local {
    root: PathBuf,
}

fn stamp(meta: Metadata) -> Stamp {
    #[cfg(windows)]
    let attrs = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes()
    };
    #[cfg(not(windows))]
    let attrs = u32::from(meta.permissions().readonly());
    let kind = if meta.is_symlink() || attrs & 0x400 != 0 {
        Kind::Link
    } else if meta.is_dir() {
        Kind::Folder
    } else if meta.is_file() {
        Kind::File
    } else {
        Kind::Link
    };
    let mut info = Stamp::new(kind, meta.len(), meta.modified().map(millis).unwrap_or_default());
    if let Ok(time) = meta.modified()
        && let Ok(delta) = time.duration_since(UNIX_EPOCH)
    {
        info.tag = delta.as_nanos().to_string();
    }
    info.attributes = attrs;
    info
}

impl Local {
    pub fn new(root: &Path) -> Result<Self> {
        let root = fs::canonicalize(root)?;
        ensure!(root.is_dir(), "该位置不是文件夹");
        Ok(Self { root })
    }

    fn path(&self, key: &str) -> Result<PathBuf> {
        if key.is_empty() {
            return Ok(self.root.clone());
        }
        let mut path = self.root.clone();
        let mut parts = key.split('/').peekable();
        while let Some(name) = parts.next() {
            path.push(name);
            if parts.peek().is_some() {
                match fs::symlink_metadata(&path) {
                    Ok(m) => ensure!(stamp(m).is_dir(), "路径中包含链接或非目录项，已停止访问"),
                    Err(e) if e.kind() == ErrorKind::NotFound => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(self.root.join(key))
    }
}

impl Backend for Local {
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        let path = self.path(key)?;
        ensure!(stamp(fs::symlink_metadata(&path)?).is_dir(), "已跳过目录链接");
        let mut out = Listing::new();
        for (i, item) in fs::read_dir(&path)?.enumerate() {
            if let Some(job) = job {
                job.inspect_entry()?;
            }
            let item = match item {
                Ok(item) => item,
                Err(e) => {
                    out.insert(
                        format!("无法读取的项目 #{}", i + 1),
                        Stamp::unavailable(false, e.to_string()),
                    );
                    continue;
                }
            };
            let name = item.file_name();
            let (name, info) = match name.into_string() {
                Ok(name) => {
                    let info = item.metadata().map(stamp).unwrap_or_else(|e| {
                        Stamp::unavailable(item.file_type().is_ok_and(|v| v.is_dir()), e.to_string())
                    });
                    (name, info)
                }
                Err(name) => {
                    (name.to_string_lossy().into_owned(), Stamp::unavailable(false, "无法识别文件名"))
                }
            };
            out.insert(name, info);
        }
        Ok(out)
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        match fs::symlink_metadata(self.path(key)?) {
            Ok(m) => Ok(Some(stamp(m))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn read(&self, key: &str) -> Result<Reader> {
        let path = self.path(key)?;
        ensure!(stamp(fs::symlink_metadata(&path)?).file(), "不能读取链接或目录");
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0);
        }
        let file = options.open(&path)?;
        ensure!(stamp(file.metadata()?).file(), "文件类型发生了变化，已停止读取");
        Ok(Box::new(file))
    }

    fn read_from(&self, key: &str, offset: u64, expected: &Stamp) -> Result<(Reader, u64)> {
        use std::io::{Seek, SeekFrom};
        check_expected(Some(expected), self.stat(key)?.as_ref())?;
        let mut file = File::open(self.path(key)?)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok((Box::new(file), offset))
    }

    fn write(&self, key: &str, mut data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        let dest = self.path(key)?;
        let dir = dest.parent().context("找不到上级目录")?;
        let mut f = tempfile::Builder::new().prefix(".bucolic-").tempfile_in(dir)?;
        let copied = io::copy(&mut data, &mut f)?;
        ensure!(copied == source.size, "读取长度变化，原文件未被覆盖");
        f.flush()?;
        if source.modified != 0 {
            let timestamp =
                chrono::DateTime::from_timestamp_millis(source.modified).context("文件时间无法识别")?;
            f.as_file().set_modified(timestamp.into())?;
        }
        if let Some(_old) = expected {
            let permissions = fs::metadata(&dest)?.permissions();
            ensure!(!permissions.readonly(), "文件为只读，不能覆盖");
            f.as_file().set_permissions(permissions)?;
        }
        f.as_file().sync_all()?;
        check_expected(expected, self.stat(key)?.as_ref())?;
        if expected.is_some() {
            f.persist(&dest)?;
        } else {
            f.persist_noclobber(&dest)?;
        }
        Ok(())
    }

    fn mkdir(&self, key: &str) -> Result<()> {
        if let Err(e) = fs::create_dir(self.path(key)?)
            && (e.kind() != ErrorKind::AlreadyExists || !self.stat(key)?.is_some_and(|s| s.is_dir()))
        {
            return Err(e.into());
        }
        Ok(())
    }

    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        check_expected(Some(old), self.stat(key)?.as_ref())?;
        let path = self.path(key)?;
        if old.is_dir() {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn rename(&self, key: &str, dest: &str, _: &Stamp) -> Result<()> {
        fs::rename(self.path(key)?, self.path(dest)?)?;
        Ok(())
    }
}

#[cfg(windows)]
pub fn is_network(path: &Path) -> bool {
    use std::{
        os::windows::ffi::OsStrExt,
        path::{Component, Prefix},
    };
    use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};
    let Some(Component::Prefix(p)) = path.components().next() else { return false };
    if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)) {
        return true;
    }
    let mut drive: Vec<_> = p.as_os_str().encode_wide().collect();
    drive.extend([b'\\' as u16, 0]);
    // 传入以反斜杠结尾、以零终止的卷路径。
    unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) == 4 }
}

#[cfg(not(windows))]
pub fn is_network(_: &Path) -> bool {
    false
}

#[cfg(windows)]
pub fn smb_root(profile: &Profile) -> Result<PathBuf> {
    use windows::{
        Win32::NetworkManagement::WNet::*,
        core::{PCWSTR, PWSTR},
    };
    let path = if profile.address.starts_with("smb://") {
        let u = url::Url::parse(&profile.address)?;
        ensure!(
            u.username().is_empty()
                && u.password().is_none()
                && u.port().is_none()
                && u.query().is_none()
                && u.fragment().is_none(),
            "请单独填写账号和密码，SMB 地址只填写主机和共享路径"
        );
        let host = u.host_str().context("请填写共享主机")?;
        let decoded = percent_encoding::percent_decode_str(u.path()).decode_utf8()?;
        format!(r"\\{host}{}", decoded.replace('/', r"\"))
    } else {
        profile.address.replace('/', r"\")
    };
    let raw = path.strip_prefix(r"\\").context(r"共享路径应为 \\主机\共享名")?.trim_end_matches('\\');
    let full = raw.replace('\\', "/");
    validate_key(&full)?;
    let mut pieces = raw.split('\\');
    let host = pieces.next().context("缺少主机名")?;
    let share = pieces.next().context("缺少共享名")?;
    if !profile.user.is_empty() {
        let mut unc: Vec<u16> = format!("\\\\{host}\\{share}\0").encode_utf16().collect();
        let user: Vec<u16> = format!("{}\0", profile.user).encode_utf16().collect();
        let password: Vec<u16> = format!("{}\0", profile.password()).encode_utf16().collect();
        let resource = NETRESOURCEW {
            dwType: RESOURCETYPE_DISK,
            lpRemoteName: PWSTR(unc.as_mut_ptr()),
            ..Default::default()
        };
        // 仅为当前登录会话建立连接，不覆盖盘符，也不移除用户已有连接。
        unsafe {
            WNetAddConnection2W(
                &resource,
                PCWSTR(password.as_ptr()),
                PCWSTR(user.as_ptr()),
                CONNECT_TEMPORARY,
            )
            .ok()?;
        }
    }
    let base = PathBuf::from(format!(r"\\{host}\{share}"));
    let mut root = base;
    for part in pieces {
        root.push(part);
        if !stamp(fs::symlink_metadata(&root)?).is_dir() {
            bail!("共享路径内含有链接或文件");
        }
    }
    Ok(root)
}

#[cfg(not(windows))]
pub fn smb_root(_: &Profile) -> Result<PathBuf> {
    bail!("请先挂载 SMB 共享，然后选择挂载目录")
}
