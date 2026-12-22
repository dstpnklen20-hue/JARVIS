//! Файл заметки (Markdown, например в Obsidian): дописать запись, прочитать
//! последние. Без окон и нажатий — только файл.
//!
//! Запись — строка «<prefix>ДД.ММ.ГГГГ ЧЧ:ММ — текст». Если в конце файла
//! подвал Obsidian («---», затем «**Связи:** …»), запись встаёт перед ним.

use std::io::{self, Write};
use std::path::Path;

/// Разделитель даты и текста в записи.
const STAMP_SEP: &str = " — ";

/// Дописать строку в файл (файла нет — создать; папки нет — ошибка).
pub fn append_entry(file: &Path, line: &str) -> io::Result<()> {
    let line = line.replace(['\r', '\n'], " ");
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let Some(footer) = footer_start(&text) else {
        // Подвала нет — просто дописать в конец.
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        let newline = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let gap = paragraph_gap(&text);
        return f.write_all(format!("{newline}{gap}{line}\n").as_bytes());
    };
    let body = text[..footer].trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(text.len() + line.len() + 4);
    if !body.is_empty() {
        out.push_str(body);
        out.push('\n');
        out.push_str(paragraph_gap(body));
    }
    out.push_str(&line);
    out.push_str("\n\n");
    out.push_str(&text[footer..]);
    write_atomically(file, &out)
}

/// Пустая строка перед первой записью, если файл кончается обычным текстом,
/// а не пунктом списка (иначе запись слипнется с абзацем).
fn paragraph_gap(text: &str) -> &'static str {
    match text.lines().rev().find(|l| !l.trim().is_empty()) {
        Some(last)
            if !last.trim_start().starts_with(['-', '*', '+']) && !text.ends_with("\n\n") =>
        {
            "\n"
        }
        _ => "",
    }
}

/// Последние `count` записей (строки с `prefix`, без него), новые первыми.
pub fn last_entries(file: &Path, prefix: &str, count: usize) -> io::Result<Vec<String>> {
    let text = std::fs::read_to_string(file)?;
    let body = without_footer(&text);
    let entries: Vec<String> = body
        .lines()
        .filter_map(|l| l.strip_prefix(prefix))
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    Ok(entries.into_iter().rev().take(count).collect())
}

/// Запись без даты в начале («14.12.2026 15:30 — текст» → «текст»): вслух
/// дата длинная и не нужна.
pub fn entry_text(entry: &str) -> &str {
    match entry.split_once(STAMP_SEP) {
        Some((stamp, text)) if looks_like_stamp(stamp) => text.trim(),
        _ => entry,
    }
}

fn looks_like_stamp(s: &str) -> bool {
    !s.is_empty()
        && s.chars().any(|c| c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ':' | ' ' | '-'))
}

/// Текст заметки без подвала «---», «**Связи:** …».
pub fn without_footer(text: &str) -> &str {
    &text[..footer_start(text).unwrap_or(text.len())]
}

/// Начало подвала: последняя строка «---», после которой есть «**Связи:**».
fn footer_start(text: &str) -> Option<usize> {
    let mut found = None;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == "---" {
            found = Some(pos);
        }
        pos += line.len();
    }
    let start = found?;
    text[start..].contains("**Связи:**").then_some(start)
}

/// Записать файл целиком: во временный рядом, затем переименовать — файл
/// не останется наполовину записанным.
fn write_atomically(file: &Path, text: &str) -> io::Result<()> {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = file.with_file_name(format!(".{name}.jarvis-tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn appends_to_plain_file_and_creates_missing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("идеи.md");
        append_entry(&file, "- 01.12.2026 10:00 — первая").unwrap();
        std::fs::write(&file, "# Идеи\n- 01.12.2026 10:00 — первая").unwrap();
        append_entry(&file, "- 02.12.2026 11:00 — вторая\nстрока").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "# Идеи\n- 01.12.2026 10:00 — первая\n- 02.12.2026 11:00 — вторая строка\n"
        );
        let missing = dir.path().join("нет").join("идеи.md");
        assert!(append_entry(&missing, "- x").is_err());
    }

    #[test]
    fn entry_goes_above_obsidian_footer() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("идеи.md");
        let head = "# Идеи\n\n---\nразделитель в тексте\n\n- 01.12.2026 10:00 — первая\n";
        let footer = "---\n**Связи:** ↑ [[Главная]]\n";
        std::fs::write(&file, format!("{head}\n{footer}")).unwrap();
        append_entry(&file, "- 02.12.2026 11:00 — вторая").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{head}- 02.12.2026 11:00 — вторая\n\n{footer}")
        );
        let last = last_entries(&file, "- ", 5).unwrap();
        assert_eq!(
            last,
            vec!["02.12.2026 11:00 — вторая", "01.12.2026 10:00 — первая"]
        );
        assert_eq!(last_entries(&file, "- ", 1).unwrap().len(), 1);
        // После абзаца — через пустую строку, дальше — подряд.
        std::fs::write(&file, format!("# Идеи\n\nАбзац.\n\n{footer}")).unwrap();
        append_entry(&file, "- a").unwrap();
        append_entry(&file, "- b").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("# Идеи\n\nАбзац.\n\n- a\n- b\n\n{footer}")
        );
        std::fs::write(&file, "Абзац.\n").unwrap();
        append_entry(&file, "- a").unwrap();
        append_entry(&file, "- b").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "Абзац.\n\n- a\n- b\n"
        );
        // Пустое тело: запись — первая строка.
        std::fs::write(&file, footer).unwrap();
        append_entry(&file, "- x").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("- x\n\n{footer}")
        );
    }

    #[test]
    fn spoken_entry_drops_the_stamp() {
        assert_eq!(entry_text("14.12.2026 15:30 — купить чай"), "купить чай");
        assert_eq!(entry_text("мысль — без даты"), "мысль — без даты");
    }
}
