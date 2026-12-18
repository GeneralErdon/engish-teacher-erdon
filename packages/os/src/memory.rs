//! The computer's physical memory, where `/proc/meminfo` cannot tell.
#![cfg_attr(windows, allow(unsafe_code))]

#[cfg(any(windows, target_os = "linux", target_os = "android"))]
const MIB: u64 = 1024 * 1024;

/// `(total, available)` in MiB: Windows' `GlobalMemoryStatusEx`; on Linux and Android
/// `(total, total)` from `sysconf`'s `_PHYS_PAGES`; elsewhere, and on failure, `None`.
#[cfg(windows)]
#[must_use]
pub fn physical_memory_mb() -> Option<(u64, u64)> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).ok()?,
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: `status` is a valid `MEMORYSTATUSEX` whose `dwLength` is its size, as the call
    // requires, and it lives for the whole call.
    unsafe { GlobalMemoryStatusEx(&raw mut status) }.ok()?;
    Some((status.ullTotalPhys / MIB, status.ullAvailPhys / MIB))
}

/// `(total, available)` in MiB: Windows' `GlobalMemoryStatusEx`; on Linux and Android
/// `(total, total)` from `sysconf`'s `_PHYS_PAGES`; elsewhere, and on failure, `None`.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[must_use]
pub fn physical_memory_mb() -> Option<(u64, u64)> {
    use nix::unistd::{SysconfVar, sysconf};

    let read = |variable| {
        sysconf(variable)
            .ok()
            .flatten()
            .and_then(|value| u64::try_from(value).ok())
    };
    let total = read(SysconfVar::PAGE_SIZE)?.checked_mul(read(SysconfVar::_PHYS_PAGES)?)? / MIB;
    Some((total, total))
}

/// `(total, available)` in MiB: Windows' `GlobalMemoryStatusEx`; on Linux and Android
/// `(total, total)` from `sysconf`'s `_PHYS_PAGES`; elsewhere, and on failure, `None`.
#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
#[must_use]
pub fn physical_memory_mb() -> Option<(u64, u64)> {
    None
}
