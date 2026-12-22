//! От распознанного текста к команде.
//!
//! - Слово активации в тексте убирается («джарвис открой ютуб» → «открой ютуб»).
//! - Текст сопоставляется с фразами команд (`jarvis_nlu`), значения слотов
//!   проверяются по описанию в манифесте.
//! - [`EarlyDecider`] выполняет команду, не дожидаясь конца фразы, если
//!   частичный текст уверенно совпал и перестал меняться.

use std::time::{Duration, Instant};

use jarvis_audio::wake::{WakeMatcher, normalize_words};
use jarvis_core::commands::Registry;
use jarvis_core::config::Nlu;
use jarvis_core::slots::{SlotSpec, SlotValues};
use jarvis_nlu::{CommandMatcher, CommandPhrases, MatchResult, SlotKind, Thresholds};

#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    Command {
        id: String,
        score: f32,
        /// Значения слотов, проверенные по манифесту.
        slots: SlotValues,
    },
    /// Два кандидата почти равны.
    Ambiguous {
        first: String,
        second: String,
    },
    NotUnderstood {
        best: Option<(String, f32)>,
    },
    /// Команда узнана, но число в ней вне допустимого диапазона
    /// («громкость на 500» у слота без `clamp`).
    OutOfRange {
        id: String,
    },
    /// После удаления слова активации ничего не осталось («Джарвис.»).
    Empty,
}

impl Resolution {
    /// Команда без слотов и с этим id и уверенностью.
    pub fn command(id: impl Into<String>, score: f32) -> Self {
        Resolution::Command {
            id: id.into(),
            score,
            slots: SlotValues::new(),
        }
    }
}

pub struct CommandResolver {
    matcher: CommandMatcher,
    wake: WakeMatcher,
    /// Фразы-начала других фраз («продолжи» ← «продолжи видео»): по ним не
    /// решать раньше конца фразы.
    prefix_phrases: std::collections::HashSet<String>,
    ids: Vec<String>,
    /// Описания слотов команд (по тем же индексам, что `ids`).
    slot_specs: Vec<std::collections::BTreeMap<String, SlotSpec>>,
    /// 0 — решение по началу фразы выключено.
    prefix_min_ratio: f32,
}

/// Сходство, при котором частичный текст считается точной фразой команды.
pub const EXACT_SCORE: f32 = 0.99;

/// Встроенные команды Джарвиса. Двоеточие в id запрещено в манифестах —
/// пакет команд не может подменить встроенную команду.
pub const BUILTIN_STOP: &str = "builtin:stop";
pub const BUILTIN_FORGET_PERMISSIONS: &str = "builtin:forget_permissions";
/// «Забудь …» из долгой памяти по просьбе нейросети — с подтверждением.
/// Фразы у неё нет: просьбу разбирает нейросеть (инструмент `memory`).
pub const BUILTIN_MEMORY_FORGET: &str = "builtin:memory_forget";
/// «Добавить в Tik Tak» по предложению нейросети — с подтверждением (вопрос
/// и есть предложение). Фразы нет: предлагает нейросеть (`planner_add`).
pub const BUILTIN_PLANNER_ADD: &str = "builtin:planner_add";
pub const BUILTIN_RELOAD_COMMANDS: &str = "builtin:reload_commands";
pub const BUILTIN_DIALOG_ON: &str = "builtin:dialog_on";
pub const BUILTIN_DIALOG_OFF: &str = "builtin:dialog_off";
/// «Сменим тему» — забыть текущий разговор с нейросетью (долгая память —
/// не трогается).
pub const BUILTIN_NEW_TOPIC: &str = "builtin:new_topic";
/// Отключиться: не слушать даже «Джарвис», но остаться открытым (пауза;
/// включить — щелчок по реактору или «Пауза» в трее).
pub const BUILTIN_SLEEP: &str = "builtin:sleep";
/// Тихий режим: команды выполняются, но Джарвис молчит (ответы нейросети —
/// в окне, таймеры — уведомлением). Микрофон работает — выйти можно голосом.
pub const BUILTIN_QUIET_ON: &str = "builtin:quiet_on";
pub const BUILTIN_QUIET_OFF: &str = "builtin:quiet_off";
/// Закрыть окно с ответом нейросети.
pub const BUILTIN_CLOSE_ANSWER: &str = "builtin:close_answer";
/// Задача Клоду: как идёт, отменить, открыть сессию в Claude Desktop.
pub const BUILTIN_CLAUDE_STATUS: &str = "builtin:claude_status";
pub const BUILTIN_CLAUDE_CANCEL: &str = "builtin:claude_cancel";
pub const BUILTIN_CLAUDE_OPEN: &str = "builtin:claude_open";
/// Таймер: поставить (длительность — слот `seconds`, разбор в
/// [`crate::timer::parse_set`]), сколько осталось, отменить.
pub const BUILTIN_TIMER_SET: &str = "builtin:timer_set";
pub const BUILTIN_TIMER_STATUS: &str = "builtin:timer_status";
pub const BUILTIN_TIMER_CANCEL: &str = "builtin:timer_cancel";
/// Слот длительности таймера, секунды.
pub const TIMER_SLOT: &str = "seconds";

const BUILTINS: &[(&str, &[&str])] = &[
    (
        BUILTIN_STOP,
        &[
            "стоп",
            "стой",
            "хватит",
            "замолчи",
            "помолчи",
            "умолкни",
            "отбой",
            "остановись",
            "прекрати",
        ],
    ),
    (
        BUILTIN_SLEEP,
        &[
            "отключись",
            "отключайся",
            "засыпай",
            "спать",
            "иди спать",
            "режим сна",
            "перестань слушать",
        ],
    ),
    (
        BUILTIN_QUIET_ON,
        &[
            "тихий режим",
            "включи тихий режим",
            "перейди в тихий режим",
            "не беспокой",
            "не беспокоить",
            "режим не беспокоить",
        ],
    ),
    (
        BUILTIN_QUIET_OFF,
        &[
            "говори",
            "можешь говорить",
            "можно говорить",
            "выключи тихий режим",
            "выйди из тихого режима",
            "обычный режим",
        ],
    ),
    (
        BUILTIN_CLOSE_ANSWER,
        &[
            "закрой ответ",
            "закрой окно ответа",
            "убери ответ",
            "убери окно",
            "скрой ответ",
        ],
    ),
    (
        BUILTIN_CLAUDE_STATUS,
        &[
            "как там задача",
            "как там клод",
            "что с задачей",
            "как дела у клода",
            "статус задачи",
        ],
    ),
    (
        BUILTIN_CLAUDE_CANCEL,
        &[
            "отмени задачу",
            "отмени задачу клода",
            "останови задачу",
            "останови клода",
        ],
    ),
    (
        BUILTIN_CLAUDE_OPEN,
        &[
            "покажи задачу",
            "покажи задачу клода",
            "открой задачу клода",
        ],
    ),
    (
        BUILTIN_TIMER_STATUS,
        &[
            "сколько осталось",
            "сколько осталось на таймере",
            "сколько осталось до таймера",
            "сколько времени осталось",
            "как там таймер",
            "что с таймером",
        ],
    ),
    (
        BUILTIN_TIMER_CANCEL,
        &[
            "отмени таймер",
            "отмени таймеры",
            "выключи таймер",
            "останови таймер",
            "сбрось таймер",
            "убери таймер",
        ],
    ),
    (
        BUILTIN_FORGET_PERMISSIONS,
        &[
            "забудь разрешения",
            "сбрось разрешения",
            "забудь все разрешения",
        ],
    ),
    (
        BUILTIN_RELOAD_COMMANDS,
        &[
            "обнови команды",
            "перезагрузи команды",
            "обнови список команд",
        ],
    ),
    (
        BUILTIN_DIALOG_ON,
        &[
            "режим диалога",
            "включи режим диалога",
            "перейди в режим диалога",
            "давай поговорим",
        ],
    ),
    (
        BUILTIN_DIALOG_OFF,
        &[
            "выйди из режима диалога",
            "выключи режим диалога",
            "отключи режим диалога",
            "закончим диалог",
            "конец диалога",
        ],
    ),
    (
        BUILTIN_NEW_TOPIC,
        &[
            "сменим тему",
            "сменить тему",
            "новая тема",
            "давай о другом",
            "начнём сначала",
        ],
    ),
];

/// «Включи» и «выключи режим диалога» различаются двумя буквами — их
/// путаница не переспрашивается, а решается по состоянию (см. core).
pub fn is_dialog_pair(first: &str, second: &str) -> bool {
    let dialog = |id: &str| id == BUILTIN_DIALOG_ON || id == BUILTIN_DIALOG_OFF;
    dialog(first) && dialog(second)
}

/// «Включи» и «выключи тихий режим» — то же: решает состояние.
pub fn is_quiet_pair(first: &str, second: &str) -> bool {
    let quiet = |id: &str| id == BUILTIN_QUIET_ON || id == BUILTIN_QUIET_OFF;
    quiet(first) && quiet(second)
}

pub fn is_builtin(id: &str) -> bool {
    id.starts_with("builtin:")
}

/// Как назвать команду вслух: первая фраза без мест для слотов
/// («громкость {level}» → «громкость»).
pub fn spoken_phrase(registry: &Registry, id: &str) -> String {
    let phrase = registry
        .get(id)
        .and_then(|c| c.phrases.first().map(String::as_str))
        .or_else(|| {
            BUILTINS
                .iter()
                .find(|(b, _)| *b == id)
                .and_then(|(_, phrases)| phrases.first().copied())
        })
        // У таймера нет фраз в `BUILTINS`: его разбирает `timer::parse_set`.
        .or_else(|| (id == BUILTIN_TIMER_SET).then_some("поставь таймер"))
        .unwrap_or(id);
    strip_placeholders(phrase)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn slot_kind(spec: &SlotSpec) -> SlotKind {
    match spec {
        // Сопоставление ловит любое число: вне диапазона — не «не понял»,
        // а прижать к границе или отказать (решает `accept_slots`).
        SlotSpec::Number { .. } => SlotKind::Number {
            min: i64::MIN,
            max: i64::MAX,
        },
        SlotSpec::Choice { values } => {
            SlotKind::Choice(values.spoken().into_iter().map(str::to_owned).collect())
        }
    }
}

impl CommandResolver {
    pub fn new(registry: &Registry, wake: WakeMatcher, nlu: &Nlu) -> Self {
        let mut entries: Vec<CommandPhrases> = BUILTINS
            .iter()
            .map(|(_, p)| CommandPhrases {
                phrases: p.iter().map(|s| (*s).to_owned()).collect(),
                slots: Vec::new(),
            })
            .collect();
        let mut ids: Vec<String> = BUILTINS.iter().map(|(id, _)| (*id).to_owned()).collect();
        let mut slot_specs = vec![Default::default(); BUILTINS.len()];
        for command in &registry.commands {
            entries.push(CommandPhrases {
                phrases: command.phrases.clone(),
                slots: command
                    .slots
                    .iter()
                    .map(|(name, spec)| (name.clone(), slot_kind(spec)))
                    .collect(),
            });
            ids.push(command.id.clone());
            slot_specs.push(command.slots.clone());
        }
        let thresholds = Thresholds {
            min_score: nlu.min_score,
            ambiguity_margin: nlu.ambiguity_margin,
        };
        // Фразы, которые — начало более длинной фразы другой команды.
        let all: Vec<String> = entries
            .iter()
            .flat_map(|e| e.phrases.iter())
            .map(|p| normalize_words(&strip_placeholders(p)).join(" "))
            .filter(|p| !p.is_empty())
            .collect();
        let prefix_phrases = all
            .iter()
            .filter(|p| {
                all.iter()
                    .any(|q| q.len() > p.len() && q.starts_with(&format!("{p} ")))
            })
            .cloned()
            .collect();
        Self {
            prefix_phrases,
            matcher: CommandMatcher::with_slots(&entries, thresholds),
            wake,
            ids,
            slot_specs,
            prefix_min_ratio: nlu.prefix_min_ratio,
        }
    }

    /// Команда, которую частичный текст определяет без ожидания: точная
    /// фраза или однозначное начало фразы (см. `CommandMatcher::unique_prefix`).
    /// Команды со слотами — никогда: «сорок» ещё может стать «сорок пять».
    /// «Сменим тему» — тоже никогда: «новая тема для курсовой…» — это вопрос.
    pub fn instant(&self, text: &str, resolution: &Resolution) -> Option<String> {
        if let Resolution::Command { id, score, slots } = resolution
            && *score >= EXACT_SCORE
        {
            // «Продолжи» — начало «продолжи видео»: ждать конца фразы.
            let said = normalize_words(&self.strip_wake(text)).join(" ");
            if self.prefix_phrases.contains(&said) {
                return None;
            }
            return (slots.is_empty() && id != BUILTIN_NEW_TOPIC).then(|| id.clone());
        }
        if self.prefix_min_ratio <= 0.0 {
            return None;
        }
        let command = self.strip_wake(text);
        self.matcher
            .unique_prefix(&command, self.prefix_min_ratio)
            .and_then(|i| self.ids.get(i).cloned())
            .filter(|id| id != BUILTIN_NEW_TOPIC)
    }

    /// Текст без слов активации.
    pub fn strip_wake(&self, text: &str) -> String {
        normalize_words(text)
            .into_iter()
            .filter(|w| !self.wake.matches(w))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Первая фраза после «Джарвис» начинается с самого слова активации
    /// (распознавание команды идёт с его начала), а распознаватель команд
    /// иногда пишет его иначе, чем детектор: «гарвес», «джарс», «с». Такие
    /// слова в начале фразы — тоже «Джарвис», а не команда (иначе — «Не
    /// понял, сэр» сразу после «Да, сэр»).
    pub fn strip_wake_lead(&self, text: &str) -> String {
        let words = normalize_words(text);
        let lead = words
            .iter()
            .take_while(|w| {
                // «Не» — смысл, а не обрывок «Джарвиса»: «Джарвис, не ставь
                // таймер…» без «не» поставило бы таймер.
                (w.chars().count() <= 2 && w.as_str() != "не")
                    || self.wake.matches(w)
                    || self.wake.near_miss(std::slice::from_ref(w)).is_some()
            })
            .count();
        let rest: Vec<String> = words[lead..]
            .iter()
            .filter(|w| !self.wake.matches(w))
            .cloned()
            .collect();
        // «Джой» вместо «Джарвис» после паузы перед командой (2026-12-16…21,
        // пять раз «Не понял» сразу после «Да, сэр»): вся фраза — одно короткое
        // слово с началом слова активации, и это не команда («стоп» — команда).
        if let [word] = rest.as_slice()
            && self.wake.is_fragment(word)
            && !matches!(self.resolve(word), Resolution::Command { .. })
        {
            return String::new();
        }
        rest.join(" ")
    }

    pub fn resolve(&self, text: &str) -> Resolution {
        let command = self.strip_wake(text);
        if command.is_empty() {
            return Resolution::Empty;
        }
        if let Some(timer) = self.timer(text) {
            return timer;
        }
        let id = |i: usize| self.ids.get(i).cloned().unwrap_or_default();
        match self.matcher.find(&command) {
            MatchResult::Matched(c) => match self.accept_slots(c.command, &c.slots) {
                Some(slots) => Resolution::Command {
                    id: id(c.command),
                    score: c.score,
                    slots,
                },
                None if self.out_of_range(c.command, &c.slots) => {
                    Resolution::OutOfRange { id: id(c.command) }
                }
                None => Resolution::NotUnderstood {
                    best: Some((id(c.command), c.score)),
                },
            },
            MatchResult::Ambiguous(a, b) => Resolution::Ambiguous {
                first: id(a.command),
                second: id(b.command),
            },
            MatchResult::NoMatch(best) => Resolution::NotUnderstood {
                best: best.map(|c| (id(c.command), c.score)),
            },
        }
    }

    /// «Поставь таймер на пять минут»: вся фраза — зачин и длительность.
    /// Числа берутся из полной нормализации (цифры не теряются).
    fn timer(&self, text: &str) -> Option<Resolution> {
        let normalized = jarvis_nlu::normalize(text);
        let words: Vec<&str> = normalized
            .split_whitespace()
            .filter(|w| !self.wake.matches(w))
            .collect();
        let secs = crate::timer::parse_set(&words)?;
        if !(crate::timer::MIN_SECS..=crate::timer::MAX_SECS).contains(&secs) {
            return Some(Resolution::OutOfRange {
                id: BUILTIN_TIMER_SET.to_owned(),
            });
        }
        Some(Resolution::Command {
            id: BUILTIN_TIMER_SET.to_owned(),
            score: 1.0,
            slots: SlotValues::from([(TIMER_SLOT.to_owned(), secs.to_string())]),
        })
    }

    /// Проверка значений слотов по манифесту и замена на подстановку.
    fn accept_slots(&self, command: usize, raw: &[(String, String)]) -> Option<SlotValues> {
        let specs = self.slot_specs.get(command)?;
        raw.iter()
            .map(|(name, value)| {
                let accepted = specs.get(name)?.accept(value)?;
                Some((name.clone(), accepted))
            })
            .collect()
    }

    fn out_of_range(&self, command: usize, raw: &[(String, String)]) -> bool {
        let Some(specs) = self.slot_specs.get(command) else {
            return false;
        };
        raw.iter()
            .any(|(name, value)| specs.get(name).is_some_and(|s| s.out_of_range(value)))
    }
}

/// Фразы для подсказок распознавателю: фразы команд и слова активации.
/// Только кириллица — латиницы в словаре русской модели нет, и sherpa-onnx
/// не смог бы закодировать такую подсказку.
pub fn hotword_phrases(registry: &Registry, wake_words: &[String]) -> Vec<String> {
    let builtin = BUILTINS
        .iter()
        .flat_map(|(_, p)| p.iter().map(|s| (*s).to_owned()));
    // Фразы со слотами — без мест слотов; значения выбора — отдельными подсказками.
    let choices = registry.commands.iter().flat_map(|c| {
        c.slots.values().flat_map(|spec| match spec {
            SlotSpec::Choice { values } => values.spoken().into_iter().map(str::to_owned).collect(),
            SlotSpec::Number { .. } => Vec::new(),
        })
    });
    let mut phrases: Vec<String> = registry
        .commands
        .iter()
        .flat_map(|c| c.phrases.iter().map(|p| strip_placeholders(p)))
        .chain(choices)
        .chain(wake_words.iter().cloned())
        .chain(builtin)
        .chain(crate::timer::HOTWORDS.iter().map(|s| (*s).to_owned()))
        .map(|p| normalize_words(&p).join(" "))
        .filter(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c == ' ' || ('а'..='я').contains(&c) || c == 'ё')
        })
        .collect();
    phrases.sort();
    phrases.dedup();
    phrases
}

/// «громкость на {level}» → «громкость на ».
fn strip_placeholders(phrase: &str) -> String {
    let mut out = String::with_capacity(phrase.len());
    let mut depth = 0;
    for c in phrase.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Раннее решение по частичному тексту.
#[derive(Debug)]
pub struct EarlyDecider {
    min_score: f32,
    stable: Duration,
    candidate: Option<Candidate>,
    /// Фраза, по которой уже выполнена команда: её итог игнорируем.
    consumed: Option<u64>,
}

#[derive(Debug, Clone)]
struct Candidate {
    utterance: u64,
    id: String,
    text: String,
    since: Instant,
}

impl EarlyDecider {
    /// `stable` = 0 — раннее срабатывание выключено.
    pub fn new(min_score: f32, stable: Duration) -> Self {
        Self {
            min_score,
            stable,
            candidate: None,
            consumed: None,
        }
    }

    /// Новый частичный текст фразы `utterance`. `instant` — команда, которую
    /// текст определяет без ожидания ([`CommandResolver::instant`]): тогда
    /// возвращается сразу, и фраза помечается выполненной.
    pub fn on_partial(
        &mut self,
        utterance: u64,
        text: &str,
        resolution: &Resolution,
        instant: Option<String>,
        now: Instant,
    ) -> Option<String> {
        if self.stable.is_zero() || self.consumed == Some(utterance) {
            return None;
        }
        if let Some(id) = instant {
            self.candidate = None;
            self.consumed = Some(utterance);
            return Some(id);
        }
        self.track(utterance, text, resolution, now);
        None
    }

    fn track(&mut self, utterance: u64, text: &str, resolution: &Resolution, now: Instant) {
        match resolution {
            Resolution::Command { id, score, slots }
                if *score >= self.min_score && slots.is_empty() =>
            {
                let same = self
                    .candidate
                    .as_ref()
                    .is_some_and(|c| c.utterance == utterance && c.id == *id && c.text == text);
                if !same {
                    self.candidate = Some(Candidate {
                        utterance,
                        id: id.clone(),
                        text: text.to_owned(),
                        since: now,
                    });
                }
            }
            _ => self.candidate = None,
        }
    }

    /// Пора ли выполнить: `(фраза, id команды)`. Фраза помечается выполненной.
    pub fn poll(&mut self, now: Instant) -> Option<(u64, String)> {
        let ready = self
            .candidate
            .as_ref()
            .is_some_and(|c| now.duration_since(c.since) >= self.stable);
        if !ready {
            return None;
        }
        let c = self.candidate.take()?;
        self.consumed = Some(c.utterance);
        Some((c.utterance, c.id))
    }

    /// Итог фразы: `false` — по ней уже выполнена команда, итог игнорировать.
    pub fn on_final(&mut self, utterance: u64) -> bool {
        if self
            .candidate
            .as_ref()
            .is_some_and(|c| c.utterance == utterance)
        {
            self.candidate = None;
        }
        self.consumed != Some(utterance)
    }

    pub fn clear(&mut self) {
        self.candidate = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn registry() -> Registry {
        Registry::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../commands"))
    }

    fn nlu() -> Nlu {
        Nlu {
            min_score: 0.75,
            ambiguity_margin: 0.05,
            early_score: 0.92,
            early_stable_ms: 300,
            prefix_min_ratio: 0.6,
        }
    }

    #[test]
    fn instant_on_exact_phrase_or_unique_prefix() {
        let r = resolver();
        let check = |text: &str| r.instant(text, &r.resolve(text));
        assert_eq!(check("тише").as_deref(), Some("media_volume_down"));
        assert_eq!(check("джарвис открой ю").as_deref(), Some("open_youtube"));
        assert_eq!(check("выключи зв").as_deref(), Some("media_mute"));
        // Неоднозначные начала — ждём.
        assert_eq!(check("сделай"), None);
        assert_eq!(check("открой"), None);
        assert_eq!(check("включи"), None);
        // «Сменим тему» — только по итогу фразы: «новая техника…» — вопрос.
        assert_eq!(check("новая т"), None);
        assert_eq!(check("давай о дру"), None);
        assert_eq!(check("сменим тему"), None);
        assert_eq!(id("сменим тему"), BUILTIN_NEW_TOPIC);
    }

    #[test]
    fn instant_fires_once_per_utterance() {
        let t0 = Instant::now();
        let mut d = EarlyDecider::new(0.92, Duration::from_millis(300));
        let first = d.on_partial(1, "тише", &cmd("x", 1.0), Some("x".into()), t0);
        assert_eq!(first.as_deref(), Some("x"));
        assert_eq!(
            d.on_partial(1, "тише", &cmd("x", 1.0), Some("x".into()), t0),
            None
        );
        assert!(!d.on_final(1));
    }

    fn resolver() -> CommandResolver {
        CommandResolver::new(
            &registry(),
            WakeMatcher::new(["джарвис", "жарвис"], 1),
            &nlu(),
        )
    }

    fn id(text: &str) -> String {
        match resolver().resolve(text) {
            Resolution::Command { id, .. } => id,
            other => panic!("«{text}»: {other:?}"),
        }
    }

    /// Фразы задачи Клоду (как в личном пакете) не путаются ни с командами
    /// проекта («открой клод»), ни со встроенными «как там задача» и т. п.
    #[test]
    fn claude_task_phrases_resolve_apart_from_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = registry();
        // Личный пакет (не в git) — убрать: тест одинаков на любой копии.
        r.commands.retain(|c| c.pack != "my");
        r.add_manifest(
            &dir.path().join("command.toml"),
            &format!(
                "pack = \"claude_test\"\nversion = 1\n[[command]]\nid = \"claude_task_test\"\n\
                 phrases = [\"дай задачу клоду\", \"задача для клода\", \"поручи клоду\", \
                 \"скажи клоду\", \"дай задание клоду\"]\ndescription = \"d\"\n\
                 [command.action]\ntype = \"claude_task\"\nworking_dir = '{}'\n",
                dir.path().display()
            ),
        );
        let resolver = CommandResolver::new(&r, WakeMatcher::new(["джарвис"], 1), &nlu());
        let id = |text: &str| match resolver.resolve(text) {
            Resolution::Command { id, .. } => id,
            other => panic!("«{text}»: {other:?}"),
        };
        for phrase in [
            "джарвис дай задачу клоду",
            "задача для клода",
            "поручи клоду",
            "скажи клоду",
            "дай задание клоду",
        ] {
            assert_eq!(id(phrase), "claude_task_test", "{phrase}");
        }
        assert_eq!(id("как там задача"), BUILTIN_CLAUDE_STATUS);
        assert_eq!(id("как там клод"), BUILTIN_CLAUDE_STATUS);
        assert_eq!(id("отмени задачу"), BUILTIN_CLAUDE_CANCEL);
        assert_eq!(id("останови клода"), BUILTIN_CLAUDE_CANCEL);
        assert_eq!(id("покажи задачу"), BUILTIN_CLAUDE_OPEN);
        assert_eq!(id("открой задачу клода"), BUILTIN_CLAUDE_OPEN);
        assert_eq!(id("открой клод"), "app_claude");
        assert_eq!(id("открой диспетчер задач"), "app_task_manager");
    }

    #[test]
    fn timer_phrases_resolve_to_builtins_with_seconds() {
        let r = resolver();
        let timer = |text: &str| match r.resolve(text) {
            Resolution::Command { id, slots, .. } if id == BUILTIN_TIMER_SET => {
                slots.get(TIMER_SLOT).cloned().unwrap_or_default()
            }
            other => panic!("«{text}»: {other:?}"),
        };
        assert_eq!(timer("Джарвис, поставь таймер на пять минут"), "300");
        assert_eq!(timer("таймер на полчаса"), "1800");
        assert_eq!(timer("засеки полторы минуты"), "90");
        assert_eq!(
            r.resolve("таймер на ноль минут"),
            Resolution::OutOfRange {
                id: BUILTIN_TIMER_SET.into()
            }
        );
        assert_eq!(
            r.resolve("таймер на двадцать пять часов"),
            Resolution::OutOfRange {
                id: BUILTIN_TIMER_SET.into()
            }
        );
        // Со слотом — без раннего решения по частичному тексту.
        assert_eq!(
            r.instant("таймер на пять минут", &r.resolve("таймер на пять минут")),
            None
        );
        assert_eq!(id("сколько осталось на таймере"), BUILTIN_TIMER_STATUS);
        assert_eq!(id("как там таймер"), BUILTIN_TIMER_STATUS);
        assert_eq!(id("отмени таймер"), BUILTIN_TIMER_CANCEL);
        assert_eq!(id("останови таймер"), BUILTIN_TIMER_CANCEL);
        assert_eq!(id("отмени задачу"), BUILTIN_CLAUDE_CANCEL);
        assert_eq!(id("как там задача"), BUILTIN_CLAUDE_STATUS);
        // Начало без длительности — не таймер.
        assert!(!matches!(
            r.resolve("поставь таймер"),
            Resolution::Command { ref id, .. } if id == BUILTIN_TIMER_SET
        ));
    }

    #[test]
    fn spoken_phrase_has_no_placeholders() {
        let r = registry();
        assert_eq!(spoken_phrase(&r, "media_volume_set"), "громкость на");
        assert_eq!(spoken_phrase(&r, BUILTIN_STOP), "стоп");
        assert_eq!(spoken_phrase(&r, "unknown_id"), "unknown_id");
    }

    #[test]
    fn wake_word_is_stripped() {
        assert_eq!(resolver().strip_wake("Джарвис, открой ютуб"), "открой ютуб");
        assert_eq!(
            resolver().strip_wake("слушай жарвиз включи музыку"),
            "слушай включи музыку"
        );
        assert_eq!(resolver().resolve("джарвис"), Resolution::Empty);
        // Обрывок «Джарвиса» в начале первой фразы — не команда.
        let r = resolver();
        assert_eq!(r.strip_wake_lead("джой"), "");
        assert_eq!(r.strip_wake_lead("джарвис джой"), "");
        assert_eq!(r.strip_wake_lead("пауза"), "пауза");
        // Команда из короткого слова — не обрывок, даже если начало похоже.
        let odd = CommandResolver::new(
            &Registry::default(),
            WakeMatcher::new(["джарвис", "старвис"], 1),
            &nlu(),
        );
        assert_eq!(odd.strip_wake_lead("джарвис стоп"), "стоп");
        assert_eq!(odd.strip_wake_lead("стоп"), "стоп");
        // «Продолжи» — начало «продолжи видео»: по частичному тексту не решать.
        let r = resolver();
        assert_eq!(r.instant("продолжи", &r.resolve("продолжи")), None);
        assert_eq!(
            r.instant("пауза", &r.resolve("пауза")).as_deref(),
            Some("media_pause")
        );
        assert_eq!(r.strip_wake_lead("не ставь таймер"), "не ставь таймер");
    }

    #[test]
    fn misheard_wake_word_at_phrase_start_is_stripped() {
        // Так распознаватель команд записывал «Джарвис» (журнал 2026-10-14).
        for heard in ["гарвес", "джарс", "с", "джарвис гарвес"] {
            assert_eq!(resolver().strip_wake_lead(heard), "", "«{heard}»");
        }
        assert_eq!(
            resolver().strip_wake_lead("джарс открой ютуб"),
            "открой ютуб"
        );
        // Не в начале и не похожее на «Джарвис» — не трогаем.
        assert_eq!(
            resolver().strip_wake_lead("открой ютуб джарвис"),
            "открой ютуб"
        );
        assert_eq!(
            resolver().strip_wake_lead("погода в самаре"),
            "погода в самаре"
        );
        // Отрицание остаётся: иначе «не ставь таймер…» стало бы командой.
        assert_eq!(
            resolver().strip_wake_lead("джарвис не ставь таймер на пять минут"),
            "не ставь таймер на пять минут"
        );
        assert!(matches!(
            resolver().resolve("не ставь таймер на пять минут"),
            Resolution::NotUnderstood { .. }
        ));
    }

    #[test]
    fn sleep_close_answer_and_more_stop_words_resolve() {
        assert_eq!(id("помолчи"), BUILTIN_STOP);
        assert_eq!(id("джарвис прекрати"), BUILTIN_STOP);
        assert_eq!(id("отключись"), BUILTIN_SLEEP);
        assert_eq!(id("джарвис режим сна"), BUILTIN_SLEEP);
        assert_eq!(id("закрой ответ"), BUILTIN_CLOSE_ANSWER);
        assert_eq!(id("убери окно"), BUILTIN_CLOSE_ANSWER);
        assert_eq!(id("джарвис как там задача"), BUILTIN_CLAUDE_STATUS);
        assert_eq!(id("отмени задачу клода"), BUILTIN_CLAUDE_CANCEL);
        assert_eq!(id("покажи задачу клода"), BUILTIN_CLAUDE_OPEN);
    }

    #[test]
    fn new_topic_phrases_resolve() {
        assert_eq!(id("джарвис сменим тему"), BUILTIN_NEW_TOPIC);
        assert_eq!(id("новая тема"), BUILTIN_NEW_TOPIC);
        assert_eq!(id("давай о другом"), BUILTIN_NEW_TOPIC);
        assert_eq!(id("начнем сначала"), BUILTIN_NEW_TOPIC);
    }

    #[test]
    fn quiet_mode_phrases_resolve() {
        assert_eq!(id("джарвис тихий режим"), BUILTIN_QUIET_ON);
        assert_eq!(id("не беспокой"), BUILTIN_QUIET_ON);
        assert_eq!(id("режим не беспокоить"), BUILTIN_QUIET_ON);
        assert_eq!(id("джарвис говори"), BUILTIN_QUIET_OFF);
        assert_eq!(id("можешь говорить"), BUILTIN_QUIET_OFF);
        assert_eq!(id("выйди из тихого режима"), BUILTIN_QUIET_OFF);
        // «Помолчи» — по-прежнему стоп, а не тихий режим.
        assert_eq!(id("помолчи"), BUILTIN_STOP);
        assert!(is_quiet_pair(BUILTIN_QUIET_ON, BUILTIN_QUIET_OFF));
        assert!(!is_quiet_pair(BUILTIN_QUIET_ON, BUILTIN_DIALOG_ON));
    }

    #[test]
    fn shipped_commands_resolve() {
        assert_eq!(id("джарвис открой ютуб"), "open_youtube");
        assert_eq!(id("но открой пожалуйста ютуб"), "open_youtube");
        assert_eq!(id("включи музыку"), "media_play_music");
        assert_eq!(id("поставь на паузу"), "media_pause");
        assert_eq!(id("продолжи видео"), "media_play_video");
        assert_eq!(id("продолжи"), "media_play");
        assert_eq!(id("следующий трек"), "media_next");
        assert_eq!(id("сделай громче"), "media_volume_up");
        assert_eq!(id("тише"), "media_volume_down");
        assert_eq!(id("выключи звук"), "media_mute");
        assert_eq!(id("открой браузер"), "open_browser");
        assert_eq!(id("открой календарь"), "open_calendar");
        assert_eq!(id("открой авито"), "open_avito");
        assert_eq!(id("открой карту"), "open_2gis");
        assert_eq!(id("джарвис открой карты"), "open_2gis");
        assert_eq!(id("открой диспетчер задач"), "app_task_manager");
        assert_eq!(id("запусти клод"), "app_claude");
        assert_eq!(id("запусти хап"), "app_happ");
        assert_eq!(id("открой проводник"), "app_explorer");
    }

    #[test]
    fn builtin_commands_resolve() {
        assert_eq!(id("джарвис стоп"), BUILTIN_STOP);
        assert_eq!(id("хватит"), BUILTIN_STOP);
        assert_eq!(id("забудь разрешения"), BUILTIN_FORGET_PERMISSIONS);
        assert_eq!(id("джарвис режим диалога"), BUILTIN_DIALOG_ON);
        assert_eq!(id("выйди из режима диалога"), BUILTIN_DIALOG_OFF);
        assert_eq!(id("закончим диалог"), BUILTIN_DIALOG_OFF);
        // «Включи» / «выключи режим диалога» отличаются двумя буквами: либо
        // точная команда, либо пара «вкл/выкл», которую ядро решает по
        // состоянию (в диалоге — выход, иначе — вход), но не чужая команда.
        for text in [
            "включи режим диалога",
            "выключи режим диалога",
            "отключи режим диалога",
        ] {
            match resolver().resolve(text) {
                Resolution::Command { id, .. } => {
                    assert!(is_dialog_pair(&id, &id), "«{text}»: {id}")
                }
                Resolution::Ambiguous { first, second } => {
                    assert!(
                        is_dialog_pair(&first, &second),
                        "«{text}»: {first} / {second}"
                    )
                }
                other => panic!("«{text}»: {other:?}"),
            }
        }
        assert!(!is_dialog_pair(BUILTIN_DIALOG_ON, BUILTIN_STOP));
        assert!(is_builtin(BUILTIN_STOP));
        assert!(!is_builtin("open_youtube"));
    }

    #[test]
    fn volume_above_maximum_is_clamped() {
        for text in [
            "поставь громкость на сто двадцать",
            "сделай громкость двести",
        ] {
            match resolver().resolve(text) {
                Resolution::Command { id, slots, .. } => {
                    assert_eq!(id, "media_volume_set", "{text}");
                    assert_eq!(slots.get("level").map(String::as_str), Some("100"));
                }
                other => panic!("«{text}»: {other:?}"),
            }
        }
    }

    #[test]
    fn number_out_of_range_without_clamp_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("t");
        std::fs::create_dir(&pack).unwrap();
        std::fs::write(
            pack.join("command.toml"),
            "pack = \"t\"
version = 1
[[command]]
id = \"brightness\"
             phrases = [\"яркость на {level}\"]
description = \"яркость\"
             [command.slots.level]
type = \"number\"
min = 10
max = 90
             [command.action]
type = \"media\"
operation = \"volume_set\"
level = \"{level}\"
",
        )
        .unwrap();
        let registry = Registry::load(dir.path());
        assert!(registry.errors.is_empty(), "{:?}", registry.errors);
        let r = CommandResolver::new(&registry, WakeMatcher::new(["джарвис"], 1), &nlu());
        assert_eq!(
            r.resolve("яркость на сто двадцать"),
            Resolution::OutOfRange {
                id: "brightness".into()
            }
        );
        assert!(matches!(
            r.resolve("яркость на пятьдесят"),
            Resolution::Command { .. }
        ));
    }

    #[test]
    fn asking_about_notes_is_a_question_not_a_command() {
        let r = resolver();
        for text in [
            "разбери мои заметки",
            "разбери мое хранилище обсидиан",
            "предложи идеи по моим заметкам",
            "предложи мне новые идеи",
            "какие у меня есть идеи",
            "что мне делать дальше по моим заметкам",
        ] {
            let got = r.resolve(text);
            assert!(
                matches!(got, Resolution::NotUnderstood { .. }),
                "{text}: {got:?}"
            );
        }
    }

    #[test]
    fn unknown_phrase_is_not_understood() {
        assert!(matches!(
            resolver().resolve("купи хлеба и молока"),
            Resolution::NotUnderstood { .. }
        ));
    }

    #[test]
    fn hotwords_keep_only_cyrillic() {
        let words = hotword_phrases(&registry(), &["джарвис".to_owned()]);
        assert!(words.contains(&"открой ютуб".to_owned()));
        assert!(words.contains(&"джарвис".to_owned()));
        assert!(!words.iter().any(|w| w.contains("youtube")));
    }

    fn cmd(id: &str, score: f32) -> Resolution {
        Resolution::command(id, score)
    }

    #[test]
    fn early_decision_fires_after_stable_period() {
        let t0 = Instant::now();
        let mut d = EarlyDecider::new(0.92, Duration::from_millis(300));
        d.on_partial(1, "открой ютуб", &cmd("open_youtube", 1.0), None, t0);
        assert_eq!(d.poll(t0 + Duration::from_millis(200)), None);
        assert_eq!(
            d.poll(t0 + Duration::from_millis(300)),
            Some((1, "open_youtube".into()))
        );
        // Итог той же фразы — игнорировать.
        assert!(!d.on_final(1));
        // Следующая фраза — снова можно.
        assert!(d.on_final(2));
    }

    #[test]
    fn changing_text_restarts_the_clock() {
        let t0 = Instant::now();
        let mut d = EarlyDecider::new(0.92, Duration::from_millis(300));
        d.on_partial(1, "открой ютуб", &cmd("open_youtube", 0.95), None, t0);
        let t1 = t0 + Duration::from_millis(250);
        d.on_partial(1, "открой ютуб и", &cmd("open_youtube", 0.93), None, t1);
        assert_eq!(d.poll(t0 + Duration::from_millis(400)), None);
        assert!(d.poll(t1 + Duration::from_millis(300)).is_some());
    }

    #[test]
    fn low_score_or_other_result_clears_candidate() {
        let t0 = Instant::now();
        let mut d = EarlyDecider::new(0.92, Duration::from_millis(300));
        d.on_partial(1, "открой ютуб", &cmd("open_youtube", 1.0), None, t0);
        d.on_partial(
            1,
            "открой ютуб и включи",
            &cmd("open_youtube", 0.6),
            None,
            t0,
        );
        assert_eq!(d.poll(t0 + Duration::from_secs(1)), None);
        d.on_partial(
            2,
            "абв",
            &Resolution::NotUnderstood { best: None },
            None,
            t0,
        );
        assert_eq!(d.poll(t0 + Duration::from_secs(1)), None);
    }

    #[test]
    fn disabled_when_stable_is_zero() {
        let t0 = Instant::now();
        let mut d = EarlyDecider::new(0.92, Duration::ZERO);
        d.on_partial(1, "открой ютуб", &cmd("open_youtube", 1.0), None, t0);
        assert_eq!(d.poll(t0 + Duration::from_secs(5)), None);
        assert!(d.on_final(1));
    }
}
