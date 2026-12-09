use crate::error::AppError;
use sha2::{Digest, Sha256};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::*;

fn target(directory: &str, id: &str) -> HSTRING {
    let location = Sha256::digest(directory.to_lowercase().replace('/', "\\").as_bytes());
    HSTRING::from(format!("D2RHub/Steam/{location:x}/{id}"))
}

pub(crate) fn save(directory: &str, id: &str, login: &str, password: &str) -> Result<(), AppError> {
    if password.is_empty() || password.contains('\0') || password.len() > 2560 {
        return Err(AppError::ConfigWriteError(
            "Steam 密码为空或格式无效".into(),
        ));
    }
    let key = target(directory, id);
    let user = HSTRING::from(login);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(key.as_ptr().cast_mut()),
        UserName: PWSTR(user.as_ptr().cast_mut()),
        CredentialBlobSize: password.len() as u32,
        CredentialBlob: password.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    unsafe { CredWriteW(&credential, 0) }
        .map_err(|e| AppError::ConfigWriteError(format!("无法保存 Steam 凭据：{e}")))
}

pub(crate) fn read(directory: &str, id: &str, login: &str) -> Result<String, AppError> {
    read_optional(directory, id, login)?.ok_or_else(|| {
        AppError::ConfigReadError("请在账号卡片的更多 → 重新配置中保存 Steam 密码".into())
    })
}

pub(crate) fn read_optional(
    directory: &str,
    id: &str,
    login: &str,
) -> Result<Option<String>, AppError> {
    let mut ptr = std::ptr::null_mut();
    if let Err(error) = unsafe { CredReadW(&target(directory, id), CRED_TYPE_GENERIC, 0, &mut ptr) }
    {
        if error.code() == ERROR_NOT_FOUND.to_hresult() {
            return Ok(None);
        }
        return Err(AppError::ConfigReadError(format!(
            "读取 Steam 凭据失败：{error}"
        )));
    }
    let password = unsafe {
        let cred = &*ptr;
        let matching = !cred.UserName.is_null()
            && cred
                .UserName
                .to_string()
                .is_ok_and(|user| user.eq_ignore_ascii_case(login));
        let result = if matching && !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
            String::from_utf8(
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                    .to_vec(),
            )
            .ok()
        } else {
            None
        };
        CredFree(ptr.cast());
        result
    };
    password
        .map(Some)
        .ok_or_else(|| AppError::ConfigReadError("Steam 凭据无效，请重新保存密码".into()))
}

pub(crate) fn remove(directory: &str, id: &str) -> Result<(), AppError> {
    match unsafe { CredDeleteW(&target(directory, id), CRED_TYPE_GENERIC, 0) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        Err(e) => Err(AppError::ConfigWriteError(format!(
            "无法清除 Steam 凭据：{e}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_credential_is_bound_to_login_and_removed_after_use() {
        let id = uuid::Uuid::new_v4().to_string();
        let directory = "D2RHub-test";
        save(directory, &id, "alpha", "test-only 密码").unwrap();
        let correct = read(directory, &id, "ALPHA");
        let wrong = read(directory, &id, "beta");
        remove(directory, &id).unwrap();
        assert_eq!(correct.unwrap(), "test-only 密码");
        assert!(wrong.is_err());
        assert!(read(directory, &id, "alpha").is_err());
        remove(directory, &id).unwrap();
    }
}
