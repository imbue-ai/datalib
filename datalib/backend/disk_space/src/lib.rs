//! How much room is left on the volume a data root lives on, and whether
//! the config's `[disk_space]` floor (`datalib_config::disk_floor`) pauses
//! the steps. While it does, the runner's loop starts no step; the app's
//! server samples the same number for the status bar, and `datalib-step`
//! checks there is room before it rewrites a store.

use std::path::Path;

use datalib_config::disk_floor::DiskFloor;
use datalib_source_common::byte_size::human_bytes;

/// One look at a volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    /// What an unprivileged process may still write. On APFS this leaves
    /// out purgeable space, so it can read lower than Finder's "available".
    pub available: u64,
    pub total: u64,
}

/// The steps are paused for want of space: what the loop logs and a
/// waiting step's row says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowDisk {
    pub available: u64,
    pub floor: DiskFloor,
}

impl LowDisk {
    pub fn describe(&self) -> String {
        format!(
            "{} free on the data root's disk; steps pause under {} and run again from {}",
            human_bytes(self.available),
            human_bytes(self.floor.pause_below),
            human_bytes(self.floor.resume_at)
        )
    }
}

#[cfg(unix)]
pub fn space(path: &Path) -> std::io::Result<Space> {
    let st = rustix::fs::statvfs(path)?;
    Ok(Space {
        available: st.f_bavail.saturating_mul(st.f_frsize),
        total: st.f_blocks.saturating_mul(st.f_frsize),
    })
}

#[cfg(windows)]
pub fn space(path: &Path) -> std::io::Result<Space> {
    use std::os::windows::ffi::OsStrExt as _;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut available, mut total) = (0, 0);
    // Safety: the path ends in a NUL, and both numbers outlive the call.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            &mut total,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Space { available, total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_description_quotes_every_number_in_decimal_units() {
        let low = LowDisk {
            available: 3_200_000_000,
            floor: DiskFloor::default(),
        };
        assert_eq!(
            low.describe(),
            "3.2 GB free on the data root's disk; steps pause under 10.0 GB and run again \
             from 15.0 GB"
        );
    }

    #[test]
    fn a_real_directory_has_room_and_a_size() {
        let td = tempfile::tempdir().unwrap();
        let s = space(td.path()).unwrap();
        assert!(s.total > 0 && s.available <= s.total, "{s:?}");
        assert!(space(&td.path().join("missing")).is_err());
    }
}
