//! A one-time title identifies the new login window even when Chromium hands
//! the request to a running browser. The window property stays with that HWND.
use crate::error::AppError;
use std::{path::Path, process::Command};

#[cfg(windows)]
pub(crate) fn open(
    mut command: Command,
    executable: &Path,
    url: Option<&str>,
) -> Result<Option<String>, AppError> {
    use std::io::Write;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowTextW, GetWindowThreadProcessId, SetPropW,
    };

    let id = uuid::Uuid::new_v4().to_string();
    let marker = format!("D2RHub-login-{id}");
    let page = std::env::temp_dir().join(format!("{marker}.html"));
    let destination = url.unwrap_or("about:blank");
    // All destinations are either about:blank or a validated Battle.net URL.
    let target = serde_json::to_string(destination)?.replace('<', "\\u003c");
    let file_url = reqwest::Url::from_file_path(&page)
        .map_err(|_| AppError::FileError("登录页路径无效".into()))?;
    let contents = format!("<!doctype html><meta charset=utf-8><meta name=referrer content=no-referrer><title>{marker}</title><script>setTimeout(()=>location.replace({target}),1000)</script>");
    let prepare_page = || -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&page)?;
        file.write_all(contents.as_bytes())?;
        drop(file);
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&page)?;
        let mut read_back = String::new();
        std::io::Read::read_to_string(&mut file, &mut read_back)?;
        if read_back != contents {
            return Err(std::io::Error::other("登录页已变更"));
        }
        Ok(file)
    };
    let Ok(page_guard) = prepare_page() else {
        command.arg(destination).spawn()?;
        return Ok(None);
    };
    let result = (|| {
        command.arg(file_url.as_str()).spawn()?;
        let property: Vec<u16> = marker.encode_utf16().chain(Some(0)).collect();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
        while std::time::Instant::now() < until {
            for hwnd in super::system::collect_chrome_windows() {
                let window = HWND(hwnd as _);
                let mut title = [0u16; 512];
                let len = unsafe { GetWindowTextW(window, &mut title) } as usize;
                if !String::from_utf16_lossy(&title[..len]).starts_with(&marker) {
                    continue;
                }
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
                if super::system::LaunchProcessGuard::capture(pid, executable).is_some()
                    && unsafe { SetPropW(window, PCWSTR(property.as_ptr()), HANDLE(1usize as _)) }
                        .is_ok()
                {
                    super::system::bring_window_to_foreground_raw(hwnd);
                    return Ok(Some(id));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        Ok(None)
    })();
    // A slow browser can still open the requested page after ownership detection timed out.
    if matches!(result, Ok(None)) {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(60));
            drop(page_guard);
            let _ = std::fs::remove_file(page);
        });
    } else {
        drop(page_guard);
        let _ = std::fs::remove_file(page);
    }
    result
}

#[cfg(windows)]
pub(crate) fn close(receipt: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, RemovePropW, WM_CLOSE};
    let Ok(id) = uuid::Uuid::parse_str(receipt) else {
        return;
    };
    let property: Vec<u16> = format!("D2RHub-login-{id}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    for hwnd in super::system::collect_chrome_windows() {
        let window = HWND(hwnd as _);
        if unsafe { RemovePropW(window, PCWSTR(property.as_ptr())) }.is_ok() {
            let _ = unsafe { PostMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0)) };
            return;
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn open(
    mut command: Command,
    _: &Path,
    url: Option<&str>,
) -> Result<Option<String>, AppError> {
    command.arg(url.unwrap_or("about:blank")).spawn()?;
    Ok(None)
}

#[cfg(not(windows))]
pub(crate) fn close(_: &str) {}
