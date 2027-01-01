use crate::tr;
use anyhow::{Result, ensure};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::{fmt, path::Path, time::SystemTime};

pub const ZIP_PACKAGES: &[&str] =
    &["zip", "jar", "war", "ear", "aar", "apk", "aab", "whl", "egg", "pyz", "nupkg", "vsix"];
pub const OTHER_ARCHIVES: &[&str] =
    &["7z", "tar", "tgz", "tbz2", "txz", "gz", "xz", "bz2", "zst", "crate", "gem"];
pub const OBJECT_FILES: &[&str] = &["lib", "a", "rlib", "obj", "o"];
pub const VIDEO_FILES: &[&str] =
    &["mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "asf", "mpeg", "mpg", "flv", "m2ts"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Folders,
    FolderMerge,
    Sync,
    Text,
    Merge,
    Edit,
    Hex,
    Media,
    Image,
    Registry,
    Table,
    Version,
    Transfer,
}

impl Mode {
    pub const ALL: [Self; 12] = [
        Self::Folders,
        Self::FolderMerge,
        Self::Sync,
        Self::Text,
        Self::Merge,
        Self::Edit,
        Self::Hex,
        Self::Media,
        Self::Image,
        Self::Registry,
        Self::Table,
        Self::Version,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Folders => tr!("mode.folders"),
            Self::FolderMerge => tr!("mode.folder_merge"),
            Self::Sync => tr!("mode.sync"),
            Self::Text => tr!("mode.text"),
            Self::Merge => tr!("mode.merge"),
            Self::Edit => tr!("mode.edit"),
            Self::Hex => tr!("mode.hex"),
            Self::Media => tr!("mode.media"),
            Self::Image => tr!("mode.image"),
            Self::Registry => tr!("mode.registry"),
            Self::Table => tr!("mode.table"),
            Self::Version => tr!("mode.version"),
            Self::Transfer => tr!("mode.transfer"),
        }
    }

    pub fn folder(self) -> bool {
        matches!(self, Self::Folders | Self::Sync | Self::FolderMerge)
    }

    pub fn merge(self) -> bool {
        matches!(self, Self::Merge | Self::FolderMerge)
    }

    pub fn for_path(path: &str) -> Self {
        match extension(path).as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico" => Self::Image,
            "csv" | "tsv" | "xls" | "xlsx" | "xlsm" | "xlsb" | "ods" => Self::Table,
            "mp3" | "wav" | "ogg" | "flac" | "m4a" | "wma" | "aac" | "opus" | "mka" | "aiff" | "ape" => {
                Self::Media
            }
            ext if VIDEO_FILES.contains(&ext) => Self::Media,
            "exe" | "dll" | "sys" | "ocx" | "cpl" | "so" | "dylib" | "elf" => Self::Version,
            ext if OBJECT_FILES.contains(&ext) => Self::Version,
            ext if ZIP_PACKAGES.contains(&ext) || OTHER_ARCHIVES.contains(&ext) || ext == "bcsnap" => {
                Self::Folders
            }
            "reg" => Self::Registry,
            "bin" | "dat" | "db" | "sqlite" | "dex" | "pyc" => Self::Hex,
            _ => Self::Text,
        }
    }
}

pub fn extension(path: &str) -> String {
    Path::new(path).extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum Kind {
    File,
    Folder,
    Link,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct Stamp {
    pub kind: Kind,
    pub size: u64,
    pub modified: i64,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub tag: String,
    #[serde(default)]
    pub attributes: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub issue: Option<String>,
}

impl Stamp {
    pub fn new(kind: Kind, size: u64, modified: i64) -> Self {
        Self {
            kind,
            size: if kind == Kind::File { size } else { 0 },
            modified,
            tag: String::new(),
            attributes: 0,
            issue: None,
        }
    }

    pub fn unavailable(directory: bool, message: impl Into<String>) -> Self {
        let mut entry = Self::new(if directory { Kind::Folder } else { Kind::File }, 0, 0);
        entry.issue = Some(message.into());
        entry
    }

    pub fn dir() -> Self {
        Self::new(Kind::Folder, 0, 0)
    }
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Folder
    }
    pub fn file(&self) -> bool {
        self.kind == Kind::File && self.issue.is_none()
    }

    pub fn size_label(&self) -> String {
        if self.issue.is_some() {
            return tr!("status.read_failed").into();
        }
        match self.kind {
            Kind::File => format_size(self.size),
            Kind::Folder => tr!("common.folder").into(),
            Kind::Link => tr!("model.link").into(),
        }
    }

    pub fn matches(&self, current: &Self) -> bool {
        if self.issue.is_some()
            || current.issue.is_some()
            || self.kind != current.kind
            || self.size != current.size
        {
            return false;
        }
        if self.is_dir() {
            return true;
        }
        if !self.tag.is_empty() && !current.tag.is_empty() {
            return self.tag == current.tag;
        }
        self.modified == current.modified
    }
}

pub fn millis(time: SystemTime) -> i64 {
    DateTime::<chrono::Utc>::from(time).timestamp_millis()
}

pub fn format_time(ms: i64) -> String {
    if ms == 0 {
        return String::from("—");
    }
    DateTime::from_timestamp_millis(ms)
        .map(|v| v.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

pub fn format_size(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let mut f = n as f64;
    for u in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        f /= 1024.;
        if f < 1024. {
            return format!("{f:.1} {u}");
        }
    }
    format!("{n} B")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    #[default]
    Left,
    Right,
}

impl Side {
    pub const BOTH: [Self; 2] = [Self::Left, Self::Right];
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn label(self) -> &'static str {
        if self == Self::Left { tr!("side.left") } else { tr!("side.right") }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

pub fn combine(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.into()
    } else if name.is_empty() {
        dir.into()
    } else {
        format!("{dir}/{name}")
    }
}

pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |v| v.0)
}
pub fn leaf(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// 所有来源（含远端目录、压缩包和快照）共用同一套相对路径约束。
pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\', ':'])
            && !name.chars().any(char::is_control),
        tr!("model.unsafe_name", name)
    );
    #[cfg(windows)]
    {
        let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        if name.ends_with([' ', '.'])
            || name.contains(['<', '>', '"', '|', '?', '*'])
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.chars().count() == 4
                && stem.ends_with(|c: char| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
        {
            anyhow::bail!(tr!("model.windows_name", name));
        }
    }
    Ok(())
}

pub fn validate_key(key: &str) -> Result<()> {
    ensure!(key.len() <= 32768, tr!("model.path_too_long"));
    for name in key.split('/') {
        validate_name(name)?;
    }
    Ok(())
}

pub fn digest(data: impl AsRef<[u8]>) -> String {
    blake3::hash(data.as_ref()).to_hex().to_string()
}
