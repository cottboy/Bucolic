use super::{Backend, Listing, Reader, check_expected};
use crate::model::{Kind, Stamp, millis};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, Metadata},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub struct Local {
    root: PathBuf,
    case_sensitive: bool,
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
        // 在后台打开目录时只查询一次磁盘规则，写入预览和占用检查使用同一结果。
        #[cfg(target_os = "macos")]
        let case_sensitive = {
            use std::{ffi::CString, os::unix::ffi::OsStrExt};
            let path = CString::new(root.as_os_str().as_bytes())?;
            // 此处路径为以零结尾的有效字符串，在系统调用返回前保持存活。
            unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) > 0 }
        };
        #[cfg(target_os = "linux")]
        let case_sensitive = {
            // FAT、exFAT、NTFS 和 SMB 默认按不区分大小写的规则保护写入目标。
            let kind = rustix::fs::statfs(&root)?.f_type as u32;
            !matches!(kind, 0x4d44 | 0x2011_bab0 | 0x5346_544e | 0xff53_4d42 | 0xfe53_4d42)
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let case_sensitive = !cfg!(windows);
        Ok(Self { root, case_sensitive })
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

    fn open_file(&self, key: &str) -> Result<File> {
        let path = self.path(key)?;
        ensure!(stamp(fs::symlink_metadata(&path)?).file(), "不能读取链接或目录");
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        ensure!(stamp(file.metadata()?).file(), "文件类型发生了变化，已停止读取");
        Ok(file)
    }
}

impl Backend for Local {
    fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }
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
        Ok(Box::new(self.open_file(key)?))
    }

    fn read_from(&self, key: &str, offset: u64, expected: &Stamp) -> Result<(Reader, u64)> {
        use std::io::{Seek, SeekFrom};
        check_expected(Some(expected), self.stat(key)?.as_ref())?;
        let mut file = self.open_file(key)?;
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
            let permissions = fs::symlink_metadata(&dest)?.permissions();
            ensure!(!permissions.readonly(), "文件为只读，不能覆盖");
            #[cfg(unix)]
            let permissions = {
                use std::os::unix::fs::PermissionsExt;
                // 只延续普通读写和执行权限，新内容不能继承特殊身份权限。
                fs::Permissions::from_mode(permissions.mode() & 0o777)
            };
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

    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        check_expected(Some(old), self.stat(key)?.as_ref())?;
        let (from, to) = (self.path(key)?, self.path(dest)?);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        fs::rename(from, to)?;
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
pub fn smb_root(profile: &crate::config::Profile) -> Result<PathBuf> {
    use crate::model::validate_key;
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
            anyhow::bail!("共享路径内含有链接或文件");
        }
    }
    Ok(root)
}
