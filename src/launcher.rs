use crate::{
    config::{Session, app_dir, atomic_file},
    model::Mode,
    storage::{DEVICE_ROOT, Hub, file_url},
};
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::Path, time::Duration};

pub enum Startup {
    Home,
    Open(Box<Session>),
    Marked,
}

fn checked_location(path: &str) -> Result<bool> {
    let location = Path::new(path);
    ensure!(
        location.is_absolute() && !path.starts_with(r"\\.\") && !path.starts_with(r"\\?\"),
        "请在文件管理器中选择普通文件或文件夹"
    );
    let meta = fs::symlink_metadata(location).context("文件已不存在，或没有读取权限")?;
    ensure!(meta.is_file() || meta.is_dir(), "不能使用链接或设备路径");
    Ok(meta.is_dir())
}

/// 从命令行打开时，设备和磁盘地址既可能指向目录，也可能指向单个文件。
pub fn auto_mode(location: &str) -> Mode {
    if location.starts_with(DEVICE_ROOT) {
        if let Ok(file) = Hub::default().file(location, &Default::default())
            && let Ok(Some(stamp)) = file.stat()
            && stamp.file()
        {
            return Mode::for_path(&file.key);
        }
        return Mode::Folders;
    }
    if location.starts_with("file://")
        && let Ok(path) = file_url(location)
    {
        return if path.is_dir() { Mode::Folders } else { Mode::for_path(&path.to_string_lossy()) };
    }
    if location.starts_with('@') || location.contains("://") || Path::new(location).is_dir() {
        Mode::Folders
    } else {
        Mode::for_path(location)
    }
}

pub fn startup(args: Vec<String>) -> Result<Startup> {
    if args.first().is_some_and(|s| s == "--mark-left" || s == "--compare-right") {
        ensure!(args.len() == 2, "请一次选择一个文件或文件夹");
        let path = &args[1];
        let folder = checked_location(path)?;
        let memo = app_dir()?.join("explorer-left.txt");
        if args[0] == "--mark-left" {
            atomic_file(&memo, path.as_bytes())?;
            return Ok(Startup::Marked);
        }
        let meta = fs::symlink_metadata(&memo).context("请先右键选择「Bucolic 选作左侧」")?;
        ensure!(
            meta.is_file()
                && meta.len() <= 128 * 1024
                && meta.modified()?.elapsed()? < Duration::from_secs(24 * 60 * 60),
            "之前选择的左侧已过期，请重新选择"
        );
        let left = fs::read_to_string(&memo)?;
        ensure!(checked_location(&left)? == folder, "请同时选择两个文件或两个文件夹");
        let mode = if folder { Mode::Folders } else { Mode::for_path(&left) };
        return Ok(Startup::Open(Box::new(Session {
            paths: [left, path.clone()],
            mode,
            ..Default::default()
        })));
    }
    let mut session = Session::default();
    let mut names = vec![];
    let mut mode = None;
    let mut args = args.into_iter();
    while let Some(s) = args.next() {
        match s.as_str() {
            "--base" => session.base = args.next().context("请指定共同原稿")?,
            "--output" => session.output = args.next().context("请指定输出位置")?,
            "--mode" => {
                let value = args.next().context("请指定比较方式")?;
                mode = Some(
                    Mode::ALL
                        .into_iter()
                        .chain([Mode::Transfer])
                        .find(|m| m.label() == value || format!("{m:?}").eq_ignore_ascii_case(&value))
                        .context("无法识别这种比较方式")?,
                );
            }
            "--" => {
                names.extend(args);
                break;
            }
            _ if s.starts_with("--") => bail!("无法识别参数 {s}"),
            _ => names.push(s),
        }
    }
    if names.is_empty() && mode.is_none() {
        return Ok(Startup::Home);
    }
    ensure!(names.len() <= 2, "一次最多选择两个位置");
    for (i, v) in names.into_iter().enumerate() {
        session.paths[i] = v;
    }
    session.mode = mode.unwrap_or_else(|| {
        let detected = auto_mode(&session.paths[0]);
        if detected.folder() {
            if session.output.is_empty() { Mode::Folders } else { Mode::FolderMerge }
        } else if !session.base.is_empty() || !session.output.is_empty() {
            Mode::Merge
        } else if session.paths[1].is_empty()
            && detected == Mode::Text
            && crate::model::extension(&session.paths[0]) != "class"
        {
            Mode::Edit
        } else {
            detected
        }
    });
    Ok(Startup::Open(Box::new(session)))
}
