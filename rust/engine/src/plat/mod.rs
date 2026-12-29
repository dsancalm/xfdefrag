//! platform_linux.c / platform_macos.c: what differs between the systems.
//!
//! Not ported (ADR-003): `plat_unmount`, `plat_remount`, `plat_authorize`,
//! `plat_run_as_root`, `plat_set_kept_env` (pkexec), `plat_utf8_default`
//! (text map). The app unmounts, mounts and opens the drive (`--fd`).

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// What a path names: a device, a file (an image) or anything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Node {
    Device,
    File,
    Other,
}

/// The fields of `struct tm` that the dates of a copy need (copy.rs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub mon: i32,
    pub mday: i32,
    pub hour: i32,
    pub min: i32,
    pub sec: i32,
    pub gmtoff: i64,
}

/// `volinfo_t`: one volume of `list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VolInfo {
    /// /dev/disk4s1, /dev/sdb1
    pub dev: String,
    /// "exFAT" or "FAT" (event list)
    pub fstype: String,
    pub label: String,
    pub mount: String,
    pub size: u64,
    /// removable / external media
    pub removable: bool,
    /// whether its media can be removed from the drive, or the system treats it
    /// that way: a card or a stick, not an external disk
    pub media_removable: bool,
    pub internal: bool,
}
