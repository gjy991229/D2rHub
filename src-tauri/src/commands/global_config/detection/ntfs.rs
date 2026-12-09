use std::{
    ffi::OsString,
    fs::OpenOptions,
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use windows::Win32::{
    Foundation::{ERROR_HANDLE_EOF, HANDLE},
    Storage::FileSystem::*,
    System::{
        Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0},
        IO::DeviceIoControl,
    },
};

fn resolve_directory(volume: HANDLE, id: i64) -> Option<PathBuf> {
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id },
    };
    let handle = unsafe {
        OpenFileById(
            volume,
            &descriptor,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    }
    .ok()?;
    let _owner = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut buffer = vec![0; 32768];
    let size =
        unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) } as usize;
    if size == 0 || size >= buffer.len() {
        return None;
    }
    let path = OsString::from_wide(&buffer[..size]).into_string().ok()?;
    Some(PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(&path)))
}

/// Enumerate NTFS metadata in batches. Open only matching game directories to resolve their paths.
/// A volume without a readable NTFS index falls back to the ordinary directory walker.
pub(super) fn scan(
    root: &Path,
    cancelled: &AtomicBool,
    progress: &mut impl FnMut(),
) -> Option<[Vec<String>; 2]> {
    let drive = root.to_str()?.trim_end_matches('\\');
    let file = OpenOptions::new()
        .read(true)
        .share_mode(7)
        .open(format!(r"\\.\{drive}"))
        .ok()?;
    let volume = HANDLE(file.as_raw_handle());
    let mut query = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: i64::MAX,
    };
    let mut buffer = vec![0u8; 256 * 1024];
    let mut found = [Vec::new(), Vec::new()];
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let mut used = 0;
        let result = unsafe {
            DeviceIoControl(
                volume,
                FSCTL_ENUM_USN_DATA,
                Some((&query as *const MFT_ENUM_DATA_V0).cast()),
                size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(buffer.as_mut_ptr().cast()),
                buffer.len() as u32,
                Some(&mut used),
                None,
            )
        };
        if let Err(error) = result {
            return (error.code() == ERROR_HANDLE_EOF.to_hresult()).then_some(found);
        }
        let batch = buffer.get(..used as usize)?;
        let next = u64::from_le_bytes(batch.get(..8)?.try_into().ok()?);
        if next <= query.StartFileReferenceNumber {
            return None;
        }
        query.StartFileReferenceNumber = next;
        let mut records = &batch[8..];
        // USN_RECORD_V2 has a variable-length UTF-16 filename following its fixed fields.
        while !records.is_empty() {
            let len = u32::from_le_bytes(records.get(..4)?.try_into().ok()?) as usize;
            let record = records.get(..len)?;
            if record.len() < 60 || record[4..6] != 2u16.to_le_bytes() {
                return None;
            }
            records = &records[len..];
            let attributes = u32::from_le_bytes(record[52..56].try_into().ok()?);
            if attributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0)
                != FILE_ATTRIBUTE_DIRECTORY.0
            {
                continue;
            }
            progress();
            let bytes = u16::from_le_bytes(record[56..58].try_into().ok()?) as usize;
            if !super::GAME_NAMES.iter().any(|name| bytes == name.len() * 2) {
                continue;
            }
            let offset = u16::from_le_bytes(record[58..60].try_into().ok()?) as usize;
            let units = record
                .get(offset..offset + bytes)?
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>();
            let name = OsString::from_wide(&units);
            let Some(index) = super::GAME_NAMES
                .iter()
                .position(|n| name.eq_ignore_ascii_case(n))
            else {
                continue;
            };
            let id = i64::from_le_bytes(record[8..16].try_into().ok()?);
            let Some(path) = resolve_directory(volume, id) else {
                return None;
            };
            if path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(super::GAME_NAMES[index]))
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(super::is_saved_games_name)
            {
                found[index].push(path.to_string_lossy().into_owned());
            }
        }
    }
}
