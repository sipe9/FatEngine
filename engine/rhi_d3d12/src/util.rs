//! Small helpers: error mapping and wide strings.

use fe_rhi::RhiError;
use windows::Win32::Graphics::Direct3D12::ID3D12Object;
use windows::core::{Interface, PCSTR, PCWSTR};

/// Maps a failed API call to [`RhiError::Api`].
pub(crate) fn api(call: &'static str) -> impl FnOnce(windows::core::Error) -> RhiError {
    move |e| RhiError::Api {
        call,
        code: e.code().0,
        message: e.message().trim().to_owned(),
    }
}

/// A NUL-terminated UTF-16 copy of `s` (keep it alive while the pointer is in use).
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 fixed-size buffer (e.g. adapter descriptions) up to the first NUL.
pub(crate) fn from_wide_buf(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// A debug name from DRED, which gives either a wide or an ANSI pointer (or neither).
///
/// # Safety
/// Each non-null pointer must point to a NUL-terminated string that stays valid during the call.
pub(crate) unsafe fn debug_name(w: PCWSTR, a: *const u8) -> String {
    if !w.is_null() {
        // SAFETY: non-null and NUL-terminated per the caller's contract.
        if let Ok(s) = unsafe { w.to_string() } {
            return s;
        }
    }
    if !a.is_null() {
        // SAFETY: as above.
        if let Ok(s) = unsafe { PCSTR(a).to_string() } {
            return s;
        }
    }
    "<unnamed>".to_owned()
}

/// Names a D3D12 object for debuggers, PIX and validation messages (ignored on failure).
pub(crate) fn set_name<T: Interface>(object: &T, name: &str) {
    let Ok(object) = object.cast::<ID3D12Object>() else {
        return;
    };
    let name = wide(name);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let _ = unsafe { object.SetName(PCWSTR(name.as_ptr())) };
}
