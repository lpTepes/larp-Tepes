//! MFG Unlocker (github.com/dashdogy/MFG-Unlocker, a third party's `winmm.dll`; not shipped): loaded before the
//! D3D12 device, NGX and Streamline are made, for DLSS frame generation on cards NVIDIA does not offer it on
//! (RTX 20 and 30). `LARP_MFG_UNLOCKER=1` (options.ini `mfg_unlocker = on`) looks for it beside tepes.exe, in
//! `mfg\` there or in the folder above, or in `%LOCALAPPDATA%\larp\mfg\`; `LARP_MFG_UNLOCKER_DLL=<path>` names it.
//! The game then asks NVIDIA's driver whether frame generation is there, and falls back to FSR frame generation by
//! itself when it says no. From larp-dilih's `apps/larp/src/mods.rs` (`find_mfg_dll`, `load_mfg`).

use std::path::{Path, PathBuf};

#[cfg(windows)]
fn load_library(path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated UTF-16 path; the altered search finds the library's own imports in its folder.
    let handle = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if handle.is_null() {
        // SAFETY: a plain query of this thread's last error.
        Err(unsafe { GetLastError() })
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn load_library(_path: &Path) -> Result<(), u32> {
    Err(0)
}

fn asked() -> bool {
    std::env::var("LARP_MFG_UNLOCKER").is_ok_and(|v| v.trim() == "1")
}

fn find() -> Option<PathBuf> {
    if let Some(named) = std::env::var_os("LARP_MFG_UNLOCKER_DLL").filter(|v| !v.is_empty()).map(PathBuf::from) {
        return Some(named);
    }
    if !asked() {
        return None;
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin) = exe.parent()
    {
        candidates.push(bin.join("winmm.dll"));
        candidates.push(bin.join("mfg").join("winmm.dll"));
        if let Some(root) = bin.parent() {
            candidates.push(root.join("mfg").join("winmm.dll"));
        }
        candidates.push(bin.join("mfg").join("MFGUnlocker.dll"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        candidates.push(local.join("larp").join("mfg").join("winmm.dll"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Loads MFG Unlocker when asked; before anything makes the D3D12 device.
pub fn load() {
    let Some(dll) = find() else {
        if asked() {
            tracing::warn!(
                "MFG Unlocker asked for (LARP_MFG_UNLOCKER=1), but no winmm.dll beside tepes.exe, in mfg\\ there or above, or in %LOCALAPPDATA%\\larp\\mfg\\"
            );
            println!("mfg unlocker   asked for, but its winmm.dll was not found: running without it");
        }
        return;
    };
    match load_library(&dll) {
        Ok(()) => {
            larp_hle::dlss::mfg_unlocker(&dll.display().to_string());
            tracing::info!(path = %dll.display(), "MFG Unlocker loaded");
            println!("mfg unlocker   loaded from {}", dll.display());
        }
        Err(code) => {
            tracing::warn!(path = %dll.display(), error = code, "MFG Unlocker did not load");
            println!("mfg unlocker   {} did not load (Windows error {code}): running without it", dll.display());
        }
    }
}
