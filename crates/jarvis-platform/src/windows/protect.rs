//! Шифрование данных ключом учётной записи Windows (DPAPI): расшифровать
//! может только тот же пользователь на том же компьютере. Ключ хранит
//! Windows — в программе и файлах его нет.

use windows_sys::Win32::Foundation::{GetLastError, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use crate::PlatformError;

/// Зашифровать `data` ключом текущего пользователя.
pub fn protect(data: &[u8]) -> Result<Vec<u8>, PlatformError> {
    let input = blob(data)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` указывает на живой срез `data` нужной длины (функция
    // его только читает); необязательные указатели — null; `output`
    // заполняет функция, буфер освобождается в `take`.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(last_error("CryptProtectData"));
    }
    Ok(take(output))
}

/// Расшифровать то, что зашифровал [`protect`] (тот же пользователь).
pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, PlatformError> {
    let input = blob(data)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: как в `protect`; описание данных не запрашивается (null).
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(last_error("CryptUnprotectData"));
    }
    Ok(take(output))
}

fn blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB, PlatformError> {
    let len = u32::try_from(data.len()).map_err(|_| PlatformError::Win32 {
        call: "CRYPT_INTEGER_BLOB",
        code: 0,
    })?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        // Функции DPAPI вход не меняют; *mut — только из-за общей структуры.
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Скопировать результат DPAPI и освободить его буфер.
fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if output.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: при успехе DPAPI выделил `cbData` байт по `pbData`.
    let bytes =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    // SAFETY: буфер выделен DPAPI через LocalAlloc — освобождается LocalFree, один раз.
    unsafe {
        LocalFree(output.pbData as HLOCAL);
    }
    bytes
}

fn last_error(call: &'static str) -> PlatformError {
    // SAFETY: без аргументов, читает код ошибки потока.
    let code = unsafe { GetLastError() };
    PlatformError::Win32 { call, code }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let text = "Пары по сопромату — по средам".as_bytes();
        let sealed = protect(text).unwrap();
        assert_ne!(sealed.as_slice(), text);
        assert_eq!(unprotect(&sealed).unwrap(), text);
        assert_eq!(unprotect(&protect(b"").unwrap()).unwrap(), b"");
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(unprotect(b"{\"facts\": []}").is_err());
    }
}
