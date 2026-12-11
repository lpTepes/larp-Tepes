//! Windows' file and folder pickers, opening a file, and starting the repository's scripts in a console of their
//! own (as the `.cmd` files run them), with a message to the window when they end.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, w};

/// The picker of a program (`folder` false: `.exe` files) or a folder, opening at `start` (or its folder) when
/// it is there. `None` when cancelled.
pub fn pick(owner: HWND, folder: bool, title: &str, start: Option<&Path>) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut options = dialog.GetOptions().ok()?;
        options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if folder {
            options |= FOS_PICKFOLDERS;
        }
        dialog.SetOptions(options).ok()?;
        if !folder {
            let types = [
                COMDLG_FILTERSPEC { pszName: w!("Programs (*.exe)"), pszSpec: w!("*.exe") },
                COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
            ];
            let _ = dialog.SetFileTypes(&types);
        }
        let _ = dialog.SetTitle(&HSTRING::from(title));
        let at = start.and_then(|p| if p.is_dir() { Some(p.to_owned()) } else { p.parent().map(Path::to_owned) });
        if let Some(at) = at.filter(|p| p.is_dir()) {
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(at.as_os_str()), None) {
                let _ = dialog.SetFolder(&item);
            }
        }
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Opens `path` in its program (the log in the text editor).
pub fn open(path: &Path) -> bool {
    let r = unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
    r.0 as isize > 32
}

/// Starts `command` (a line for cmd.exe) in a console of its own in `dir`; when it ends, posts `message` to
/// `window` with its exit code (`u32::MAX` if it could not be waited for).
pub fn start(command: &str, dir: &Path, window: HWND, message: u32) -> std::io::Result<()> {
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
    // `/s /c "..."`: cmd takes the line between the outer quotes as it is.
    let mut child = Command::new(shell)
        .raw_arg(format!("/s /c \"{command}\""))
        .current_dir(dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()?;
    let hwnd = window.0 as isize;
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|s| s.code()).map_or(u32::MAX, |c| c as u32);
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), message, WPARAM(code as usize), LPARAM(0));
        }
    });
    Ok(())
}

/// The line that runs `script` as the `.cmd` files do: `powershell -NoProfile -ExecutionPolicy Bypass -File`.
pub fn powershell(script: &Path, args: &[&str]) -> String {
    let mut line = format!("powershell -NoProfile -ExecutionPolicy Bypass -File \"{}\"", script.display());
    for a in args {
        line.push(' ');
        line.push_str(a);
    }
    line
}
