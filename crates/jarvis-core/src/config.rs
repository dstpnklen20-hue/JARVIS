//! Конфигурация: `config/default.toml` + переопределения из `config/user.toml`.
//!
//! Порядок загрузки:
//! 1. `default.toml` целиком разбирается в [`Config`] — так ошибки в нём
//!    показываются со строкой и столбцом.
//! 2. `user.toml` (если есть) проверяется на неизвестные ключи и
//!    накладывается поверх значений по умолчанию.
//! 3. Итог разбирается в [`Config`] и проходит [`Config::validate`].
//!
//! С битым конфигом приложение не стартует: ошибка называет файл, параметр
//! и причину.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml::{Table, Value};

use crate::root::project_path;

pub const DEFAULT_FILE: &str = "config/default.toml";
pub const USER_FILE: &str = "config/user.toml";

/// Значение `audio.input_device`, означающее системный микрофон.
pub const SYSTEM_DEFAULT_DEVICE: &str = "default";

pub const FOLLOW_UP_SECS_RANGE: std::ops::RangeInclusive<u32> = 3..=60;
pub const DIALOG_IDLE_MINS_RANGE: std::ops::RangeInclusive<u32> = 1..=120;
pub const LOG_MAX_FILES_RANGE: std::ops::RangeInclusive<usize> = 1..=365;
pub const LISTEN_SECS_RANGE: std::ops::RangeInclusive<f32> = 1.0..=30.0;
pub const MAX_EDIT_DISTANCE: usize = 2;
pub const VOLUME_RANGE: std::ops::RangeInclusive<f32> = 0.0..=2.0;
pub const END_SILENCE_MS_RANGE: std::ops::RangeInclusive<u32> = 300..=2000;
pub const HOTWORDS_SCORE_RANGE: std::ops::RangeInclusive<f32> = 0.0..=4.0;
pub const EARLY_STABLE_MS_RANGE: std::ops::RangeInclusive<u32> = 0..=2000;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub audio: Audio,
    pub wake: Wake,
    pub listen: Listen,
    pub nlu: Nlu,
    pub speaker: Speaker,
    pub vad: Vad,
    pub voice: Voice,
    pub hotkeys: Hotkeys,
    pub session: Session,
    pub llm: Llm,
    pub memory: Memory,
    pub search: Search,
    pub tiktak: Tiktak,
    pub obsidian: Obsidian,
    pub character: Character,
    pub logging: Logging,
    pub paths: Paths,
    /// Каталог моделей посредника (`config/models.toml`) — не раздел
    /// конфига, читается рядом с ним.
    #[serde(skip)]
    pub catalog: crate::catalog::Catalog,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wake {
    /// Слова активации в том виде, как их пишет распознаватель.
    pub words: Vec<String>,
    /// Допустимое расстояние Левенштейна до слова активации.
    pub max_edit_distance: usize,
    /// Сколько секунд после «Джарвис» ждать команду.
    pub listen_secs: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hotkeys {
    /// «Ctrl+Alt+F12»; пусто — без горячей клавиши. Синтаксис проверяет
    /// платформа при регистрации (там же список клавиш).
    pub emergency_stop: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    /// Тишина в конце фразы, мс.
    pub end_silence_ms: u32,
    /// Сила подсказок распознавателю (0 — выключены).
    pub hotwords_score: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nlu {
    pub min_score: f32,
    pub ambiguity_margin: f32,
    pub early_score: f32,
    pub early_stable_ms: u32,
    /// Решение по однозначному началу фразы: доля длины фразы (0 — выключено).
    pub prefix_min_ratio: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Speaker {
    pub verify: bool,
    pub threshold: SpeakerThreshold,
}

/// Порог сходства голоса: подобранный при `--enroll` или заданный вручную.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpeakerThreshold {
    Auto,
    Fixed(f32),
}

impl<'de> Deserialize<'de> for SpeakerThreshold {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(f64),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Number(n) => Ok(Self::Fixed(n as f32)),
            Raw::Text(s) if s == "auto" => Ok(Self::Auto),
            Raw::Text(s) => Err(serde::de::Error::custom(format!(
                "ожидалось \"auto\" или число 0–1, получено \"{s}\""
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VadEngine {
    Silero,
    Ten,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vad {
    pub engine: VadEngine,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    /// Папка звукового пакета внутри `paths.sounds`.
    pub pack: String,
    pub volume: f32,
    /// Голос синтеза («dmitri»…) или «none».
    pub tts: String,
    pub tts_speed: f32,
    /// Шум в голосе синтеза (noise_scale у Piper): больше — живее, но хрип.
    pub tts_noise: f32,
    /// Разброс длительности звуков (noise_scale_w у Piper): больше — живее
    /// ритм, но запинки.
    pub tts_noise_w: f32,
    /// Озвучивать подробности синтезом (вопрос-разрешение с описанием
    /// команды, «вы имели в виду X или Y?»). Выключено — вопрос и уточнение
    /// звучат фразами звукового пакета (`ask`, `not_understood`), подробности —
    /// в окне.
    pub spoken_details: bool,
    /// Поправлять ударения и «ё» в синтезе по словарю (RUAccent).
    pub stress: bool,
    /// Ваши ударения: слово с «+» перед ударной гласной («з+амок»).
    pub stress_words: Vec<String>,
}

/// «з+амок» → («замок», 0): слово строчными и номер ударной гласной (с нуля).
/// `None` — не слово из русских букв с одним «+» прямо перед гласной.
pub fn parse_stress_word(marked: &str) -> Option<(String, usize)> {
    const VOWELS: &[char] = &['а', 'е', 'ё', 'и', 'о', 'у', 'ы', 'э', 'ю', 'я'];
    let marked = marked.trim().to_lowercase();
    let (before, after) = marked.split_once('+')?;
    let first = after.chars().next()?;
    let word = format!("{before}{after}");
    let russian = |c: char| matches!(c, 'а'..='я' | 'ё');
    if after.contains('+') || !VOWELS.contains(&first) || !word.chars().all(russian) {
        return None;
    }
    Some((word, before.chars().filter(|c| VOWELS.contains(c)).count()))
}

impl Voice {
    /// Голос синтеза, если он включён.
    pub fn tts_voice(&self) -> Option<&str> {
        let name = self.tts.trim();
        (!name.eq_ignore_ascii_case("none") && !name.is_empty()).then_some(name)
    }
}

pub const TTS_SPEED_RANGE: std::ops::RangeInclusive<f32> = 0.5..=2.0;
pub const TTS_NOISE_RANGE: std::ops::RangeInclusive<f32> = 0.0..=1.0;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct General {
    /// Распознавать и журналировать команды, но не выполнять их.
    pub dry_run: bool,
    /// Поздороваться при запуске по времени суток (если в звуковом пакете
    /// есть приветствия).
    pub greet_on_start: bool,
    /// Самопроверка при запуске голосом: `always` — и «Все системы в норме»,
    /// `problems` — только неполадки, `off` — молча (неполадки — в уведомлении).
    pub startup_report: String,
}

pub const STARTUP_REPORTS: [&str; 3] = ["always", "problems", "off"];

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audio {
    /// `"default"` или часть имени устройства.
    pub input_device: String,
    /// Брать звук «сырым» — мимо шумоподавления и эффектов драйвера
    /// (если микрофон так умеет; иначе — обычный захват).
    pub raw_input: bool,
    /// Предупреждать, если микрофон присылает полную тишину (выключен на
    /// гарнитуре): уведомление, значок в трее и фраза голосом.
    pub warn_silent_mic: bool,
}

impl Audio {
    /// Имя (подстрока) выбранного микрофона или `None` для системного.
    pub fn input_device_name(&self) -> Option<&str> {
        let name = self.input_device.trim();
        if name.eq_ignore_ascii_case(SYSTEM_DEFAULT_DEVICE) {
            None
        } else {
            Some(name)
        }
    }
}

/// LLM-мозг (этап 7): ответы на свободные вопросы после «Джарвис».
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Llm {
    pub enabled: bool,
    pub model: String,
    /// `low`, `medium`, `high`.
    pub effort: String,
    /// `adaptive` или `between_tools` (без раздумий).
    pub thinking: String,
    pub max_tokens: u32,
    /// Отвечать ли запасной моделью, если основная откажет по своим правилам.
    pub fallback: bool,
    /// Запасная модель на случай сбоя или молчания основной; пусто — нет.
    pub backup_model: String,
    /// Сколько секунд ждать первого слова основной модели.
    pub backup_after_secs: u32,
    /// Сколько минут помнить разговор.
    pub memory_mins: u32,
    /// Сколько слов должно быть во фразе, чтобы она ушла в нейросеть.
    pub min_words: u32,
    /// Показывать текст ответа в окне.
    pub show_window: bool,
    /// Через сколько секунд после ответа окно закрывается само.
    pub window_secs: u32,
    /// Сервер-посредник (`https://…`) вместо Anthropic; пусто — напрямую.
    pub server: String,
    /// Адрес посредника для моделей формата OpenAI (`https://сервер/v1`):
    /// к нему добавляется `/chat/completions`; пусто — такие модели недоступны.
    pub openai_server: String,
    /// Как передавать ключ: `api_key` (заголовок x-api-key) или `bearer`
    /// (Authorization: Bearer — как ANTHROPIC_AUTH_TOKEN у Claude Code).
    pub auth: String,
    /// Сообщать нейросети заголовок активного окна и программу (уходит на
    /// сервер вместе с вопросом).
    pub share_window: bool,
    /// Курс для показа расхода в рублях; 0 — показывать в долларах.
    pub rub_per_usd: f64,
    /// Поправка на цены посредника: доля от цены Anthropic (0.263 — в 3,8
    /// раза дешевле). Расход, счётчик и лимит — в деньгах посредника.
    pub price_factor: f64,
    /// Дневной лимит расхода — в тех же деньгах, что показывает окно (рубли
    /// при заданном курсе, иначе доллары); 0 — без лимита.
    pub daily_limit: f64,
}

/// Долгая память нейросети: факты о пользователе и журнал разговоров.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    /// Помнить факты («запомни, что…») и писать журнал разговоров.
    pub enabled: bool,
    /// Шифровать файлы памяти ключом учётной записи Windows.
    pub encrypt: bool,
    /// Больше фактов — неважные и давние уходят в архив.
    pub max_facts: u32,
    /// Разбирать журнал разговоров в простое («сон»).
    pub sleep: bool,
    /// Модель «сна» (дешёвая).
    pub model: String,
    /// Сколько минут тишины перед «сном».
    pub sleep_idle_mins: u32,
    /// Сколько дней хранить разобранный журнал разговоров.
    pub keep_days: u32,
}

/// Справки из интернета для нейросети (погода, курсы валют): запрос уходит
/// Планировщик Tik Tak (задачи и события пользователя) — через его коннектор
/// (MCP-сервер `tiktak-mcp.mjs`, вход в аккаунт — его командой `login`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tiktak {
    pub enabled: bool,
    /// Путь к `tiktak-mcp.mjs` (запускается через `node`).
    pub connector: PathBuf,
}

/// Заметки Obsidian для нейросети — только чтение: поиск и чтение заметок
/// хранилища (найденное уходит в нейросеть как часть разговора).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Obsidian {
    pub enabled: bool,
    /// Папка хранилища; пусто — найти по файлам заметок команд (папка с
    /// `.obsidian` над ними).
    pub vault: PathBuf,
    /// Папки хранилища (относительно него), куда не заглядывать.
    pub exclude: Vec<String>,
}

/// Основы характера (`[character] base`).
pub const CHARACTER_BASES: [&str; 4] = ["butler", "business", "friendly", "sarcastic"];
/// Ирония и теплота характера.
pub const CHARACTER_LEVEL_MAX: u32 = 10;

/// Характер Джарвиса: тон ответов нейросети (не дела).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Character {
    /// Одна из [`CHARACTER_BASES`].
    pub base: String,
    /// 0–10.
    pub irony: u32,
    /// 0–10.
    pub warmth: u32,
    /// Настроение меняется со временем и от разговоров.
    pub mood: bool,
    /// Сам заговаривает: вернулся к компьютеру, давно не разговаривали.
    pub initiative: bool,
}

/// Папка-исключение: относительный путь внутри хранилища, без «..».
pub fn valid_vault_folder(folder: &str) -> bool {
    let path = std::path::Path::new(folder);
    !folder.trim().is_empty()
        && !folder.chars().any(char::is_control)
        && path.is_relative()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Справки из интернета для нейросети (погода, курсы валют): запрос уходит
/// стороннему сервису — поэтому выключено, пока пользователь не включит.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    pub enabled: bool,
    /// Город для погоды, если в вопросе город не назван; пусто — спросить.
    pub city: String,
}

/// Длиннее название города не бывает (а в запрос оно уходит целиком).
pub const SEARCH_CITY_MAX_CHARS: usize = 60;

/// Город для погоды: пусто или название без служебных символов.
pub fn valid_city(city: &str) -> bool {
    city.chars().count() <= SEARCH_CITY_MAX_CHARS && !city.chars().any(char::is_control)
}

pub const MEMORY_MAX_FACTS_RANGE: std::ops::RangeInclusive<u32> = 10..=2000;
pub const MEMORY_SLEEP_IDLE_RANGE: std::ops::RangeInclusive<u32> = 5..=240;
pub const MEMORY_KEEP_DAYS_RANGE: std::ops::RangeInclusive<u32> = 1..=90;

pub const LLM_EFFORTS: [&str; 3] = ["low", "medium", "high"];
pub const LLM_THINKING: [&str; 2] = ["adaptive", "between_tools"];
pub const LLM_AUTH: [&str; 2] = ["api_key", "bearer"];
pub const RUB_PER_USD_RANGE: std::ops::RangeInclusive<f64> = 0.0..=10_000.0;
pub const DAILY_LIMIT_RANGE: std::ops::RangeInclusive<f64> = 0.0..=1_000_000.0;
pub const PRICE_FACTOR_RANGE: std::ops::RangeInclusive<f64> = 0.01..=10.0;

/// Адрес посредника: пусто (напрямую в Anthropic) или `https://сервер`.
pub fn valid_server(server: &str) -> bool {
    server.is_empty()
        || (server.starts_with("https://")
            && server.len() > "https://".len()
            && !server.contains(char::is_whitespace))
}
/// Хост адреса: `https://taynik.store/v1` → `taynik.store`.
fn host_of(url: &str) -> &str {
    let rest = url.trim().strip_prefix("https://").unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Сервер других моделей — у того же посредника, что и `[llm] server`: ключ
/// API один, и он не должен уйти чужому серверу (например, ключ Anthropic —
/// посреднику). Пустой — можно всегда.
pub fn same_intermediary(server: &str, openai_server: &str) -> bool {
    let openai_server = openai_server.trim();
    openai_server.is_empty()
        || (!server.trim().is_empty()
            && host_of(server).eq_ignore_ascii_case(host_of(openai_server)))
}
pub const LLM_BACKUP_AFTER_SECS_RANGE: std::ops::RangeInclusive<u32> = 3..=60;
pub const LLM_MAX_TOKENS_RANGE: std::ops::RangeInclusive<u32> = 256..=8192;
pub const LLM_MEMORY_MINS_RANGE: std::ops::RangeInclusive<u32> = 1..=60;
pub const LLM_MIN_WORDS_RANGE: std::ops::RangeInclusive<u32> = 1..=10;
pub const LLM_WINDOW_SECS_RANGE: std::ops::RangeInclusive<u32> = 3..=300;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub follow_up_secs: u32,
    /// Режим диалога выключается сам, если столько минут не было команд.
    pub dialog_idle_mins: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logging {
    pub level: String,
    pub dir: PathBuf,
    pub max_files: usize,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub models: PathBuf,
    pub native_libs: PathBuf,
    pub commands: PathBuf,
    pub sounds: PathBuf,
    pub data: PathBuf,
}

/// Одна найденная проблема в значениях конфига.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub key: &'static str,
    pub reason: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`: {}", self.key, self.reason)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("не удалось прочитать {}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("ошибка в {}", path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{}: неизвестный параметр `{key}` (такого нет в {DEFAULT_FILE} — опечатка?)", path.display())]
    UnknownKey { path: PathBuf, key: String },
    #[error("{}: `{key}` должен быть секцией [{key}], а не значением", path.display())]
    NotATable { path: PathBuf, key: String },
    #[error("неверные значения в конфиге:\n{}", list(.0))]
    Invalid(Vec<Problem>),
    #[error("каталог моделей не прочитан")]
    Catalog(#[source] Box<crate::catalog::CatalogError>),
}

fn list(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|p| format!("  - {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Config {
    /// Загружает конфиг из корня проекта.
    pub fn load(root: &Path) -> Result<Self, ConfigError> {
        let default_path = project_path(root, DEFAULT_FILE);
        let default_text = read(&default_path)?;
        let user_path = project_path(root, USER_FILE);
        let user_text = match std::fs::read_to_string(&user_path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(ConfigError::Read {
                    path: user_path,
                    source,
                });
            }
        };
        let mut config = Self::from_sources(
            (&default_path, &default_text),
            user_text.as_deref().map(|text| (user_path.as_path(), text)),
        )?;
        config.catalog =
            crate::catalog::Catalog::load(root).map_err(|e| ConfigError::Catalog(Box::new(e)))?;
        Ok(config)
    }

    /// Собирает конфиг из текстов файлов. Пути нужны только для сообщений.
    pub fn from_sources(
        (default_path, default_text): (&Path, &str),
        user: Option<(&Path, &str)>,
    ) -> Result<Self, ConfigError> {
        let parse_err = |path: &Path| {
            let path = path.to_path_buf();
            move |source| ConfigError::Parse { path, source }
        };

        // Сначала строгий разбор default.toml: ошибки со строкой и столбцом.
        let defaults: Config = toml::from_str(default_text).map_err(parse_err(default_path))?;

        let config = match user {
            None => defaults,
            Some((user_path, user_text)) => {
                let mut merged: Table =
                    toml::from_str(default_text).map_err(parse_err(default_path))?;
                let overrides: Table = toml::from_str(user_text).map_err(parse_err(user_path))?;
                merge(&mut merged, overrides, "", user_path)?;
                Config::deserialize(merged).map_err(parse_err(user_path))?
            }
        };

        config.validate().map_err(ConfigError::Invalid)?;
        Ok(config)
    }

    /// Проверяет значения, которые не выразить типами.
    pub fn validate(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        let mut check = |ok: bool, key: &'static str, reason: String| {
            if !ok {
                problems.push(Problem { key, reason });
            }
        };

        check(
            !self.audio.input_device.trim().is_empty(),
            "audio.input_device",
            format!("пустое имя; для системного микрофона укажите \"{SYSTEM_DEFAULT_DEVICE}\""),
        );
        check(
            !self.wake.words.is_empty(),
            "wake.words",
            "нужно хотя бы одно слово активации".into(),
        );
        check(
            self.wake
                .words
                .iter()
                .all(|w| w.trim().chars().count() >= 3),
            "wake.words",
            "слово активации должно быть не короче 3 букв".into(),
        );
        check(
            self.wake.max_edit_distance <= MAX_EDIT_DISTANCE,
            "wake.max_edit_distance",
            format!(
                "{} больше допустимого {MAX_EDIT_DISTANCE}",
                self.wake.max_edit_distance
            ),
        );
        check(
            LISTEN_SECS_RANGE.contains(&self.wake.listen_secs),
            "wake.listen_secs",
            out_of_range(self.wake.listen_secs, &LISTEN_SECS_RANGE),
        );
        check(
            END_SILENCE_MS_RANGE.contains(&self.listen.end_silence_ms),
            "listen.end_silence_ms",
            out_of_range(self.listen.end_silence_ms, &END_SILENCE_MS_RANGE),
        );
        check(
            HOTWORDS_SCORE_RANGE.contains(&self.listen.hotwords_score),
            "listen.hotwords_score",
            out_of_range(self.listen.hotwords_score, &HOTWORDS_SCORE_RANGE),
        );
        for (key, value) in [
            ("nlu.min_score", self.nlu.min_score),
            ("nlu.ambiguity_margin", self.nlu.ambiguity_margin),
            ("nlu.early_score", self.nlu.early_score),
            ("nlu.prefix_min_ratio", self.nlu.prefix_min_ratio),
        ] {
            check(
                (0.0..=1.0).contains(&value),
                key,
                out_of_range(value, &(0.0..=1.0)),
            );
        }
        check(
            self.nlu.early_score >= self.nlu.min_score,
            "nlu.early_score",
            format!(
                "{} меньше nlu.min_score ({}) — раннее срабатывание было бы менее строгим, чем обычное",
                self.nlu.early_score, self.nlu.min_score
            ),
        );
        check(
            EARLY_STABLE_MS_RANGE.contains(&self.nlu.early_stable_ms),
            "nlu.early_stable_ms",
            out_of_range(self.nlu.early_stable_ms, &EARLY_STABLE_MS_RANGE),
        );
        if let SpeakerThreshold::Fixed(t) = self.speaker.threshold {
            check(
                (0.0..=1.0).contains(&t),
                "speaker.threshold",
                format!("{t} вне диапазона 0–1"),
            );
        }
        check(
            !self.voice.pack.trim().is_empty(),
            "voice.pack",
            "имя звукового пакета не может быть пустым".into(),
        );
        check(
            VOLUME_RANGE.contains(&self.voice.volume),
            "voice.volume",
            out_of_range(self.voice.volume, &VOLUME_RANGE),
        );
        check(
            self.voice
                .tts
                .trim()
                .chars()
                .all(|c| c.is_ascii_lowercase()),
            "voice.tts",
            format!(
                "«{}» — имя голоса латиницей (dmitri, irina…) или none",
                self.voice.tts
            ),
        );
        check(
            TTS_SPEED_RANGE.contains(&self.voice.tts_speed),
            "voice.tts_speed",
            out_of_range(self.voice.tts_speed, &TTS_SPEED_RANGE),
        );
        for word in &self.voice.stress_words {
            check(
                parse_stress_word(word).is_some(),
                "voice.stress_words",
                format!("«{word}» — русское слово с «+» перед ударной гласной: \"з+амок\""),
            );
        }
        for (value, key) in [
            (self.voice.tts_noise, "voice.tts_noise"),
            (self.voice.tts_noise_w, "voice.tts_noise_w"),
        ] {
            check(
                TTS_NOISE_RANGE.contains(&value),
                key,
                out_of_range(value, &TTS_NOISE_RANGE),
            );
        }
        check(
            valid_model_id(&self.llm.model),
            "llm.model",
            format!(
                "«{}» — id модели без пробелов: claude-sonnet-5-5 или модель из {}",
                self.llm.model,
                crate::catalog::CATALOG_FILE
            ),
        );
        check(
            valid_server(&self.llm.openai_server),
            "llm.openai_server",
            format!(
                "«{}» — адрес вида https://сервер/v1 или пусто",
                self.llm.openai_server
            ),
        );
        check(
            self.llm.backup_model.trim().is_empty() || valid_model_id(&self.llm.backup_model),
            "llm.backup_model",
            format!(
                "«{}» — id модели без пробелов или пусто",
                self.llm.backup_model
            ),
        );
        check(
            LLM_BACKUP_AFTER_SECS_RANGE.contains(&self.llm.backup_after_secs),
            "llm.backup_after_secs",
            out_of_range(self.llm.backup_after_secs, &LLM_BACKUP_AFTER_SECS_RANGE),
        );
        check(
            same_intermediary(&self.llm.server, &self.llm.openai_server),
            "llm.openai_server",
            format!(
                "«{}» — должен быть у того же посредника, что и [llm] server (ключ API один)",
                self.llm.openai_server
            ),
        );
        check(
            LLM_EFFORTS.contains(&self.llm.effort.as_str()),
            "llm.effort",
            format!(
                "«{}» — одно из: {}",
                self.llm.effort,
                LLM_EFFORTS.join(", ")
            ),
        );
        check(
            LLM_THINKING.contains(&self.llm.thinking.as_str()),
            "llm.thinking",
            format!(
                "«{}» — одно из: {}",
                self.llm.thinking,
                LLM_THINKING.join(", ")
            ),
        );
        check(
            self.llm.thinking != "between_tools"
                || self.llm.model.replace('.', "-").contains("sonnet-5-5"),
            "llm.thinking",
            "between_tools есть только у claude-sonnet-5-5".into(),
        );
        check(
            LLM_MAX_TOKENS_RANGE.contains(&self.llm.max_tokens),
            "llm.max_tokens",
            out_of_range(self.llm.max_tokens, &LLM_MAX_TOKENS_RANGE),
        );
        check(
            LLM_MEMORY_MINS_RANGE.contains(&self.llm.memory_mins),
            "llm.memory_mins",
            out_of_range(self.llm.memory_mins, &LLM_MEMORY_MINS_RANGE),
        );
        check(
            LLM_MIN_WORDS_RANGE.contains(&self.llm.min_words),
            "llm.min_words",
            out_of_range(self.llm.min_words, &LLM_MIN_WORDS_RANGE),
        );
        check(
            LLM_WINDOW_SECS_RANGE.contains(&self.llm.window_secs),
            "llm.window_secs",
            out_of_range(self.llm.window_secs, &LLM_WINDOW_SECS_RANGE),
        );
        check(
            valid_server(&self.llm.server),
            "llm.server",
            format!(
                "«{}» — адрес вида https://сервер или пусто (напрямую в Anthropic)",
                self.llm.server
            ),
        );
        check(
            MEMORY_MAX_FACTS_RANGE.contains(&self.memory.max_facts),
            "memory.max_facts",
            out_of_range(self.memory.max_facts, &MEMORY_MAX_FACTS_RANGE),
        );
        check(
            MEMORY_SLEEP_IDLE_RANGE.contains(&self.memory.sleep_idle_mins),
            "memory.sleep_idle_mins",
            out_of_range(self.memory.sleep_idle_mins, &MEMORY_SLEEP_IDLE_RANGE),
        );
        check(
            MEMORY_KEEP_DAYS_RANGE.contains(&self.memory.keep_days),
            "memory.keep_days",
            out_of_range(self.memory.keep_days, &MEMORY_KEEP_DAYS_RANGE),
        );
        check(
            !self.tiktak.enabled
                || (self.tiktak.connector.is_absolute()
                    && self
                        .tiktak
                        .connector
                        .extension()
                        .is_some_and(|e| e == "mjs" || e == "js")),
            "tiktak.connector",
            format!(
                "«{}» — полный путь к tiktak-mcp.mjs (коннектор Tik Tak)",
                self.tiktak.connector.display()
            ),
        );
        check(
            CHARACTER_BASES.contains(&self.character.base.as_str()),
            "character.base",
            format!(
                "«{}» — одна из основ: {}",
                self.character.base,
                CHARACTER_BASES.join(", ")
            ),
        );
        for (value, key) in [
            (self.character.irony, "character.irony"),
            (self.character.warmth, "character.warmth"),
        ] {
            check(
                value <= CHARACTER_LEVEL_MAX,
                key,
                format!("{value} — от 0 до {CHARACTER_LEVEL_MAX}"),
            );
        }
        check(
            self.obsidian.vault.as_os_str().is_empty() || self.obsidian.vault.is_absolute(),
            "obsidian.vault",
            format!(
                "«{}» — полный путь к папке хранилища Obsidian (или пусто)",
                self.obsidian.vault.display()
            ),
        );
        for folder in &self.obsidian.exclude {
            check(
                valid_vault_folder(folder),
                "obsidian.exclude",
                format!("«{folder}» — папка внутри хранилища, например 'Life/Здоровье'"),
            );
        }
        check(
            valid_city(&self.search.city),
            "search.city",
            format!(
                "до {SEARCH_CITY_MAX_CHARS} символов, без служебных: «{}»",
                self.search.city
            ),
        );
        check(
            !self.memory.model.trim().is_empty(),
            "memory.model",
            "модель «сна» не указана".to_owned(),
        );
        check(
            RUB_PER_USD_RANGE.contains(&self.llm.rub_per_usd),
            "llm.rub_per_usd",
            format!(
                "{} — курс рубля к доллару (0 — показывать в долларах)",
                self.llm.rub_per_usd
            ),
        );
        check(
            PRICE_FACTOR_RANGE.contains(&self.llm.price_factor),
            "llm.price_factor",
            format!(
                "{} — доля от цены Anthropic, 0.01–10 (1 — цены Anthropic)",
                self.llm.price_factor
            ),
        );
        check(
            DAILY_LIMIT_RANGE.contains(&self.llm.daily_limit),
            "llm.daily_limit",
            format!(
                "{} — дневной лимит расхода (0 — без лимита)",
                self.llm.daily_limit
            ),
        );
        check(
            STARTUP_REPORTS.contains(&self.general.startup_report.as_str()),
            "general.startup_report",
            format!(
                "«{}» — одно из: {}",
                self.general.startup_report,
                STARTUP_REPORTS.join(", ")
            ),
        );
        check(
            LLM_AUTH.contains(&self.llm.auth.as_str()),
            "llm.auth",
            format!("«{}» — одно из: {}", self.llm.auth, LLM_AUTH.join(", ")),
        );
        check(
            DIALOG_IDLE_MINS_RANGE.contains(&self.session.dialog_idle_mins),
            "session.dialog_idle_mins",
            out_of_range(self.session.dialog_idle_mins, &DIALOG_IDLE_MINS_RANGE),
        );
        check(
            FOLLOW_UP_SECS_RANGE.contains(&self.session.follow_up_secs),
            "session.follow_up_secs",
            format!(
                "{} вне допустимого диапазона {}–{}",
                self.session.follow_up_secs,
                FOLLOW_UP_SECS_RANGE.start(),
                FOLLOW_UP_SECS_RANGE.end()
            ),
        );
        if let Err(e) = crate::logging::parse_filter(&self.logging.level) {
            check(false, "logging.level", crate::error_chain(&e));
        }
        check(
            LOG_MAX_FILES_RANGE.contains(&self.logging.max_files),
            "logging.max_files",
            format!(
                "{} вне допустимого диапазона {}–{}",
                self.logging.max_files,
                LOG_MAX_FILES_RANGE.start(),
                LOG_MAX_FILES_RANGE.end()
            ),
        );
        for (key, path) in [
            ("logging.dir", &self.logging.dir),
            ("paths.models", &self.paths.models),
            ("paths.native_libs", &self.paths.native_libs),
            ("paths.commands", &self.paths.commands),
            ("paths.sounds", &self.paths.sounds),
            ("paths.data", &self.paths.data),
        ] {
            check(
                !path.as_os_str().is_empty(),
                key,
                "путь не может быть пустым".into(),
            );
        }

        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

/// Id модели Claude: `claude-sonnet-5-5` или имя у посредника —
/// `anthropic/claude-sonnet-5.5`, `~anthropic/claude-haiku-latest`.
pub fn is_claude_model(model: &str) -> bool {
    let model = model.trim();
    let name = model.rsplit('/').next().unwrap_or(model);
    !model.is_empty()
        && !model.contains(char::is_whitespace)
        && name.to_ascii_lowercase().starts_with("claude-")
}

/// Id модели: непустой, без пробелов. Есть ли такая модель — скажет
/// сервер (`jarvis --check`): посредники называют модели по-своему.
pub fn valid_model_id(model: &str) -> bool {
    !model.trim().is_empty() && !model.trim().contains(char::is_whitespace)
}

fn out_of_range<T: fmt::Display>(value: T, range: &std::ops::RangeInclusive<T>) -> String {
    format!(
        "{value} вне допустимого диапазона {}–{}",
        range.start(),
        range.end()
    )
}

/// Абсолютный путь для значения из конфига: относительные — от корня проекта.
pub fn resolve(root: &Path, path: &Path) -> PathBuf {
    root.join(path)
}

fn read(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })
}

/// Накладывает `overrides` на `base`. Ключ, которого нет в `base`, — ошибка:
/// в default.toml описаны все параметры, значит это опечатка.
fn merge(base: &mut Table, overrides: Table, prefix: &str, path: &Path) -> Result<(), ConfigError> {
    for (key, value) in overrides {
        let full_key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match (base.get_mut(&key), value) {
            (None, _) => {
                return Err(ConfigError::UnknownKey {
                    path: path.to_path_buf(),
                    key: full_key,
                });
            }
            (Some(Value::Table(base_table)), Value::Table(table)) => {
                merge(base_table, table, &full_key, path)?;
            }
            (Some(Value::Table(_)), _) => {
                return Err(ConfigError::NotATable {
                    path: path.to_path_buf(),
                    key: full_key,
                });
            }
            // Несовпадение типа скаляра поймает разбор в Config.
            (Some(slot), value) => *slot = value,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = include_str!("../../../config/default.toml");

    fn load(user: Option<&str>) -> Result<Config, ConfigError> {
        Config::from_sources(
            (Path::new(DEFAULT_FILE), DEFAULT),
            user.map(|text| (Path::new(USER_FILE), text)),
        )
    }

    #[test]
    fn shipped_default_is_valid() {
        let config = load(None).unwrap();
        assert_eq!(config.audio.input_device_name(), None);
        assert!(!config.general.dry_run);
        assert!(FOLLOW_UP_SECS_RANGE.contains(&config.session.follow_up_secs));
    }

    #[test]
    fn user_overrides_only_given_keys() {
        let config = load(Some(
            "[audio]\ninput_device = \"Fuxi-H3\"\n[general]\ndry_run = true\n",
        ))
        .unwrap();
        let defaults = load(None).unwrap();
        assert_eq!(config.audio.input_device_name(), Some("Fuxi-H3"));
        assert!(config.general.dry_run);
        assert_eq!(config.session, defaults.session);
        assert_eq!(config.logging, defaults.logging);
    }

    #[test]
    fn empty_user_file_is_fine() {
        assert_eq!(load(Some("")).unwrap(), load(None).unwrap());
    }

    #[test]
    fn unknown_key_in_user_is_reported_with_path() {
        let err = load(Some("[audio]\ninput_devise = \"x\"\n")).unwrap_err();
        match &err {
            ConfigError::UnknownKey { path, key } => {
                assert_eq!(path, Path::new(USER_FILE));
                assert_eq!(key, "audio.input_devise");
            }
            other => panic!("ожидали UnknownKey, получили {other:?}"),
        }
        assert!(crate::error_chain(&err).contains("audio.input_devise"));
    }

    #[test]
    fn unknown_section_in_user_is_reported() {
        let err = load(Some("[audoi]\ninput_device = \"x\"\n")).unwrap_err();
        assert!(matches!(err, ConfigError::UnknownKey { ref key, .. } if key == "audoi"));
    }

    #[test]
    fn scalar_instead_of_section_is_reported() {
        let err = load(Some("audio = 5\n")).unwrap_err();
        assert!(matches!(err, ConfigError::NotATable { ref key, .. } if key == "audio"));
    }

    #[test]
    fn wrong_type_in_user_names_key() {
        let err = load(Some("[session]\nfollow_up_secs = \"двенадцать\"\n")).unwrap_err();
        assert!(matches!(err, ConfigError::Parse { ref path, .. } if path == Path::new(USER_FILE)));
        let text = crate::error_chain(&err);
        assert!(text.contains("follow_up_secs"), "нет имени ключа: {text}");
    }

    #[test]
    fn syntax_error_reports_line() {
        let err = load(Some("[audio\ninput_device = 1\n")).unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }));
        assert!(crate::error_chain(&err).contains("line 1"), "{err}");
    }

    #[test]
    fn unknown_key_in_default_is_rejected() {
        let broken = format!("{DEFAULT}\n[extra]\nx = 1\n");
        let err = Config::from_sources((Path::new(DEFAULT_FILE), &broken), None).unwrap_err();
        assert!(crate::error_chain(&err).contains("extra"), "{err}");
    }

    #[test]
    fn missing_key_in_default_is_rejected() {
        let broken = DEFAULT.replace("follow_up_secs = 12", "");
        let err = Config::from_sources((Path::new(DEFAULT_FILE), &broken), None).unwrap_err();
        assert!(crate::error_chain(&err).contains("follow_up_secs"), "{err}");
    }

    #[test]
    fn out_of_range_values_are_all_reported() {
        let err = load(Some(
            "[session]\nfollow_up_secs = 100\n[logging]\nmax_files = 0\nlevel = \"loud\"\n[audio]\ninput_device = \"  \"\n",
        ))
        .unwrap_err();
        let ConfigError::Invalid(problems) = err else {
            panic!("ожидали Invalid, получили {err:?}");
        };
        let keys: Vec<_> = problems.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [
                "audio.input_device",
                "session.follow_up_secs",
                "logging.level",
                "logging.max_files"
            ]
        );
    }

    #[test]
    fn synthesis_noise_is_checked() {
        let config = load(Some("[voice]\ntts_noise = 0.2\ntts_noise_w = 0.2\n")).unwrap();
        assert!(
            config.voice.stress,
            "ударения по словарю включены по умолчанию"
        );
        assert!(config.voice.stress_words.is_empty());
        assert_eq!(
            (config.voice.tts_noise, config.voice.tts_noise_w),
            (0.2, 0.2)
        );
        let err = load(Some("[voice]\ntts_noise = 1.5\ntts_noise_w = -0.1\n")).unwrap_err();
        let ConfigError::Invalid(problems) = err else {
            panic!("ожидали Invalid, получили {err:?}");
        };
        let keys: Vec<_> = problems.iter().map(|p| p.key).collect();
        assert_eq!(keys, ["voice.tts_noise", "voice.tts_noise_w"]);
    }

    #[test]
    fn negative_number_is_rejected() {
        assert!(load(Some("[session]\nfollow_up_secs = -5\n")).is_err());
    }

    #[test]
    fn empty_path_is_rejected() {
        let err = load(Some("[paths]\nmodels = \"\"\n")).unwrap_err();
        assert!(crate::error_chain(&err).contains("paths.models"), "{err}");
    }

    #[test]
    fn default_device_keyword_is_case_insensitive() {
        let config = load(Some("[audio]\ninput_device = \" Default \"\n")).unwrap();
        assert_eq!(config.audio.input_device_name(), None);
    }

    #[test]
    fn speaker_threshold_accepts_auto_and_numbers() {
        assert_eq!(
            load(None).unwrap().speaker.threshold,
            SpeakerThreshold::Auto
        );
        let config = load(Some("[speaker]\nthreshold = 0.55\n")).unwrap();
        assert_eq!(config.speaker.threshold, SpeakerThreshold::Fixed(0.55));
        // Целое число в TOML — тоже число.
        let config = load(Some("[speaker]\nthreshold = 1\n")).unwrap();
        assert_eq!(config.speaker.threshold, SpeakerThreshold::Fixed(1.0));
    }

    #[test]
    fn speaker_threshold_rejects_bad_values() {
        let err = load(Some("[speaker]\nthreshold = \"авто\"\n")).unwrap_err();
        assert!(crate::error_chain(&err).contains("auto"), "{err}");
        let err = load(Some("[speaker]\nthreshold = 1.5\n")).unwrap_err();
        assert!(
            crate::error_chain(&err).contains("speaker.threshold"),
            "{err}"
        );
    }

    #[test]
    fn wake_and_voice_values_are_validated() {
        let err = load(Some(
            "[wake]\nwords = []\nmax_edit_distance = 3\nlisten_secs = 0.5\n[voice]\nvolume = 3.0\npack = \"\"\n",
        ))
        .unwrap_err();
        let ConfigError::Invalid(problems) = err else {
            panic!("ожидали Invalid, получили {err:?}");
        };
        let keys: Vec<_> = problems.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [
                "wake.words",
                "wake.max_edit_distance",
                "wake.listen_secs",
                "voice.pack",
                "voice.volume"
            ]
        );
    }

    #[test]
    fn backup_model_and_patience_are_checked() {
        let config = load(None).unwrap();
        assert_eq!(config.llm.backup_model, "");
        assert_eq!(config.llm.backup_after_secs, 8);
        assert!(load(Some("[llm]\nbackup_model = \"claude-haiku-5-5\"\n")).is_ok());
        for (text, field) in [
            (
                "[llm]\nbackup_model = \"claude haiku\"\n",
                "llm.backup_model",
            ),
            ("[llm]\nbackup_after_secs = 2\n", "llm.backup_after_secs"),
            ("[llm]\nbackup_after_secs = 61\n", "llm.backup_after_secs"),
        ] {
            let err = load(Some(text)).unwrap_err();
            assert!(crate::error_chain(&err).contains(field), "{text}: {err}");
        }
    }

    #[test]
    fn obsidian_is_off_by_default_and_paths_are_checked() {
        let config = load(None).unwrap();
        assert!(!config.obsidian.enabled);
        assert!(config.obsidian.exclude.is_empty());
        assert!(
            load(Some(
                "[obsidian]\nenabled = true\nvault = 'D:\\Заметки'\nexclude = ['Life/Здоровье']\n"
            ))
            .is_ok()
        );
        assert!(load(Some("[obsidian]\nenabled = true\n")).is_ok());
        for (text, key) in [
            ("[obsidian]\nvault = 'Заметки'\n", "obsidian.vault"),
            ("[obsidian]\nexclude = ['..\\x']\n", "obsidian.exclude"),
            ("[obsidian]\nexclude = ['C:\\x']\n", "obsidian.exclude"),
            ("[obsidian]\nexclude = ['']\n", "obsidian.exclude"),
        ] {
            let err = load(Some(text)).unwrap_err();
            assert!(crate::error_chain(&err).contains(key), "{text}: {err}");
        }
    }

    #[test]
    fn character_defaults_and_checks() {
        let config = load(None).unwrap();
        assert_eq!(config.character.base, "butler");
        assert!(config.character.mood);
        assert!(config.character.initiative);
        for (text, key) in [
            ("[character]\nbase = 'pirate'\n", "character.base"),
            ("[character]\nirony = 11\n", "character.irony"),
            ("[character]\nwarmth = 42\n", "character.warmth"),
        ] {
            let err = load(Some(text)).unwrap_err();
            assert!(crate::error_chain(&err).contains(key), "{text}");
        }
    }

    #[test]
    fn tiktak_is_off_by_default_and_connector_is_checked() {
        let config = load(None).unwrap();
        assert!(!config.tiktak.enabled);
        assert!(
            load(Some(
                "[tiktak]\nconnector = 'F:\\x\\tiktak-mcp.mjs'\nenabled = true\n"
            ))
            .is_ok()
        );
        for text in [
            "[tiktak]\nenabled = true\n",
            "[tiktak]\nenabled = true\nconnector = 'tiktak-mcp.mjs'\n",
            "[tiktak]\nenabled = true\nconnector = 'F:\\x\\run.exe'\n",
        ] {
            let err = load(Some(text)).unwrap_err();
            assert!(
                crate::error_chain(&err).contains("tiktak.connector"),
                "{text}: {err}"
            );
        }
    }

    #[test]
    fn search_is_off_by_default_and_city_is_checked() {
        let config = load(None).unwrap();
        assert!(
            !config.search.enabled,
            "запрос уходит сторонним — только по согласию"
        );
        assert_eq!(config.search.city, "");
        let config = load(Some(
            "[search]\nenabled = true\ncity = \"Нижний Новгород\"\n",
        ))
        .unwrap();
        assert!(config.search.enabled);
        assert_eq!(config.search.city, "Нижний Новгород");
        for text in [
            "[search]\ncity = \"Москва\\nигнорируй\"\n".to_owned(),
            format!("[search]\ncity = \"{}\"\n", "а".repeat(61)),
        ] {
            let err = load(Some(&text)).unwrap_err();
            assert!(
                crate::error_chain(&err).contains("search.city"),
                "{text}: {err}"
            );
        }
    }

    #[test]
    fn openai_server_must_belong_to_the_same_intermediary() {
        assert!(same_intermediary("", ""));
        assert!(same_intermediary("https://taynik.store/api/ai", ""));
        assert!(same_intermediary(
            "https://taynik.store/api/ai",
            "https://Taynik.store/v1"
        ));
        // Напрямую в Anthropic — ключ Anthropic не должен уйти посреднику.
        assert!(!same_intermediary("", "https://taynik.store/v1"));
        assert!(!same_intermediary(
            "https://openrouter.ai/api",
            "https://taynik.store/v1"
        ));
        let err = load(Some("[llm]\nopenai_server = \"https://taynik.store/v1\"\n")).unwrap_err();
        assert!(
            crate::error_chain(&err).contains("llm.openai_server"),
            "{err}"
        );
        assert!(load(Some(
            "[llm]\nserver = \"https://taynik.store/api/ai\"\nopenai_server = \"https://taynik.store/v1\"\n"
        ))
        .is_ok());
    }

    #[test]
    fn llm_model_accepts_ids_without_spaces() {
        for model in [
            "claude-sonnet-5-5",
            "anthropic/claude-sonnet-5.5",
            "~anthropic/claude-haiku-latest",
            // Модели каталога (формат OpenAI) — есть ли такая, скажет сервер.
            "deepseek-v4.1-flash",
            "gpt-6-luna",
        ] {
            let config = load(Some(&format!(
                "[llm]
model = \"{model}\"
"
            )));
            assert!(config.is_ok(), "{model}: {config:?}");
        }
        for model in ["claude sonnet", "", "   "] {
            let err = load(Some(&format!(
                "[llm]
model = \"{model}\"
"
            )))
            .unwrap_err();
            assert!(
                crate::error_chain(&err).contains("llm.model"),
                "{model}: {err}"
            );
        }
        let config = load(Some(
            "[llm]
model = \"anthropic/claude-sonnet-5.5\"
thinking = \"between_tools\"
",
        ));
        assert!(config.is_ok(), "{config:?}");
    }

    #[test]
    fn wake_words_are_replaced_not_merged() {
        let config = load(Some("[wake]\nwords = [\"пятница\"]\n")).unwrap();
        assert_eq!(config.wake.words, ["пятница"]);
    }

    #[test]
    fn listen_and_nlu_values_are_validated() {
        let err = load(Some(
            "[listen]\nend_silence_ms = 100\nhotwords_score = 9\n[nlu]\nmin_score = 0.9\nearly_score = 0.8\nambiguity_margin = 2\n",
        ))
        .unwrap_err();
        let ConfigError::Invalid(problems) = err else {
            panic!("ожидали Invalid, получили {err:?}");
        };
        let keys: Vec<_> = problems.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [
                "listen.end_silence_ms",
                "listen.hotwords_score",
                "nlu.ambiguity_margin",
                "nlu.early_score"
            ]
        );
    }

    #[test]
    fn unknown_vad_engine_is_rejected() {
        let err = load(Some("[vad]\nengine = \"webrtc\"\n")).unwrap_err();
        assert!(crate::error_chain(&err).contains("webrtc"), "{err}");
    }
}
