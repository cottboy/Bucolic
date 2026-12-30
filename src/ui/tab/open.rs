use super::{Slot, Tab};
use anyhow::Result;
use gpui::{Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::*,
        UI::Shell::*,
    },
    core::w,
};

impl Tab {
    pub(super) fn open_source(&mut self, slot: Slot, computer: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Ok(RawWindowHandle::Win32(handle)) = HasWindowHandle::window_handle(w).map(|h| h.as_raw()) else {
            self.fail("无法打开系统选择窗口", cx);
            return;
        };
        let owner = handle.hwnd.get();
        let folder = self.wants_folder(slot);
        self.run(
            "正在选择位置",
            w,
            cx,
            move |_, _, _| {
                // 系统选择框需要独立的单线程单元，窗口在选择完成前由当前任务持有。
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
                let result = choose(HWND(owner as _), folder, computer);
                unsafe { CoUninitialize() };
                result
            },
            move |s, path, w, cx| {
                if let Some(path) = path {
                    s.picked(slot, path, w, cx);
                }
            },
        );
    }
}

fn choose(owner: HWND, folder: bool, computer: bool) -> Result<Option<String>> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        // 不要求所选项目有盘符。普通磁盘、共享目录和手机共用系统的打开窗口。
        let mut options =
            (dialog.GetOptions()? & !FOS_FORCEFILESYSTEM) | FOS_ALLNONSTORAGEITEMS | FOS_NOCHANGEDIR;
        if folder {
            options |= FOS_PICKFOLDERS;
            dialog.SetTitle(w!("选择文件夹"))?;
        } else {
            options |= FOS_SUPPORTSTREAMABLEITEMS | FOS_FILEMUSTEXIST;
            dialog.SetTitle(w!("选择文件"))?;
        }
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
        bucolic::storage::shell_location(dialog.GetResult()?).map(Some)
    }
}
