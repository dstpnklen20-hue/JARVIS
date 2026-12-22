//! Вкладка «Настройки» главного окна: что показать и как сохранить.
//!
//! Сохранение правит `config/user.toml` через `toml_edit`: ваши комментарии и
//! порядок остаются, пишутся только изменённые значения (остальное и дальше
//! берётся из `default.toml`). Новый файл сначала проверяется целиком
//! (`Config::from_sources`) — сломанный конфиг на диск не попадает.
//! Применяется после перезапуска Джарвиса.

use std::path::Path;

use jarvis_core::Config;
use jarvis_core::config::{
    DAILY_LIMIT_RANGE, DEFAULT_FILE, FOLLOW_UP_SECS_RANGE, PRICE_FACTOR_RANGE, RUB_PER_USD_RANGE,
    STARTUP_REPORTS, SYSTEM_DEFAULT_DEVICE, SpeakerThreshold, USER_FILE, VOLUME_RANGE, resolve,
};
use jarvis_core::root::project_path;
use serde::Deserialize;
use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item};

/// Значения из окна (кнопка «Сохранить»).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsForm {
    pub mic: String,
    pub pack: String,
    pub tts: String,
    /// Проценты: 100 — без изменений, 0–200.
    pub volume: u32,
    pub llm: bool,
    pub show_window: bool,
    /// Сколько секунд ждать следующую команду без «Джарвис».
    pub follow_up_secs: u32,
    /// Аварийная остановка («Ctrl+Alt+F12»; пусто — без клавиши).
    pub emergency_stop: String,
    /// Команды распознаются и пишутся в журнал, но не выполняются.
    pub dry_run: bool,
    pub greet: bool,
    /// Самопроверка при запуске: `always`, `problems`, `off`.
    pub startup_report: String,
    /// Сообщать нейросети активное окно.
    pub share_window: bool,
    /// Модель ответов (`[llm] model`).
    pub model: String,
    /// Запасная модель (`[llm] backup_model`); пусто — нет.
    pub backup_model: String,
    /// Сервер-посредник (`https://…`); пусто — напрямую в Anthropic.
    pub server: String,
    /// Адрес посредника для моделей формата OpenAI (`https://…/v1`).
    pub openai_server: String,
    /// Цены посредника — доля от цены Anthropic.
    pub price_factor: f64,
    /// Курс для показа расхода в рублях; 0 — в долларах.
    pub rub_per_usd: f64,
    /// Дневной лимит расхода (в деньгах показа); 0 — без лимита.
    pub daily_limit: f64,
    /// Откликаться только на ваш голос.
    pub voice_check: bool,
    /// Порог сходства голоса: «auto» или число 0.10–0.90.
    pub threshold: String,
    /// Справки из интернета (`[search] enabled`): погода, курсы ЦБ.
    pub search: bool,
    /// Город для погоды (`[search] city`); пусто — спросить.
    pub city: String,
    /// Планировщик Tik Tak для нейросети (`[tiktak] enabled`).
    pub tiktak: bool,
    /// Путь к коннектору Tik Tak (`[tiktak] connector`).
    pub tiktak_connector: String,
    /// Заметки Obsidian для нейросети (`[obsidian] enabled`).
    pub obsidian: bool,
    /// Папка хранилища (`[obsidian] vault`); пусто — найти самому.
    pub obsidian_vault: String,
    /// Папки-исключения через точку с запятой (`[obsidian] exclude`).
    pub obsidian_exclude: String,
    /// Основа характера (`[character] base`).
    pub character: String,
    /// Ирония и теплота, 0–10.
    pub irony: u32,
    pub warmth: u32,
    /// Настроение меняется (`[character] mood`).
    pub mood: bool,
    /// Сам заговаривает (`[character] initiative`).
    pub initiative: bool,
}

/// Основы характера для окна.
const CHARACTER_LABELS: [(&str, &str); 4] = [
    ("butler", "Ироничный британский дворецкий"),
    ("business", "Деловой, без шуток"),
    ("friendly", "Дружелюбный"),
    ("sarcastic", "Язвительный (подкалывает, но не грубит)"),
];

/// Самопроверка при запуске: варианты для окна.
const STARTUP_REPORT_LABELS: [(&str, &str); 3] = [
    ("always", "Вслух — и «в норме», и неполадки"),
    ("problems", "Вслух только неполадки"),
    ("off", "Молча (уведомление)"),
];

/// Модель ответов: варианты для окна (id — как у Anthropic; так же их
/// называют посредники с форматом Anthropic). Своя модель из конфига
/// добавляется в список отдельно.
const MODEL_LABELS: [(&str, &str); 4] = [
    ("claude-sonnet-5-5", "Sonnet 5.5 (рекомендую)"),
    ("claude-sonnet-5", "Sonnet 5 — прошлая"),
    ("claude-opus-5-5", "Opus 5.5 — умнее, дороже"),
    ("claude-haiku-5-5", "Haiku 5.5 — дешевле всех"),
];

/// Список моделей для окна: Claude, модели каталога посредника и текущая,
/// если её нет ни там, ни там.
fn model_options(current: &str, catalog: &jarvis_core::catalog::Catalog) -> Vec<Value> {
    let mut list: Vec<Value> = MODEL_LABELS
        .iter()
        .map(|(value, label)| json!({ "value": value, "label": label }))
        .collect();
    for m in &catalog.models {
        let label = if m.note.is_empty() {
            m.name.clone()
        } else {
            format!("{} — {}", m.name, m.note)
        };
        list.push(json!({ "value": m.id, "label": label }));
    }
    if !list.iter().any(|item| item["value"] == current) {
        list.push(json!({ "value": current, "label": current }));
    }
    list
}

/// Запасная модель: «нет» и те же модели, что для основной.
fn backup_options(current: &str, catalog: &jarvis_core::catalog::Catalog) -> Vec<Value> {
    let mut list = vec![json!({ "value": "", "label": "Нет" })];
    list.extend(
        model_options(current, catalog)
            .into_iter()
            .filter(|item| item["value"] != ""),
    );
    list
}

/// Строгость проверки голоса: варианты для окна.
const THRESHOLDS: [(&str, &str); 6] = [
    ("auto", "Авто (по образцу)"),
    ("0.25", "Мягко — 0.25"),
    ("0.30", "0.30"),
    ("0.35", "0.35"),
    ("0.40", "0.40"),
    ("0.50", "Строго — 0.50"),
];

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("горячая клавиша «{0}» не распознана (пример: Ctrl+Alt+F12)")]
    Hotkey(String),
    #[error("«{value}» нет среди вариантов «{field}»")]
    Unknown { field: &'static str, value: String },
    #[error("не удалось прочитать {path}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("в {USER_FILE} ошибка — исправьте её вручную")]
    Parse(#[source] toml_edit::TomlError),
    #[error("в {USER_FILE} раздел [{0}] записан не таблицей — исправьте вручную")]
    NotTable(&'static str),
    #[error("новые настройки не прошли проверку")]
    Invalid(#[source] jarvis_core::config::ConfigError),
    #[error("не удалось записать {path}")]
    Write {
        path: String,
        source: std::io::Error,
    },
}

/// Микрофоны системы (имена cpal).
pub fn input_devices() -> Vec<String> {
    use cpal::traits::HostTrait as _;
    cpal::default_host()
        .input_devices()
        .map(|devices| devices.map(|d| d.to_string()).collect())
        .unwrap_or_default()
}

/// Звуковые пакеты: папка → имя из pack.toml.
pub fn sound_packs(root: &Path, config: &Config) -> Vec<(String, String)> {
    let dir = resolve(root, &config.paths.sounds);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut packs: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let folder = e.file_name().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(e.path().join("pack.toml")).ok()?;
            let name = text
                .parse::<toml::Table>()
                .ok()
                .and_then(|t| t.get("name").and_then(|n| n.as_str()).map(str::to_owned))
                .unwrap_or_else(|| folder.clone());
            Some((folder, name))
        })
        .collect();
    packs.sort();
    packs
}

/// Всё для вкладки «Настройки».
pub fn settings_json(root: &Path, config: &Config, devices: &[String], autostart: bool) -> Value {
    let mut mics =
        vec![json!({ "value": SYSTEM_DEFAULT_DEVICE, "label": "Системный по умолчанию" })];
    mics.extend(devices.iter().map(|d| json!({ "value": d, "label": d })));
    // В конфиге — часть имени: показать устройство, которое ей соответствует.
    let mic = match config.audio.input_device_name() {
        None => SYSTEM_DEFAULT_DEVICE.to_owned(),
        Some(part) => match find_device(devices, part) {
            Some(name) => name.to_owned(),
            None => {
                mics.push(json!({ "value": part, "label": format!("{part} (не подключён)") }));
                part.to_owned()
            }
        },
    };
    let packs: Vec<Value> = sound_packs(root, config)
        .into_iter()
        .map(|(value, label)| json!({ "value": value, "label": label }))
        .collect();
    let mut voices = vec![json!({ "value": "none", "label": "Без синтеза" })];
    voices.extend(
        jarvis_audio::models::installed_voices(root, config)
            .into_iter()
            .map(|name| json!({ "value": name, "label": title_case(&name) })),
    );
    let has_key = matches!(jarvis_llm::secrets::api_key(), Ok(Some(_)));
    let has_search_key = matches!(jarvis_llm::secrets::search_key(), Ok(Some(_)));
    let mut out = json!({ "settings": {
        "mics": mics,
        "mic": mic,
        "packs": packs,
        "pack": config.voice.pack,
        "voices": voices,
        "tts": config.voice.tts,
        "volume": volume_percent(config.voice.volume),
        "llm": config.llm.enabled,
        "show_window": config.llm.show_window,
        "autostart": autostart,
        "has_key": has_key,
        "has_search_key": has_search_key,
        "follow_up_secs": config.session.follow_up_secs,
        "emergency_stop": config.hotkeys.emergency_stop,
        "dry_run": config.general.dry_run,
        "greet": config.general.greet_on_start,
        "startup_reports": STARTUP_REPORT_LABELS
            .iter()
            .map(|(value, label)| json!({ "value": value, "label": label }))
            .collect::<Vec<_>>(),
        "startup_report": config.general.startup_report,
        "share_window": config.llm.share_window,
        "models": model_options(&config.llm.model, &config.catalog),
        "openai_server": config.llm.openai_server,
        "model": config.llm.model,
        "backups": backup_options(&config.llm.backup_model, &config.catalog),
        "backup_model": config.llm.backup_model,
        "backup_after_secs": config.llm.backup_after_secs,
        "server": config.llm.server,
        "price_factor": config.llm.price_factor,
        "rub_per_usd": config.llm.rub_per_usd,
        "daily_limit": config.llm.daily_limit,
        "voice_check": config.speaker.verify,
        "thresholds": THRESHOLDS
            .iter()
            .map(|(value, label)| json!({ "value": value, "label": label }))
            .collect::<Vec<_>>(),
        "threshold": threshold_text(&config.speaker.threshold),
        "search": config.search.enabled,
        "city": config.search.city,
        "tiktak": config.tiktak.enabled,
        "tiktak_connector": tiktak_connector(root, config),
        "obsidian": config.obsidian.enabled,
        "obsidian_vault": config.obsidian.vault.to_string_lossy(),
        "obsidian_exclude": config.obsidian.exclude.join("; "),
    }});
    // Отдельно: в одном json! не помещается (предел вложенности макроса).
    let settings = &mut out["settings"];
    settings["character"] = json!(config.character.base);
    settings["irony"] = json!(config.character.irony);
    settings["warmth"] = json!(config.character.warmth);
    settings["mood"] = json!(config.character.mood);
    settings["initiative"] = json!(config.character.initiative);
    settings["characters"] = CHARACTER_LABELS
        .iter()
        .map(|(value, label)| json!({ "value": value, "label": label }))
        .collect();
    out
}

/// Сохранить изменённое в user.toml; вернуть, что изменилось (для окна).
pub fn save(
    root: &Path,
    config: &Config,
    devices: &[String],
    form: &SettingsForm,
) -> Result<Vec<&'static str>, SettingsError> {
    // Значения — только из предложенных вариантов.
    let mic_ok = form.mic == SYSTEM_DEFAULT_DEVICE
        || devices.contains(&form.mic)
        || config.audio.input_device_name() == Some(form.mic.as_str());
    if !mic_ok {
        return Err(unknown("микрофон", &form.mic));
    }
    if !sound_packs(root, config)
        .iter()
        .any(|(folder, _)| *folder == form.pack)
    {
        return Err(unknown("звуковой пакет", &form.pack));
    }
    let voices = jarvis_audio::models::installed_voices(root, config);
    if form.tts != "none" && !voices.contains(&form.tts) {
        return Err(unknown("голос синтеза", &form.tts));
    }
    let volume = form.volume as f32 / 100.0;
    if !VOLUME_RANGE.contains(&volume) {
        return Err(unknown("громкость", &form.volume.to_string()));
    }
    if !FOLLOW_UP_SECS_RANGE.contains(&form.follow_up_secs) {
        return Err(unknown(
            "ожидание команды",
            &form.follow_up_secs.to_string(),
        ));
    }
    if !jarvis_core::config::valid_server(form.server.trim()) {
        return Err(unknown("сервер нейросети", form.server.trim()));
    }
    if !jarvis_core::config::valid_server(form.openai_server.trim()) {
        return Err(unknown("сервер других моделей", form.openai_server.trim()));
    }
    if !jarvis_core::config::same_intermediary(form.server.trim(), form.openai_server.trim()) {
        return Err(unknown(
            "сервер других моделей (должен быть у того же посредника, что и сервер нейросети: ключ один)",
            form.openai_server.trim(),
        ));
    }
    // Модель формата OpenAI без адреса для неё — не отвечала бы.
    let openai_model =
        config.catalog.format_of(form.model.trim()) == jarvis_core::catalog::Format::Openai;
    let openai_backup =
        config.catalog.format_of(form.backup_model.trim()) == jarvis_core::catalog::Format::Openai;
    if (openai_model || openai_backup) && form.openai_server.trim().is_empty() {
        return Err(unknown(
            "сервер других моделей (нужен для выбранной модели)",
            "пусто",
        ));
    }
    if !PRICE_FACTOR_RANGE.contains(&form.price_factor) {
        return Err(unknown("доля от цены", &form.price_factor.to_string()));
    }
    if !RUB_PER_USD_RANGE.contains(&form.rub_per_usd) {
        return Err(unknown("курс рубля", &form.rub_per_usd.to_string()));
    }
    if !DAILY_LIMIT_RANGE.contains(&form.daily_limit) {
        return Err(unknown("дневной лимит", &form.daily_limit.to_string()));
    }
    if !jarvis_core::config::valid_city(form.city.trim()) {
        return Err(unknown("город для погоды", form.city.trim()));
    }
    let hotkey = form.emergency_stop.trim();
    if !hotkey.is_empty() && jarvis_platform::parse_hotkey(hotkey).is_err() {
        return Err(SettingsError::Hotkey(hotkey.to_owned()));
    }
    if !THRESHOLDS.iter().any(|(value, _)| *value == form.threshold)
        && threshold_text(&config.speaker.threshold) != form.threshold
    {
        return Err(unknown("строгость проверки голоса", &form.threshold));
    }

    let user_path = project_path(root, USER_FILE);
    let user_text = match std::fs::read_to_string(&user_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(SettingsError::Read {
                path: user_path.display().to_string(),
                source,
            });
        }
    };
    let (text, changed) = apply(&user_text, config, form)?;
    if changed.is_empty() {
        return Ok(changed);
    }

    let default_path = project_path(root, DEFAULT_FILE);
    let default_text =
        std::fs::read_to_string(&default_path).map_err(|source| SettingsError::Read {
            path: default_path.display().to_string(),
            source,
        })?;
    Config::from_sources((&default_path, &default_text), Some((&user_path, &text)))
        .map_err(SettingsError::Invalid)?;

    // Через временный файл: оборванная запись не портит настройки.
    let write_err = |source| SettingsError::Write {
        path: user_path.display().to_string(),
        source,
    };
    let tmp = user_path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(write_err)?;
    std::fs::rename(&tmp, &user_path).map_err(write_err)?;
    Ok(changed)
}

/// Новый текст user.toml и названия изменённых настроек.
fn apply(
    user_text: &str,
    config: &Config,
    form: &SettingsForm,
) -> Result<(String, Vec<&'static str>), SettingsError> {
    let mut doc: DocumentMut = user_text.parse().map_err(SettingsError::Parse)?;
    let mut changed = Vec::new();
    let current_mic = config
        .audio
        .input_device_name()
        .unwrap_or(SYSTEM_DEFAULT_DEVICE);
    if form.mic != current_mic {
        set(&mut doc, "audio", "input_device", form.mic.as_str().into())?;
        changed.push("микрофон");
    }
    if form.pack != config.voice.pack {
        set(&mut doc, "voice", "pack", form.pack.as_str().into())?;
        changed.push("звуковой пакет");
    }
    if form.tts != config.voice.tts {
        set(&mut doc, "voice", "tts", form.tts.as_str().into())?;
        changed.push("голос синтеза");
    }
    if form.volume != volume_percent(config.voice.volume) {
        set(
            &mut doc,
            "voice",
            "volume",
            (f64::from(form.volume) / 100.0).into(),
        )?;
        changed.push("громкость");
    }
    if form.llm != config.llm.enabled {
        set(&mut doc, "llm", "enabled", form.llm.into())?;
        changed.push("нейросеть");
    }
    if form.show_window != config.llm.show_window {
        set(&mut doc, "llm", "show_window", form.show_window.into())?;
        changed.push("окно ответа");
    }
    if form.follow_up_secs != config.session.follow_up_secs {
        set(
            &mut doc,
            "session",
            "follow_up_secs",
            i64::from(form.follow_up_secs).into(),
        )?;
        changed.push("ожидание команды");
    }
    let hotkey = form.emergency_stop.trim();
    if hotkey != config.hotkeys.emergency_stop.trim() {
        set(&mut doc, "hotkeys", "emergency_stop", hotkey.into())?;
        changed.push("горячая клавиша");
    }
    if form.dry_run != config.general.dry_run {
        set(&mut doc, "general", "dry_run", form.dry_run.into())?;
        changed.push("режим отладки");
    }
    if form.greet != config.general.greet_on_start {
        set(&mut doc, "general", "greet_on_start", form.greet.into())?;
        changed.push("приветствие");
    }
    if form.startup_report != config.general.startup_report {
        if !STARTUP_REPORTS.contains(&form.startup_report.as_str()) {
            return Err(unknown("самопроверка", &form.startup_report));
        }
        set(
            &mut doc,
            "general",
            "startup_report",
            form.startup_report.as_str().into(),
        )?;
        changed.push("самопроверка");
    }
    let model = form.model.trim();
    if model != config.llm.model {
        // Claude — или модель из каталога посредника.
        if !jarvis_core::config::is_claude_model(model) && config.catalog.get(model).is_none() {
            return Err(unknown("модель", model));
        }
        // «Думать только между инструментами» умеет одна модель — с другой
        // конфиг не прочитался бы.
        if config.llm.thinking == "between_tools" && !model.replace('.', "-").contains("sonnet-5-5")
        {
            return Err(unknown(
                "модель (с thinking = between_tools — только Sonnet 5.5)",
                model,
            ));
        }
        set(&mut doc, "llm", "model", model.into())?;
        changed.push("модель");
    }
    let backup = form.backup_model.trim();
    if backup != config.llm.backup_model {
        if !backup.is_empty()
            && !jarvis_core::config::is_claude_model(backup)
            && config.catalog.get(backup).is_none()
        {
            return Err(unknown("запасная модель", backup));
        }
        set(&mut doc, "llm", "backup_model", backup.into())?;
        changed.push("запасная модель");
    }
    if form.share_window != config.llm.share_window {
        set(&mut doc, "llm", "share_window", form.share_window.into())?;
        changed.push("активное окно для нейросети");
    }
    let openai_server = form.openai_server.trim().trim_end_matches('/');
    if openai_server != config.llm.openai_server {
        set(&mut doc, "llm", "openai_server", openai_server.into())?;
        changed.push("сервер других моделей");
    }
    let server = form.server.trim().trim_end_matches('/');
    if server != config.llm.server {
        set(&mut doc, "llm", "server", server.into())?;
        changed.push("сервер нейросети");
    }
    if differs(form.price_factor, config.llm.price_factor) {
        set(&mut doc, "llm", "price_factor", form.price_factor.into())?;
        changed.push("цены посредника");
    }
    if differs(form.rub_per_usd, config.llm.rub_per_usd) {
        set(&mut doc, "llm", "rub_per_usd", form.rub_per_usd.into())?;
        changed.push("курс рубля");
    }
    if differs(form.daily_limit, config.llm.daily_limit) {
        set(&mut doc, "llm", "daily_limit", form.daily_limit.into())?;
        changed.push("дневной лимит");
    }
    if form.voice_check != config.speaker.verify {
        set(&mut doc, "speaker", "verify", form.voice_check.into())?;
        changed.push("проверка голоса");
    }
    if form.threshold != threshold_text(&config.speaker.threshold) {
        let value: toml_edit::Value = match form.threshold.parse::<f64>() {
            Ok(number) => number.into(),
            Err(_) => "auto".into(),
        };
        set(&mut doc, "speaker", "threshold", value)?;
        changed.push("строгость проверки голоса");
    }
    if form.search != config.search.enabled {
        set(&mut doc, "search", "enabled", form.search.into())?;
        changed.push("справки из интернета");
    }
    let city = form.city.split_whitespace().collect::<Vec<_>>().join(" ");
    if city != config.search.city {
        set(&mut doc, "search", "city", city.as_str().into())?;
        changed.push("город для погоды");
    }
    let connector = form.tiktak_connector.trim().trim_matches('"');
    if connector != config.tiktak.connector.to_string_lossy() {
        set(&mut doc, "tiktak", "connector", connector.into())?;
        changed.push("коннектор Tik Tak");
    }
    if form.tiktak != config.tiktak.enabled {
        set(&mut doc, "tiktak", "enabled", form.tiktak.into())?;
        changed.push("Tik Tak");
    }
    let vault = form.obsidian_vault.trim().trim_matches('"');
    if vault != config.obsidian.vault.to_string_lossy() {
        set(&mut doc, "obsidian", "vault", vault.into())?;
        changed.push("хранилище Obsidian");
    }
    let exclude = exclude_list(&form.obsidian_exclude);
    if exclude != config.obsidian.exclude {
        let array: toml_edit::Array = exclude.iter().map(String::as_str).collect();
        set(&mut doc, "obsidian", "exclude", array.into())?;
        changed.push("папки-исключения Obsidian");
    }
    if form.obsidian != config.obsidian.enabled {
        set(&mut doc, "obsidian", "enabled", form.obsidian.into())?;
        changed.push("заметки Obsidian");
    }
    if form.character != config.character.base {
        if !jarvis_core::config::CHARACTER_BASES.contains(&form.character.as_str()) {
            return Err(unknown("характер", &form.character));
        }
        set(
            &mut doc,
            "character",
            "base",
            form.character.as_str().into(),
        )?;
        changed.push("характер");
    }
    let max = jarvis_core::config::CHARACTER_LEVEL_MAX;
    for (value, current, key, name) in [
        (form.irony, config.character.irony, "irony", "ирония"),
        (form.warmth, config.character.warmth, "warmth", "теплота"),
    ] {
        if value != current {
            if value > max {
                return Err(unknown(name, &value.to_string()));
            }
            set(&mut doc, "character", key, i64::from(value).into())?;
            changed.push(name);
        }
    }
    if form.mood != config.character.mood {
        set(&mut doc, "character", "mood", form.mood.into())?;
        changed.push("настроение");
    }
    if form.initiative != config.character.initiative {
        set(&mut doc, "character", "initiative", form.initiative.into())?;
        changed.push("заговаривать первым");
    }
    Ok((doc.to_string(), changed))
}

/// Папки через точку с запятой → список (косые — прямые). Запятая бывает в
/// имени папки, поэтому не разделитель.
fn exclude_list(text: &str) -> Vec<String> {
    text.split([';', '\n'])
        .map(|f| {
            f.trim()
                .trim_matches(['"', '\'', '/', '\\'])
                .replace('\\', "/")
        })
        .filter(|f| !f.is_empty())
        .collect()
}

/// Коннектор Tik Tak для окна: из настроек, а если не задан — найденный рядом
/// с папкой Джарвиса (`..\Tik Tak app\mcp\dist\tiktak-mcp.mjs`), иначе пусто.
fn tiktak_connector(root: &Path, config: &Config) -> String {
    if !config.tiktak.connector.as_os_str().is_empty() {
        return config.tiktak.connector.to_string_lossy().into_owned();
    }
    root.parent()
        .map(|p| {
            p.join("Tik Tak app")
                .join("mcp")
                .join("dist")
                .join("tiktak-mcp.mjs")
        })
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Записать значение; комментарий справа от старого значения сохраняется.
fn set(
    doc: &mut DocumentMut,
    section: &'static str,
    key: &str,
    value: toml_edit::Value,
) -> Result<(), SettingsError> {
    let table = doc
        .as_table_mut()
        .entry(section)
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or(SettingsError::NotTable(section))?;
    match table.get_mut(key) {
        Some(Item::Value(old)) => {
            let decor = old.decor().clone();
            *old = value;
            *old.decor_mut() = decor;
        }
        _ => {
            table.insert(key, Item::Value(value));
        }
    }
    Ok(())
}

/// Числа из окна приходят через JSON — сравнивать с допуском.
fn differs(a: f64, b: f64) -> bool {
    (a - b).abs() > 1e-9
}

/// Порог так, как его показывает окно: «auto» или «0.35».
fn threshold_text(threshold: &SpeakerThreshold) -> String {
    match threshold {
        SpeakerThreshold::Auto => "auto".to_owned(),
        SpeakerThreshold::Fixed(value) => format!("{value:.2}"),
    }
}

fn unknown(field: &'static str, value: &str) -> SettingsError {
    SettingsError::Unknown {
        field,
        value: value.to_owned(),
    }
}

fn volume_percent(volume: f32) -> u32 {
    (volume * 100.0).round().clamp(0.0, 200.0) as u32
}

fn find_device<'a>(names: &'a [String], part: &str) -> Option<&'a str> {
    let part = part.to_lowercase();
    names
        .iter()
        .find(|n| n.to_lowercase().contains(&part))
        .map(String::as_str)
}

fn title_case(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(user: &str) -> Config {
        let default_text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/default.toml"),
        )
        .unwrap();
        Config::from_sources(
            (Path::new("default.toml"), &default_text),
            Some((Path::new("user.toml"), user)),
        )
        .unwrap()
    }

    fn form(config: &Config) -> SettingsForm {
        SettingsForm {
            mic: config
                .audio
                .input_device_name()
                .unwrap_or(SYSTEM_DEFAULT_DEVICE)
                .to_owned(),
            pack: config.voice.pack.clone(),
            tts: config.voice.tts.clone(),
            volume: volume_percent(config.voice.volume),
            llm: config.llm.enabled,
            show_window: config.llm.show_window,
            follow_up_secs: config.session.follow_up_secs,
            emergency_stop: config.hotkeys.emergency_stop.clone(),
            dry_run: config.general.dry_run,
            greet: config.general.greet_on_start,
            startup_report: config.general.startup_report.clone(),
            share_window: config.llm.share_window,
            model: config.llm.model.clone(),
            backup_model: config.llm.backup_model.clone(),
            server: config.llm.server.clone(),
            openai_server: config.llm.openai_server.clone(),
            price_factor: config.llm.price_factor,
            rub_per_usd: config.llm.rub_per_usd,
            daily_limit: config.llm.daily_limit,
            voice_check: config.speaker.verify,
            threshold: threshold_text(&config.speaker.threshold),
            search: config.search.enabled,
            city: config.search.city.clone(),
            tiktak: config.tiktak.enabled,
            tiktak_connector: config.tiktak.connector.to_string_lossy().into_owned(),
            obsidian: config.obsidian.enabled,
            obsidian_vault: config.obsidian.vault.to_string_lossy().into_owned(),
            obsidian_exclude: config.obsidian.exclude.join("; "),
            character: config.character.base.clone(),
            irony: config.character.irony,
            warmth: config.character.warmth,
            mood: config.character.mood,
            initiative: config.character.initiative,
        }
    }

    #[test]
    fn character_is_written_and_checked() {
        let cfg = config("");
        let mut f = form(&cfg);
        f.character = "sarcastic".into();
        f.irony = 8;
        f.mood = false;
        f.initiative = false;
        let (text, changed) = apply("", &cfg, &f).unwrap();
        assert_eq!(
            changed,
            ["характер", "ирония", "настроение", "заговаривать первым"]
        );
        let saved = config(&text);
        assert_eq!(saved.character.base, "sarcastic");
        assert_eq!((saved.character.irony, saved.character.warmth), (8, 5));
        assert!(!saved.character.mood);
        assert!(!saved.character.initiative);
        for bad in [
            SettingsForm {
                character: "pirate".into(),
                ..form(&cfg)
            },
            SettingsForm {
                warmth: 11,
                ..form(&cfg)
            },
        ] {
            assert!(apply("", &cfg, &bad).is_err());
        }
    }

    #[test]
    fn startup_report_and_share_window_are_written_and_checked() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.startup_report = "problems".into();
        f.share_window = true;
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["самопроверка", "активное окно для нейросети"]);
        let new = config(&text);
        assert_eq!(new.general.startup_report, "problems");
        assert!(new.llm.share_window);
        f.startup_report = "громко".into();
        assert!(matches!(
            apply(USER, &cfg, &f),
            Err(SettingsError::Unknown { .. })
        ));
    }

    #[test]
    fn new_settings_are_written_and_load() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.follow_up_secs = 20;
        f.emergency_stop = "Ctrl+Alt+F11".into();
        f.dry_run = true;
        f.threshold = "0.40".into();
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(
            changed,
            [
                "ожидание команды",
                "горячая клавиша",
                "режим отладки",
                "строгость проверки голоса"
            ]
        );
        let new = config(&text);
        assert_eq!(new.session.follow_up_secs, 20);
        assert_eq!(new.hotkeys.emergency_stop, "Ctrl+Alt+F11");
        assert!(new.general.dry_run);
        assert_eq!(threshold_text(&new.speaker.threshold), "0.40");
        // Обратно на «auto».
        f.threshold = "auto".into();
        let (text, _) = apply(&text, &new, &f).unwrap();
        assert_eq!(threshold_text(&config(&text).speaker.threshold), "auto");
    }

    #[test]
    fn rate_and_daily_limit_are_written() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.rub_per_usd = 95.5;
        f.daily_limit = 50.0;
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["курс рубля", "дневной лимит"]);
        let new = config(&text);
        assert!((new.llm.rub_per_usd - 95.5).abs() < 1e-9);
        assert!((new.llm.daily_limit - 50.0).abs() < 1e-9);
        // Целое число в TOML — тоже число с точкой: конфиг читается.
        assert!(text.contains("daily_limit = 50.0"), "{text}");
    }

    #[test]
    fn model_is_written_and_checked() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.model = "claude-opus-5-5".into();
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["модель"]);
        assert_eq!(config(&text).llm.model, "claude-opus-5-5");
        f.model = "gpt-6-luna".into();
        assert!(apply(USER, &cfg, &f).is_err());
        // Своя модель из конфига остаётся в списке окна.
        let empty = jarvis_core::catalog::Catalog::default();
        let list = model_options("anthropic/claude-sonnet-5.5", &empty);
        assert_eq!(list.len(), MODEL_LABELS.len() + 1);
        assert_eq!(
            model_options("claude-sonnet-5-5", &empty).len(),
            MODEL_LABELS.len()
        );
        // Модели каталога — в списке; выбрать можно.
        let mut with_catalog = cfg.clone();
        with_catalog.catalog = jarvis_core::catalog::Catalog::parse(
            "[[model]]\nid = \"deepseek-v4.1-flash\"\nname = \"DeepSeek V4.1 Flash\"\nformat = \"openai\"\ninput = 0.015\noutput = 0.06\nnote = \"дёшево\"\n",
        )
        .unwrap();
        let list = model_options("claude-sonnet-5-5", &with_catalog.catalog);
        assert_eq!(
            list.last().unwrap()["label"],
            "DeepSeek V4.1 Flash — дёшево"
        );
        f.model = "deepseek-v4.1-flash".into();
        f.server = "https://taynik.store/api/ai".into();
        f.openai_server = "https://taynik.store/v1".into();
        let (text, changed) = apply(USER, &with_catalog, &f).unwrap();
        assert_eq!(
            changed,
            ["модель", "сервер других моделей", "сервер нейросети"]
        );
        let new = config(&text);
        assert_eq!(new.llm.model, "deepseek-v4.1-flash");
        assert_eq!(new.llm.openai_server, "https://taynik.store/v1");
    }

    #[test]
    fn backup_model_is_written_and_checked() {
        let mut cfg = config(USER);
        cfg.catalog = jarvis_core::catalog::Catalog::parse(
            "[[model]]\nid = \"deepseek-v4.1-flash\"\nname = \"DeepSeek V4.1 Flash\"\nformat = \"openai\"\ninput = 0.015\noutput = 0.06\n",
        )
        .unwrap();
        let mut f = form(&cfg);
        // В списке — «Нет» первым и модели каталога.
        let list = backup_options("", &cfg.catalog);
        assert_eq!(list[0]["value"], "");
        assert!(list.iter().any(|m| m["value"] == "deepseek-v4.1-flash"));
        assert_eq!(list.iter().filter(|m| m["value"] == "").count(), 1);
        f.backup_model = "claude-haiku-5-5".into();
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["запасная модель"]);
        assert_eq!(config(&text).llm.backup_model, "claude-haiku-5-5");
        f.backup_model = "no-such-model".into();
        assert!(apply(USER, &cfg, &f).is_err());
        f.backup_model = String::new();
        assert!(apply(USER, &cfg, &f).unwrap().1.is_empty());
    }

    #[test]
    fn search_and_city_are_written_and_checked() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.search = true;
        f.city = "  Нижний   Новгород ".into();
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["справки из интернета", "город для погоды"]);
        let new = config(&text);
        assert!(new.search.enabled);
        assert_eq!(new.search.city, "Нижний Новгород");
        // Тот же город другими пробелами — не изменение.
        assert!(apply(&text, &new, &f).unwrap().1.is_empty());
    }

    #[test]
    fn obsidian_is_written() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.obsidian = true;
        f.obsidian_vault = r#" "D:\Заметки\Obsidian" "#.into();
        f.obsidian_exclude = " Life\\Здоровье ; Архив/ ; Личное, медицина;".into();
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(
            changed,
            [
                "хранилище Obsidian",
                "папки-исключения Obsidian",
                "заметки Obsidian"
            ]
        );
        let new = config(&text);
        assert!(new.obsidian.enabled);
        assert_eq!(
            new.obsidian.vault,
            std::path::PathBuf::from(r"D:\Заметки\Obsidian")
        );
        assert_eq!(
            new.obsidian.exclude,
            ["Life/Здоровье", "Архив", "Личное, медицина"]
        );
        let f = form(&new);
        assert!(apply(&text, &new, &f).unwrap().1.is_empty());
    }

    #[test]
    fn tiktak_is_written_and_checked() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.tiktak = true;
        f.tiktak_connector = r#" "F:\Tik Tak app\mcp\dist\tiktak-mcp.mjs" "#.into();
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["коннектор Tik Tak", "Tik Tak"]);
        let new = config(&text);
        assert!(new.tiktak.enabled);
        assert_eq!(
            new.tiktak.connector,
            std::path::PathBuf::from(r"F:\Tik Tak app\mcp\dist\tiktak-mcp.mjs")
        );
        assert!(apply(&text, &new, &f).unwrap().1.is_empty());
    }

    #[test]
    fn server_and_price_factor_are_written() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.server = " https://taynik.store/api/ai/ ".into();
        f.price_factor = 0.263;
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(changed, ["сервер нейросети", "цены посредника"]);
        let new = config(&text);
        assert_eq!(new.llm.server, "https://taynik.store/api/ai");
        assert!((new.llm.price_factor - 0.263).abs() < 1e-9);
        // Проверка значений — в save(), до записи: правила те же, что у конфига.
        assert!(!jarvis_core::config::valid_server("http://example.com"));
        assert!(!PRICE_FACTOR_RANGE.contains(&0.0));
    }

    const USER: &str = "# Ваши настройки\n[voice]\npack = \"jarvis\"   # голос из фильма\n\n[llm]\nenabled = true    # мой ключ\n";

    #[test]
    fn nothing_changed_writes_nothing() {
        let cfg = config(USER);
        let (text, changed) = apply(USER, &cfg, &form(&cfg)).unwrap();
        assert!(changed.is_empty());
        assert_eq!(text, USER);
    }

    #[test]
    fn changes_keep_comments_and_add_missing_keys() {
        let cfg = config(USER);
        let mut f = form(&cfg);
        f.pack = "default".into();
        f.volume = 80;
        f.mic = "Микрофон (ME6S)".into();
        f.llm = false;
        let (text, changed) = apply(USER, &cfg, &f).unwrap();
        assert_eq!(
            changed,
            ["микрофон", "звуковой пакет", "громкость", "нейросеть"]
        );
        assert!(text.starts_with("# Ваши настройки\n"), "{text}");
        assert!(
            text.contains("pack = \"default\"   # голос из фильма"),
            "{text}"
        );
        assert!(text.contains("enabled = false    # мой ключ"), "{text}");
        assert!(text.contains("volume = 0.8"), "{text}");
        assert!(
            text.contains("[audio]\ninput_device = \"Микрофон (ME6S)\""),
            "{text}"
        );
        // Результат — корректный конфиг с новыми значениями.
        let new = config(&text);
        assert_eq!(new.voice.pack, "default");
        assert!((new.voice.volume - 0.8).abs() < 1e-6);
        assert!(!new.llm.enabled);
    }

    #[test]
    fn empty_user_file_gets_sections() {
        let cfg = config("");
        let mut f = form(&cfg);
        f.show_window = !cfg.llm.show_window;
        let (text, changed) = apply("", &cfg, &f).unwrap();
        assert_eq!(changed, ["окно ответа"]);
        assert_eq!(config(&text).llm.show_window, f.show_window);
    }

    #[test]
    fn broken_user_file_is_not_overwritten() {
        let cfg = config("");
        let err = apply("[voice\npack=", &cfg, &form(&cfg)).unwrap_err();
        assert!(matches!(err, SettingsError::Parse(_)));
        let err = apply(
            "voice = 5\n",
            &cfg,
            &SettingsForm {
                pack: "x".into(),
                ..form(&cfg)
            },
        )
        .unwrap_err();
        assert!(matches!(err, SettingsError::NotTable("voice")));
    }

    #[test]
    fn volume_percent_rounds_and_clamps() {
        assert_eq!(volume_percent(1.0), 100);
        assert_eq!(volume_percent(0.805), 81);
        assert_eq!(volume_percent(5.0), 200);
    }
}
