//! Перестановка ударения в звуках одного слова (IPA espeak-ng голоса).
//!
//! espeak записывает гласную по-разному в зависимости от того, где она стоит
//! относительно ударения («замок»: `zamˈok` ↔ `zˈɑmʌk`). Таблица `vowels.tsv`
//! (её строит `tools/stress/export.py` по сотням тысяч слов, где espeak и словарь
//! ударений согласны) говорит, какой звук даёт буква в каждом положении.
//! При переносе ударения меняются только гласные, чьё положение изменилось;
//! остальные звуки слова остаются ровно такими, какими их дал espeak.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Гласные буквы русского языка.
pub(crate) const VOWEL_LETTERS: &[char] = &['а', 'е', 'ё', 'и', 'о', 'у', 'ы', 'э', 'ю', 'я'];
/// Гласные звуки в записи espeak (все, что встречаются у русского голоса).
const IPA_VOWELS: &[char] = &[
    'a', 'ɑ', 'ʌ', 'ə', 'o', 'ɵ', 'u', 'ʉ', 'i', 'ɪ', 'y', 'ɨ', 'e', 'ɛ', 'æ', 'ʊ', 'ɐ', 'ɔ', 'ɒ',
    'ø', 'ɜ',
];
/// Знак ударения espeak.
pub(crate) const STRESS: char = 'ˈ';

/// Что стоит перед гласной буквой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Ctx {
    /// Начало слова.
    Start,
    /// Другая гласная.
    Vowel,
    /// ъ или ь.
    Sign,
    /// Всегда твёрдая: ж, ш, ц.
    Hard,
    /// Всегда мягкая: ч, щ, й.
    Soft,
    /// Прочие согласные.
    Cons,
}

/// Положение гласной относительно ударения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Pos {
    /// Ударная.
    Stressed,
    /// Сразу перед ударной.
    Pretonic,
    /// Раньше.
    Before,
    /// После ударной, не последняя.
    After,
    /// Последняя гласная, за ней согласные.
    LastClosed,
    /// Последняя буква слова.
    Final,
}

#[derive(Debug, Clone, Copy)]
struct Letter {
    ch: char,
    ctx: Ctx,
    /// Последняя гласная слова: `Some(true)` — и последняя буква, `Some(false)` — за ней согласные.
    last: Option<bool>,
}

fn is_vowel_letter(c: char) -> bool {
    VOWEL_LETTERS.contains(&c)
}

fn is_ipa_vowel(c: char) -> bool {
    IPA_VOWELS.contains(&c)
}

/// Гласные буквы слова (строчными) с тем, что стоит перед ними.
fn letters(word: &[char]) -> Vec<Letter> {
    let mut out = Vec::new();
    for (i, &ch) in word.iter().enumerate() {
        if !is_vowel_letter(ch) {
            continue;
        }
        let ctx = match i.checked_sub(1).map(|p| word[p]) {
            None | Some('-') => Ctx::Start,
            Some(p) if is_vowel_letter(p) => Ctx::Vowel,
            Some('ъ' | 'ь') => Ctx::Sign,
            Some('ж' | 'ш' | 'ц') => Ctx::Hard,
            Some('ч' | 'щ' | 'й') => Ctx::Soft,
            Some(_) => Ctx::Cons,
        };
        let rest = &word[i + 1..];
        let last = if rest.is_empty() {
            Some(true)
        } else if !rest.iter().any(|&c| is_vowel_letter(c)) {
            Some(false)
        } else {
            None
        };
        out.push(Letter { ch, ctx, last });
    }
    out
}

/// Сколько гласных букв в слове.
pub(crate) fn vowel_letters(word: &str) -> usize {
    word.chars()
        .filter(|c| is_vowel_letter(c.to_lowercase().next().unwrap_or(*c)))
        .count()
}

/// Сколько гласных звуков в записи слова.
pub(crate) fn ipa_vowels(ipa: &str) -> usize {
    ipa.chars().filter(|&c| is_ipa_vowel(c)).count()
}

/// Номера (по порядку) гласных звуков, перед которыми стоит знак ударения.
pub(crate) fn stressed_vowels(ipa: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut pending = false;
    let mut n = 0;
    for c in ipa.chars() {
        if c == STRESS {
            pending = true;
        } else if is_ipa_vowel(c) {
            if pending {
                out.push(n);
                pending = false;
            }
            n += 1;
        }
    }
    out
}

fn position(i: usize, stress: usize, letter: &Letter) -> Pos {
    if i == stress {
        Pos::Stressed
    } else if i + 1 == stress {
        Pos::Pretonic
    } else if i < stress {
        Pos::Before
    } else {
        match letter.last {
            Some(true) => Pos::Final,
            Some(false) => Pos::LastClosed,
            None => Pos::After,
        }
    }
}

/// Таблица «буква, положение, что перед ней → звук» (`None` в ключе — по букве
/// и положению, когда точного сочетания нет).
type VowelTable = HashMap<(char, Pos, Option<Ctx>), char>;

fn table() -> &'static VowelTable {
    static TABLE: OnceLock<VowelTable> = OnceLock::new();
    TABLE.get_or_init(|| parse_table(include_str!("vowels.tsv")))
}

fn parse_table(text: &str) -> VowelTable {
    let mut out = HashMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [letter, pos, ctx, sound] = fields[..] else {
            continue;
        };
        let (Some(letter), Some(sound)) = (single(letter), single(sound)) else {
            continue;
        };
        let pos = match pos {
            "S" => Pos::Stressed,
            "P1" => Pos::Pretonic,
            "P" => Pos::Before,
            "T" => Pos::After,
            "L" => Pos::LastClosed,
            "F" => Pos::Final,
            _ => continue,
        };
        let ctx = match ctx {
            "*" => None,
            "start" => Some(Ctx::Start),
            "vowel" => Some(Ctx::Vowel),
            "sign" => Some(Ctx::Sign),
            "hard" => Some(Ctx::Hard),
            "soft" => Some(Ctx::Soft),
            "cons" => Some(Ctx::Cons),
            _ => continue,
        };
        out.insert((letter, pos, ctx), sound);
    }
    out
}

fn single(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Звуки слова `ipa` (ровно одно ударение) → те же звуки с ударением на гласной
/// номер `target` (с нуля). `word` — слово строчными буквами, только кириллица.
/// `None` — слово не разложить (число гласных букв и звуков не совпадает и т. п.).
pub(crate) fn restress(word: &str, ipa: &str, target: usize) -> Option<String> {
    let word: Vec<char> = word.chars().collect();
    let vowels = letters(&word);
    let mut chars: Vec<char> = ipa.chars().collect();
    let nuclei: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(_, c)| is_ipa_vowel(**c))
        .map(|(i, _)| i)
        .collect();
    let stressed = stressed_vowels(ipa);
    let [old] = stressed[..] else {
        return None;
    };
    if nuclei.len() != vowels.len() || target >= vowels.len() {
        return None;
    }
    if old == target {
        return Some(ipa.to_owned());
    }
    // «ё» всегда ударная, и как она звучит без ударения, таблица не знает.
    if vowels.iter().any(|l| l.ch == 'ё') {
        return None;
    }
    let table = table();
    for (i, letter) in vowels.iter().enumerate() {
        let before = position(i, old, letter);
        let after = position(i, target, letter);
        if before == after {
            continue;
        }
        let sound = table
            .get(&(letter.ch, after, Some(letter.ctx)))
            .or_else(|| table.get(&(letter.ch, after, None)));
        if let Some(&sound) = sound {
            chars[nuclei[i]] = sound;
        }
    }
    // Новый знак — перед ударной гласной, у йотированной в начале слога — перед j.
    let k = nuclei[target];
    let letter = vowels[target];
    let iotated = matches!(letter.ch, 'е' | 'ё' | 'ю' | 'я')
        && matches!(letter.ctx, Ctx::Start | Ctx::Vowel | Ctx::Sign);
    let at = if k > 0 && chars[k - 1] == 'j' && iotated {
        k - 1
    } else {
        k
    };
    let mut out = String::with_capacity(ipa.len() + 2);
    for (i, &c) in chars.iter().enumerate() {
        if i == at {
            out.push(STRESS);
        }
        if c != STRESS {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_words_are_restressed() {
        assert_eq!(restress("замок", "zamˈok", 0).as_deref(), Some("zˈɑmʌk"));
        assert_eq!(restress("замок", "zˈɑmʌk", 1).as_deref(), Some("zamˈok"));
        assert_eq!(restress("мука", "mˈuka", 1).as_deref(), Some("mukˈɑ"));
        // Тот же номер — без изменений.
        assert_eq!(restress("замок", "zamˈok", 1).as_deref(), Some("zamˈok"));
    }

    #[test]
    fn unsuitable_words_are_refused() {
        // Номер за пределами слова.
        assert_eq!(restress("замок", "zamˈok", 2), None);
        // Два ударения.
        assert_eq!(restress("северо", "sʲˈevʲirˈo", 0), None);
        // Число гласных не совпало.
        assert_eq!(restress("биос", "bʲˈos", 0), None);
        // В слове «ё»: ударение с неё не переносим.
        assert_eq!(restress("вёдра", "vʲˈɵdra", 1), None);
    }

    #[test]
    fn iotated_vowel_gets_mark_before_j() {
        // «яблоко»: ударение на первую «я» — знак перед j.
        let out = restress("яблоко", "jabɭˈokʌ", 0).unwrap_or_default();
        assert!(out.starts_with("ˈj"), "{out}");
    }

    #[test]
    fn stressed_vowels_are_counted() {
        assert_eq!(stressed_vowels("zamˈok"), vec![1]);
        assert_eq!(stressed_vowels("ˈjasnʌ"), vec![0]);
        assert_eq!(stressed_vowels("pˈomʌjˈemu"), vec![0, 2]);
        assert_eq!(ipa_vowels("pˈomʌjˈemu"), 4);
        assert_eq!(vowel_letters("По-моему"), 4);
    }

    /// Образцы из `tools/stress/export.py`: перестановка на Rust даёт ровно то же,
    /// что образец на Python (а он в 99 % случаев — ровно звуки espeak).
    #[test]
    fn matches_reference_cases() {
        let cases = include_str!("restress_cases.tsv");
        let mut n = 0;
        for line in cases.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let [word, wrong, target, expected] = f[..] else {
                panic!("плохая строка: {line}");
            };
            let target: usize = target.parse().unwrap();
            assert_eq!(
                restress(word, wrong, target).as_deref(),
                Some(expected),
                "{word}: {wrong} → {target}"
            );
            n += 1;
        }
        assert!(n >= 300, "образцов мало: {n}");
    }
}
