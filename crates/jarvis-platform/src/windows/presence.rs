//! Присутствие человека: давно ли трогали клавиатуру и мышь, можно ли
//! беспокоить (не полноэкранная игра или фильм, не презентация), не занят ли
//! микрофон другой программой (звонок). Для инициативы Джарвиса — заговорить
//! самому, только когда это уместно.

use std::time::Duration;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::Shell::{
    QUERY_USER_NOTIFICATION_STATE, QUNS_ACCEPTS_NOTIFICATIONS, SHQueryUserNotificationState,
};

/// Сколько прошло с последнего нажатия клавиши или движения мыши.
/// `None` — Windows не ответила.
pub fn user_idle() -> Option<Duration> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` — живая структура нужного размера (cbSize задан),
    // функция только пишет в неё.
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if ok == 0 {
        return None;
    }
    // SAFETY: без аргументов, только читает счётчик.
    let now = unsafe { GetTickCount() };
    // Оба счётчика 32-битные и переполняются через 49,7 суток — разность
    // по модулю остаётся верной.
    Some(Duration::from_millis(u64::from(
        now.wrapping_sub(info.dwTime),
    )))
}

/// Windows разрешает уведомления: нет полноэкранной игры или фильма,
/// презентации. Режим «Не беспокоить» Windows 11 сюда, по-видимому, не
/// попадает. При ошибке — `false` (молчать).
pub fn can_disturb() -> bool {
    let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
    // SAFETY: `state` — живая переменная, функция только пишет в неё.
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    hr >= 0 && state == QUNS_ACCEPTS_NOTIFICATIONS
}

/// Разделы, где Windows отмечает, кто пользуется микрофоном (то же, что
/// значок микрофона на панели задач).
const MIC_STORE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

/// Открытый раздел реестра; закрывается сам.
struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Key> {
        let path = super::wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: строка нуль-терминирована и живёт до конца вызова, `key` —
        // живая переменная для результата.
        let code = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ, &mut key) };
        (code == ERROR_SUCCESS).then_some(Key(key))
    }

    /// Имена подразделов.
    fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = [0u16; 512];
        for index in 0.. {
            let mut len = buf.len() as u32;
            // SAFETY: буфер на `len` символов, `len` — живая переменная;
            // остальные необязательные указатели — null.
            let code = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if code != ERROR_SUCCESS {
                break; // ERROR_NO_MORE_ITEMS или ошибка — дальше не читать
            }
            let len = (len as usize).min(buf.len());
            out.push(String::from_utf16_lossy(&buf[..len]));
        }
        out
    }

    /// Значение REG_QWORD в подразделе `sub`.
    fn qword(&self, sub: &str, name: &str) -> Option<u64> {
        let sub = super::wide(sub);
        let name = super::wide(name);
        let mut value = 0u64;
        let mut size = size_of::<u64>() as u32;
        // SAFETY: строки нуль-терминированы; буфер — `value` на `size` байт.
        let code = unsafe {
            RegGetValueW(
                self.0,
                sub.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_QWORD,
                std::ptr::null_mut(),
                (&mut value as *mut u64).cast(),
                &mut size,
            )
        };
        (code == ERROR_SUCCESS).then_some(value)
    }

    /// Пользуется ли микрофоном программа из подраздела `sub` прямо сейчас:
    /// начало отмечено, конца ещё нет.
    fn in_use(&self, sub: &str) -> bool {
        self.qword(sub, "LastUsedTimeStart").is_some_and(|t| t != 0)
            && self.qword(sub, "LastUsedTimeStop") == Some(0)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: раздел открыт RegOpenKeyExW и закрывается один раз.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

/// Микрофоном пользуется другая программа (звонок, запись) — сам Джарвис не
/// в счёт. При ошибке чтения — `false`.
pub fn mic_busy_elsewhere() -> bool {
    let Some(store) = Key::open(HKEY_CURRENT_USER, MIC_STORE) else {
        return false;
    };
    let own = std::env::current_exe()
        .map(|p| p.to_string_lossy().replace('\\', "#").to_lowercase())
        .unwrap_or_default();
    let ours = |name: &str| {
        let name = name.to_lowercase();
        name == own || name.contains("jarvis")
    };
    // Обычные программы — в NonPackaged (путь с «#» вместо «\»), программы из
    // Microsoft Store — прямо в разделе.
    let desktop = Key::open(store.0, "NonPackaged")
        .is_some_and(|k| k.subkeys().iter().any(|n| !ours(n) && k.in_use(n)));
    desktop
        || store
            .subkeys()
            .iter()
            .any(|n| n != "NonPackaged" && !ours(n) && store.in_use(n))
}

#[cfg(test)]
mod tests {
    /// Живая проверка: `cargo test -p jarvis-platform presence -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn presence_is_read() {
        println!(
            "idle {:?}, can disturb {}, mic busy elsewhere {}",
            super::user_idle(),
            super::can_disturb(),
            super::mic_busy_elsewhere()
        );
        assert!(super::user_idle().is_some());
    }
}
