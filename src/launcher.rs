use crate::tr;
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
        tr!("launcher.pick_plain")
    );
    let meta = fs::symlink_metadata(location).context(tr!("launcher.gone"))?;
    ensure!(meta.is_file() || meta.is_dir(), tr!("launcher.no_links"));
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
        ensure!(args.len() == 2, tr!("launcher.one_at_a_time"));
        let path = &args[1];
        let folder = checked_location(path)?;
        let memo = app_dir()?.join("explorer-left.txt");
        if args[0] == "--mark-left" {
            atomic_file(&memo, path.as_bytes())?;
            return Ok(Startup::Marked);
        }
        let meta = fs::symlink_metadata(&memo).context(tr!("launcher.mark_left_first"))?;
        ensure!(
            meta.is_file()
                && meta.len() <= 128 * 1024
                && meta.modified()?.elapsed()? < Duration::from_secs(24 * 60 * 60),
            tr!("launcher.mark_expired")
        );
        let left = fs::read_to_string(&memo)?;
        ensure!(checked_location(&left)? == folder, tr!("launcher.same_kind"));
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
            "--base" => session.base = args.next().context(tr!("launcher.need_base"))?,
            "--output" => session.output = args.next().context(tr!("launcher.need_output"))?,
            "--mode" => {
                let value = args.next().context(tr!("launcher.need_mode"))?;
                mode = Some(
                    Mode::ALL
                        .into_iter()
                        .chain([Mode::Transfer])
                        .find(|m| m.label() == value || format!("{m:?}").eq_ignore_ascii_case(&value))
                        .context(tr!("launcher.unknown_mode"))?,
                );
            }
            "--" => {
                names.extend(args);
                break;
            }
            _ if s.starts_with("--") => bail!(tr!("launcher.unknown_argument", s)),
            _ => names.push(s),
        }
    }
    if names.is_empty() && mode.is_none() {
        return Ok(Startup::Home);
    }
    ensure!(names.len() <= 2, tr!("launcher.two_max"));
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
