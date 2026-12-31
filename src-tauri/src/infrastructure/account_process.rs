// Keep a handle to the original process throughout validation, termination and
// exit verification. Never taskkill a bare PID or fall back to killing by name.
#[cfg(target_os = "windows")]
pub(crate) fn terminate_verified(
    pid: u32,
    title: &str,
    executable: &std::path::Path,
) -> Result<(), String> {
    terminate_matching(pid, |actual| {
        matches_close_target(
            pid,
            crate::infrastructure::system::find_unique_d2r_pid_by_window_identity(
                title, executable,
            ),
            actual,
            executable,
        )
    })
}

#[cfg(target_os = "windows")]
fn image_path(handle: windows::Win32::Foundation::HANDLE) -> Result<std::path::PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PWSTR;
    use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};

    let mut image = vec![0u16; 32768];
    let mut length = image.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut length,
        )
    }
    .map_err(|e| e.to_string())?;
    if length == 0 {
        return Err("进程路径为空".into());
    }
    Ok(std::ffi::OsString::from_wide(&image[..length as usize]).into())
}

// An exited process invalidates the snapshot. The caller must enumerate again.
#[cfg(target_os = "windows")]
pub(crate) fn live_image_path(pid: u32) -> Result<std::path::PathBuf, String> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        },
    };
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    }
    .map_err(|e| e.to_string())?;
    let _owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    match unsafe { WaitForSingleObject(handle, 0) } {
        WAIT_OBJECT_0 => Err("进程已退出".into()),
        WAIT_TIMEOUT => image_path(handle),
        _ => Err("无法确认进程状态".into()),
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn terminate_matching(
    pid: u32,
    matches: impl FnOnce(&std::path::Path) -> bool,
) -> Result<(), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        },
    };
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
            false,
            pid,
        )
    }
    .map_err(|e| e.to_string())?;
    let owned = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw.0) };
    let handle = HANDLE(owned.as_raw_handle());
    if unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    let actual = image_path(handle)?;
    if !matches(&actual) {
        return Err("进程身份不匹配，未执行关闭".into());
    }
    let status = unsafe { WaitForSingleObject(handle, 0) };
    if status == WAIT_OBJECT_0 {
        return Ok(());
    }
    if status != WAIT_TIMEOUT {
        return Err("无法确认目标进程状态，未执行关闭".into());
    }
    unsafe { TerminateProcess(handle, 1) }.map_err(|e| e.to_string())?;
    if unsafe { WaitForSingleObject(handle, 3000) } != WAIT_OBJECT_0 {
        return Err("目标进程尚未退出，请稍后重试".into());
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn matches_close_target(
    pid: u32,
    unique_pid: Option<u32>,
    actual: &std::path::Path,
    expected: &std::path::Path,
) -> bool {
    pid != 0
        && unique_pid == Some(pid)
        && crate::launch_context::paths_have_same_identity(actual, expected)
}

#[cfg(test)]
mod tests {
    use super::matches_close_target;

    #[test]
    fn close_requires_both_the_exact_executable_and_unique_account_pid() {
        let executable = std::env::current_exe().unwrap();
        assert!(matches_close_target(42, Some(42), &executable, &executable));
        assert!(!matches_close_target(
            42,
            Some(43),
            &executable,
            &executable
        ));
        assert!(!matches_close_target(42, None, &executable, &executable));
        assert!(!matches_close_target(
            42,
            Some(42),
            &executable,
            &executable.with_file_name("wrong-edition.exe")
        ));
        assert!(!matches_close_target(0, Some(0), &executable, &executable));
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn terminate_verified(_: u32, _: &str, _: &std::path::Path) -> Result<(), String> {
    Err("仅支持 Windows".into())
}
