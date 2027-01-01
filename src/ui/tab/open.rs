use super::{Picker, Tab};
use bucolic::tr;
use gpui::{Context, Window};

impl Tab {
    /// 比较、传输和保存共用同一个系统选择窗口。
    pub(super) fn choose_location(
        &mut self,
        kind: Picker,
        name: &str,
        current: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let title = match kind {
            Picker::Folder => tr!("common.choose_folder"),
            Picker::File => tr!("browser.pick_file"),
            Picker::Save => tr!("common.save_as"),
        };
        #[cfg(not(windows))]
        {
            let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
            if !name.is_empty() {
                dialog = dialog.set_file_name(name);
            }
            if let Some(dir) = std::path::Path::new(current).parent().filter(|dir| dir.is_absolute()) {
                dialog = dialog.set_directory(dir);
            }
            super::picker(dialog, kind, w, cx, move |s, path, w, cx| {
                apply(s, path.display().to_string(), w, cx)
            });
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::Com::*;
            let computer = current.trim().starts_with(bucolic::storage::DEVICE_ROOT);
            let name = name.to_owned();
            let (selected, ready) = async_channel::bounded(1);
            self.run_task(
                super::Work::Choose,
                tr!("open.choosing"),
                w,
                cx,
                move |_, _, job| {
                    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
                    let result = choose(kind, title, &name, computer, || {
                        job.start(0, tr!("open.reading"));
                        let _ = selected.try_send(job);
                    });
                    unsafe { CoUninitialize() };
                    result
                },
                move |s, path, w, cx| {
                    if let Some(path) = path {
                        apply(s, path, w, cx);
                    } else {
                        s.info(tr!("open.cancelled"), cx);
                    }
                },
            );
            // 系统窗口关闭后，读取设备名称和上级目录也可能很慢，此时允许立即停止等待。
            cx.spawn(async move |this, cx| {
                if let Ok(job) = ready.recv().await {
                    let _ = this.update(cx, |s, cx| {
                        if let Some(active) = &mut s.busy
                            && std::sync::Arc::ptr_eq(&active.job, &job)
                        {
                            active.work = super::Work::Read;
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
    }
}

#[cfg(windows)]
fn choose(
    kind: Picker,
    title: &str,
    name: &str,
    computer: bool,
    selected: impl FnOnce(),
) -> anyhow::Result<Option<String>> {
    use windows::{
        Win32::{Foundation::ERROR_CANCELLED, System::Com::*, UI::Shell::*},
        core::HSTRING,
    };
    unsafe {
        let class = if matches!(kind, Picker::Save) { FileSaveDialog } else { FileOpenDialog };
        let dialog: IFileDialog = CoCreateInstance(&class, None, CLSCTX_INPROC_SERVER)?;
        let mut options =
            (dialog.GetOptions()? & !FOS_FORCEFILESYSTEM) | FOS_ALLNONSTORAGEITEMS | FOS_NOCHANGEDIR;
        match kind {
            Picker::Folder => options |= FOS_PICKFOLDERS,
            Picker::File => options |= FOS_SUPPORTSTREAMABLEITEMS | FOS_FILEMUSTEXIST,
            Picker::Save => {
                // 这里只选择地址，真正的写入、确认覆盖和备份由保存流程负责。
                options |= FOS_NOTESTFILECREATE;
                if !name.is_empty() {
                    dialog.SetFileName(&HSTRING::from(name))?;
                }
            }
        }
        dialog.SetTitle(&HSTRING::from(title))?;
        dialog.SetOptions(options)?;
        if computer {
            let root: IShellItem = SHGetKnownFolderItem(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None)?;
            dialog.SetFolder(&root)?;
        }
        // 选择框独立运行，不让 Windows 在等候设备时禁用整个主窗口。
        if let Err(e) = dialog.Show(None) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        selected();
        if matches!(kind, Picker::Save) {
            bucolic::storage::save_location(&dialog).map(Some)
        } else {
            bucolic::storage::shell_location(dialog.GetResult()?).map(Some)
        }
    }
}
