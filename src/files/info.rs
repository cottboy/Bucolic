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
const RUNTIME: &str = "运行环境";

pub fn supports_csharp(rows: &[Property], single: Option<crate::model::Side>) -> bool {
    let Ok(index) = rows.binary_search_by_key(&RUNTIME, |row| row.key.as_str()) else { return false };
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
    p.insert("文件大小".into(), format!("{}（{} 字节）", format_size(stamp.size), stamp.size));
    p.insert("内容指纹 · BLAKE3".into(), digest(bytes));
    if OBJECT_FILES.contains(&extension(path).as_str()) {
        super::library::describe(bytes, &mut p)?;
    } else {
        p.insert("修改时间".into(), format_time(stamp.modified));
        version(bytes, &mut p)?;
    }
    Ok(p)
}

fn media(bytes: &[u8], p: &mut Properties) -> Result<()> {
    let f =
        Probe::new(Cursor::new(bytes)).guess_file_type()?.read().context("不支持这种媒体格式或文件已损坏")?;
    let props = f.properties();
    p.insert("媒体格式".into(), format!("{:?}", f.file_type()));
    let ms = props.duration().as_millis();
    p.insert(
        "时长".into(),
        format!("{:02}:{:02}:{:02}.{:03}", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000),
    );
    if let Some(v) = props.overall_bitrate() {
        p.insert("总码率".into(), format!("{v} kb/s"));
    }
    if let Some(v) = props.audio_bitrate() {
        p.insert("音频码率".into(), format!("{v} kb/s"));
    }
    if let Some(v) = props.sample_rate() {
        p.insert("采样率".into(), format!("{v} Hz"));
    }
    if let Some(v) = props.channels() {
        p.insert("声道".into(), v.to_string());
    }
    if let Some(v) = props.bit_depth() {
        p.insert("位深".into(), format!("{v} 位"));
    }
    for tag in f.tags() {
        let section = format!("{:?}", tag.tag_type());
        for item in tag.items() {
            let raw = format!("{:?}", item.key());
            let name = match raw.as_str() {
                "TrackTitle" => "标题",
                "TrackArtist" => "艺术家",
                "AlbumTitle" => "专辑",
                "AlbumArtist" => "专辑艺术家",
                "Genre" => "流派",
                "Comment" => "注释",
                "RecordingDate" => "录制日期",
                "Year" => "年份",
                "TrackNumber" => "曲目",
                "TrackTotal" => "总曲数",
                "DiscNumber" => "碟号",
                "Composer" => "作曲",
                "CopyrightMessage" => "版权",
                "EncoderSoftware" => "编码软件",
                "Lyrics" => "歌词",
                _ => &raw,
            };
            let val = item.value();
            let text = val
                .text()
                .or_else(|| val.locator())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("二进制内容 {}", digest(val.binary().unwrap_or_default())));
            p.entry(format!("{name} · {section}"))
                .and_modify(|old| {
                    old.push_str(" / ");
                    old.push_str(&text);
                })
                .or_insert(text);
        }
        for (i, cover) in tag.pictures().iter().enumerate() {
            p.insert(
                format!("封面 {} · {section}", i + 1),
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
        let slices = match FileKind::parse(bytes).context("无法识别程序文件")? {
            FileKind::MachOFat32 => {
                let fat = MachOFatFile32::parse(bytes)?;
                ensure!((1..=64).contains(&fat.arches().len()), "程序架构数量异常");
                fat.arches().iter().map(|a| a.data(bytes)).collect::<Result<Vec<_>, _>>()?
            }
            FileKind::MachOFat64 => {
                let fat = MachOFatFile64::parse(bytes)?;
                ensure!((1..=64).contains(&fat.arches().len()), "程序架构数量异常");
                fat.arches().iter().map(|a| a.data(bytes)).collect::<Result<Vec<_>, _>>()?
            }
            FileKind::Elf32 | FileKind::Elf64 | FileKind::MachO32 | FileKind::MachO64 => vec![bytes],
            _ => bail!("请选择 Windows、macOS 或 Linux 的程序和组件"),
        };
        for slice in &slices {
            use object::Object;
            let binary = object::File::parse(*slice)?;
            let arch = format!("{:?}", binary.architecture());
            let field =
                |name: &str| if slices.len() == 1 { name.to_owned() } else { format!("{arch} · {name}") };
            p.insert(field("处理器架构"), arch.clone());
            p.insert(field("文件格式"), format!("{:?}", binary.format()));
            p.insert(field("程序位数"), if binary.is_64() { "64" } else { "32" }.into());
            p.insert(field("区段数量"), binary.sections().count().to_string());
            if let Some(id) = binary.mach_uuid()? {
                p.insert(field("构建标识"), uuid::Uuid::from_bytes(id).to_string());
            }
            if let Some(id) = binary.build_id()? {
                ensure!(id.len() <= 256, "程序构建标识过长");
                p.insert(field("构建标识"), id.iter().map(|b| format!("{b:02x}")).collect());
            }
        }
        return Ok(());
    }
    let pe = pelite::PeFile::from_bytes(bytes).context("无法识别 Windows 程序文件")?;
    if managed(bytes) {
        p.insert(RUNTIME.into(), ".NET".into());
    }
    let head = pe.file_header();
    let arch = match head.Machine {
        0x8664 => "x64",
        0x14c => "x86",
        0xaa64 => "ARM64",
        0x1c4 => "ARM",
        _ => "未知",
    };
    p.insert("处理器架构".into(), arch.into());
    p.insert(
        "程序类型".into(),
        if head.Characteristics & 0x2000 != 0 { "动态链接库" } else { "应用程序" }.into(),
    );
    p.insert("区段数量".into(), head.NumberOfSections.to_string());
    p.insert("文件头时间".into(), format_time(head.TimeDateStamp as i64 * 1000));
    if let Ok(resources) = pe.resources()
        && let Ok(info) = resources.version_info()
    {
        if let Some(fixed) = info.fixed() {
            p.insert("文件版本".into(), fixed.dwFileVersion.to_string());
            p.insert("产品版本".into(), fixed.dwProductVersion.to_string());
            p.insert("文件标志".into(), format!("0x{:08X}", fixed.dwFileFlags));
        }
        for lang in info.translation() {
            info.strings(*lang, |key, value| {
                let name = match key {
                    "CompanyName" => "公司名称",
                    "FileDescription" => "文件说明",
                    "FileVersion" => "文件版本说明",
                    "InternalName" => "内部名称",
                    "LegalCopyright" => "版权",
                    "LegalTrademarks" => "商标",
                    "OriginalFilename" => "原始文件名",
                    "ProductName" => "产品名称",
                    "ProductVersion" => "产品版本说明",
                    "Comments" => "备注",
                    "PrivateBuild" => "专用构建",
                    "SpecialBuild" => "特殊构建",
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
                let name = if name == "@" { "(默认)" } else { name };
                result.insert(format!("{section} \\ {name}"), line[i + 1..].to_owned());
            }
        }
    }
    ensure!(!result.is_empty(), "没有读到注册表项，请打开 .reg 文件或输入完整注册表路径");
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
    let (root, sub) = path.split_once('\\').context("请选择一个具体子项")?;
    ensure!(!sub.trim_matches('\\').is_empty() && !path.contains('\0'), "请输入具体的注册表子项");
    let hive = match root.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
        "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
        "HKCR" | "HKEY_CLASSES_ROOT" => HKEY_CLASSES_ROOT,
        "HKU" | "HKEY_USERS" => HKEY_USERS,
        "HKCC" | "HKEY_CURRENT_CONFIG" => HKEY_CURRENT_CONFIG,
        _ => bail!("注册表根路径无法识别"),
    };
    let start = RegKey::predef(hive).open_subkey_with_flags(sub, KEY_READ)?;
    let mut result = Properties::new();
    let mut work = vec![(String::new(), 0)];
    while let Some((prefix, depth)) = work.pop() {
        ensure!(depth < 96 && result.len() < 200000, "注册表范围过大，请选择更具体的子项");
        let key = start.open_subkey_with_flags(&prefix, KEY_READ)?;
        result.insert(format!("[{prefix}]"), String::new());
        for value in key.enum_values() {
            let (name, v) = value?;
            let name = if name.is_empty() { "(默认)".into() } else { name };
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
    let (root, sub) = path.split_once('\\').context("请选择一个具体子项")?;
    ensure!(!sub.is_empty() && !sub.chars().any(char::is_control), "注册表子项无效");
    // Wine 将注册表存入文本文件。只读已保存的数据，不启动 Wine，也不创建新的环境。
    let prefix = std::env::var_os("WINEPREFIX")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|base| base.home_dir().join(".wine")))
        .context("找不到 Wine 配置目录")?;
    let (file, key) = match root.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => ("user.reg", sub.to_owned()),
        "HKLM" | "HKEY_LOCAL_MACHINE" => ("system.reg", sub.to_owned()),
        "HKCR" | "HKEY_CLASSES_ROOT" => ("system.reg", format!("Software\\Classes\\{sub}")),
        _ => bail!("请选择 .reg 文件，或输入 Wine 的 HKCU、HKLM 或 HKCR 子项"),
    };
    let file = prefix.join(file);
    let meta = fs::symlink_metadata(&file).context("没有找到 Wine 注册表，请选择 .reg 导出文件")?;
    ensure!(meta.is_file() && meta.len() <= 128 * 1024 * 1024, "Wine 注册表不是普通文件或过大");
    let key = key.trim_end_matches('\\').to_lowercase();
    ensure!(!key.is_empty(), "请选择一个具体子项");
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
    reg_file(&text).context("Wine 注册表中没有这个子项")
}

pub fn media_properties(source: &super::Source, bytes: Vec<u8>) -> Result<Properties> {
    use mediainfo::{InfoKind, MediaInfo, StreamKind};
    let file = source.file.as_ref().context("未选择媒体文件")?;
    let stamp = source.stamp.as_ref().context("缺少媒体文件信息")?;
    let mut data = MediaInfo::new();
    let mut props = Properties::new();
    props.insert("文件大小".into(), format!("{}（{} 字节）", format_size(stamp.size), stamp.size));
    props.insert("修改时间".into(), format_time(stamp.modified));
    let recognized = if bytes.is_empty()
        && stamp.size > 0
        && let Some(root) = &file.store.local_root
    {
        // 大文件直接跳到需要的媒体头部和索引，不把整个视频载入内存。
        file.store.checked(&file.key, Some(stamp))?;
        let ok = data.open(root.join(&file.key));
        file.store.checked(&file.key, Some(stamp))?;
        props.insert("核对范围".into(), "媒体属性，未逐字节核对".into());
        ok
    } else {
        ensure!(!bytes.is_empty(), "媒体文件是空的");
        props.insert("内容指纹 · BLAKE3".into(), digest(&bytes));
        let tagged = media(&bytes, &mut props).is_ok();
        data.open_bytes(bytes, Some(&file.key)) || tagged
    };
    ensure!(recognized, "未识别这种媒体格式，请使用十六进制或按文件内容比较");
    let fields = [
        ("Format", "格式", ""),
        ("Format_Profile", "格式配置", ""),
        ("CodecID", "编码标识", ""),
        ("Duration", "时长", " 毫秒"),
        ("Title", "标题", ""),
        ("Language", "语言", ""),
        ("Width", "画面宽度", " 像素"),
        ("Height", "画面高度", " 像素"),
        ("DisplayAspectRatio", "显示宽高比", ""),
        ("FrameRate", "帧率", " 帧/秒"),
        ("FrameCount", "帧数", ""),
        ("BitRate", "码率", " 位/秒"),
        ("BitDepth", "位深", " 位"),
        ("ColorSpace", "色彩空间", ""),
        ("ChromaSubsampling", "色度采样", ""),
        ("Rotation", "旋转", "°"),
        ("ScanType", "扫描方式", ""),
        ("Channel(s)", "声道数", ""),
        ("ChannelLayout", "声道排列", ""),
        ("SamplingRate", "采样率", " Hz"),
        ("Compression_Mode", "压缩方式", ""),
        ("Encoded_Library", "编码工具", ""),
        ("Performer", "表演者", ""),
        ("Album", "专辑", ""),
        ("Genre", "流派", ""),
        ("Recorded_Date", "录制日期", ""),
        ("Encoded_Date", "编码日期", ""),
        ("WritingApplication", "写入程序", ""),
    ];
    for (kind, title) in [
        (StreamKind::General, "容器"),
        (StreamKind::Video, "视频"),
        (StreamKind::Audio, "音轨"),
        (StreamKind::Text, "字幕"),
        (StreamKind::Image, "嵌入图片"),
    ] {
        let streams = data.streams(kind).len();
        ensure!(streams <= 512, "媒体轨道数量过多");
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
