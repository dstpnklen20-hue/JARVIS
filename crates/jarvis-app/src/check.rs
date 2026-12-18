//! `jarvis --check`: проверка окружения, конфига и ресурсов.
//!
//! Работает и с битым конфигом — именно чтобы показать, что в нём не так.
//! Код возврата ненулевой, если есть хотя бы одна ошибка (FAIL).

use std::fmt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait as _, HostTrait as _};
use jarvis_app::brain::local_now;
use jarvis_app::spend::{AnswerCost, Ledger, money};
use jarvis_audio::capture::Capture;
use jarvis_audio::models::SpeechModels;
use jarvis_audio::pack::VoicePack;
use jarvis_audio::speaker::Voiceprint;
use jarvis_core::assets::{Asset, AssetStatus, MARKER_FILE, Manifest};
use jarvis_core::commands::Registry;
use jarvis_core::config::{DEFAULT_FILE, USER_FILE, resolve};
use jarvis_core::permissions::{PERMISSIONS_FILE, PermissionStore};
use jarvis_core::root::{self, project_path};
use jarvis_core::state::Reply;
use jarvis_core::{Config, error_chain};
use jarvis_llm::{AssistantTurn, LanguageModel, LlmError, Request};
use jarvis_platform::{MIN_SUPPORTED_BUILD, OsInfo};
use serde_json::json;

const DOWNLOAD_HINT: &str = r"запустите scripts\download-models.ps1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Warn,
    Fail,
    /// Необязательная часть отсутствует — не ошибка.
    Skip,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Status::Ok => "[ OK ]",
            Status::Warn => "[WARN]",
            Status::Fail => "[FAIL]",
            Status::Skip => "[ -- ]",
        })
    }
}

#[derive(Debug)]
struct Item {
    status: Status,
    title: String,
    detail: String,
    /// Дополнительные строки под пунктом (списки устройств и т. п.).
    notes: Vec<String>,
}

impl Item {
    fn new(status: Status, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            title: title.into(),
            detail: detail.into(),
            notes: Vec::new(),
        }
    }

    fn with_notes(mut self, notes: Vec<String>) -> Self {
        self.notes = notes;
        self
    }
}

pub fn run(explicit_root: Option<&Path>) -> ExitCode {
    let (header, items) = collect(explicit_root);
    print!("{}", render(&header, &items));
    if items.iter().any(|i| i.status == Status::Fail) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn collect(explicit_root: Option<&Path>) -> (String, Vec<Item>) {
    let mut items = vec![check_os(), check_elevation()];

    let root = match root::find_root(explicit_root) {
        Ok(root) => root,
        Err(e) => {
            items.push(Item::new(Status::Fail, "Корень проекта", error_chain(&e)));
            return ("Корень проекта не найден".into(), items);
        }
    };
    let header = format!("Корень проекта: {}", root.display());

    let config = match Config::load(&root) {
        Ok(config) => {
            let sources = if project_path(&root, USER_FILE).is_file() {
                format!("{DEFAULT_FILE} + {USER_FILE}")
            } else {
                format!("{DEFAULT_FILE} ({USER_FILE} нет — всё по умолчанию)")
            };
            items.push(Item::new(Status::Ok, "Конфиг", sources));
            if config.general.dry_run {
                items.push(Item::new(
                    Status::Warn,
                    "Dry-run",
                    "включён: команды не будут выполняться",
                ));
            }
            Some(config)
        }
        Err(e) => {
            items.push(Item::new(Status::Fail, "Конфиг", error_chain(&e)));
            None
        }
    };

    items.push(check_microphone(config.as_ref()));
    if let Some(config) = &config {
        items.push(check_signal(config));
    }

    match (Manifest::load(&root), &config) {
        (Ok(manifest), Some(config)) => {
            items.extend(
                manifest
                    .assets
                    .iter()
                    .map(|a| check_asset(a, &root, config)),
            );
        }
        (Err(e), _) => items.push(Item::new(Status::Fail, "Ресурсы", error_chain(&e))),
        (Ok(_), None) => items.push(Item::new(
            Status::Skip,
            "Ресурсы",
            "не проверены: сначала исправьте конфиг",
        )),
    }

    if let Some(config) = &config {
        items.push(check_voice_pack(&root, config));
        items.push(check_tts(&root, config));
        items.push(check_voiceprint(&root, config));
        items.push(check_commands(&root, config));
        items.push(check_permissions(&root));
        items.extend(check_llm(&root, config));
        items.push(check_search(config));
        items.push(check_tiktak(config));
        items.push(check_obsidian(&root, config));
        items.push(match crate::daemon::check_hotkey(config) {
            Ok(Some(spec)) => Item::new(
                Status::Ok,
                "Аварийная остановка",
                format!("{spec} и «Джарвис, стоп»"),
            ),
            Ok(None) => Item::new(
                Status::Warn,
                "Аварийная остановка",
                "горячая клавиша выключена — только «Джарвис, стоп» и трей",
            ),
            Err(e) => Item::new(
                Status::Fail,
                "Аварийная остановка",
                format!("hotkeys.emergency_stop: {e}"),
            ),
        });
    }

    (header, items)
}

fn check_asset(asset: &Asset, root: &Path, config: &Config) -> Item {
    let location = asset.location(root, config);
    let shown = location.strip_prefix(root).unwrap_or(&location).display();
    let what = &asset.description;
    let (status, detail) = match asset.status(&location) {
        AssetStatus::Ok => (Status::Ok, format!("{shown} — {what}")),
        AssetStatus::Missing if asset.build_only => (
            Status::Skip,
            format!("нет — нужно только для сборки ({what})"),
        ),
        AssetStatus::Missing if !asset.required => (
            Status::Skip,
            format!("не скачано — {what}; необязательно ({DOWNLOAD_HINT} -Full)"),
        ),
        AssetStatus::Missing => (
            Status::Fail,
            format!("не скачано — {what}; {DOWNLOAD_HINT}"),
        ),
        AssetStatus::NotVerified => (
            Status::Fail,
            format!(
                "{shown}: нет метки {MARKER_FILE} — распаковано не скриптом или загрузка прервана; {DOWNLOAD_HINT}"
            ),
        ),
        AssetStatus::HashMismatch { found } => (
            Status::Fail,
            format!(
                "{shown}: SHA-256 архива {found} не совпадает с ожидаемым — {DOWNLOAD_HINT} -Force"
            ),
        ),
        AssetStatus::FileMissing(file) => (
            Status::Fail,
            format!("{shown}: нет файла {file} — {DOWNLOAD_HINT} -Force"),
        ),
    };
    // Поломка необязательного ресурса — не повод для ошибки.
    let status = match status {
        Status::Fail if !asset.required => Status::Warn,
        other => other,
    };
    Item::new(status, &asset.name, detail)
}

fn check_voice_pack(root: &Path, config: &Config) -> Item {
    const TITLE: &str = "Звуковой пакет";
    let dir = resolve(root, &config.paths.sounds).join(&config.voice.pack);
    match VoicePack::load(&dir) {
        Ok(pack) => {
            let replies: Vec<String> = Reply::ALL
                .iter()
                .map(|r| format!("{} ×{}", r.key(), pack.variants(*r).len()))
                .collect();
            let greetings: Vec<String> = jarvis_audio::pack::DayPart::ALL
                .iter()
                .map(|p| (p.key(), pack.greetings(*p).len()))
                .filter(|(_, n)| *n > 0)
                .map(|(k, n)| format!("{k} ×{n}"))
                .collect();
            let mut notes = if greetings.is_empty() {
                vec!["приветствий при запуске нет".to_owned()]
            } else {
                vec![format!("приветствия: {}", greetings.join(", "))]
            };
            let rare: Vec<String> = Reply::ALL
                .iter()
                .map(|r| (r.key(), pack.rare_variants(*r).len()))
                .filter(|(_, n)| *n > 0)
                .map(|(k, n)| format!("{k} ×{n}"))
                .collect();
            if !rare.is_empty() {
                notes.push(format!("редкие (с шуткой): {}", rare.join(", ")));
            }
            Item::new(
                Status::Ok,
                TITLE,
                format!("{}: {}", pack.name, replies.join(", ")),
            )
            .with_notes(notes)
        }
        Err(e) => Item::new(Status::Fail, TITLE, error_chain(&e)),
    }
}

/// Голос синтеза: установлен ли и синтезирует ли (короткая фраза).
fn check_tts(root: &Path, config: &Config) -> Item {
    const TITLE: &str = "Синтез речи";
    let Some(name) = config.voice.tts_voice() else {
        return Item::new(
            Status::Skip,
            TITLE,
            "выключен (voice.tts = \"none\") — динамические ответы звуковым пакетом",
        );
    };
    let installed = jarvis_audio::models::installed_voices(root, config).join(", ");
    let model = match jarvis_audio::models::tts_voice(root, config, name) {
        Ok(model) => model,
        Err(e) => {
            return Item::new(
                Status::Warn,
                TITLE,
                format!(
                    "голос «{name}» не установлен — ответы звуковым пакетом ({})",
                    error_chain(&e)
                ),
            )
            .with_notes(vec![format!(
                "установлены: {}; остальные голоса: scripts\\download-models.ps1 -Full",
                if installed.is_empty() {
                    "нет"
                } else {
                    &installed
                }
            )]);
        }
    };
    let started = std::time::Instant::now();
    let result = jarvis_audio::tts::PiperTts::new(
        &model,
        jarvis_audio::tts::SynthParams::from_config(&config.voice),
        jarvis_audio::stress::from_config(&config.voice),
    )
    .and_then(|tts| {
        use jarvis_audio::tts::TextToSpeech as _;
        let load = started.elapsed();
        let t = std::time::Instant::now();
        tts.synthesize("Проверка голоса.")
            .map(|clip| (load, t.elapsed(), clip.duration_secs()))
    });
    match result {
        Ok((load, synth, secs)) => Item::new(
            Status::Ok,
            TITLE,
            format!(
                "голос {name}, темп {}: загрузка {} мс, фраза {secs:.1} с за {} мс",
                config.voice.tts_speed,
                load.as_millis(),
                synth.as_millis()
            ),
        )
        .with_notes(vec![format!("установлены голоса: {installed}")]),
        Err(e) => Item::new(Status::Fail, TITLE, error_chain(&e)),
    }
}

fn check_commands(root: &Path, config: &Config) -> Item {
    const TITLE: &str = "Команды";
    let registry = Registry::load(&resolve(root, &config.paths.commands));
    let packs: std::collections::BTreeSet<&str> =
        registry.commands.iter().map(|c| c.pack.as_str()).collect();
    let summary = format!(
        "{} команд в пакетах: {}",
        registry.commands.len(),
        packs.into_iter().collect::<Vec<_>>().join(", ")
    );
    let mut notes: Vec<String> = registry
        .errors
        .iter()
        .map(|e| format!("пропущено: {e}"))
        .collect();
    notes.extend(registry.warnings.iter().cloned());
    // Файлы заметок («запиши идею»): папка должна быть (диск Google подключён).
    let missing: Vec<String> = registry
        .note_files()
        .into_iter()
        .filter(|(file, _)| !file.parent().is_some_and(Path::is_dir))
        .map(|(file, _)| {
            format!(
                "заметка {}: папки нет (диск не подключён?) — записать идею не получится",
                file.display()
            )
        })
        .collect();
    let notes_ok = missing.is_empty();
    notes.extend(missing);
    let status = match (
        registry.commands.is_empty(),
        registry.errors.is_empty(),
        registry.warnings.is_empty() && notes_ok,
    ) {
        (true, _, _) => Status::Fail,
        (false, false, _) | (false, true, false) => Status::Warn,
        (false, true, true) => Status::Ok,
    };
    Item::new(status, TITLE, summary).with_notes(notes)
}

/// Справки из интернета: оба сервиса отвечают (город пользователя не уходит).
fn check_search(config: &Config) -> Item {
    const TITLE: &str = "Справки из интернета";
    if !config.search.enabled {
        return Item::new(
            Status::Skip,
            TITLE,
            "выключены ([search] enabled = false; в окне — «Справки из интернета»)",
        );
    }
    if !config.llm.enabled {
        return Item::new(Status::Skip, TITLE, "нужна нейросеть ([llm] enabled)");
    }
    let lookups = match jarvis_app::lookup::WebLookups::new(&config.search.city) {
        Ok(l) => l,
        Err(e) => return Item::new(Status::Fail, TITLE, error_chain(&e)),
    };
    let results = lookups.probe();
    let failed = results.iter().filter(|(_, r)| r.is_err()).count();
    let notes = results
        .iter()
        .map(|(name, result)| match result {
            Ok(took) => format!("{name}: отвечает за {} мс", took.as_millis()),
            Err(why) => format!("{name}: {why}"),
        })
        .collect();
    let mut notes: Vec<String> = notes;
    let mut status_warn = false;
    // Поиск: остаток кредитов (запрос `/usage` их не тратит).
    match lookups.search_usage() {
        Ok(Some(usage)) => {
            let left = match usage.limit {
                Some(limit) => format!(
                    "использовано {} из {limit}, осталось {}",
                    usage.used,
                    limit.saturating_sub(usage.used)
                ),
                None => format!("использовано {}", usage.used),
            };
            notes.push(format!("поиск (Tavily): ключ принят, {left}"));
        }
        Ok(None) => {
            status_warn = true;
            notes.push(
                "поиск (Tavily): ключа нет — окно «Настройки → Ключ поиска» или jarvis --set-search-key"
                    .to_owned(),
            );
        }
        Err(why) => {
            status_warn = true;
            notes.push(format!("поиск (Tavily): {why}"));
        }
    }
    let city = config.search.city.trim();
    let city = if city.is_empty() {
        "город для погоды не задан — Джарвис спросит".to_owned()
    } else {
        format!("город для погоды: {city}")
    };
    let status = match failed {
        0 if status_warn => Status::Warn,
        0 => Status::Ok,
        n if n == results.len() => Status::Fail,
        _ => Status::Warn,
    };
    Item::new(status, TITLE, format!("погода, курсы ЦБ, поиск; {city}")).with_notes(notes)
}

fn check_tiktak(config: &Config) -> Item {
    const TITLE: &str = "Tik Tak";
    if !config.tiktak.enabled {
        return Item::new(Status::Skip, TITLE, "выключен ([tiktak] enabled = false)");
    }
    if !config.llm.enabled {
        return Item::new(Status::Skip, TITLE, "нужна нейросеть ([llm] enabled)");
    }
    // Настоящий вопрос коннектору (только чтение): node, вход, сервер.
    let started = std::time::Instant::now();
    match jarvis_app::lookup::tiktak::call_tool(
        &config.tiktak.connector,
        "tiktak_agenda",
        serde_json::json!({ "days": 1 }),
    ) {
        Ok(_) => Item::new(
            Status::Ok,
            TITLE,
            format!(
                "коннектор отвечает за {} мс: расписание и «добавить» (с вашим «да»)",
                started.elapsed().as_millis()
            ),
        ),
        Err(why) => Item::new(Status::Fail, TITLE, why).with_notes(vec![
            "вход в аккаунт: node \"<путь к tiktak-mcp.mjs>\" login".to_owned(),
        ]),
    }
}

fn check_obsidian(root: &Path, config: &Config) -> Item {
    const TITLE: &str = "Заметки Obsidian";
    if !config.obsidian.enabled {
        return Item::new(
            Status::Skip,
            TITLE,
            "выключены ([obsidian] enabled = false)",
        );
    }
    if !config.llm.enabled {
        return Item::new(Status::Skip, TITLE, "нужна нейросеть ([llm] enabled)");
    }
    use jarvis_app::lookup::notes::{Notes, Vault};
    let source = if config.obsidian.vault.as_os_str().is_empty() {
        let registry = Registry::load(&resolve(root, &config.paths.commands));
        Vault::FindBy(
            registry
                .note_files()
                .into_iter()
                .map(|(path, _)| path.to_path_buf())
                .collect(),
        )
    } else {
        Vault::Fixed(config.obsidian.vault.clone())
    };
    let notes = Notes::new(source, &config.obsidian.exclude, false);
    let started = std::time::Instant::now();
    match notes
        .vault()
        .and_then(|vault| notes.scan().map(|count| (vault, count)))
    {
        Ok((vault, count)) => Item::new(
            if count == 0 { Status::Warn } else { Status::Ok },
            TITLE,
            format!(
                "{count} заметок в «{}», прочитано за {} мс (только чтение)",
                vault.display(),
                started.elapsed().as_millis()
            ),
        ),
        Err(why) => Item::new(Status::Fail, TITLE, why).with_notes(vec![
            "папку хранилища можно указать в окне настроек («Хранилище Obsidian»)".to_owned(),
        ]),
    }
}

fn check_llm(root: &Path, config: &Config) -> Vec<Item> {
    const TITLE: &str = "Нейросеть";
    let key = jarvis_llm::secrets::api_key();
    let key_text = match &key {
        Ok(Some(_)) => "ключ API сохранён".to_owned(),
        Ok(None) => "ключа API нет (jarvis --set-api-key)".to_owned(),
        Err(e) => format!("хранилище ключей: {}", error_chain(e)),
    };
    let llm = &config.llm;
    let key = match (llm.enabled, key) {
        (false, _) => {
            return vec![Item::new(
                Status::Skip,
                TITLE,
                format!("выключена ([llm] enabled = false); {key_text}"),
            )];
        }
        (true, Ok(Some(key))) => key,
        (true, _) => {
            return vec![Item::new(
                Status::Warn,
                TITLE,
                format!("включена, но {key_text}"),
            )];
        }
    };
    // Куда пойдёт вопрос к модели: формат и адрес.
    let server = |model: &str| {
        let mut settings = jarvis_app::brain::claude_settings(llm);
        settings.model = model.trim().to_owned();
        match jarvis_app::brain::ModelTarget::new(config, settings) {
            Ok(target @ jarvis_app::brain::ModelTarget::OpenAi { .. }) => {
                format!("формат OpenAI, через {}", target.url())
            }
            Err(e) => error_chain(&e),
            _ if llm.server.trim().is_empty() => "напрямую в Anthropic".to_owned(),
            _ => format!("через {}", llm.server.trim()),
        }
    };

    eprintln!("Проверяю связь с нейросетью (короткий платный вопрос, доли цента)…");
    let mut ledger =
        Ledger::open(&crate::hearing::data_dir(root, config), local_now()).priced_by(config);
    let main = jarvis_app::brain::ModelTarget::new(config, jarvis_app::brain::claude_settings(llm))
        .and_then(|target| target.connect(key.clone()));
    let (main, reached) = probe_item(
        TITLE,
        &format!(
            "{}, усилие {}, {}",
            llm.model.trim(),
            llm.effort,
            server(&llm.model)
        ),
        main,
        &mut ledger,
        llm.rub_per_usd,
    );
    let mut items = vec![main];
    let backup = llm.backup_model.trim();
    if !backup.is_empty() && backup != llm.model.trim() {
        // Запасная проверяется всегда: она и нужна, когда основная не отвечает.
        let mut settings = jarvis_app::brain::settings_for(llm, backup);
        settings.fallback = false;
        let model = jarvis_app::brain::ModelTarget::new(config, settings)
            .and_then(|target| target.connect(key.clone()));
        items.push(
            probe_item(
                "Запасная нейросеть",
                &format!(
                    "{backup}, {}; вступает через {} с молчания",
                    server(backup),
                    llm.backup_after_secs
                ),
                model,
                &mut ledger,
                llm.rub_per_usd,
            )
            .0,
        );
    }
    if config.memory.enabled && config.memory.sleep {
        const SLEEP_TITLE: &str = "Нейросеть «сна»";
        let what = format!(
            "{}, {}",
            config.memory.model.trim(),
            server(&config.memory.model)
        );
        // Модель «сна» может идти на другой сервер (формат OpenAI) — тогда
        // связь основной модели о ней ничего не говорит.
        let target = |model: &str| {
            jarvis_app::brain::ModelTarget::new(config, jarvis_app::brain::settings_for(llm, model))
                .ok()
                .map(|t| t.url().to_owned())
        };
        let same_server = target(&llm.model) == target(&config.memory.model);
        items.push(if reached || !same_server {
            probe_item(
                SLEEP_TITLE,
                &what,
                jarvis_app::sleep::sleep_model(config),
                &mut ledger,
                llm.rub_per_usd,
            )
            .0
        } else {
            Item::new(
                Status::Skip,
                SLEEP_TITLE,
                format!("{what}: не проверена — сначала связь и ключ (выше)"),
            )
        });
    }
    items
}

/// Вопрос проверки связи: ответ — одно слово, расход — доли цента.
const PROBE_SYSTEM: &str = "Это проверка связи. Отвечай одним словом.";
const PROBE_QUESTION: &str = "Ответь одним словом: «готов».";

/// Короткий вопрос модели: время до ответа и сам ход.
fn probe(model: &dyn LanguageModel) -> Result<(AssistantTurn, Duration), LlmError> {
    let start = Instant::now();
    let messages = [json!({"role": "user", "content": PROBE_QUESTION})];
    let turn = model.respond(
        &Request {
            system: PROBE_SYSTEM,
            tools: &[],
            messages: &messages,
            answer_only: false,
        },
        &AtomicBool::new(false),
        &mut |_| {},
    )?;
    Ok((turn, start.elapsed()))
}

fn probe_item(
    title: &str,
    what: &str,
    model: Result<Box<dyn LanguageModel>, LlmError>,
    ledger: &mut Ledger,
    rub_per_usd: f64,
) -> (Item, bool) {
    match model.and_then(|m| probe(m.as_ref())) {
        Ok((turn, took)) => {
            let cost = ledger.record(local_now(), &turn.model, &turn.usage);
            (probe_ok(title, what, &turn, took, &cost, rub_per_usd), true)
        }
        Err(e) => {
            let mut notes = Vec::new();
            if let Some(hint) = llm_hint(&e) {
                notes.push(hint);
            }
            let item = Item::new(Status::Fail, title, format!("{what}: {}", error_chain(&e)))
                .with_notes(notes);
            (item, server_reached(&e))
        }
    }
}

/// Сервер ответил и принял ключ (ошибка — в самом запросе): другую модель
/// проверять есть смысл.
fn server_reached(e: &LlmError) -> bool {
    matches!(
        e,
        LlmError::Api { .. } | LlmError::Busy | LlmError::Protocol { .. }
    )
}

fn probe_ok(
    title: &str,
    what: &str,
    turn: &AssistantTurn,
    took: Duration,
    cost: &AnswerCost,
    rub_per_usd: f64,
) -> Item {
    let reply: String = turn.text.trim().chars().take(40).collect();
    let reply = if reply.is_empty() {
        format!("без текста, stop_reason {}", turn.stop_reason)
    } else {
        format!("«{reply}»")
    };
    let mut notes = vec![format!(
        "ответила {} за {:.1} с: {reply}; ключ принят",
        if turn.model.is_empty() {
            "модель"
        } else {
            turn.model.as_str()
        },
        took.as_secs_f64()
    )];
    let status = match cost.usd {
        Some(usd) => {
            notes.push(format!(
                "токены: вход {}, выход {} · {}",
                turn.usage.total_input(),
                turn.usage.output,
                money(usd, rub_per_usd)
            ));
            Status::Ok
        }
        None => {
            notes.push(format!(
                "цена модели «{}» неизвестна — расход в окне не посчитается",
                turn.model
            ));
            Status::Warn
        }
    };
    Item::new(status, title, what.to_owned()).with_notes(notes)
}

/// Что поправить, если проверка связи не прошла.
fn llm_hint(e: &LlmError) -> Option<String> {
    let text = match e {
        LlmError::NoKey => "сохраните ключ: jarvis --set-api-key",
        LlmError::BadKey { .. } => {
            "ключ не принят: сохраните верный (jarvis --set-api-key); OpenRouter и \
             большинство посредников ждут [llm] auth = \"bearer\""
        }
        LlmError::Offline(_) | LlmError::Timeout => {
            "проверьте интернет и адрес [llm] server (OpenRouter — https://openrouter.ai/api, \
             без /v1 на конце)"
        }
        LlmError::Busy => "сервер занят, лимит запросов исчерпан или кончился баланс",
        LlmError::Api { status: 404, .. } => {
            "адрес или модель не найдены: [llm] server — без /v1 на конце; имя модели — \
             как у сервера (OpenRouter: anthropic/claude-sonnet-5.5)"
        }
        LlmError::Api { message, .. } => {
            let m = message.to_lowercase();
            if m.contains("fallback") {
                "сервер не принимает запасные модели: [llm] fallback = false"
            } else if m.contains("model") {
                "имя модели не подходит этому серверу (OpenRouter: anthropic/claude-…)"
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(text.to_owned())
}

fn check_permissions(root: &Path) -> Item {
    const TITLE: &str = "Разрешения";
    let path = project_path(root, PERMISSIONS_FILE);
    match PermissionStore::load(&path) {
        Ok(store) if store.remembered() == 0 => Item::new(
            Status::Ok,
            TITLE,
            "пока ни одного — Джарвис спросит перед первой командой",
        ),
        Ok(store) => Item::new(
            Status::Ok,
            TITLE,
            format!(
                "запомнено решений: {} ({PERMISSIONS_FILE})",
                store.remembered()
            ),
        ),
        Err(e) => Item::new(Status::Fail, TITLE, error_chain(&e)),
    }
}

fn check_voiceprint(root: &Path, config: &Config) -> Item {
    const TITLE: &str = "Образец голоса";
    if !config.speaker.verify {
        return Item::new(
            Status::Skip,
            TITLE,
            "проверка голоса выключена (speaker.verify)",
        );
    }
    let models = match SpeechModels::locate(root, config) {
        Ok(m) => m,
        Err(_) => return Item::new(Status::Skip, TITLE, "не проверен: нет моделей"),
    };
    match Voiceprint::load(&crate::hearing::data_dir(root, config), &models.speaker) {
        Ok(Some(print)) => Item::new(
            Status::Ok,
            TITLE,
            format!("{} образцов, порог {:.2}", print.samples, print.threshold),
        ),
        Ok(None) => Item::new(
            Status::Warn,
            TITLE,
            "не записан — Джарвис откликнется на любой голос; запишите свой: jarvis --enroll",
        ),
        Err(e) => Item::new(Status::Fail, TITLE, error_chain(&e)),
    }
}

fn check_os() -> Item {
    match jarvis_platform::os_info() {
        Ok(info) => Item::new(os_status(&info), "ОС", info.to_string()),
        Err(e) => Item::new(Status::Fail, "ОС", error_chain(&e)),
    }
}

fn os_status(info: &OsInfo) -> Status {
    if info.build >= MIN_SUPPORTED_BUILD {
        Status::Ok
    } else {
        Status::Warn
    }
}

fn check_elevation() -> Item {
    match jarvis_platform::is_elevated() {
        Ok(false) => Item::new(Status::Ok, "Права", "обычный пользователь"),
        Ok(true) => Item::new(
            Status::Warn,
            "Права",
            "запущено от администратора — команды тоже получат эти права",
        ),
        Err(e) => Item::new(Status::Warn, "Права", format!("не удалось проверить: {e}")),
    }
}

fn check_microphone(config: Option<&Config>) -> Item {
    const TITLE: &str = "Микрофон";
    let host = cpal::default_host();
    let names: Vec<String> = match host.input_devices() {
        Ok(devices) => devices.map(|d| d.to_string()).collect(),
        Err(e) => {
            return Item::new(
                Status::Fail,
                TITLE,
                format!("не удалось получить список устройств: {e}"),
            );
        }
    };
    let notes = std::iter::once("устройства ввода:".to_owned())
        .chain(names.iter().map(|n| format!("  - {n}")))
        .collect();

    if names.is_empty() {
        return Item::new(Status::Fail, TITLE, "в системе нет ни одного микрофона");
    }

    let wanted = config.and_then(|c| c.audio.input_device_name());
    let chosen = match wanted {
        None => host.default_input_device().map(|d| d.to_string()),
        Some(part) => find_device(&names, part).map(str::to_owned),
    };

    match (chosen, wanted) {
        (Some(name), None) => Item::new(
            Status::Ok,
            TITLE,
            format!(
                "системный по умолчанию: {name}{}",
                describe_config(&host, &name)
            ),
        ),
        (Some(name), Some(part)) => Item::new(
            Status::Ok,
            TITLE,
            format!("«{part}» → {name}{}", describe_config(&host, &name)),
        ),
        (None, None) => Item::new(
            Status::Fail,
            TITLE,
            "системный микрофон по умолчанию не выбран в Windows",
        ),
        (None, Some(part)) => Item::new(
            Status::Fail,
            TITLE,
            format!("устройство «{part}» из audio.input_device не найдено"),
        ),
    }
    .with_notes(notes)
}

/// Короткая запись с микрофона: доходит ли звук вообще.
fn check_signal(config: &Config) -> Item {
    const TITLE: &str = "Сигнал";
    let mut capture = match Capture::open(config.audio.input_device_name(), config.audio.raw_input)
    {
        Ok(c) => c,
        Err(e) => return Item::new(Status::Fail, TITLE, error_chain(&e)),
    };
    std::thread::sleep(std::time::Duration::from_millis(600));
    let mut buf = vec![0.0f32; capture.available().max(1)];
    let n = capture.read(&mut buf);
    let peak = buf[..n].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    signal_item(n, peak)
}

fn signal_item(samples: usize, peak: f32) -> Item {
    const TITLE: &str = "Сигнал";
    let db = 20.0 * peak.max(1e-6).log10();
    if samples == 0 {
        Item::new(Status::Fail, TITLE, "микрофон открыт, но не присылает звук")
    } else if peak < 1e-5 {
        // Даже тихая комната даёт шум около −70…−50 dBFS; меньше −100 —
        // цифровая тишина: микрофон выключен на устройстве или в драйвере.
        Item::new(
            Status::Warn,
            TITLE,
            format!(
                "цифровая тишина ({db:.0} dBFS) — микрофон выключен кнопкой на устройстве или в драйвере"
            ),
        )
    } else if db < -70.0 {
        Item::new(
            Status::Warn,
            TITLE,
            format!("очень тихо ({db:.0} dBFS) — проверьте громкость микрофона в Windows"),
        )
    } else {
        Item::new(
            Status::Ok,
            TITLE,
            format!("есть, пик {db:.0} dBFS за 0.6 с"),
        )
    }
}

/// Первое устройство, имя которого содержит `part` без учёта регистра.
fn find_device<'a>(names: &'a [String], part: &str) -> Option<&'a str> {
    let part = part.to_lowercase();
    names
        .iter()
        .find(|n| n.to_lowercase().contains(&part))
        .map(String::as_str)
}

/// Формат захвата устройства по умолчанию, например «, 48000 Гц, 2 кан.».
fn describe_config(host: &cpal::Host, name: &str) -> String {
    let device = host
        .input_devices()
        .ok()
        .and_then(|mut it| it.find(|d| d.to_string() == name));
    match device.map(|d| d.default_input_config()) {
        Some(Ok(cfg)) => format!(
            " ({} Гц, {} кан., {})",
            cfg.sample_rate(),
            cfg.channels(),
            cfg.sample_format()
        ),
        _ => String::new(),
    }
}

fn render(header: &str, items: &[Item]) -> String {
    let width = items
        .iter()
        .map(|i| i.title.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = format!(
        "Джарвис {} — проверка окружения\n{header}\n\n",
        jarvis_app::version_full()
    );
    for item in items {
        let pad = width - item.title.chars().count();
        // Многострочные ошибки конфига выравниваем под текст пункта.
        let indent = " ".repeat(6 + 1 + width + 2);
        let detail = item.detail.replace('\n', &format!("\n{indent}"));
        out.push_str(&format!(
            "{} {}{}  {detail}\n",
            item.status,
            item.title,
            " ".repeat(pad)
        ));
        for note in &item.notes {
            out.push_str(&format!("{indent}{note}\n"));
        }
    }
    let count = |s| items.iter().filter(|i| i.status == s).count();
    let (fails, warns) = (count(Status::Fail), count(Status::Warn));
    out.push('\n');
    out.push_str(&if fails == 0 && warns == 0 {
        "Итог: всё в порядке.\n".to_owned()
    } else {
        format!("Итог: ошибок — {fails}, предупреждений — {warns}.\n")
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_is_found_by_case_insensitive_part() {
        let names = vec![
            "Микрофон (ME6S)".to_owned(),
            "Микрофон (Fuxi-H3 )".to_owned(),
        ];
        assert_eq!(find_device(&names, "fuxi"), Some("Микрофон (Fuxi-H3 )"));
        assert_eq!(find_device(&names, "me6s"), Some("Микрофон (ME6S)"));
        assert_eq!(find_device(&names, "микрофон"), Some("Микрофон (ME6S)"));
        assert_eq!(find_device(&names, "Blue Yeti"), None);
    }

    /// Модель-заглушка для проверки связи.
    struct Fake(Result<AssistantTurn, fn() -> LlmError>);

    impl LanguageModel for Fake {
        fn respond(
            &self,
            request: &Request<'_>,
            _cancel: &AtomicBool,
            _on_text: &mut dyn FnMut(&str),
        ) -> Result<AssistantTurn, LlmError> {
            assert!(request.tools.is_empty());
            assert_eq!(request.messages.len(), 1);
            self.0.clone().map_err(|e| e())
        }
    }

    fn answered(model: &str) -> AssistantTurn {
        AssistantTurn {
            text: "Готов.".into(),
            stop_reason: "end_turn".into(),
            model: model.into(),
            usage: jarvis_llm::Usage {
                input: 30,
                output: 12,
                cache_write: 0,
                cache_read: 0,
            },
            ..AssistantTurn::default()
        }
    }

    fn probe_with(fake: Fake) -> Item {
        let mut ledger = Ledger::in_memory(local_now());
        probe_item("Нейросеть", "модель", Ok(Box::new(fake)), &mut ledger, 0.0).0
    }

    #[test]
    fn probe_reports_answer_and_cost() {
        let item = probe_with(Fake(Ok(answered("anthropic/claude-haiku-5.5"))));
        assert_eq!(item.status, Status::Ok, "{item:?}");
        assert!(item.notes[0].contains("«Готов.»"), "{item:?}");
        assert!(item.notes[0].contains("ключ принят"), "{item:?}");
        assert!(item.notes[1].contains("вход 30, выход 12"), "{item:?}");
    }

    #[test]
    fn probe_warns_about_unknown_price() {
        let item = probe_with(Fake(Ok(answered("~anthropic/claude-haiku-latest"))));
        assert_eq!(item.status, Status::Warn, "{item:?}");
        assert!(item.notes[1].contains("цена модели"), "{item:?}");
    }

    #[test]
    fn probe_failure_explains_what_to_fix() {
        let item = probe_with(Fake(Err(|| LlmError::BadKey {
            status: 401,
            message: "invalid x-api-key".into(),
        })));
        assert_eq!(item.status, Status::Fail, "{item:?}");
        assert!(item.notes[0].contains("auth = \"bearer\""), "{item:?}");

        let item = probe_with(Fake(Err(|| LlmError::Api {
            status: 404,
            kind: "not_found_error".into(),
            message: "Not Found".into(),
        })));
        assert!(item.notes[0].contains("без /v1"), "{item:?}");

        let item = probe_with(Fake(Err(|| LlmError::Api {
            status: 400,
            kind: "invalid_request_error".into(),
            message: "fallbacks: Extra inputs are not permitted".into(),
        })));
        assert!(item.notes[0].contains("fallback = false"), "{item:?}");

        let item = probe_with(Fake(Err(|| LlmError::Api {
            status: 500,
            kind: "api_error".into(),
            message: "boom".into(),
        })));
        assert!(item.notes.is_empty(), "{item:?}");
    }

    #[test]
    fn only_request_errors_mean_the_server_was_reached() {
        let mut ledger = Ledger::in_memory(local_now());
        let mut reached = |e: fn() -> LlmError| {
            probe_item("Н", "м", Ok(Box::new(Fake(Err(e)))), &mut ledger, 0.0).1
        };
        assert!(!reached(|| LlmError::Timeout));
        assert!(!reached(|| LlmError::BadKey {
            status: 401,
            message: String::new()
        }));
        assert!(reached(|| LlmError::Api {
            status: 404,
            kind: String::new(),
            message: String::new()
        }));
        assert!(reached(|| LlmError::Busy));
    }

    #[test]
    fn render_summarises_and_aligns() {
        let items = vec![
            Item::new(Status::Ok, "ОС", "Windows"),
            Item::new(Status::Fail, "Конфиг", "строка 1\nстрока 2"),
            Item::new(Status::Warn, "Права", "админ").with_notes(vec!["заметка".into()]),
        ];
        let text = render("Корень проекта: X", &items);
        assert!(text.contains("[ OK ] ОС      Windows"), "{text}");
        // Отступ = "[FAIL] " (7) + ширина заголовка (6) + 2 пробела.
        let indent = " ".repeat(15);
        assert!(
            text.contains(&format!("[FAIL] Конфиг  строка 1\n{indent}строка 2")),
            "{text}"
        );
        assert!(text.contains(&format!("\n{indent}заметка\n")), "{text}");
        assert!(
            text.ends_with("Итог: ошибок — 1, предупреждений — 1.\n"),
            "{text}"
        );
    }

    #[test]
    fn signal_levels_are_classified() {
        assert_eq!(signal_item(0, 0.0).status, Status::Fail);
        assert_eq!(signal_item(100, 0.0).status, Status::Warn);
        assert_eq!(signal_item(100, 0.0001).status, Status::Warn);
        assert_eq!(signal_item(100, 0.05).status, Status::Ok);
    }

    #[test]
    fn render_all_ok() {
        let text = render("h", &[Item::new(Status::Ok, "ОС", "Windows")]);
        assert!(text.ends_with("Итог: всё в порядке.\n"));
    }

    #[test]
    fn missing_root_is_a_failure() {
        let empty = std::env::temp_dir().join("jarvis-check-no-root-here");
        let (_, items) = collect(Some(&empty));
        let last = items.last().unwrap();
        assert_eq!(last.status, Status::Fail);
        assert_eq!(last.title, "Корень проекта");
    }
}
