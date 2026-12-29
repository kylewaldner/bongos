//! Process start times from `proc_pidinfo`.

use std::ffi::{c_int, c_void};
use std::mem;

/// `pbi_start_tvsec` of the process: its start in seconds since the epoch.
pub(super) fn start_time(pid: u32) -> Option<u64> {
    let pid = c_int::try_from(pid).ok()?;
    // SAFETY: `proc_bsdinfo` is plain data for which all-zero bytes are a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = c_int::try_from(mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is `info`, `size` bytes long, and outlives the call.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(),
            size,
        )
    };
    (written == size).then_some(info.pbi_start_tvsec)
}
