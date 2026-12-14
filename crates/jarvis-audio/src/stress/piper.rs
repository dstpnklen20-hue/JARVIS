//! Фразы espeak → предложения звуков для голоса Piper.
//!
//! Повторяет `piper::phonemize_eSpeak` (piper-phonemize в sherpa-onnx 1.13.8):
//! звуки фразы без меток языка «(en)…(ru)», после фразы — её знак (`.` `?` `!`
//! без пробела, `,` `:` `;` с пробелом), предложение кончается на фразе с
//! признаком конца предложения. Разложение NFD, которое делает Piper, здесь не
//! нужно: в звуках espeak нет составных символов (проверено на 60 тыс. фраз и
//! текстах с латиницей, греческим, значками — `tools/stress`, `docs/STRESS_PLAN.md`).
//!
//! До этого в звуках фразы переставляются ударения (`restress`), если слова
//! текста и звуков удалось сопоставить один к одному.

use std::collections::HashMap;

use jarvis_platform::espeak::Clause;

use super::restress;
use super::{Accents, is_cyrillic};

// Коды концов фраз (piper-phonemize, phonemize.hpp).
const INTONATION_FULL_STOP: i32 = 0x0000_0000;
const INTONATION_COMMA: i32 = 0x0000_1000;
const INTONATION_QUESTION: i32 = 0x0000_2000;
const INTONATION_EXCLAMATION: i32 = 0x0000_3000;
const TYPE_CLAUSE: i32 = 0x0004_0000;
const TYPE_SENTENCE: i32 = 0x0008_0000;
const PERIOD: i32 = 40 | INTONATION_FULL_STOP | TYPE_SENTENCE;
const COMMA: i32 = 20 | INTONATION_COMMA | TYPE_CLAUSE;
const QUESTION: i32 = 40 | INTONATION_QUESTION | TYPE_SENTENCE;
const EXCLAMATION: i32 = 45 | INTONATION_EXCLAMATION | TYPE_SENTENCE;
const COLON: i32 = 30 | INTONATION_FULL_STOP | TYPE_CLAUSE;
const SEMICOLON: i32 = 30 | INTONATION_COMMA | TYPE_CLAUSE;

/// Звуки одного предложения (по символу на звук, как у Piper).
pub(crate) type Sentence = Vec<char>;

/// Слово, где ударение перенесено (для журнала и проверки).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restressed {
    pub word: String,
    pub before: String,
    pub after: String,
}

/// Текст (ровно тот, что получил espeak) и его фразы → предложения звуков.
/// `marks` — ударения, отмеченные в тексте (байтовое начало слова → номер гласной).
pub(crate) fn sentences(
    text: &str,
    clauses: &[Clause],
    accents: Option<&Accents>,
    marks: &HashMap<usize, usize>,
) -> (Vec<Sentence>, Vec<Restressed>) {
    let ends = if accents.is_some() || !marks.is_empty() {
        clause_ends(text, clauses)
    } else {
        None
    };
    let mut out = Vec::new();
    let mut current: Option<Sentence> = None;
    let mut changed = Vec::new();
    let mut start = 0;
    for (i, clause) in clauses.iter().enumerate() {
        let phonemes = ends.as_ref().and_then(|ends| {
            let end = ends[i];
            let slice = text.get(start..end)?;
            let at = start;
            start = end;
            restress_clause(slice, at, &clause.phonemes, accents, marks, &mut changed)
        });
        let phonemes = phonemes.as_deref().unwrap_or(&clause.phonemes);
        let sentence = current.get_or_insert_with(Vec::new);
        let mut in_flag = false;
        for c in phonemes.chars() {
            if in_flag {
                in_flag = c != ')';
            } else if c == '(' {
                in_flag = true;
            } else {
                sentence.push(c);
            }
        }
        match clause.terminator & 0x000F_FFFF {
            PERIOD => sentence.push('.'),
            QUESTION => sentence.push('?'),
            EXCLAMATION => sentence.push('!'),
            COMMA => sentence.extend([',', ' ']),
            COLON => sentence.extend([':', ' ']),
            SEMICOLON => sentence.extend([';', ' ']),
            _ => {}
        }
        if clause.terminator & TYPE_SENTENCE == TYPE_SENTENCE {
            out.extend(current.take());
        }
    }
    out.extend(current);
    (out, changed)
}

/// Где в тексте кончается каждая фраза. espeak сообщает место на один символ
/// дальше: он заглядывает в начало следующей фразы (первый непробельный символ
/// после знака) — его надо отнять. `None` — фразу не отделить знаком (длинную
/// фразу без знаков espeak режет сам) или место странное: тогда ударения во
/// всём тексте не трогаем.
fn clause_ends(text: &str, clauses: &[Clause]) -> Option<Vec<usize>> {
    let mut out = Vec::with_capacity(clauses.len());
    let mut prev = 0;
    for (i, clause) in clauses.iter().enumerate() {
        let mut end = clause.text_end.clamp(prev, text.len());
        if !text.is_char_boundary(end) {
            return None;
        }
        // У последней фразы заглядывать некуда; у остальных — даже если espeak
        // дочитал до конца текста («Да. Я»: первая фраза кончается на «Я»).
        if i + 1 < clauses.len() {
            if let Some(next) = text[prev..end].chars().next_back()
                && next.is_alphanumeric()
            {
                end -= next.len_utf8();
            }
            // Фраза кончается знаком, а не посреди слова.
            if text[prev..end]
                .trim_end()
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
            {
                return None;
            }
        }
        out.push(end);
        prev = end;
    }
    Some(out)
}

/// Звуки фразы с перенесёнными ударениями; `None` — менять нечего или слова
/// текста и звуков не сопоставить. `slice` — кусок текста фразы, `offset` — его начало.
fn restress_clause(
    slice: &str,
    offset: usize,
    phonemes: &str,
    accents: Option<&Accents>,
    marks: &HashMap<usize, usize>,
    changed: &mut Vec<Restressed>,
) -> Option<String> {
    // Слова текста: без знаков по краям; только русские слова (числа, латиница,
    // сокращения с точками espeak читает по-своему — такие фразы не трогаем).
    let mut words = Vec::new();
    let mut pos = 0;
    for piece in slice.split(char::is_whitespace) {
        let piece_start = pos;
        pos += piece.len() + 1;
        let lead = piece.len()
            - piece
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .len();
        let core = piece.trim_matches(|c: char| !c.is_alphanumeric());
        if core.is_empty() {
            continue;
        }
        if !core.chars().all(|c| is_cyrillic(c) || c == '-') {
            return None;
        }
        words.push((offset + piece_start + lead, core));
    }
    let pieces: Vec<&str> = phonemes.split(' ').collect();
    let sounds: Vec<usize> = (0..pieces.len())
        .filter(|&i| !pieces[i].is_empty())
        .collect();
    if words.len() != sounds.len() {
        return None;
    }
    if words
        .iter()
        .zip(&sounds)
        .any(|((_, w), &i)| restress::vowel_letters(w) != restress::ipa_vowels(pieces[i]))
    {
        return None;
    }
    let mut out: Vec<String> = pieces.iter().map(|p| (*p).to_owned()).collect();
    let mut any = false;
    for ((at, word), &i) in words.iter().zip(&sounds) {
        let lower = word.to_lowercase();
        let Some(target) = marks
            .get(at)
            .copied()
            .or_else(|| accents.and_then(|a| a.stress_of(&lower)))
        else {
            continue;
        };
        let ipa = pieces[i];
        // Слово без ударения в речи (предлог, частица) или с двумя — не трогаем.
        let stressed = restress::stressed_vowels(ipa);
        if stressed.len() != 1 || stressed[0] == target {
            continue;
        }
        if let Some(new) = restress::restress(&lower, ipa, target) {
            changed.push(Restressed {
                word: (*word).to_owned(),
                before: ipa.to_owned(),
                after: new.clone(),
            });
            out[i] = new;
            any = true;
        }
    }
    any.then(|| out.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clause(phonemes: &str, terminator: i32, text_end: usize) -> Clause {
        Clause {
            phonemes: phonemes.to_owned(),
            terminator,
            text_end,
        }
    }

    fn joined(sentences: &[Sentence]) -> Vec<String> {
        sentences.iter().map(|s| s.iter().collect()).collect()
    }

    #[test]
    fn punctuation_and_sentences_as_piper() {
        let text = "Сэр, на улице: ясно; да! Как? Всё";
        let clauses = [
            clause("sˈɛr", COMMA, 9),
            clause("nə ˈuɭʲitsy", COLON, 25),
            clause("ˈjasnʌ", SEMICOLON, 36),
            clause("dˈɑ", EXCLAMATION, 41),
            clause("kˈɑk", QUESTION, 49),
            clause("fsʲˈɵ", 0, text.len()),
        ];
        let (s, changed) = sentences(text, &clauses, None, &HashMap::new());
        assert_eq!(
            joined(&s),
            ["sˈɛr, nə ˈuɭʲitsy: ˈjasnʌ; dˈɑ!", "kˈɑk?", "fsʲˈɵ"]
        );
        assert!(changed.is_empty());
        let (s, _) = sentences("Да.", &[clause("dˈɑ", PERIOD, 5)], None, &HashMap::new());
        assert_eq!(joined(&s), ["dˈɑ."]);
    }

    #[test]
    fn language_flags_are_dropped() {
        let (s, _) = sentences(
            "Это iPhone",
            &[clause("ˈɛtʌ (en)ˈaɪ fˈəʊn(ru)", 0, 14)],
            None,
            &HashMap::new(),
        );
        assert_eq!(joined(&s), ["ˈɛtʌ ˈaɪ fˈəʊn"]);
    }

    #[test]
    fn words_are_restressed() {
        let accents = Accents::only_user(&["з+амок"]);
        let text = "Старый замок, мука.";
        // espeak сообщает конец фразы вместе с первой буквой следующей («м»).
        let comma = text.find(',').unwrap() + 2 + 'м'.len_utf8();
        let clauses = [
            clause("stˈɑryj zamˈok", COMMA, comma),
            clause("mˈuka", PERIOD, text.len()),
        ];
        let mut marks = HashMap::new();
        marks.insert(text.find("мука").unwrap(), 1);
        let (s, changed) = sentences(text, &clauses, Some(&accents), &marks);
        assert_eq!(joined(&s), ["stˈɑryj zˈɑmʌk, mukˈɑ."]);
        assert_eq!(changed.len(), 2);
        assert_eq!(changed[0].word, "замок");
    }

    #[test]
    fn unaligned_clauses_are_left_alone() {
        let accents = Accents::only_user(&["з+амок"]);
        // Число: слов в звуках больше, чем в тексте.
        let text = "5 замок";
        let (s, changed) = sentences(
            text,
            &[clause("pʲˈɑtʲ zamˈok", 0, text.len())],
            Some(&accents),
            &HashMap::new(),
        );
        assert_eq!(joined(&s), ["pʲˈɑtʲ zamˈok"]);
        assert!(changed.is_empty());
        // Граница фразы посреди слова — ударения не трогаем во всём тексте.
        let text = "замок замок";
        let (s, changed) = sentences(
            text,
            &[clause("zamˈok", COMMA, 6), clause("zamˈok", 0, text.len())],
            Some(&accents),
            &HashMap::new(),
        );
        assert_eq!(joined(&s), ["zamˈok, zamˈok"]);
        assert!(changed.is_empty());
    }

    #[test]
    fn clause_ends_drop_lookahead() {
        let text = "Да, нет. «Иди» 5 раз";
        let c = |end| clause("", COMMA, end);
        let after_comma = text.find('н').unwrap() + 'н'.len_utf8();
        let after_dot = text.find('«').unwrap() + '«'.len_utf8();
        let after_quote = text.find('5').unwrap() + 1;
        let ends = clause_ends(
            text,
            &[c(after_comma), c(after_dot), c(after_quote), c(text.len())],
        )
        .unwrap();
        assert_eq!(&text[..ends[0]], "Да, ");
        assert_eq!(&text[ends[0]..ends[1]], "нет. «");
        assert_eq!(&text[ends[1]..ends[2]], "Иди» ");
        assert_eq!(ends[3], text.len());
        // Последняя фраза в одну букву: espeak отдаёт конец первой = конец текста.
        let text = "Да. Я";
        let ends = clause_ends(text, &[c(text.len()), c(text.len())]).unwrap();
        assert_eq!(&text[..ends[0]], "Да. ");
        assert_eq!(&text[ends[0]..ends[1]], "Я");
        // Конец без знака (espeak сам разрезал длинную фразу) — не отделить.
        assert_eq!(clause_ends("раз два три", &[c(10), c(20)]), None);
    }

    #[test]
    fn unstressed_words_are_kept() {
        let accents = Accents::only_user(&["б+ыл"]);
        let text = "не был там";
        let (s, changed) = sentences(
            text,
            &[clause("nʲɪ byɭ tˈɑm", 0, text.len())],
            Some(&accents),
            &HashMap::new(),
        );
        assert_eq!(joined(&s), ["nʲɪ byɭ tˈɑm"]);
        assert!(changed.is_empty());
    }
}
