//! Ударения и «ё» для синтеза речи (этап 1, `docs/STRESS_PLAN.md`).
//!
//! Голос Piper получает звуки от espeak-ng, а тот часто ошибается в ударениях
//! и не знает, где «е» читается как «ё». Здесь:
//! - «ё» возвращается в текст по словарю однозначных слов RUAccent (MIT);
//! - ударение берётся из словаря исправлений (слова, где espeak ставит его не там,
//!   где словарь RUAccent), из ваших слов (`voice.stress_words`) или из знака
//!   ударения в самом тексте («за́мок» — U+0301 после гласной);
//! - в звуках espeak ударение переносится (`restress`), и звуки идут голосу
//!   напрямую (`piper`) — остальные слова звучат ровно как раньше.
//!
//! Таблицы строит `tools/stress/build.py`, они вшиты в программу.

mod piper;
mod restress;
mod table;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub use piper::Restressed;
pub(crate) use piper::{Sentence, sentences};
use restress::VOWEL_LETTERS;
use table::SortedTable;

/// Знак ударения в тексте (combining acute accent): «за́мок».
pub const ACUTE: char = '\u{301}';

/// Слова, где espeak ставит ударение не там, где словарь: «слово<TAB>номер ударной гласной».
static FIXES_GZ: &[u8] = include_bytes!("fixes.tsv.gz");
/// Однозначные слова с «ё»: «слово с е<TAB>слово с ё».
static YO_GZ: &[u8] = include_bytes!("yo.tsv.gz");

/// Словари ударений и «ё».
pub struct Accents {
    fixes: SortedTable,
    yo: SortedTable,
    /// Ваши слова: слово строчными → номер ударной гласной.
    user: HashMap<String, usize>,
}

impl Accents {
    /// Вшитые словари и ваши слова («з+амок»: «+» перед ударной гласной).
    /// Слова с ошибкой пропускаются (их отмечает проверка конфига).
    pub fn load(user_words: &[String]) -> std::io::Result<Self> {
        let user = user_words.iter().filter_map(|w| parse_marked(w)).collect();
        Ok(Self {
            fixes: SortedTable::from_gzip(FIXES_GZ)?,
            yo: SortedTable::from_gzip(YO_GZ)?,
            user,
        })
    }

    /// Только ваши слова, без словарей (для тестов).
    #[cfg(test)]
    pub(crate) fn only_user(user_words: &[&str]) -> Self {
        Self {
            fixes: SortedTable::from_text(String::new()),
            yo: SortedTable::from_text(String::new()),
            user: user_words.iter().filter_map(|w| parse_marked(w)).collect(),
        }
    }

    /// Номер ударной гласной слова (строчными), если его надо поправить.
    pub fn stress_of(&self, word: &str) -> Option<usize> {
        if let Some(&n) = self.user.get(word) {
            return Some(n);
        }
        self.fixes.get(word)?.parse().ok()
    }

    /// Текст с «ё» там, где без неё слово не прочитать иначе («ее» → «её»).
    pub fn restore_yo(&self, text: &str) -> String {
        self.restore_yo_except(text, &HashMap::new())
    }

    /// То же, но слова с ударением из текста (`marks`, байтовое начало слова) и
    /// ваши слова не трогаются: ударение задано для формы с «е» («ведра́», не «вёдра»).
    /// Длина текста в байтах не меняется («е» и «ё» — по два байта).
    pub(crate) fn restore_yo_except(&self, text: &str, marks: &HashMap<usize, usize>) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find(is_cyrillic) {
            out.push_str(&rest[..start]);
            let word_len = rest[start..]
                .find(|c: char| !is_cyrillic(c))
                .unwrap_or(rest.len() - start);
            let word = &rest[start..start + word_len];
            let marked = marks.contains_key(&out.len());
            match self.yo_form(word).filter(|_| !marked) {
                Some(yo) => out.push_str(&yo),
                None => out.push_str(word),
            }
            rest = &rest[start + word_len..];
        }
        out.push_str(rest);
        out
    }

    fn yo_form(&self, word: &str) -> Option<String> {
        if !word.chars().any(|c| matches!(c, 'е' | 'Е')) {
            return None;
        }
        let lower = word.to_lowercase();
        if self.user.contains_key(&lower) {
            return None;
        }
        let yo = self.yo.get(&lower)?;
        if yo.chars().count() != word.chars().count() {
            return None;
        }
        // Регистр — как в исходном слове.
        Some(
            word.chars()
                .zip(yo.chars())
                .map(|(orig, new)| match (orig, new) {
                    ('Е', 'ё') => 'Ё',
                    ('е', 'ё') => 'ё',
                    _ => orig,
                })
                .collect(),
        )
    }

    pub(crate) fn len(&self) -> (usize, usize, usize) {
        (self.fixes.len(), self.yo.len(), self.user.len())
    }
}

/// Словари для синтеза по настройкам голоса: `None` — выключено
/// (`voice.stress = false`) или не загрузилось (причина — в журнал).
pub fn from_config(voice: &jarvis_core::config::Voice) -> Option<Arc<Accents>> {
    voice
        .stress
        .then(|| load_or_log(&voice.stress_words))
        .flatten()
}

/// Словари с вашими словами; не загрузились — `None` и запись в журнал.
/// Распакованные словари остаются в памяти процесса (~35 МБ): голос выгружается
/// после простоя, а повторная распаковка задержала бы первый ответ (~0,1 с).
pub fn load_or_log(user_words: &[String]) -> Option<Arc<Accents>> {
    static CACHE: Mutex<Option<(Vec<String>, Arc<Accents>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((words, accents)) = cache.as_ref()
        && words.as_slice() == user_words
    {
        return Some(Arc::clone(accents));
    }
    let started = std::time::Instant::now();
    match Accents::load(user_words) {
        Ok(accents) => {
            let (fixes, yo, user) = accents.len();
            tracing::info!(target: "tts", fixes, yo, user, ms = started.elapsed().as_millis(), "словари ударений загружены");
            let accents = Arc::new(accents);
            *cache = Some((user_words.to_vec(), Arc::clone(&accents)));
            Some(accents)
        }
        Err(e) => {
            tracing::warn!(target: "tts", error = %jarvis_core::error_chain(&e), "словари ударений не загрузились — звуки как у espeak");
            None
        }
    }
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё')
}

/// «з+амок» → («замок», 0): см. [`jarvis_core::config::parse_stress_word`].
pub use jarvis_core::config::parse_stress_word as parse_marked;

/// Знаки ударения в тексте: текст без них и для каждого отмеченного слова —
/// байтовое начало слова (в новом тексте) и номер ударной гласной.
pub(crate) fn take_acute_marks(text: &str) -> (String, HashMap<usize, usize>) {
    if !text.contains(ACUTE) {
        return (text.to_owned(), HashMap::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut marks = HashMap::new();
    let mut word_start = None;
    let mut vowels = 0;
    for c in text.chars() {
        if c == ACUTE {
            // Знак после гласной текущего слова: она ударная.
            if let (Some(start), Some(prev)) = (word_start, out.chars().next_back()) {
                let prev: char = prev;
                if VOWEL_LETTERS.contains(&prev.to_lowercase().next().unwrap_or(prev)) {
                    marks.insert(start, vowels - 1);
                }
            }
            continue;
        }
        if is_cyrillic(c) || (c == '-' && word_start.is_some()) {
            if word_start.is_none() {
                word_start = Some(out.len());
                vowels = 0;
            }
            if VOWEL_LETTERS.contains(&c.to_lowercase().next().unwrap_or(c)) {
                vowels += 1;
            }
        } else {
            word_start = None;
        }
        out.push(c);
    }
    (out, marks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_words_are_parsed() {
        assert_eq!(parse_marked("з+амок"), Some(("замок".into(), 0)));
        assert_eq!(parse_marked(" Мук+а "), Some(("мука".into(), 1)));
        assert_eq!(parse_marked("+ёлка"), Some(("ёлка".into(), 0)));
        assert_eq!(parse_marked("замок"), None);
        assert_eq!(parse_marked("за+м+ок"), None);
        assert_eq!(parse_marked("за+мок"), None, "«+» перед согласной");
        assert_eq!(parse_marked("lo+ck"), None);
        assert_eq!(parse_marked("+"), None);
    }

    #[test]
    fn acute_marks_are_taken() {
        let (text, marks) = take_acute_marks("Старый за\u{301}мок и мука\u{301}.");
        assert_eq!(text, "Старый замок и мука.");
        let zamok = text.find("замок").unwrap();
        let muka = text.find("мука").unwrap();
        assert_eq!(marks.get(&zamok), Some(&0));
        assert_eq!(marks.get(&muka), Some(&1));
        assert_eq!(marks.len(), 2);
        // Знак не после гласной — просто убирается.
        let (text, marks) = take_acute_marks("м\u{301}ир");
        assert_eq!(text, "мир");
        assert!(marks.is_empty());
    }

    #[test]
    fn yo_is_not_restored_in_marked_or_user_words() {
        let mut accents = Accents::only_user(&["ведр+а"]);
        accents.yo = SortedTable::from_text("ведра\tвёдра\nеж\tёж\n".to_owned());
        assert_eq!(accents.restore_yo("ведра и еж"), "ведра и ёж", "ваше слово");
        let mut accents = Accents::only_user(&[]);
        accents.yo = SortedTable::from_text("ведра\tвёдра\n".to_owned());
        let (text, marks) = take_acute_marks("нет ведра\u{301}, ведра");
        assert_eq!(accents.restore_yo_except(&text, &marks), "нет ведра, вёдра");
    }

    #[test]
    fn builtin_tables_load_and_answer() {
        let accents = Accents::load(&["з+амок".to_owned()]).unwrap();
        let (fixes, yo, user) = accents.len();
        assert!(fixes > 500_000, "исправлений {fixes}");
        assert!(yo > 50_000, "ё-слов {yo}");
        assert_eq!(user, 1);
        assert!(accents.fixes.is_sorted());
        assert!(accents.yo.is_sorted());
        // «перед»: espeak — перЕд, словарь — пЕред.
        assert_eq!(accents.stress_of("перед"), Some(0));
        assert_eq!(accents.stress_of("замок"), Some(0));
        assert_eq!(accents.stress_of("словонет"), None);
        assert_eq!(
            accents.restore_yo("Ее елка идет, Ежик. Все берет."),
            "Её ёлка идёт, Ёжик. Все берет."
        );
    }
}
