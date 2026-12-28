use crate::model::{Mode, digest, validate_key, validate_name};
use anyhow::{Context, Result, bail, ensure};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, Eq, PartialEq, Hash)]
pub enum Protocol {
    #[default]
    WebDav,
    Ftp,
    Ftps,
    Sftp,
    S3,
    Smb,
    Azure,
    Dropbox,
    OneDrive,
    GoogleDrive,
}

impl Protocol {
    pub const ALL: [Self; 10] = [
        Self::WebDav,
        Self::Ftp,
        Self::Ftps,
        Self::Sftp,
        Self::S3,
        Self::Smb,
        Self::Azure,
        Self::Dropbox,
        Self::OneDrive,
        Self::GoogleDrive,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::WebDav => "WebDAV",
            Self::Ftp => "FTP",
            Self::Ftps => "FTPS",
            Self::Sftp => "SFTP",
            Self::S3 => "S3",
            Self::Smb => "SMB",
            Self::Azure => "Azure Blob",
            Self::Dropbox => "Dropbox",
            Self::OneDrive => "OneDrive",
            Self::GoogleDrive => "Google Drive",
        }
    }
    pub fn example(self) -> &'static str {
        match self {
            Self::WebDav => "https://cloud.example.com/dav/",
            Self::Ftp => "ftp://files.example.com:21/目录",
            Self::Ftps => "ftps://files.example.com:21/目录",
            Self::Sftp => "sftp://files.example.com:22/目录",
            Self::S3 => "https://s3.us-east-1.amazonaws.com",
            Self::Smb => r"\\服务器\共享名\目录",
            Self::Azure => "https://账户名.blob.core.windows.net",
            _ => "/",
        }
    }
    pub fn drive(self) -> bool {
        matches!(self, Self::Dropbox | Self::OneDrive | Self::GoogleDrive)
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub protocol: Protocol,
    pub address: String,
    pub user: String,
    pub bucket: String,
    pub region: String,
    pub private_key: String,
    pub remember: bool,
    pub trust_first: bool,
    #[serde(skip)]
    pub password: String,
}

impl Profile {
    pub fn check(&self) -> Result<()> {
        validate_name(&self.name)?;
        ensure!(!self.name.starts_with('@') && self.name.len() <= 120, "请填写简短的连接名称，不要以 @ 开头");
        ensure!(!self.address.is_empty(), "请填写服务器地址");
        for field in
            [&self.address, &self.user, &self.bucket, &self.region, &self.private_key, &self.password]
        {
            ensure!(!field.chars().any(char::is_control), "连接信息中不能含有换行或控制字符");
        }
        if self.protocol.drive() {
            ensure!(self.address.starts_with('/'), "请填写网盘内的目录，例如 /照片");
            if self.address != "/" {
                validate_key(self.address.trim_matches('/'))?;
            }
        } else if self.protocol == Protocol::Smb {
            if self.address.starts_with("smb://") {
                let u = url::Url::parse(&self.address)?;
                ensure!(
                    u.has_host()
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.port().is_none()
                        && u.query().is_none()
                        && u.fragment().is_none(),
                    "SMB 地址只填写主机和共享路径，账号密码请分开填写"
                );
                validate_key(
                    percent_encoding::percent_decode_str(u.path()).decode_utf8()?.trim_matches('/'),
                )?;
            } else {
                let path = self.address.replace('\\', "/");
                let raw =
                    path.strip_prefix("//").context(r"网络共享请填写 \\主机\共享名")?.trim_end_matches('/');
                ensure!(raw.contains('/'), "请填写共享名");
                validate_key(raw)?;
            }
        } else {
            let url = url::Url::parse(&self.address).context("地址格式不正确，请填写完整地址")?;
            ensure!(
                url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "地址中不能带账号、密码或查询参数，请分开填写"
            );
            let valid = match self.protocol {
                Protocol::Sftp => url.scheme() == "sftp",
                Protocol::Ftp => url.scheme() == "ftp",
                Protocol::Ftps => url.scheme() == "ftps",
                _ => matches!(url.scheme(), "https" | "http"),
            };
            ensure!(valid, "请按示例填写地址，例如 {}", self.protocol.example());
        }
        if matches!(self.protocol, Protocol::S3 | Protocol::Azure) {
            ensure!(!self.bucket.is_empty() && !self.bucket.contains(['/', '\\']), "请填写存储桶或容器名");
        }
        if self.protocol == Protocol::Sftp {
            ensure!(!self.user.is_empty(), "请填写 SFTP 用户名");
            ensure!(self.private_key.is_empty() || self.password.is_empty(), "密码和密钥文件请选择其中一种");
        }
        Ok(())
    }

    pub fn id(&self) -> String {
        digest(
            serde_json::to_vec(&(
                &self.name,
                self.protocol,
                &self.address,
                &self.user,
                &self.bucket,
                &self.region,
                &self.private_key,
            ))
            .unwrap_or_default(),
        )
    }

    pub fn location(&self) -> String {
        format!("@{}", self.name)
    }

    pub fn store_password(&self) -> Result<()> {
        if self.remember && !self.password.is_empty() {
            vault::save(&self.id(), &self.password)
        } else {
            self.forget_password()
        }
    }

    pub fn forget_password(&self) -> Result<()> {
        vault::forget(&self.id())
    }

    pub fn with_password(mut self) -> Result<Self> {
        if self.password.is_empty() {
            if self.remember {
                self.password = vault::load(&self.id())?;
            } else if let Ok(secret) =
                std::env::var(format!("BUCOLIC_SECRET_{}", self.id()[..12].to_uppercase()))
            {
                self.password = secret;
            }
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum CompareBy {
    #[default]
    Smart,
    Quick,
    Size,
    Content,
    Text,
}
impl CompareBy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Smart => "智能比较",
            Self::Quick => "大小和时间",
            Self::Size => "仅大小",
            Self::Content => "逐字节核对",
            Self::Text => "文本规则",
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextRules {
    pub whitespace: bool,
    pub case: bool,
    pub comments: bool,
    pub blank: bool,
    pub line_endings: bool,
    pub pattern: String,
    pub pretty: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub compare: CompareBy,
    pub recursive: bool,
    pub match_case: bool,
    pub time_slop: u64,
    pub attributes: bool,
    pub include: String,
    pub pairing: [String; 2],
    pub exclude: String,
    pub min_size: u64,
    pub max_size: u64,
    pub since: String,
    pub until: String,
    pub skip_hidden: bool,
    pub text: TextRules,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            compare: CompareBy::Smart,
            recursive: true,
            match_case: !cfg!(windows),
            time_slop: 2,
            attributes: false,
            pairing: Default::default(),
            include: String::new(),
            exclude: String::new(),
            min_size: 0,
            max_size: 0,
            since: String::new(),
            until: String::new(),
            skip_hidden: false,
            text: TextRules::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub title: String,
    pub mode: Mode,
    pub paths: [String; 2],
    pub base: String,
    pub output: String,
    pub options: Options,
}

impl Session {
    pub fn single_side(&self) -> Option<crate::model::Side> {
        let [l, r] = self.paths.each_ref().map(|s| !s.is_empty());
        match (l, r) {
            (true, false) => Some(crate::model::Side::Left),
            (false, true) => Some(crate::model::Side::Right),
            _ => None,
        }
    }
    pub fn same_setup(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.paths == other.paths
            && self.base == other.base
            && self.output == other.output
            && self.options == other.options
    }
    pub fn label(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        let names: Vec<_> = self
            .paths
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| crate::model::leaf(p.trim_end_matches(['/', '\\'])))
            .collect();
        if names.is_empty() { self.mode.label().into() } else { names.join(" ↔ ") }
    }
    pub fn safe_to_save(&self) -> bool {
        self.paths.iter().chain([&self.base, &self.output]).all(|s| {
            if !s.contains("://") {
                return true;
            }
            url::Url::parse(s).is_ok_and(|u| {
                u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
            })
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub profiles: Vec<Profile>,
    pub recent: Vec<Session>,
    pub favorites: Vec<Session>,
    pub workspace: Vec<Session>,
    pub restore: bool,
    pub dark: bool,
    pub font_size: u16,
    pub workers: usize,
    pub cache_seconds: u64,
    pub backup: bool,
    pub resume: bool,
    pub verify: bool,
    pub disk_cache: bool,
    pub default_options: Options,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            profiles: vec![],
            recent: vec![],
            favorites: vec![],
            workspace: vec![],
            restore: false,
            dark: false,
            font_size: 14,
            workers: 8,
            cache_seconds: 120,
            backup: true,
            resume: true,
            verify: false,
            disk_cache: true,
            default_options: Options::default(),
        }
    }
}

pub fn app_dir() -> Result<PathBuf> {
    let path = ProjectDirs::from("", "", "Bucolic").context("找不到用户文件夹")?.data_local_dir().to_owned();
    fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn atomic_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("文件路径不完整")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

impl Settings {
    pub const FONT_RANGE: std::ops::RangeInclusive<u16> = 8..=23;

    const LIMIT: u64 = 8 * 1024 * 1024;

    fn read_file(path: &Path) -> Result<Vec<u8>> {
        ensure!(fs::symlink_metadata(path)?.is_file(), "设置文件位置不能是链接或文件夹");
        let mut data = vec![];
        fs::File::open(path)?.take(Self::LIMIT + 1).read_to_end(&mut data)?;
        ensure!(data.len() as u64 <= Self::LIMIT, "设置文件超过 8 MB，原文件已保留");
        Ok(data)
    }

    pub fn load() -> Result<Self> {
        let path = app_dir()?.join("settings.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let data = Self::read_file(&path)?;
        let mut settings: Self = serde_json::from_slice(&data).context("设置文件读取失败")?;
        settings.workers = settings.workers.clamp(1, 32);
        settings.cache_seconds = settings.cache_seconds.min(86400);
        settings.font_size = settings.font_size.clamp(*Self::FONT_RANGE.start(), *Self::FONT_RANGE.end());
        Ok(settings)
    }

    pub fn save(&self) -> Result<()> {
        if self.favorites.iter().chain(&self.recent).chain(&self.workspace).any(|v| !v.safe_to_save()) {
            bail!("不能保存带有密码或查询参数的地址");
        }
        for p in &self.profiles {
            p.check()?;
        }
        let path = app_dir()?.join("settings.json");
        let encoded = serde_json::to_vec_pretty(self)?;
        ensure!(encoded.len() as u64 <= Self::LIMIT, "设置内容超过 8 MB，请减少收藏或清理历史记录");
        if path.try_exists()? {
            let old = Self::read_file(&path)?;
            if old == encoded {
                return Ok(());
            }
            // 无法读取旧配置时，先保留原始数据，避免退出时用默认值抹去已有设置。
            if serde_json::from_slice::<Self>(&old).is_err() {
                let backup =
                    path.with_file_name(format!("settings-unreadable-{}.json", uuid::Uuid::new_v4()));
                atomic_file(&backup, &old)?;
            }
        }
        atomic_file(&path, &encoded)
    }

    pub fn record(&mut self, session: &Session) {
        if !session.safe_to_save() || session.paths.iter().all(String::is_empty) {
            return;
        }
        self.recent.retain(|s| s.mode != session.mode || s.paths != session.paths || s.base != session.base);
        self.recent.insert(0, session.clone());
        self.recent.truncate(30);
    }
}

#[cfg(windows)]
mod vault {
    use anyhow::{Result, ensure};
    use windows::{
        Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*},
        core::{PCWSTR, PWSTR},
    };

    fn name(id: &str) -> Vec<u16> {
        format!("Bucolic/{id}\0").encode_utf16().collect()
    }

    pub fn save(id: &str, value: &str) -> Result<()> {
        let mut key = name(id);
        ensure!(value.len() <= 2560, "密码太长，无法存入 Windows 凭据管理器");
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(key.as_mut_ptr()),
            CredentialBlobSize: value.len() as u32,
            CredentialBlob: value.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // 凭据管理器在返回前拷贝请求，指针指向本次调用期间有效的字符串。
        unsafe {
            CredWriteW(&entry, 0)?;
        }
        Ok(())
    }

    pub fn load(id: &str) -> Result<String> {
        let key = name(id);
        let mut ptr = std::ptr::null_mut();
        // 系统分配的凭据只在释放前读取，复制到进程内后立即释放。
        unsafe {
            CredReadW(PCWSTR(key.as_ptr()), CRED_TYPE_GENERIC, None, &mut ptr)?;
            let data = if (*ptr).CredentialBlobSize == 0 {
                vec![]
            } else {
                std::slice::from_raw_parts((*ptr).CredentialBlob, (*ptr).CredentialBlobSize as usize).to_vec()
            };
            CredFree(ptr.cast());
            Ok(String::from_utf8(data)?)
        }
    }

    pub fn forget(id: &str) -> Result<()> {
        let key = name(id);
        // 只处理当前连接的凭据，不遍历系统内其他账号。
        if let Err(e) = unsafe { CredDeleteW(PCWSTR(key.as_ptr()), CRED_TYPE_GENERIC, None) }
            && e.code() != ERROR_NOT_FOUND.to_hresult()
        {
            return Err(e.into());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod vault {
    use anyhow::{Result, bail};
    pub fn save(_: &str, _: &str) -> Result<()> {
        bail!("当前系统只支持在本次使用中记住密码")
    }
    pub fn load(_: &str) -> Result<String> {
        bail!("请重新填写密码")
    }
    pub fn forget(_: &str) -> Result<()> {
        Ok(())
    }
}
