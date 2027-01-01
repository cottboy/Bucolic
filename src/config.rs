use crate::tr;
use crate::{
    i18n::Language,
    model::{Mode, digest, validate_key, validate_name},
};
use anyhow::{Context, Result, bail, ensure};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, Eq, PartialEq, Hash)]
pub enum Protocol {
    #[default]
    WebDav,
    Ftps,
    Sftp,
    S3,
    Smb,
}

impl Protocol {
    pub const ALL: [Self; 5] = [Self::WebDav, Self::Ftps, Self::Sftp, Self::S3, Self::Smb];
    pub fn name(self) -> &'static str {
        match self {
            Self::WebDav => "WebDAV",
            Self::Ftps => "FTPS",
            Self::Sftp => "SFTP",
            Self::S3 => "S3",
            Self::Smb => "SMB",
        }
    }
    pub fn example(self) -> &'static str {
        match self {
            Self::WebDav => "https://cloud.example.com/dav/",
            Self::Ftps => tr!("config.example_ftps"),
            Self::Sftp => tr!("config.example_sftp"),
            Self::S3 => "https://s3.us-east-1.amazonaws.com",
            Self::Smb => tr!("config.example_smb"),
        }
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
    pub trust_first: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub password: String,
    // 未勾选记住的密码只在本次运行中使用，保存任何设置时都不会写入文件。
    #[serde(skip)]
    pub session_password: String,
}

impl Profile {
    pub fn check(&self) -> Result<()> {
        validate_name(&self.name)?;
        ensure!(!self.name.starts_with('@') && self.name.len() <= 120, tr!("config.name_rule"));
        ensure!(!self.address.is_empty(), tr!("config.address_required"));
        for field in
            [&self.address, &self.user, &self.bucket, &self.region, &self.private_key, self.password()]
        {
            ensure!(!field.chars().any(char::is_control), tr!("config.no_control_chars"));
        }
        if self.protocol == Protocol::Smb {
            if self.address.starts_with("smb://") {
                let u = url::Url::parse(&self.address)?;
                ensure!(
                    u.has_host()
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.port().is_none()
                        && u.query().is_none()
                        && u.fragment().is_none(),
                    tr!("config.smb_host_only")
                );
                validate_key(
                    percent_encoding::percent_decode_str(u.path()).decode_utf8()?.trim_matches('/'),
                )?;
            } else {
                let path = self.address.replace('\\', "/");
                let raw = path.strip_prefix("//").context(tr!("config.smb_format"))?.trim_end_matches('/');
                ensure!(raw.contains('/'), tr!("config.share_required"));
                validate_key(raw)?;
            }
        } else {
            let url = url::Url::parse(&self.address).context(tr!("config.bad_address"))?;
            ensure!(
                url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                tr!("config.address_credentials")
            );
            let valid = match self.protocol {
                Protocol::Sftp => url.scheme() == "sftp",
                Protocol::Ftps => url.scheme() == "ftps",
                _ => matches!(url.scheme(), "https" | "http"),
            };
            ensure!(valid, tr!("config.address_example", self.protocol.example()));
        }
        if self.protocol == Protocol::S3 {
            ensure!(
                !self.bucket.is_empty() && !self.bucket.contains(['/', '\\']),
                tr!("config.bucket_required")
            );
        }
        if self.protocol == Protocol::Sftp {
            ensure!(!self.user.is_empty(), tr!("config.sftp_user_required"));
            ensure!(self.private_key.is_empty() || self.password().is_empty(), tr!("config.one_auth_method"));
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

    pub fn password(&self) -> &str {
        if self.password.is_empty() { &self.session_password } else { &self.password }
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
            Self::Smart => tr!("compare_by.smart"),
            Self::Quick => tr!("compare_by.quick"),
            Self::Size => tr!("compare_by.size"),
            Self::Content => tr!("compare_by.content"),
            Self::Text => tr!("compare_by.text"),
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
            match_case: !cfg!(any(windows, target_os = "macos")),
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
    pub language: Language,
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
            backup: false,
            resume: true,
            verify: false,
            disk_cache: true,
            language: Language::System,
            default_options: Options::default(),
        }
    }
}

pub fn app_dir() -> Result<PathBuf> {
    let path = ProjectDirs::from("", "", "Bucolic")
        .context(tr!("config.user_dir_missing"))?
        .data_local_dir()
        .to_owned();
    fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn atomic_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context(tr!("config.incomplete_path"))?;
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
        ensure!(fs::symlink_metadata(path)?.is_file(), tr!("config.not_plain_file"));
        let mut data = vec![];
        fs::File::open(path)?.take(Self::LIMIT + 1).read_to_end(&mut data)?;
        ensure!(data.len() as u64 <= Self::LIMIT, tr!("config.file_too_large"));
        Ok(data)
    }

    pub fn load() -> Result<Self> {
        let path = app_dir()?.join("settings.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let data = Self::read_file(&path)?;
        let mut settings: Self = serde_json::from_slice(&data).context(tr!("config.read_failed"))?;
        settings.workers = settings.workers.clamp(1, 32);
        settings.cache_seconds = settings.cache_seconds.min(86400);
        settings.font_size = settings.font_size.clamp(*Self::FONT_RANGE.start(), *Self::FONT_RANGE.end());
        Ok(settings)
    }

    pub fn save(&self) -> Result<()> {
        self.save_request()()
    }

    /// 按界面发起的顺序保存，避免较晚完成的旧任务覆盖新设置或清空后的历史。
    pub fn save_request(&self) -> impl FnOnce() -> Result<()> + Send + 'static {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        static SAVED: Mutex<u64> = Mutex::new(0);
        let order = NEXT.fetch_add(1, Ordering::Relaxed);
        let settings = self.clone();
        move || {
            let mut saved = SAVED.lock().unwrap();
            if order > *saved {
                settings.write_settings()?;
                *saved = order;
            }
            Ok(())
        }
    }

    fn write_settings(&self) -> Result<()> {
        if self.favorites.iter().chain(&self.recent).chain(&self.workspace).any(|v| !v.safe_to_save()) {
            bail!(tr!("config.unsafe_address"));
        }
        for p in &self.profiles {
            p.check()?;
        }
        let path = app_dir()?.join("settings.json");
        let encoded = serde_json::to_vec_pretty(self)?;
        ensure!(encoded.len() as u64 <= Self::LIMIT, tr!("config.too_large"));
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
