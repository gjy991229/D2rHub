//! Hold the verified path stable while Windows opens an installer or native runtime.
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) struct LockedFile {
    pub path: PathBuf,
    _file: fs::File,
    #[cfg(windows)]
    _directories: Vec<fs::File>,
}

impl LockedFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = fs::canonicalize(path)?;
        #[cfg(windows)]
        let directories = {
            use windows::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            };
            let mut directories = Vec::new();
            let parents: Vec<_> = path
                .ancestors()
                .skip(1)
                .filter(|p| p.parent().is_some())
                .collect();
            for directory in parents.into_iter().rev() {
                let handle = fs::OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES.0)
                    .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
                    .open(directory)?;
                if handle.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                    return Err(io::Error::other("校验路径在打开时发生变化"));
                }
                directories.push(handle);
            }
            directories
        };
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        options
            .share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0)
            .custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0);
        let file = options.open(&path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(io::Error::other("校验对象不是常规文件"));
        }
        #[cfg(windows)]
        if metadata.file_attributes()
            & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
            != 0
        {
            return Err(io::Error::other("校验对象是重解析点"));
        }
        Ok(Self {
            path,
            _file: file,
            #[cfg(windows)]
            _directories: directories,
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn verified_bytes_cannot_be_replaced_while_the_consumer_opens_the_path() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let path = root.join("asset");
        fs::write(&path, b"original").unwrap();
        let held = LockedFile::open(&path).unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::rename(&path, root.join("other")).is_err());
        assert_eq!(fs::read(&held.path).unwrap(), b"original");
        drop(held);
        fs::write(&path, b"new").unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
