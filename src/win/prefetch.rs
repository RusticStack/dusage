//! Loading file records into the NTFS cache in bulk, ahead of opening the files.
//!
//! NTFS reads the $MFT one 4 KiB page at a time as files are opened, and a hard disk takes a
//! turn of the platter for each. `FSCTL_FILE_PREFETCH`, which the Windows prefetcher uses at
//! program start, takes a list of files and reads their records in one pass.

use super::enumerate::volume_serial;
use super::mft::{NtfsVolumeData, FSCTL_GET_NTFS_VOLUME_DATA};
use super::sys::{self, HANDLE};
use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;

/// winioctl.h: CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 72, METHOD_BUFFERED, FILE_SPECIAL_ACCESS).
const FSCTL_FILE_PREFETCH: u32 = 0x0009_0120;
/// winioctl.h: load what opening these files needs.
const FILE_PREFETCH_TYPE_FOR_CREATE: u64 = 1;
/// NTFS rejects a request that names more files than this (measured in ntfs.sys 10.0.26100).
const MAX_FILES: usize = 768;
/// What NTFS loads for each file named: one page of the $MFT.
const PAGE: u64 = 4096;

#[link(name = "kernel32")]
extern "system" {
    fn GetVolumePathNameW(path: *const u16, out: *mut u16, len: u32) -> i32;
    fn GetVolumeNameForVolumeMountPointW(mount: *const u16, out: *mut u16, len: u32) -> i32;
}

/// An NTFS volume opened for loading records.
pub struct RecordLoader {
    volume: OwnedHandle,
    records_per_page: u64,
}

impl RecordLoader {
    /// The volume holding `path`. Fails without administrator rights and on anything but NTFS.
    pub fn for_path(path: &Path) -> io::Result<Self> {
        let w = sys::wide_verbatim(path)?;
        let mut mount = vec![0u16; w.len().max(260)];
        // SAFETY: `w` is NUL-terminated and `mount` is writable for the length passed.
        sys::check(unsafe {
            GetVolumePathNameW(w.as_ptr(), mount.as_mut_ptr(), mount.len() as u32)
        })?;
        let mut name = [0u16; 64];
        // SAFETY: the call above NUL-terminated `mount`; `name` is writable for 64 units.
        sys::check(unsafe {
            GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), 64)
        })?;
        // With its trailing backslash the name opens the root directory, not the volume.
        let end = name.iter().position(|&c| c == 0).unwrap_or(0);
        if end == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        name[end - 1] = 0;
        let volume = sys::open_wide(&name[..end], sys::GENERIC_READ, 0)?;

        let mut data = [0u64; 16];
        let mut len = 0u32;
        // SAFETY: a live handle and an output buffer writable for the size passed.
        sys::check(unsafe {
            sys::DeviceIoControl(
                volume.as_raw_handle() as HANDLE,
                FSCTL_GET_NTFS_VOLUME_DATA,
                std::ptr::null(),
                0,
                data.as_mut_ptr() as *mut c_void,
                std::mem::size_of_val(&data) as u32,
                &mut len,
                std::ptr::null_mut(),
            )
        })?;
        if (len as usize) < std::mem::size_of::<NtfsVolumeData>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: `data` is 8-aligned and the kernel filled in the whole struct, whose fields
        // are plain integers.
        let data = unsafe { std::ptr::read(data.as_ptr() as *const NtfsVolumeData) };
        // A path through a junction can name a mount point it does not end up on.
        if data.volume_serial_number as u32 as u64 != volume_serial(path)? {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        Ok(RecordLoader {
            volume,
            records_per_page: (PAGE / u64::from(data.bytes_per_file_record_segment).max(1)).max(1),
        })
    }

    /// Loads the records of `ids`, given in disk order, and returns once they are in memory.
    pub fn load(&self, ids: impl Iterator<Item = u128>) -> io::Result<()> {
        // FILE_PREFETCH: Type and Count, both u32, then one u64 file reference per file.
        let mut req: Vec<u64> = vec![0];
        let mut last = None;
        for id in ids {
            let page = super::delete::disk_order(id) as u64 / self.records_per_page;
            if last.replace(page) != Some(page) {
                req.push(id as u64);
                if req.len() > MAX_FILES {
                    self.request(&mut req)?;
                }
            }
        }
        self.request(&mut req)
    }

    fn request(&self, req: &mut Vec<u64>) -> io::Result<()> {
        let count = req.len() as u64 - 1;
        if count == 0 {
            return Ok(());
        }
        req[0] = count << 32 | FILE_PREFETCH_TYPE_FOR_CREATE;
        let mut len = 0u32;
        // SAFETY: a live handle; `req` is a FILE_PREFETCH naming `count` files, of the byte
        // length passed; there is no output.
        sys::check(unsafe {
            sys::DeviceIoControl(
                self.volume.as_raw_handle() as HANDLE,
                FSCTL_FILE_PREFETCH,
                req.as_ptr() as *const c_void,
                std::mem::size_of_val(&req[..]) as u32,
                std::ptr::null_mut(),
                0,
                &mut len,
                std::ptr::null_mut(),
            )
        })?;
        req.truncate(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::delete::disk_order;
    use crate::win::enumerate::file_id_of;

    /// Needs an elevated shell and an NTFS temp folder; skips itself otherwise.
    #[test]
    fn loads_records_of_real_files() {
        let dir = std::env::temp_dir().join(format!("dusage-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ids: Vec<u128> = (0..40)
            .map(|i| {
                let f = dir.join(format!("f{i}"));
                std::fs::write(&f, b"x").unwrap();
                file_id_of(&f).unwrap()
            })
            .collect();
        ids.sort_by_key(|&i| disk_order(i));
        if let Ok(l) = RecordLoader::for_path(&dir) {
            l.load(std::iter::empty()).unwrap();
            l.load(ids.iter().copied()).unwrap();
            // More pages than one request may name.
            l.load((0..4 * MAX_FILES as u128 + 8).chain(ids)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_loader_for_a_missing_path() {
        assert!(RecordLoader::for_path(Path::new(r"C:\no\such\folder\dusage")).is_err());
    }
}
