//! Уведомления Windows от Джарвиса (задача Клоду, таймеры, самопроверка, немой микрофон): показываются в своём
//! потоке — ядро не ждёт COM. Значок — реактор, записанный в .ico.

use std::path::{Path, PathBuf};

/// Идентификатор приложения в уведомлениях (имя «Джарвис» — в реестре).
pub const APP_ID: &str = "Jarvis.Assistant";
pub const APP_NAME: &str = "Джарвис";
/// Все уведомления о задаче Клоду — с одной меткой: новое заменяет
/// прежнее, в центре уведомлений виден последний статус.
pub const CLAUDE_TAG: &str = "jarvis-claude";
/// Сработавшие таймеры.
pub const TIMER_TAG: &str = "jarvis-timer";
/// Неполадки, найденные самопроверкой при запуске.
pub const STARTUP_TAG: &str = "jarvis-startup";
/// Дневной лимит расхода на нейросеть (80 % и исчерпан).
pub const LIMIT_TAG: &str = "jarvis-limit";
/// Тихий режим включён.
pub const QUIET_TAG: &str = "jarvis-quiet";
/// Микрофон присылает полную тишину (выключен на гарнитуре).
pub const MIC_TAG: &str = "jarvis-mic";
/// Записи заметки, когда сказать их нельзя (тихий режим, голоса нет).
pub const NOTES_TAG: &str = "jarvis-notes";

/// Показать уведомление (в своём потоке; ошибка — в лог).
pub fn notify(icon: Option<PathBuf>, title: String, body: String, tag: &'static str, silent: bool) {
    let spawned = std::thread::Builder::new()
        .name("jarvis-toast".into())
        .spawn(move || {
            let app = jarvis_platform::ToastApp {
                id: APP_ID,
                name: APP_NAME,
                icon: icon.as_deref(),
            };
            let toast = jarvis_platform::Toast {
                title: &title,
                body: &body,
                tag,
                silent,
            };
            match std::panic::catch_unwind(|| jarvis_platform::show_toast(&app, &toast)) {
                Ok(Ok(())) => tracing::debug!(%title, "уведомление показано"),
                Ok(Err(e)) => {
                    tracing::warn!(error = %jarvis_core::error_chain(&e), %title, "уведомление не показано")
                }
                Err(_) => tracing::error!(%title, "уведомление: паника"),
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "уведомление: поток не запустился");
    }
}

/// Записать значок (RGBA без предумножения, квадрат `size`) в .ico.
pub fn write_icon(path: &Path, rgba: &[u8], size: u32) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, ico_bytes(rgba, size))
}

/// .ico с одним 32-битным изображением (BMP внутри, прозрачность — альфа).
pub fn ico_bytes(rgba: &[u8], size: u32) -> Vec<u8> {
    let side = size as usize;
    let mask_row = side.div_ceil(32) * 4;
    let pixels = side * side * 4;
    let image_len = 40 + pixels + mask_row * side;
    let mut out = Vec::with_capacity(22 + image_len);
    // ICONDIR: зарезервировано, тип 1 (значок), одно изображение.
    out.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    // ICONDIRENTRY: 256 записывается как 0.
    let dim = if size >= 256 { 0 } else { size as u8 };
    out.extend_from_slice(&[dim, dim, 0, 0]);
    out.extend_from_slice(&1u16.to_le_bytes()); // плоскости
    out.extend_from_slice(&32u16.to_le_bytes()); // бит на пиксель
    out.extend_from_slice(&(image_len as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // смещение изображения
    // BITMAPINFOHEADER: высота удвоена (цвет + маска).
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&(2 * size as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // без сжатия
    out.extend_from_slice(&((pixels + mask_row * side) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 16]); // разрешение и палитра
    // Пиксели BGRA, строки снизу вверх.
    for row in (0..side).rev() {
        for [r, g, b, a] in rgba[row * side * 4..(row + 1) * side * 4]
            .as_chunks::<4>()
            .0
        {
            out.extend_from_slice(&[*b, *g, *r, *a]);
        }
    }
    // Маска AND — нули: прозрачность задаёт альфа-канал.
    out.resize(out.len() + mask_row * side, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_layout_is_valid() {
        let size = 2u32;
        // Левый верхний пиксель красный, остальные прозрачные.
        let mut rgba = vec![0u8; 16];
        rgba[..4].copy_from_slice(&[255, 0, 0, 255]);
        let ico = ico_bytes(&rgba, size);
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(ico[6], 2);
        let image_len = u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(ico[18..22].try_into().unwrap()) as usize;
        assert_eq!(offset, 22);
        assert_eq!(ico.len(), offset + image_len);
        // Строки снизу вверх: красный пиксель — в последней строке, BGRA.
        let pixels = offset + 40;
        assert_eq!(&ico[pixels + 8..pixels + 12], &[0, 0, 255, 255]);
        assert_eq!(&ico[pixels..pixels + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn icon_written_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("j.ico");
        write_icon(&path, &[0; 4 * 4 * 4], 4).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 22);
    }
}
