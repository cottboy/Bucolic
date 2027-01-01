use crate::tr;
use crate::{
    model::{Mode, OBJECT_FILES, Stamp, digest, extension, format_size, format_time},
    text::decode,
};
use anyhow::{Context, Result, bail, ensure};
use lofty::{
    file::{AudioFile, TaggedFileExt},
    probe::Probe,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Cursor,
};

pub type Properties = BTreeMap<String, String>;

pub fn supports_csharp(rows: &[Property], single: Option<crate::model::Side>) -> bool {
    let Ok(index) = rows.binary_search_by_key(&tr!("info.runtime"), |row| row.key.as_str()) else {
        return false;
    };
    rows[index]
        .values
        .iter()
        .enumerate()
        .all(|(i, v)| single.is_some_and(|s| s.index() != i) || v.as_deref() == Some(".NET"))
}

#[derive(Clone, Debug)]
pub struct Property {
    pub key: String,
    pub values: [Option<String>; 2],
}

impl Property {
    pub fn different(&self) -> bool {
        self.values[0] != self.values[1]
    }
}

pub fn align(mut data: [Properties; 2]) -> Vec<Property> {
    let keys: BTreeSet<_> = data.iter().flat_map(|v| v.keys().cloned()).collect();
    keys.into_iter()
        .map(|key| Property { values: [data[0].remove(&key), data[1].remove(&key)], key })
        .collect()
}

pub fn properties(mode: Mode, path: &str, bytes: &[u8], stamp: &Stamp) -> Result<Properties> {
    if mode == Mode::Registry {
        return reg_file(&decode(bytes)?.0);
    }
    let mut p = Properties::new();
    p.insert(tr!("info.file_size").into(), tr!("info.size_bytes", format_size(stamp.size), stamp.size));
    p.insert(tr!("info.fingerprint").into(), digest(bytes));
    if OBJECT_FILES.contains(&extension(path).as_str()) {
        super::library::describe(bytes, &mut p)?;
    } else {
        p.insert(tr!("common.modified").into(), format_time(stamp.modified));
        version(bytes, &mut p)?;
    }
    Ok(p)
}

fn media(bytes: &[u8], p: &mut Properties) -> Result<()> {
    let f =
        Probe::new(Cursor::new(bytes)).guess_file_type()?.read().context(tr!("info.unsupported_media"))?;
    let props = f.properties();
    p.insert(tr!("info.media_format").into(), format!("{:?}", f.file_type()));
    let ms = props.duration().as_millis();
    p.insert(
        tr!("info.duration").into(),
        format!("{:02}:{:02}:{:02}.{:03}", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000),
    );
    if let Some(v) = props.overall_bitrate() {
        p.insert(tr!("info.overall_bitrate").into(), format!("{v} kb/s"));
    }
    if let Some(v) = props.audio_bitrate() {
        p.insert(tr!("info.audio_bitrate").into(), format!("{v} kb/s"));
    }
    if let Some(v) = props.sample_rate() {
        p.insert(tr!("info.sample_rate").into(), format!("{v} Hz"));
    }
    if let Some(v) = props.channels() {
        p.insert(tr!("info.channels").into(), v.to_string());
    }
    if let Some(v) = props.bit_depth() {
        p.insert(tr!("info.bit_depth").into(), tr!("info.bits", v));
    }
    for tag in f.tags() {
        let section = format!("{:?}", tag.tag_type());
        for item in tag.items() {
            let raw = format!("{:?}", item.key());
            let name = match raw.as_str() {
                "TrackTitle" => tr!("info.title"),
                "TrackArtist" => tr!("info.artist"),
                "AlbumTitle" => tr!("info.album"),
                "AlbumArtist" => tr!("info.album_artist"),
                "Genre" => tr!("info.genre"),
                "Comment" => tr!("info.comment"),
                "RecordingDate" => tr!("info.recording_date"),
                "Year" => tr!("info.year"),
                "TrackNumber" => tr!("info.track"),
                "TrackTotal" => tr!("info.track_total"),
                "DiscNumber" => tr!("info.disc"),
                "Composer" => tr!("info.composer"),
                "CopyrightMessage" => tr!("info.copyright"),
                "EncoderSoftware" => tr!("info.encoder"),
                "Lyrics" => tr!("info.lyrics"),
                _ => &raw,
            };
            let val = item.value();
            let text = val
                .text()
                .or_else(|| val.locator())
                .map(str::to_owned)
                .unwrap_or_else(|| tr!("info.binary_content", digest(val.binary().unwrap_or_default())));
            p.entry(format!("{name} · {section}"))
                .and_modify(|old| {
                    old.push_str(" / ");
                    old.push_str(&text);
                })
                .or_insert(text);
        }
        for (i, cover) in tag.pictures().iter().enumerate() {
            p.insert(
                tr!("info.cover", i + 1, section),
                format!("{}  {}", format_size(cover.data().len() as u64), digest(cover.data())),
            );
        }
    }
    Ok(())
}

pub(super) fn managed(bytes: &[u8]) -> bool {
    pelite::PeFile::from_bytes(bytes).is_ok_and(|pe| {
        pe.data_directory()
            .get(pelite::image::IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR)
            .is_some_and(|dir| dir.VirtualAddress != 0 && dir.Size >= 72)
    })
}

fn version(bytes: &[u8], p: &mut Properties) -> Result<()> {
    if !bytes.starts_with(b"MZ") {
        use object::{
            FileKind,
            read::macho::{FatArch, MachOFatFile32, MachOFatFile64},
        };
        let slices = match FileKind::parse(bytes).context(tr!("info.unknown_binary"))? {
            FileKind::MachOFat32 => {
                let fat = MachOFatFile32::parse(bytes)?;
                ensure!((1..=64).contains(&fat.arches().len()), tr!("info.too_many_arches"));
                fat.arches().iter().map(|a| a.data(bytes)).collect::<Result<Vec<_>, _>>()?
            }
            FileKind::MachOFat64 => {
                let fat = MachOFatFile64::parse(bytes)?;
                ensure!((1..=64).contains(&fat.arches().len()), tr!("info.too_many_arches"));
                fat.arches().iter().map(|a| a.data(bytes)).collect::<Result<Vec<_>, _>>()?
            }
            FileKind::Elf32 | FileKind::Elf64 | FileKind::MachO32 | FileKind::MachO64 => vec![bytes],
            _ => bail!(tr!("info.pick_known_platform")),
        };
        for slice in &slices {
            use object::Object;
            let binary = object::File::parse(*slice)?;
            let arch = format!("{:?}", binary.architecture());
            let field =
                |name: &str| if slices.len() == 1 { name.to_owned() } else { format!("{arch} · {name}") };
            p.insert(field(tr!("info.arch")), arch.clone());
            p.insert(field(tr!("info.file_format")), format!("{:?}", binary.format()));
            p.insert(field(tr!("info.bitness")), if binary.is_64() { "64" } else { "32" }.into());
            p.insert(field(tr!("info.sections")), binary.sections().count().to_string());
            if let Some(id) = binary.mach_uuid()? {
                p.insert(field(tr!("info.build_id")), uuid::Uuid::from_bytes(id).to_string());
            }
            if let Some(id) = binary.build_id()? {
                ensure!(id.len() <= 256, tr!("info.build_id_long"));
                p.insert(field(tr!("info.build_id")), id.iter().map(|b| format!("{b:02x}")).collect());
            }
        }
        return Ok(());
    }
    let pe = pelite::PeFile::from_bytes(bytes).context(tr!("info.unknown_pe"))?;
    if managed(bytes) {
        p.insert(tr!("info.runtime").into(), ".NET".into());
    }
    let head = pe.file_header();
    let arch = match head.Machine {
        0x8664 => "x64",
        0x14c => "x86",
        0xaa64 => "ARM64",
        0x1c4 => "ARM",
        _ => tr!("common.unknown"),
    };
    p.insert(tr!("info.arch").into(), arch.into());
    p.insert(
        tr!("info.app_type").into(),
        if head.Characteristics & 0x2000 != 0 { tr!("info.dll") } else { tr!("info.application") }.into(),
    );
    p.insert(tr!("info.sections").into(), head.NumberOfSections.to_string());
    p.insert(tr!("info.header_time").into(), format_time(head.TimeDateStamp as i64 * 1000));
    if let Ok(resources) = pe.resources()
        && let Ok(info) = resources.version_info()
    {
        if let Some(fixed) = info.fixed() {
            p.insert(tr!("info.file_version").into(), fixed.dwFileVersion.to_string());
            p.insert(tr!("info.product_version").into(), fixed.dwProductVersion.to_string());
            p.insert(tr!("info.file_flags").into(), format!("0x{:08X}", fixed.dwFileFlags));
        }
        for lang in info.translation() {
            info.strings(*lang, |key, value| {
                let name = match key {
                    "CompanyName" => tr!("info.company"),
                    "FileDescription" => tr!("info.description"),
                    "FileVersion" => tr!("info.file_version_text"),
                    "InternalName" => tr!("info.internal_name"),
                    "LegalCopyright" => tr!("info.copyright"),
                    "LegalTrademarks" => tr!("info.trademarks"),
                    "OriginalFilename" => tr!("info.original_filename"),
                    "ProductName" => tr!("info.product_name"),
                    "ProductVersion" => tr!("info.product_version_text"),
                    "Comments" => tr!("info.comments"),
                    "PrivateBuild" => tr!("info.private_build"),
                    "SpecialBuild" => tr!("info.special_build"),
                    _ => key,
                };
                let name =
                    if info.translation().len() > 1 { format!("{name} · {lang:?}") } else { name.into() };
                p.insert(name, value.to_owned());
            });
        }
    }
    Ok(())
}

fn reg_file(text: &str) -> Result<Properties> {
    let mut result = Properties::new();
    let mut section = None;
    let mut pending = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        pending.push_str(line);
        if pending.ends_with('\\') {
            pending.pop();
            continue;
        }
        let line = std::mem::take(&mut pending);
        if line.starts_with('[') && line.ends_with(']') {
            let key = &line[1..line.len() - 1];
            result.insert(format!("[{key}]"), String::new());
            section = Some(key.to_owned());
        } else if let Some(section) = &section {
            let split = if line.starts_with('"') { line.find("\"=").map(|i| i + 1) } else { line.find('=') };
            if let Some(i) = split {
                let name = line[..i].trim_matches('"');
                let name = if name == "@" { tr!("info.default_hive") } else { name };
                result.insert(format!("{section} \\ {name}"), line[i + 1..].to_owned());
            }
        }
    }
    ensure!(!result.is_empty(), tr!("info.registry_empty"));
    Ok(result)
}

pub fn live_registry(path: &str) -> bool {
    matches!(
        path.split('\\').next().unwrap_or("").to_ascii_uppercase().as_str(),
        "HKCU"
            | "HKLM"
            | "HKCR"
            | "HKU"
            | "HKCC"
            | "HKEY_CURRENT_USER"
            | "HKEY_LOCAL_MACHINE"
            | "HKEY_CLASSES_ROOT"
            | "HKEY_USERS"
            | "HKEY_CURRENT_CONFIG"
    )
}

#[cfg(windows)]
pub fn registry(path: &str) -> Result<Properties> {
    use winreg::{RegKey, enums::*};
    let (root, sub) = path.split_once('\\').context(tr!("info.registry_pick_subkey"))?;
    ensure!(!sub.trim_matches('\\').is_empty() && !path.contains('\0'), tr!("info.registry_enter_subkey"));
    let hive = match root.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
        "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
        "HKCR" | "HKEY_CLASSES_ROOT" => HKEY_CLASSES_ROOT,
        "HKU" | "HKEY_USERS" => HKEY_USERS,
        "HKCC" | "HKEY_CURRENT_CONFIG" => HKEY_CURRENT_CONFIG,
        _ => bail!(tr!("info.registry_root_unknown")),
    };
    let start = RegKey::predef(hive).open_subkey_with_flags(sub, KEY_READ)?;
    let mut result = Properties::new();
    let mut work = vec![(String::new(), 0)];
    while let Some((prefix, depth)) = work.pop() {
        ensure!(depth < 96 && result.len() < 200000, tr!("info.registry_too_large"));
        let key = start.open_subkey_with_flags(&prefix, KEY_READ)?;
        result.insert(format!("[{prefix}]"), String::new());
        for value in key.enum_values() {
            let (name, v) = value?;
            let name = if name.is_empty() { tr!("info.default_hive").into() } else { name };
            result.insert(format!("{prefix} \\ {name}"), format!("{:?}    {}", v.vtype, v));
        }
        for sub in key.enum_keys() {
            let name = sub?;
            work.push((if prefix.is_empty() { name } else { format!("{prefix}\\{name}") }, depth + 1));
        }
    }
    Ok(result)
}
#[cfg(not(windows))]
pub fn registry(path: &str) -> Result<Properties> {
    use std::{
        fs,
        io::{BufRead, BufReader},
        path::PathBuf,
    };
    let (root, sub) = path.split_once('\\').context(tr!("info.registry_pick_subkey"))?;
    ensure!(!sub.is_empty() && !sub.chars().any(char::is_control), tr!("info.registry_invalid"));
    // Wine 将注册表存入文本文件。只读已保存的数据，不启动 Wine，也不创建新的环境。
    let prefix = std::env::var_os("WINEPREFIX")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|base| base.home_dir().join(".wine")))
        .context(tr!("info.wine_dir_missing"))?;
    let (file, key) = match root.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => ("user.reg", sub.to_owned()),
        "HKLM" | "HKEY_LOCAL_MACHINE" => ("system.reg", sub.to_owned()),
        "HKCR" | "HKEY_CLASSES_ROOT" => ("system.reg", format!("Software\\Classes\\{sub}")),
        _ => bail!(tr!("info.wine_pick")),
    };
    let file = prefix.join(file);
    let meta = fs::symlink_metadata(&file).context(tr!("info.wine_missing"))?;
    ensure!(meta.is_file() && meta.len() <= 128 * 1024 * 1024, tr!("info.wine_invalid"));
    let key = key.trim_end_matches('\\').to_lowercase();
    ensure!(!key.is_empty(), tr!("info.registry_pick_subkey"));
    let mut selected = false;
    let mut text = String::new();
    for line in BufReader::new(fs::File::open(file)?).lines() {
        let line = line?;
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.rsplit_once(']')) {
            let name = name.0.replace("\\\\", "\\");
            let lower = name.to_lowercase();
            selected = lower == key || lower.strip_prefix(&key).is_some_and(|tail| tail.starts_with('\\'));
            if selected {
                let relative = name.split('\\').skip(key.split('\\').count()).collect::<Vec<_>>().join("\\");
                text.push_str(&format!("[{relative}]\n"));
            }
        } else if selected && !line.starts_with('#') {
            text.push_str(&line);
            text.push('\n');
        }
    }
    reg_file(&text).context(tr!("info.wine_subkey_missing"))
}

pub fn media_properties(source: &super::Source, bytes: Vec<u8>) -> Result<Properties> {
    use mediainfo::{InfoKind, MediaInfo, StreamKind};
    let file = source.file.as_ref().context(tr!("info.no_media_file"))?;
    let stamp = source.stamp.as_ref().context(tr!("info.no_media_info"))?;
    let mut data = MediaInfo::new();
    let mut props = Properties::new();
    props.insert(tr!("info.file_size").into(), tr!("info.size_bytes", format_size(stamp.size), stamp.size));
    props.insert(tr!("common.modified").into(), format_time(stamp.modified));
    let recognized = if bytes.is_empty()
        && stamp.size > 0
        && let Some(root) = &file.store.local_root
    {
        // 大文件直接跳到需要的媒体头部和索引，不把整个视频载入内存。
        file.store.checked(&file.key, Some(stamp))?;
        let ok = data.open(root.join(&file.key));
        file.store.checked(&file.key, Some(stamp))?;
        props.insert(tr!("info.check_scope").into(), tr!("info.media_scope").into());
        ok
    } else {
        ensure!(!bytes.is_empty(), tr!("info.media_empty"));
        props.insert(tr!("info.fingerprint").into(), digest(&bytes));
        let tagged = media(&bytes, &mut props).is_ok();
        data.open_bytes(bytes, Some(&file.key)) || tagged
    };
    ensure!(recognized, tr!("info.media_unrecognized"));
    let fields = [
        ("Format", tr!("info.format"), ""),
        ("Format_Profile", tr!("info.format_profile"), ""),
        ("CodecID", tr!("info.codec_id"), ""),
        ("Duration", tr!("info.duration"), tr!("info.ms")),
        ("Title", tr!("info.title"), ""),
        ("Language", tr!("info.language"), ""),
        ("Width", tr!("info.width"), tr!("info.px")),
        ("Height", tr!("info.height"), tr!("info.px")),
        ("DisplayAspectRatio", tr!("info.aspect"), ""),
        ("FrameRate", tr!("info.frame_rate"), tr!("info.fps")),
        ("FrameCount", tr!("info.frame_count"), ""),
        ("BitRate", tr!("info.bitrate"), tr!("info.bps")),
        ("BitDepth", tr!("info.bit_depth"), tr!("info.bits_unit")),
        ("ColorSpace", tr!("info.color_space"), ""),
        ("ChromaSubsampling", tr!("info.chroma"), ""),
        ("Rotation", tr!("info.rotation"), "°"),
        ("ScanType", tr!("info.scan_type"), ""),
        ("Channel(s)", tr!("info.channel_count"), ""),
        ("ChannelLayout", tr!("info.channel_layout"), ""),
        ("SamplingRate", tr!("info.sample_rate"), " Hz"),
        ("Compression_Mode", tr!("info.compression"), ""),
        ("Encoded_Library", tr!("info.encoding_library"), ""),
        ("Performer", tr!("info.performer"), ""),
        ("Album", tr!("info.album"), ""),
        ("Genre", tr!("info.genre"), ""),
        ("Recorded_Date", tr!("info.recording_date"), ""),
        ("Encoded_Date", tr!("info.encoded_date"), ""),
        ("WritingApplication", tr!("info.writing_app"), ""),
    ];
    for (kind, title) in [
        (StreamKind::General, tr!("info.container")),
        (StreamKind::Video, tr!("info.video")),
        (StreamKind::Audio, tr!("info.audio")),
        (StreamKind::Text, tr!("info.subtitle")),
        (StreamKind::Image, tr!("info.embedded_image")),
    ] {
        let streams = data.streams(kind).len();
        ensure!(streams <= 512, tr!("info.too_many_tracks"));
        for index in 0..streams {
            let group =
                if kind == StreamKind::General { title.to_owned() } else { format!("{title} {}", index + 1) };
            for (key, name, unit) in fields {
                let value = data.get(kind, index, key, InfoKind::Text);
                if !value.trim().is_empty() {
                    props.insert(format!("{group} · {name}"), format!("{value}{unit}"));
                }
            }
        }
    }
    Ok(props)
}
