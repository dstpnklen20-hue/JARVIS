//! Уведомления Windows (всплывают в углу экрана и остаются в центре
//! уведомлений). У программы без установщика MSIX своё имя и значок в
//! уведомлении берутся из `HKCU\Software\Classes\AppUserModelId\<id>`.

use std::path::Path;

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

use super::wide;
use crate::PlatformError;

/// Чьё уведомление: идентификатор, имя и значок в заголовке.
#[derive(Debug, Clone)]
pub struct ToastApp<'a> {
    /// Идентификатор приложения (AppUserModelID), например «Jarvis.Assistant».
    pub id: &'a str,
    pub name: &'a str,
    /// Значок (.ico или .png).
    pub icon: Option<&'a Path>,
}

/// Одно уведомление. С тем же `tag` новое заменяет прежнее — в центре
/// уведомлений виден последний статус, а не вся история.
#[derive(Debug, Clone)]
pub struct Toast<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub tag: &'a str,
    /// Без звука (промежуточные статусы).
    pub silent: bool,
}

/// Показать уведомление. Блокирует ненадолго (COM) — звать из своего потока.
pub fn show_toast(app: &ToastApp<'_>, toast: &Toast<'_>) -> Result<(), PlatformError> {
    register(app)?;
    // SAFETY: инициализация COM в текущем потоке; RPC_E_CHANGED_MODE (поток
    // уже инициализирован) тоже годится.
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let shown = show(app.id, &toast_xml(toast), toast.tag);
    if init.is_ok() {
        // SAFETY: парный вызов к успешному CoInitializeEx в этом потоке; все
        // объекты WinRT уже освобождены внутри `show`.
        unsafe { CoUninitialize() };
    }
    shown.map_err(|e| PlatformError::Toast(e.message().to_string()))
}

fn show(app_id: &str, xml: &str, tag: &str) -> windows::core::Result<()> {
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&toast)
}

const GROUP: &str = "jarvis";

/// Имя и значок приложения в реестре (только текущий пользователь).
fn register(app: &ToastApp<'_>) -> Result<(), PlatformError> {
    let key = format!(r"Software\Classes\AppUserModelId\{}", app.id);
    set_string(&key, "DisplayName", app.name)?;
    if let Some(icon) = app.icon {
        set_string(&key, "IconUri", &icon.to_string_lossy())?;
    }
    Ok(())
}

fn set_string(key: &str, name: &str, value: &str) -> Result<(), PlatformError> {
    let (key, name, data) = (wide(key), wide(name), wide(value));
    // SAFETY: строки нуль-терминированы и живут до конца вызова; размер
    // данных — в байтах, с нулём в конце. Ключ создаётся, если его нет.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(PlatformError::Win32 {
            call: "RegSetKeyValueW",
            code,
        })
    }
}

/// XML уведомления: заголовок, текст, звук.
pub(crate) fn toast_xml(toast: &Toast<'_>) -> String {
    let audio = if toast.silent {
        r#"<audio silent="true"/>"#
    } else {
        ""
    };
    format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual>{audio}</toast>"#,
        escape(toast.title),
        escape(toast.body)
    )
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Управляющие символы XML не допускает — кроме перевода строки и табуляции.
            c if c.is_control() && c != '\n' && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escapes_text_and_silences_on_request() {
        let xml = toast_xml(&Toast {
            title: "Клод <работает>",
            body: "правит a&b.rs \"сейчас\"\u{7}",
            tag: "t",
            silent: true,
        });
        assert!(xml.contains("Клод &lt;работает&gt;"), "{xml}");
        assert!(xml.contains("a&amp;b.rs &quot;сейчас&quot; "), "{xml}");
        assert!(xml.contains(r#"<audio silent="true"/>"#), "{xml}");
        let loud = toast_xml(&Toast {
            title: "a",
            body: "b",
            tag: "t",
            silent: false,
        });
        assert!(!loud.contains("audio"), "{loud}");
    }

    /// Вживую: показывает одно уведомление (`cargo test -p jarvis-platform toast_live -- --ignored`).
    #[test]
    #[ignore]
    fn toast_live() {
        let app = ToastApp {
            id: "Jarvis.Assistant",
            name: "Джарвис",
            icon: None,
        };
        show_toast(
            &app,
            &Toast {
                title: "Джарвис: проверка уведомлений",
                body: "Если вы это видите — уведомления работают.",
                tag: "jarvis-test",
                silent: true,
            },
        )
        .unwrap();
    }
}
