//! Deleting to the recycle bin: what the content browser's delete does (the session's trash),
//! so a deleted asset can be restored from Windows.

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
    SHFileOperationW,
};
use windows_core::PCWSTR;

/// Moves files and folders to the recycle bin, without asking (the page asked already).
pub fn to_recycle_bin(paths: &[PathBuf]) -> std::io::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    // A list of absolute paths, each ended by a nul, and the list by another.
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        from.extend(std::path::absolute(p)?.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    // SAFETY: `op` points at `from`, a double-nul-terminated list that outlives the call.
    let result = unsafe { SHFileOperationW(&mut op) };
    if result != 0 {
        return Err(std::io::Error::other(format!(
            "the recycle bin refused the files (error {result:#x})"
        )));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err(std::io::Error::other("deleting was cancelled"));
    }
    Ok(())
}
