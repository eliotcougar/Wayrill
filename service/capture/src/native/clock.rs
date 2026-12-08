// SPDX-License-Identifier: GPL-3.0-only
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
pub fn milliseconds() -> u64 {
    // SAFETY: no arguments, monotonic system uptime; not wall-clock time.
    unsafe { GetTickCount64() }
}
