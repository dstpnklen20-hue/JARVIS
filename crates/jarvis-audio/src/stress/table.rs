//! Отсортированная таблица «ключ<TAB>значение» в памяти: поиск двоичный,
//! без разбора миллиона строк в хеш-таблицу (быстрее загрузка, меньше памяти).

use std::io::Read as _;

pub(crate) struct SortedTable {
    text: String,
    /// Начала строк в `text`.
    lines: Vec<u32>,
}

impl SortedTable {
    /// Из текста, отсортированного по байтам ключа (так пишет `tools/stress/build.py`).
    pub(crate) fn from_text(text: String) -> Self {
        let mut lines = Vec::new();
        let mut start = 0usize;
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                if i > start {
                    lines.push(u32::try_from(start).unwrap_or(u32::MAX));
                }
                start = i + 1;
            }
        }
        if start < text.len() {
            lines.push(u32::try_from(start).unwrap_or(u32::MAX));
        }
        Self { text, lines }
    }

    /// Из сжатого gzip текста.
    pub(crate) fn from_gzip(bytes: &[u8]) -> std::io::Result<Self> {
        let mut text = String::new();
        flate2::read::GzDecoder::new(bytes).read_to_string(&mut text)?;
        if text.len() >= u32::MAX as usize {
            return Err(std::io::Error::other("таблица больше 4 ГБ"));
        }
        Ok(Self::from_text(text))
    }

    fn line(&self, i: usize) -> (&str, &str) {
        let start = self.lines[i] as usize;
        let rest = &self.text[start..];
        let line = rest.split('\n').next().unwrap_or_default();
        line.split_once('\t').unwrap_or((line, ""))
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        let i = self
            .lines
            .partition_point(|&s| self.key_at(s as usize).as_bytes() < key.as_bytes());
        let (k, v) = (i < self.lines.len()).then(|| self.line(i))?;
        (k == key).then_some(v)
    }

    fn key_at(&self, start: usize) -> &str {
        let rest = &self.text[start..];
        let end = rest.find(['\t', '\n']).unwrap_or(rest.len());
        &rest[..end]
    }

    pub(crate) fn len(&self) -> usize {
        self.lines.len()
    }

    /// Ключи идут строго по возрастанию (иначе двоичный поиск врёт).
    #[cfg(test)]
    pub(crate) fn is_sorted(&self) -> bool {
        self.lines
            .windows(2)
            .all(|w| self.key_at(w[0] as usize).as_bytes() < self.key_at(w[1] as usize).as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_keys() {
        let t = SortedTable::from_text("а\t1\nбег\t0\nбеги\t1\nя\t0".to_owned());
        assert_eq!(t.len(), 4);
        assert!(t.is_sorted());
        assert_eq!(t.get("бег"), Some("0"));
        assert_eq!(t.get("беги"), Some("1"));
        assert_eq!(t.get("я"), Some("0"));
        assert_eq!(t.get("а"), Some("1"));
        assert_eq!(t.get("бе"), None);
        assert_eq!(t.get("ю"), None);
        assert_eq!(t.get(""), None);
    }

    #[test]
    fn empty_table() {
        let t = SortedTable::from_text(String::new());
        assert_eq!(t.len(), 0);
        assert_eq!(t.get("а"), None);
    }
}
