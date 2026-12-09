//! Bounded read-only primitives shared by the local transcript sources.
use std::{
    fs::{File, Metadata},
    io::{self, BufRead, Read},
    time::SystemTime,
};

const MAX_LINE: u64 = 1024 * 1024;

#[derive(PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
}

impl From<Metadata> for Stamp {
    fn from(m: Metadata) -> Self {
        Self {
            len: m.len(),
            modified: m.modified().ok(),
            created: m.created().ok(),
        }
    }
}

#[cfg(windows)]
pub fn identity(file: &File) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    (unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } != 0).then_some(
        (
            info.dwVolumeSerialNumber,
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ),
    )
}

#[cfg(not(windows))]
pub fn identity(_file: &File) -> Option<(u32, u64)> {
    None
}

// Only complete records enter the summary; oversized rows are skipped in place.
pub fn walk_lines(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    mut accept: impl FnMut(u64, &[u8]),
) -> io::Result<(u64, bool)> {
    let mut read = 0;
    loop {
        line.clear();
        let n = (&mut *reader).take(MAX_LINE).read_until(b'\n', line)? as u64;
        if n == 0 {
            return Ok((read, true));
        }
        read += n;
        if line.ends_with(b"\n") {
            accept(read, line);
        } else if n == MAX_LINE {
            loop {
                let chunk = reader.fill_buf()?;
                if chunk.is_empty() {
                    return Ok((read, false));
                }
                let newline = chunk.iter().position(|&b| b == b'\n');
                let used = newline.map_or(chunk.len(), |index| index + 1);
                read += used as u64;
                reader.consume(used);
                if newline.is_some() {
                    accept(read, &[]);
                    break;
                }
            }
        } else {
            return Ok((read, false));
        }
    }
}
