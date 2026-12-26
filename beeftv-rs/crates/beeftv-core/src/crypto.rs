//! 1:1 字节级兼容原 Go 后端 `backend/internal/localcrypto`。
//!
//! - 密钥路径：`<data_dir>/.settings-key`（固定 32 字节 AES-256 密钥）
//! - 密文格式：`enc:v1:<base64_raw_std(nonce_12 || ciphertext || gcm_tag_16)>`
//! - 安全约束：
//!   - 解密路径绝不自动创建替换密钥
//!   - 创建密钥使用临时文件落盘后原子发布
//!   - Unix 下强制 `0o600` 权限，Windows 下通过 Win32 DACL 保护并核对仅当前用户可访问

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use rand::RngCore;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

pub const PREFIX: &str = "enc:v1:";
const KEY_FILENAME: &str = ".settings-key";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

static KEY_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("本地密钥密文格式无效")]
    InvalidFormat,
    #[error("本地密钥密文长度无效")]
    InvalidLength,
    #[error("本地密钥解密失败，请检查工作区密钥")]
    DecryptFailed,
    #[error("工作区密钥不是普通文件")]
    NotRegularFile,
    #[error("工作区密钥长度无效")]
    InvalidKeyLength,
    #[error("无法保护或确认工作区密钥权限: {0}")]
    Permission(String),
    #[error("本地密钥加密失败")]
    EncryptFailed,
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

/// 加密明文字符串。空字符串直接返回空字符串（与 Go 实现一致）。
pub fn encrypt(data_dir: impl AsRef<Path>, value: &str) -> Result<String, CryptoError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let key = load_or_create_key(data_dir.as_ref())?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| CryptoError::InvalidKeyLength)?;

    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, value.as_bytes())
        .map_err(|_| CryptoError::EncryptFailed)?;

    let mut combined = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);

    Ok(format!("{PREFIX}{}", STANDARD_NO_PAD.encode(combined)))
}

/// 解密 `enc:v1:` 格式密文。解密绝不会创建新的 `.settings-key`。
pub fn decrypt(data_dir: impl AsRef<Path>, value: &str) -> Result<String, CryptoError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let encoded = value.strip_prefix(PREFIX).ok_or(CryptoError::InvalidFormat)?;
    let payload = STANDARD_NO_PAD
        .decode(encoded)
        .map_err(|_| CryptoError::InvalidFormat)?;

    if payload.len() < NONCE_LEN {
        return Err(CryptoError::InvalidLength);
    }

    let key = read_key(&key_path(data_dir.as_ref()))?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| CryptoError::InvalidKeyLength)?;
    let nonce = Nonce::from_slice(&payload[..NONCE_LEN]);
    let plaintext = cipher
        .decrypt(nonce, &payload[NONCE_LEN..])
        .map_err(|_| CryptoError::DecryptFailed)?;

    String::from_utf8(plaintext).map_err(|_| CryptoError::DecryptFailed)
}

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join(KEY_FILENAME)
}

/// 读取已有授权文件前只核对权限，不能自动收紧后就当成可信来源。
pub fn verify_private_file(path: &Path) -> Result<(), CryptoError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(CryptoError::NotRegularFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(CryptoError::NotRegularFile);
        }
    }
    check_private_permissions(path)
}

fn read_key(path: &Path) -> Result<[u8; KEY_LEN], CryptoError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(CryptoError::NotRegularFile);
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(CryptoError::NotRegularFile);
    }
    if check_private_permissions(path).is_err() {
        protect_private_permissions(path)?;
        check_private_permissions(path)?;
    }
    let mut buf = Vec::with_capacity(KEY_LEN + 1);
    file.take((KEY_LEN + 1) as u64).read_to_end(&mut buf)?;
    if buf.len() != KEY_LEN {
        return Err(CryptoError::InvalidKeyLength);
    }
    let mut key = [0u8; KEY_LEN];
    key.copy_from_slice(&buf);
    Ok(key)
}

pub fn load_or_create_key(data_dir: &Path) -> Result<[u8; KEY_LEN], CryptoError> {
    let _guard = KEY_MUTEX.lock().expect("key mutex poisoned");
    let path = key_path(data_dir);
    match read_key(&path) {
        Ok(key) => return Ok(key),
        Err(CryptoError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    fs::create_dir_all(data_dir)?;
    create_key_atomic(&path)
}

fn create_key_atomic(path: &Path) -> Result<[u8; KEY_LEN], CryptoError> {
    let mut key = [0u8; KEY_LEN];
    rand::rng().fill_bytes(&mut key);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(".settings-key-{}", uuid::Uuid::new_v4());
    let tmp_path = parent.join(tmp_name);

    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(&key)?;
        file.sync_all()?;
    }

    if let Err(err) = protect_private_permissions(&tmp_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if path.exists() {
        let _ = fs::remove_file(&tmp_path);
        return read_key(path);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        if path.exists() {
            return read_key(path);
        }
        return Err(CryptoError::Io(err));
    }

    Ok(key)
}

#[cfg(unix)]
fn check_private_permissions(path: &Path) -> Result<(), CryptoError> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path)?;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(CryptoError::Permission(
            "密钥文件权限过宽，必须仅允许当前用户访问".to_string(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn protect_private_permissions(path: &Path) -> Result<(), CryptoError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(windows)]
fn check_private_permissions(path: &Path) -> Result<(), CryptoError> {
    win_acl::check_owner_only(path)
}

#[cfg(windows)]
fn protect_private_permissions(path: &Path) -> Result<(), CryptoError> {
    win_acl::protect_owner_only(path)
}

#[cfg(not(any(unix, windows)))]
fn check_private_permissions(_path: &Path) -> Result<(), CryptoError> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn protect_private_permissions(_path: &Path) -> Result<(), CryptoError> {
    Ok(())
}

#[cfg(windows)]
mod win_acl {
    use super::CryptoError;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const SE_DACL_PROTECTED: u16 = 0x1000;

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }

    #[repr(C)]
    struct TokenUser {
        user: SidAndAttributes,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut c_void,
            token_information_class: u32,
            token_information: *mut c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_sd: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
            security_descriptor: *mut c_void,
            requested_string_sd_revision: u32,
            security_information: u32,
            string_sd: *mut *mut u16,
            string_sd_len: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorOwner(
            security_descriptor: *mut c_void,
            owner: *mut *mut c_void,
            owner_defaulted: *mut i32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            security_descriptor: *mut c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn GetSecurityDescriptorControl(
            security_descriptor: *mut c_void,
            control: *mut u16,
            revision: *mut u32,
        ) -> i32;
        fn GetNamedSecurityInfoW(
            object_name: *const u16,
            object_type: u32,
            security_info: u32,
            sid_owner: *mut *mut c_void,
            sid_group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            security_descriptor: *mut *mut c_void,
        ) -> u32;
        fn SetNamedSecurityInfoW(
            object_name: *const u16,
            object_type: u32,
            security_info: u32,
            sid_owner: *mut c_void,
            sid_group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
    }

    fn to_wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe fn wide_ptr_to_string(ptr: *mut u16) -> String {
        let mut len = 0usize;
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        String::from_utf16_lossy(slice)
    }

    fn current_user_sid_string() -> Result<String, CryptoError> {
        unsafe {
            let mut token: *mut c_void = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(CryptoError::Permission("OpenProcessToken 失败".to_string()));
            }
            let mut needed: u32 = 0;
            let _ = GetTokenInformation(token, TOKEN_USER_CLASS, ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                let _ = CloseHandle(token);
                return Err(CryptoError::Permission("无法获取用户 SID 长度".to_string()));
            }
            let mut buf = vec![0u8; needed as usize];
            if GetTokenInformation(
                token,
                TOKEN_USER_CLASS,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            ) == 0
            {
                let _ = CloseHandle(token);
                return Err(CryptoError::Permission("GetTokenInformation 失败".to_string()));
            }
            let _ = CloseHandle(token);

            let user = &*(buf.as_ptr() as *const TokenUser);
            let mut sid_str_ptr: *mut u16 = ptr::null_mut();
            if ConvertSidToStringSidW(user.user.sid, &mut sid_str_ptr) == 0 || sid_str_ptr.is_null()
            {
                return Err(CryptoError::Permission("ConvertSidToStringSidW 失败".to_string()));
            }
            let sid = wide_ptr_to_string(sid_str_ptr);
            let _ = LocalFree(sid_str_ptr as *mut c_void);
            Ok(sid)
        }
    }

    fn extract_aces(sddl: &str) -> &str {
        let Some((_, tail)) = sddl.split_once("D:") else {
            return "";
        };
        let Some(idx) = tail.find('(') else {
            return "";
        };
        &tail[idx..]
    }

    fn sd_to_sddl(sd: *mut c_void) -> Result<String, CryptoError> {
        unsafe {
            let mut sddl_ptr: *mut u16 = ptr::null_mut();
            if ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut sddl_ptr,
                ptr::null_mut(),
            ) == 0
                || sddl_ptr.is_null()
            {
                return Err(CryptoError::Permission("无法序列化安全描述符".to_string()));
            }
            let s = wide_ptr_to_string(sddl_ptr);
            let _ = LocalFree(sddl_ptr as *mut c_void);
            Ok(s)
        }
    }

    pub fn check_owner_only(path: &Path) -> Result<(), CryptoError> {
        let sid = current_user_sid_string()?;
        let wanted_sddl = format!("O:{sid}D:P(A;;FA;;;{sid})");
        let wide_path = to_wide(path);
        unsafe {
            let mut actual_sd: *mut c_void = ptr::null_mut();
            let err = GetNamedSecurityInfoW(
                wide_path.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut actual_sd,
            );
            if err != 0 || actual_sd.is_null() {
                return Err(CryptoError::Permission("无法读取文件 Windows 权限".to_string()));
            }
            let mut control: u16 = 0;
            let mut rev: u32 = 0;
            let ok_ctrl = GetSecurityDescriptorControl(actual_sd, &mut control, &mut rev) != 0;
            let actual_sddl = sd_to_sddl(actual_sd);
            let mut owner_ptr: *mut c_void = ptr::null_mut();
            let mut owner_def: i32 = 0;
            let ok_owner =
                GetSecurityDescriptorOwner(actual_sd, &mut owner_ptr, &mut owner_def) != 0
                    && !owner_ptr.is_null();
            let owner_sid = if ok_owner {
                let mut sp: *mut u16 = ptr::null_mut();
                if ConvertSidToStringSidW(owner_ptr, &mut sp) != 0 && !sp.is_null() {
                    let s = wide_ptr_to_string(sp);
                    let _ = LocalFree(sp as *mut c_void);
                    s
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            let _ = LocalFree(actual_sd);

            let actual_sddl = actual_sddl?;
            let wanted_aces = extract_aces(&wanted_sddl);
            let actual_aces = extract_aces(&actual_sddl);
            if !ok_ctrl
                || owner_sid != sid
                || (control & SE_DACL_PROTECTED) == 0
                || wanted_aces.is_empty()
                || actual_aces != wanted_aces
            {
                return Err(CryptoError::Permission(
                    "文件必须仅允许当前 Windows 用户访问".to_string(),
                ));
            }
        }
        Ok(())
    }

    pub fn protect_owner_only(path: &Path) -> Result<(), CryptoError> {
        let sid = current_user_sid_string()?;
        let wanted_sddl: Vec<u16> = format!("O:{sid}D:P(A;;FA;;;{sid})")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let wide_path = to_wide(path);
        unsafe {
            let mut sd: *mut c_void = ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wanted_sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            ) == 0
                || sd.is_null()
            {
                return Err(CryptoError::Permission("无法构建 Windows 安全描述符".to_string()));
            }

            let mut dacl_present: i32 = 0;
            let mut dacl: *mut c_void = ptr::null_mut();
            let mut dacl_defaulted: i32 = 0;
            if GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) == 0
                || dacl_present == 0
            {
                let _ = LocalFree(sd);
                return Err(CryptoError::Permission("无法获取目标 DACL".to_string()));
            }

            let mut owner: *mut c_void = ptr::null_mut();
            let mut owner_defaulted: i32 = 0;
            let _ = GetSecurityDescriptorOwner(sd, &mut owner, &mut owner_defaulted);

            let err = SetNamedSecurityInfoW(
                wide_path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                dacl,
                ptr::null_mut(),
            );
            let _ = LocalFree(sd);
            if err != 0 {
                return Err(CryptoError::Permission(format!(
                    "SetNamedSecurityInfoW 失败: code={err}"
                )));
            }
        }
        check_owner_only(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_format_compatibility() {
        let dir = std::env::temp_dir().join(format!("beeftv-crypto-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let plain = "sk-beeftv-test-secret-123456";
        let encrypted = encrypt(&dir, plain).unwrap();
        assert!(encrypted.starts_with(PREFIX));
        assert!(!encrypted.contains('='), "RawStdEncoding must not include padding");

        let decrypted = decrypt(&dir, &encrypted).unwrap();
        assert_eq!(decrypted, plain);

        assert_eq!(encrypt(&dir, "").unwrap(), "");
        assert_eq!(decrypt(&dir, "").unwrap(), "");

        // 验证密钥权限已受保护
        assert!(check_private_permissions(&dir.join(KEY_FILENAME)).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decrypt_does_not_create_missing_key() {
        let dir = std::env::temp_dir().join(format!("beeftv-crypto-nokey-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let fake = format!("{PREFIX}{}", STANDARD_NO_PAD.encode([0u8; 32]));
        assert!(decrypt(&dir, &fake).is_err());
        assert!(!dir.join(KEY_FILENAME).exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
