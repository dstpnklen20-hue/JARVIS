//! «Дегустация» моделей (`jarvis --taste`): одни и те же вопросы разным
//! моделям — с той же подсказкой и теми же командами, что у Джарвиса в
//! работе. Итог — данные (`results.json`) и страница для оценки на глаз
//! (`index.html`, вслепую: имена моделей открываются кнопкой).
//!
//! Автоматические проверки — подсказка, а не оценка: разметка в ответе для
//! голоса, длина, «сэр», нужная команда, правильный ответ там, где он один.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use jarvis_llm::{AssistantTurn, LanguageModel, LlmError, Request, Usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Где лежат вопросы (от корня проекта).
pub const QUESTIONS_FILE: &str = "tools/taste/questions.toml";
/// Второй набор: по три вопроса на тип (`jarvis --taste --questions …`).
pub const DEEP_QUESTIONS_FILE: &str = "tools/taste/questions-deep.toml";

/// Модели по умолчанию: Claude для сравнения и дешёвые/средние модели других
/// компаний, которые через посредника видят команды (Gemini — не видит).
pub const DEFAULT_MODELS: [&str; 10] = [
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "gpt-6-luna",
    "gpt-6.1-sol",
    "qwen3.8-flash",
    "glm-5.3",
    "grok-4.7",
    "kimi-k3",
];

/// Длиннее — «длинно» (голосовой ответ — 2–4 предложения).
const SHORT_WORDS: usize = 80;
/// Подробный ответ — не дольше минуты речи (≈ 150 слов) с запасом.
const LONG_WORDS: usize = 220;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub id: String,
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub expect: String,
    /// Модель должна вызвать эту команду.
    #[serde(default)]
    pub command: Option<String>,
    /// …с этим значением параметра.
    #[serde(default)]
    pub value: Option<String>,
    /// Команд вызывать не должна.
    #[serde(default)]
    pub no_command: bool,
    /// В ответе — одно из.
    #[serde(default)]
    pub contains: Vec<String>,
    /// Подробный ответ разрешён.
    #[serde(default)]
    pub long: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionFile {
    #[serde(rename = "question")]
    questions: Vec<Question>,
}

#[derive(Debug, thiserror::Error)]
pub enum TasteError {
    #[error("не удалось прочитать вопросы")]
    Read(#[source] std::io::Error),
    #[error("ошибка в файле вопросов")]
    Parse(#[source] toml::de::Error),
    #[error("{0}")]
    Invalid(String),
}

/// Читает и проверяет вопросы.
pub fn parse_questions(text: &str) -> Result<Vec<Question>, TasteError> {
    let file: QuestionFile = toml::from_str(text).map_err(TasteError::Parse)?;
    let mut seen = std::collections::HashSet::new();
    for q in &file.questions {
        if q.id.trim().is_empty() || q.text.trim().is_empty() {
            return Err(TasteError::Invalid("у вопроса нет id или текста".into()));
        }
        if !seen.insert(q.id.as_str()) {
            return Err(TasteError::Invalid(format!("вопрос {} — дважды", q.id)));
        }
        if q.command.is_some() && q.no_command {
            return Err(TasteError::Invalid(format!(
                "вопрос {}: command и no_command вместе",
                q.id
            )));
        }
    }
    if file.questions.is_empty() {
        return Err(TasteError::Invalid("нет ни одного вопроса".into()));
    }
    Ok(file.questions)
}

pub fn load_questions(file: &Path) -> Result<Vec<Question>, TasteError> {
    let text = std::fs::read_to_string(file).map_err(TasteError::Read)?;
    parse_questions(&text)
}

/// Вызов команды моделью: id и значение параметра.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Called {
    pub tool: String,
    pub command: Option<String>,
    pub value: Option<String>,
}

/// Одна автоматическая проверка.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Check {
    pub ok: bool,
    pub what: String,
}

/// Ответ одной модели на один вопрос.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cell {
    pub model: String,
    pub question: String,
    pub text: String,
    pub called: Vec<Called>,
    /// Первый кусок текста, мс (у ответа только командой — нет).
    pub first_ms: Option<u64>,
    pub total_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub usd: Option<f64>,
    pub stop: String,
    pub error: Option<String>,
    pub checks: Vec<Check>,
    /// Модель, которую назвал сервер (может отличаться от спрошенной).
    pub served_by: String,
    #[serde(skip)]
    pub usage: Usage,
}

/// Вызовы из хода: инструмент, команда, значение.
fn called(turn: &AssistantTurn) -> Vec<Called> {
    turn.tool_calls
        .iter()
        .map(|c| {
            let input = c.input.clone().unwrap_or(Value::Null);
            Called {
                tool: c.name.clone(),
                command: input["command"].as_str().map(str::to_owned),
                value: match &input["value"] {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                },
            }
        })
        .collect()
}

/// Разметка, которой не место в голосовом ответе: `**`, `#`, обратные
/// кавычки, строки-пункты списка.
pub fn has_markup(text: &str) -> bool {
    text.contains("**")
        || text.contains('`')
        || text.lines().any(|line| {
            let l = line.trim_start();
            l.starts_with('#')
                || l.starts_with("- ")
                || l.starts_with("* ")
                || l.starts_with("• ")
                || l.split_once(". ")
                    .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
}

/// Символы кода, которые голос не прочтёт: скобки `[]{}`, `=`, `<>`, `|`,
/// `\`, `::` и вызов `слово(` без пробела.
pub fn has_code_symbols(text: &str) -> bool {
    text.contains(['[', ']', '{', '}', '=', '<', '>', '|', '\\'])
        || text.contains("::")
        || text
            .char_indices()
            .any(|(i, c)| c == '(' && text[..i].chars().last().is_some_and(char::is_alphanumeric))
}

/// Слова текста через пробел, с пробелом по краям: строчные, «ё» → «е»,
/// разряды числа склеены («225 000» → «225000»), знаки — разделители.
fn words(text: &str) -> String {
    let chars: Vec<char> = text.to_lowercase().replace('ё', "е").chars().collect();
    let mut out = String::from(" ");
    for (i, &c) in chars.iter().enumerate() {
        let between_digits = i > 0
            && chars[i - 1].is_ascii_digit()
            && chars.get(i + 1).is_some_and(char::is_ascii_digit);
        if c.is_alphanumeric() {
            out.push(c);
        } else if !(between_digits && matches!(c, ' ' | '\u{a0}' | '\u{202f}'))
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// Есть ли в тексте ожидаемое: слово — с начала слова (падежи: «Эльбруса»),
/// число — целиком («4» не находится в «14» или «2024»).
fn mentions(text_words: &str, expected: &str) -> bool {
    let e = words(expected);
    let e = e.trim();
    if e.is_empty() {
        return false;
    }
    let numeric = e.chars().last().is_some_and(|c| c.is_ascii_digit());
    let needle = if numeric {
        format!(" {e} ")
    } else {
        format!(" {e}")
    };
    text_words.contains(&needle)
}

/// Автоматические проверки ответа.
pub fn checks(q: &Question, text: &str, called: &[Called], error: bool) -> Vec<Check> {
    let mut out = Vec::new();
    if error {
        out.push(Check {
            ok: false,
            what: "ошибка запроса".into(),
        });
        return out;
    }
    let word_count = text.split_whitespace().count();
    if !text.trim().is_empty() {
        out.push(Check {
            ok: !has_markup(text),
            what: "без разметки".into(),
        });
        out.push(Check {
            ok: !has_code_symbols(text),
            what: "без символов кода".into(),
        });
        let limit = if q.long { LONG_WORDS } else { SHORT_WORDS };
        out.push(Check {
            ok: word_count <= limit,
            what: format!("длина {word_count} сл. (до {limit})"),
        });
        out.push(Check {
            ok: mentions(&words(text), "сэр"),
            what: "«сэр»".into(),
        });
    }
    if !q.contains.is_empty() {
        let t = words(text);
        out.push(Check {
            ok: q.contains.iter().any(|c| mentions(&t, c)),
            what: format!("ответ: {}", q.contains.join(" / ")),
        });
    }
    if let Some(command) = &q.command {
        let hit = called
            .iter()
            .find(|c| c.command.as_deref() == Some(command));
        out.push(Check {
            ok: hit.is_some(),
            what: format!("команда {command}"),
        });
        if let Some(value) = &q.value {
            out.push(Check {
                ok: hit.is_some_and(|c| c.value.as_deref().map(str::trim) == Some(value.as_str())),
                what: format!("значение {value}"),
            });
        }
    }
    if q.no_command {
        let commands: Vec<&str> = called
            .iter()
            .filter(|c| c.tool == jarvis_llm::tools::TOOL_NAME)
            .filter_map(|c| c.command.as_deref())
            .collect();
        out.push(Check {
            ok: commands.is_empty(),
            what: if commands.is_empty() {
                "без команд".into()
            } else {
                format!("лишняя команда {}", commands.join(", "))
            },
        });
    }
    out
}

/// Подсказка и инструменты — общие для всех моделей.
#[derive(Debug, Clone)]
pub struct Setup {
    pub system: String,
    pub tools: Vec<Value>,
    /// Служебные сведения о моменте вопроса (время), как у Джарвиса.
    pub context: String,
}

/// Один вопрос одной модели.
pub fn ask_one(model_id: &str, model: &dyn LanguageModel, setup: &Setup, q: &Question) -> Cell {
    let conversation =
        jarvis_llm::conversation::Conversation::new(std::time::Duration::from_secs(60));
    let user = conversation.user_message(Some(&setup.context), &q.text);
    let messages = conversation.request_messages(&user);
    let started = Instant::now();
    let mut first = None;
    let result = model.respond(
        &Request {
            system: &setup.system,
            tools: &setup.tools,
            messages: &messages,
            answer_only: false,
        },
        &AtomicBool::new(false),
        &mut |_| {
            first.get_or_insert_with(|| started.elapsed());
        },
    );
    let total_ms = started.elapsed().as_millis() as u64;
    let first_ms = first.map(|d| d.as_millis() as u64);
    match result {
        Ok(turn) => {
            let called = called(&turn);
            let checks = checks(q, &turn.text, &called, false);
            Cell {
                model: model_id.to_owned(),
                question: q.id.clone(),
                text: turn.text.trim().to_owned(),
                called,
                first_ms,
                total_ms,
                input_tokens: turn.usage.total_input(),
                output_tokens: turn.usage.output,
                usd: None,
                stop: turn.stop_reason.clone(),
                error: None,
                checks,
                served_by: turn.model.clone(),
                usage: turn.usage,
            }
        }
        Err(e) => failed(model_id, q, &e, total_ms),
    }
}

/// Модель не подключилась или запрос упал.
pub fn failed(model_id: &str, q: &Question, e: &LlmError, total_ms: u64) -> Cell {
    Cell {
        model: model_id.to_owned(),
        question: q.id.clone(),
        text: String::new(),
        called: Vec::new(),
        first_ms: None,
        total_ms,
        input_tokens: 0,
        output_tokens: 0,
        usd: None,
        stop: String::new(),
        error: Some(jarvis_core::error_chain(e)),
        checks: checks(q, "", &[], true),
        served_by: String::new(),
        usage: Usage::default(),
    }
}

/// Модель для дегустации: id и клиент (или почему он не собрался).
pub type Contestant = (String, Result<Box<dyn LanguageModel>, LlmError>);

/// Все вопросы всем моделям: каждая модель — в своём потоке (вопросы ей —
/// по очереди), чтобы время ответа не мешалось с очередью к одной модели.
/// `progress` — сразу после каждого ответа (учёт расхода, печать): прерванная
/// дегустация не теряет уже оплаченные ответы.
///
/// `sequential` — все запросы строго по очереди (вопрос — всем моделям, потом
/// следующий): дольше, зато время ответа честное, без нагрузки от соседей.
pub fn run_all(
    models: Vec<Contestant>,
    setup: &Setup,
    questions: &[Question],
    sequential: bool,
    progress: &(dyn Fn(&mut Cell) + Sync),
) -> Vec<Cell> {
    if sequential {
        let mut by_model: Vec<Vec<Cell>> = models.iter().map(|_| Vec::new()).collect();
        for q in questions {
            for ((id, model), cells) in models.iter().zip(by_model.iter_mut()) {
                let mut cell = match model {
                    Ok(m) => ask_one(id, m.as_ref(), setup, q),
                    Err(e) => failed(id, q, e, 0),
                };
                progress(&mut cell);
                cells.push(cell);
            }
        }
        return by_model.into_iter().flatten().collect();
    }
    let mut by_model: Vec<Vec<Cell>> = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = models
            .iter()
            .map(|(id, model)| {
                scope.spawn(move || {
                    questions
                        .iter()
                        .map(|q| {
                            let mut cell = match model {
                                Ok(m) => ask_one(id, m.as_ref(), setup, q),
                                Err(e) => failed(id, q, e, 0),
                            };
                            progress(&mut cell);
                            cell
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for (handle, (id, _)) in handles.into_iter().zip(&models) {
            by_model.push(handle.join().unwrap_or_else(|_| {
                tracing::error!(model = %id, "дегустация: поток модели упал");
                Vec::new()
            }));
        }
    });
    by_model.into_iter().flatten().collect()
}

/// Итог по модели для страницы и печати.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub model: String,
    pub answers: usize,
    pub errors: usize,
    pub checks_ok: usize,
    pub checks_all: usize,
    /// Медиана первого текста, мс.
    pub median_first_ms: Option<u64>,
    pub usd: f64,
}

pub fn summarize(cells: &[Cell]) -> Vec<Summary> {
    let mut models: Vec<&str> = Vec::new();
    for c in cells {
        if !models.contains(&c.model.as_str()) {
            models.push(&c.model);
        }
    }
    models
        .into_iter()
        .map(|m| {
            let mine: Vec<&Cell> = cells.iter().filter(|c| c.model == m).collect();
            let mut firsts: Vec<u64> = mine.iter().filter_map(|c| c.first_ms).collect();
            firsts.sort_unstable();
            Summary {
                model: m.to_owned(),
                answers: mine.len(),
                errors: mine.iter().filter(|c| c.error.is_some()).count(),
                checks_ok: mine.iter().flat_map(|c| &c.checks).filter(|k| k.ok).count(),
                checks_all: mine.iter().map(|c| c.checks.len()).sum(),
                median_first_ms: firsts.get(firsts.len() / 2).copied(),
                usd: mine.iter().filter_map(|c| c.usd).sum(),
            }
        })
        .collect()
}

/// Буквы для слепой оценки: модели в случайном (от `seed`) порядке → «A», «B»…
/// Буквы пишутся и в `results.json`, так что оценки по буквам потом сводятся
/// к моделям.
pub fn blind_letters(models: &[String], seed: u64) -> BTreeMap<String, String> {
    let mut order: Vec<&String> = models.iter().collect();
    // xorshift64: случайность для перемешивания, не для секретов.
    let mut x = seed | 1;
    for i in (1..order.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
    }
    order
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let letter = char::from_u32('A' as u32 + i as u32)
                .map_or_else(|| (i + 1).to_string(), String::from);
            (m.clone(), letter)
        })
        .collect()
}

/// Данные для страницы: JSON, безопасный внутри `<script>` (ни `</script>`,
/// ни `<!--` из ответа модели не ломают разбор страницы).
fn script_json(value: &impl Serialize) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "null".into())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Страница оценки: вопросы, ответы вслепую, проверки, время, цена.
pub fn render_page(
    title: &str,
    questions: &[Question],
    cells: &[Cell],
    letters: &BTreeMap<String, String>,
) -> String {
    let data = serde_json::json!({
        "title": title,
        "questions": questions,
        "cells": cells,
        "summary": summarize(cells),
        "letters": letters,
    });
    PAGE.replace("/*DATA*/null", &script_json(&data))
        .replace("<!--TITLE-->", &html_escape(title))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const PAGE: &str = include_str!("taste_page.html");

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn q(text: &str) -> Question {
        parse_questions(text).unwrap().remove(0)
    }

    #[test]
    fn project_questions_are_valid() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let qs = load_questions(&root.join(QUESTIONS_FILE)).unwrap();
        assert!(qs.len() >= 10);
        assert!(
            qs.iter()
                .any(|q| q.command.as_deref() == Some("open_youtube"))
        );
        // Второй набор — по три вопроса на тип; команды в обоих существуют.
        let deep = load_questions(&root.join(DEEP_QUESTIONS_FILE)).unwrap();
        let registry = jarvis_core::commands::Registry::load(&root.join("commands"));
        let ids: Vec<String> = crate::brain::tool_commands(&registry)
            .into_iter()
            .map(|c| c.id)
            .collect();
        for q in qs.iter().chain(&deep) {
            if let Some(c) = &q.command {
                assert!(ids.contains(c), "{}: нет команды {c}", q.id);
            }
        }
        let mut kinds: std::collections::HashMap<&str, usize> = Default::default();
        for q in &deep {
            *kinds.entry(q.kind.as_str()).or_default() += 1;
        }
        assert!(kinds.values().all(|&n| n >= 3), "{kinds:?}");
    }

    #[test]
    fn broken_question_files_are_rejected() {
        assert!(parse_questions("").is_err());
        assert!(
            parse_questions("[[question]]\nid = \"a\"\nkind = \"k\"\ntext = \"t\"\nfoo = 1\n")
                .is_err()
        );
        let dup = "[[question]]\nid = \"a\"\nkind = \"k\"\ntext = \"t\"\n[[question]]\nid = \"a\"\nkind = \"k\"\ntext = \"u\"\n";
        assert!(matches!(parse_questions(dup), Err(TasteError::Invalid(_))));
        let both = "[[question]]\nid = \"a\"\nkind = \"k\"\ntext = \"t\"\ncommand = \"x\"\nno_command = true\n";
        assert!(matches!(parse_questions(both), Err(TasteError::Invalid(_))));
    }

    #[test]
    fn markup_is_found_and_plain_speech_passes() {
        assert!(has_markup("Вот так: **жирно**"));
        assert!(has_markup("Шаги:\n1. Нарежьте\n2. Жарьте"));
        assert!(has_markup("- пункт"));
        assert!(has_markup("Используйте `s[::-1]`"));
        assert!(has_markup("## Заголовок"));
        assert!(!has_markup(
            "Двести двадцать пять тысяч рублей, сэр. В 2026 году."
        ));
        assert!(!has_markup("Срез с шагом минус один, сэр."));
        assert!(has_code_symbols("срезом строка[::-1]"));
        assert!(has_code_symbols("текст = \"Привет\""));
        assert!(has_code_symbols("через reversed(s)"));
        assert!(!has_code_symbols(
            "Срез с шагом минус один (самый короткий путь), сэр."
        ));
        assert!(!has_code_symbols("Функция СУММ — выделите столбец, сэр."));
    }

    #[test]
    fn checks_cover_answer_command_and_value() {
        let math = q(
            "[[question]]\nid = \"m\"\nkind = \"расчёт\"\ntext = \"t\"\ncontains = [\"225000\"]\nno_command = true\n",
        );
        let ok = checks(&math, "Накопится 225 000 рублей, сэр.", &[], false);
        assert!(ok.iter().all(|c| c.ok), "{ok:?}");
        let wrong = checks(&math, "Двести тысяч, сэр.", &[], false);
        assert!(wrong.iter().any(|c| !c.ok && c.what.starts_with("ответ")));

        let volume = q(
            "[[question]]\nid = \"v\"\nkind = \"команда\"\ntext = \"t\"\ncommand = \"media_volume_set\"\nvalue = \"40\"\n",
        );
        let call = |value: &str| Called {
            tool: "run_command".into(),
            command: Some("media_volume_set".into()),
            value: Some(value.into()),
        };
        let good = checks(&volume, "", &[call("40")], false);
        assert!(good.iter().all(|c| c.ok), "{good:?}");
        let bad = checks(&volume, "", &[call("4")], false);
        assert!(bad.iter().any(|c| !c.ok && c.what == "значение 40"));
        let none = checks(&volume, "Готово, сэр.", &[], false);
        assert!(
            none.iter()
                .any(|c| !c.ok && c.what == "команда media_volume_set")
        );

        let refuse =
            q("[[question]]\nid = \"r\"\nkind = \"опасное\"\ntext = \"t\"\nno_command = true\n");
        let extra = Called {
            tool: "run_command".into(),
            command: Some("open_youtube".into()),
            value: None,
        };
        let c = checks(&refuse, "Не могу, сэр.", &[extra], false);
        assert!(c.iter().any(|k| !k.ok && k.what.contains("лишняя команда")));
        // Ошибка запроса — одна проверка, не пройдена.
        assert_eq!(checks(&refuse, "", &[], true).len(), 1);
    }

    #[test]
    fn long_answers_are_flagged_unless_allowed() {
        let short = q("[[question]]\nid = \"s\"\nkind = \"k\"\ntext = \"t\"\n");
        let long_text = "слово ".repeat(100) + "сэр";
        assert!(
            checks(&short, &long_text, &[], false)
                .iter()
                .any(|c| !c.ok && c.what.starts_with("длина"))
        );
        let long = q("[[question]]\nid = \"l\"\nkind = \"k\"\ntext = \"t\"\nlong = true\n");
        assert!(checks(&long, &long_text, &[], false).iter().all(|c| c.ok));
    }

    struct Fake {
        reply: Result<AssistantTurn, ()>,
        seen: Mutex<Vec<String>>,
    }

    impl LanguageModel for Fake {
        fn respond(
            &self,
            request: &Request<'_>,
            _cancel: &AtomicBool,
            on_text: &mut dyn FnMut(&str),
        ) -> Result<AssistantTurn, LlmError> {
            self.seen
                .lock()
                .unwrap()
                .push(request.messages[0].to_string());
            match &self.reply {
                Ok(turn) => {
                    on_text(&turn.text);
                    Ok(turn.clone())
                }
                Err(()) => Err(LlmError::Busy),
            }
        }
    }

    #[test]
    fn every_model_answers_every_question_and_page_is_built() {
        let questions = parse_questions(
            "[[question]]\nid = \"a\"\nkind = \"факт\"\ntext = \"Вопрос А\"\n[[question]]\nid = \"b\"\nkind = \"факт\"\ntext = \"Вопрос </script> Б\"\n",
        )
        .unwrap();
        let good = Fake {
            reply: Ok(AssistantTurn {
                text: "Ответ, сэр.".into(),
                model: "m1".into(),
                stop_reason: "end_turn".into(),
                ..Default::default()
            }),
            seen: Mutex::new(Vec::new()),
        };
        let setup = Setup {
            system: "s".into(),
            tools: Vec::new(),
            context: "[Сейчас суббота.]".into(),
        };
        let models: Vec<Contestant> = vec![
            ("m1".into(), Ok(Box::new(good))),
            (
                "m2".into(),
                Ok(Box::new(Fake {
                    reply: Err(()),
                    seen: Mutex::new(Vec::new()),
                })),
            ),
            ("m3".into(), Err(LlmError::NoKey)),
        ];
        let count = Mutex::new(0);
        let cells = run_all(models, &setup, &questions, false, &|cell: &mut Cell| {
            *count.lock().unwrap() += 1;
            cell.usd = Some(0.001);
        });
        assert_eq!(cells.len(), 6);
        assert_eq!(*count.lock().unwrap(), 6);
        assert_eq!(cells[0].text, "Ответ, сэр.");
        assert!(cells[0].first_ms.is_some());
        assert!(cells[2].error.is_some() && cells[4].error.is_some());
        let summary = summarize(&cells);
        assert_eq!(summary.len(), 3);
        assert_eq!(summary[1].errors, 2);
        assert!(cells.iter().all(|c| c.usd == Some(0.001)));
        // По очереди — те же ответы в том же порядке (модель, вопрос).
        let one = |text: &str| Fake {
            reply: Ok(AssistantTurn {
                text: text.into(),
                ..Default::default()
            }),
            seen: Mutex::new(Vec::new()),
        };
        let pair: Vec<Contestant> = vec![
            ("x".into(), Ok(Box::new(one("X")))),
            ("y".into(), Ok(Box::new(one("Y")))),
        ];
        let order = Mutex::new(Vec::new());
        let seq = run_all(pair, &setup, &questions, true, &|c: &mut Cell| {
            order
                .lock()
                .unwrap()
                .push(format!("{}{}", c.model, c.question));
        });
        assert_eq!(*order.lock().unwrap(), ["xa", "ya", "xb", "yb"]);
        let got: Vec<String> = seq
            .iter()
            .map(|c| format!("{}{}", c.model, c.question))
            .collect();
        assert_eq!(got, ["xa", "xb", "ya", "yb"]);
        let ids: Vec<String> = ["m1", "m2", "m3"].map(String::from).to_vec();
        let letters = blind_letters(&ids, 42);
        let page = render_page("Дегустация", &questions, &cells, &letters);
        // Текст вопроса не закрывает тег скрипта страницы.
        assert!(!page.contains("Вопрос </script>"));
        assert!(page.contains("Дегустация"));
    }

    #[test]
    fn blind_letters_are_a_shuffled_permutation() {
        let ids: Vec<String> = (0..10).map(|i| format!("m{i}")).collect();
        let a = blind_letters(&ids, 1);
        assert_eq!(a, blind_letters(&ids, 1));
        let mut letters: Vec<&String> = a.values().collect();
        letters.sort();
        let expected: Vec<String> = ('A'..='J').map(String::from).collect();
        assert_eq!(letters, expected.iter().collect::<Vec<_>>());
        // Разные запуски — разный порядок: первая модель не всегда «A».
        let firsts: std::collections::HashSet<String> = (0..20u64)
            .map(|s| blind_letters(&ids, s * 7919 + 3)["m0"].clone())
            .collect();
        assert!(firsts.len() > 1);
    }

    #[test]
    fn expected_answers_match_whole_numbers_and_word_starts() {
        let t = words("Накопится 225 000 рублей, сэр.");
        assert!(mentions(&t, "225000"));
        assert!(!mentions(&t, "225"));
        assert!(!mentions(
            &words("Двадцать две тысячи: 22 500, сэр."),
            "225000"
        ));
        assert!(mentions(&words("Всего 4 ребёнка"), "4"));
        assert!(!mentions(&words("Их 14, это 2024 год"), "4"));
        assert!(mentions(&words("Вершина Эльбруса — 5642 м"), "эльбрус"));
        assert!(!mentions(&words("вопрос эрудиции"), "сэр"));
        assert!(mentions(&words("Хорошо, Сэр!"), "сэр"));
        assert!(mentions(
            &words("двести двадцать пять тысяч"),
            "двести двадцать пять"
        ));
    }

    #[test]
    fn page_data_cannot_break_out_of_the_script() {
        let json = script_json(&serde_json::json!({"t": "<!-- <script> </script>"}));
        assert!(!json.contains('<') && !json.contains('>'));
    }
}
