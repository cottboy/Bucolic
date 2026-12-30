use super::{Picker, Tab};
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
            Picker::Folder => "选择文件夹",
            Picker::File => "选择文件",
            Picker::Save => "另存为",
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
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            use windows::Win32::{Foundation::HWND, System::Com::*};

            let Ok(RawWindowHandle::Win32(handle)) = HasWindowHandle::window_handle(w).map(|h| h.as_raw())
            else {
                self.fail("无法打开系统选择窗口", cx);
                return;
            };
            let owner = handle.hwnd.get();
            let computer = current.trim().starts_with(bucolic::storage::DEVICE_ROOT);
            let name = name.to_owned();
            self.run(
                "正在选择位置",
                w,
                cx,
                move |_, _, _| {
                    // 系统对话框在独立线程中运行，选择期间保持所属窗口有效。
                    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
                    let result = choose(HWND(owner as _), kind, title, &name, computer);
                    unsafe { CoUninitialize() };
                    result
                },
                move |s, path, w, cx| {
                    if let Some(path) = path {
                        apply(s, path, w, cx);
                    }
                },
            );
        }
    }
}

#[cfg(windows)]
fn choose(
    owner: windows::Win32::Foundation::HWND,
    kind: Picker,
    title: &str,
    name: &str,
    computer: bool,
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
        if let Err(e) = dialog.Show(Some(owner)) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        if matches!(kind, Picker::Save) {
            bucolic::storage::save_location(&dialog).map(Some)
        } else {
            bucolic::storage::shell_location(dialog.GetResult()?).map(Some)
        }
    }
}
