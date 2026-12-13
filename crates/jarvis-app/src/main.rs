//! `jarvis` — демон голосового ассистента.

mod ask;
mod bench;
mod check;
mod command_editor;
mod core;
mod daemon;
mod enroll;
mod hearing;
mod main_window;
mod record;
mod say;
mod settings;
mod sleep_cli;
mod taste_run;
mod tray;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use clap::{ArgGroup, Parser};
use jarvis_core::{Config, logging, root};

#[derive(Debug, Parser)]
#[command(
    name = "jarvis",
    version,
    about = "Джарвис — голосовой ассистент для ПК",
    group(ArgGroup::new("mode").args(["check", "stop", "restart", "bench", "enroll", "voice_test", "enroll_from", "record", "say", "set_api_key", "forget_api_key", "set_search_key", "forget_search_key", "ask", "sleep", "taste"]))
)]
struct Cli {
    /// Проверить окружение, конфиг и модели, напечатать отчёт и выйти.
    #[arg(long)]
    check: bool,

    /// Мягко остановить работающего Джарвиса.
    #[arg(long)]
    stop: bool,

    /// Перезапустить: остановить работающего, дождаться и запуститься
    /// (кнопка «Перезапустить» в окне настроек).
    #[arg(long)]
    restart: bool,

    /// Сохранить ключ API Anthropic для нейросети (ввод скрыт; ключ — в
    /// Диспетчере учётных данных Windows, не в файлах).
    #[arg(long)]
    set_api_key: bool,

    /// Удалить сохранённый ключ API.
    #[arg(long)]
    forget_api_key: bool,

    /// Сохранить ключ поиска Tavily (tvly-…; ввод скрыт; ключ — в Диспетчере
    /// учётных данных Windows). То же — в окне настроек.
    #[arg(long)]
    set_search_key: bool,

    /// Удалить сохранённый ключ поиска.
    #[arg(long)]
    forget_search_key: bool,

    /// Спросить нейросеть текстом и услышать ответ (проверка без микрофона;
    /// нужен ключ API). Команды, которые она попросит, только называются.
    #[arg(long, value_name = "TEXT")]
    ask: Option<String>,

    /// «Дегустация»: вопросы из tools/taste/questions.toml разным моделям,
    /// страница для оценки в data/taste/ (платно — доли цента за ответ).
    #[arg(long)]
    taste: bool,

    /// Файл вопросов для --taste (по умолчанию tools/taste/questions.toml).
    #[arg(long, value_name = "FILE", requires = "taste")]
    questions: Option<PathBuf>,

    /// --taste строго по очереди: дольше, но время ответа честное.
    #[arg(long, requires = "taste")]
    sequential: bool,

    /// Модели для --taste через запятую (по умолчанию — набор из десяти).
    #[arg(long, value_name = "ID,ID", value_delimiter = ',', requires = "taste")]
    models: Vec<String>,

    /// Модель для --ask вместо [llm] model: Claude или id из config/models.toml
    /// (например deepseek-v4.1-flash).
    #[arg(long, value_name = "ID", requires = "ask")]
    model: Option<String>,

    /// Разобрать журнал разговоров сейчас («сон» долгой памяти), включая
    /// сегодняшний день, и показать, что в памяти. Джарвис должен быть
    /// остановлен (jarvis --stop).
    #[arg(long)]
    sleep: bool,

    /// Замеры слуха на WAV-файлах (по умолчанию — tests/fixtures).
    #[arg(long, value_name = "WAV", num_args = 0..)]
    bench: Option<Vec<PathBuf>>,

    /// Записать образец вашего голоса с микрофона.
    #[arg(long)]
    enroll: bool,

    /// Проверить, узнаёт ли Джарвис ваш голос: несколько раз «Джарвис» как обычно,
    /// таблица по каждой попытке. Сохранённый образец голоса не меняется.
    #[arg(long)]
    voice_test: bool,

    /// Сколько раз сказать «Джарвис» при --enroll (3–20, по умолчанию 5: больше
    /// попыток с разных расстояний — увереннее узнавание) или --voice-test (по умолчанию 10).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(3..=20))]
    samples: Option<u8>,

    /// Сохранить попытки --enroll / --voice-test в data/enroll/ (для разбора, по умолчанию звук не пишется).
    #[arg(long)]
    save_samples: bool,

    /// Записать образец голоса из WAV-файлов (по одному «Джарвис» в файле).
    #[arg(long, value_name = "WAV", num_args = 3..)]
    enroll_from: Option<Vec<PathBuf>>,

    /// Отладка: записать звук с микрофона (16 кГц, как его слышат модели) в WAV.
    #[arg(long, value_name = "WAV")]
    record: Option<PathBuf>,

    /// Длительность записи для --record, секунды.
    #[arg(long, value_name = "SECS", default_value_t = 5, requires = "record")]
    seconds: u32,

    /// Произнести фразу голосом синтеза (послушать голос и темп).
    #[arg(long, value_name = "TEXT")]
    say: Option<String>,

    /// Голос для --say вместо voice.tts: dmitri, irina, ruslan, denis или свой (папка models/vits-piper-ru_RU-<имя>).
    #[arg(long, value_name = "NAME", requires = "say")]
    voice: Option<String>,

    /// Сохранить фразу --say в WAV вместо проигрывания.
    #[arg(long, value_name = "WAV", requires = "say")]
    out: Option<PathBuf>,

    /// Корень проекта (папка с config/). По умолчанию ищется от текущей
    /// папки и от папки программы вверх.
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.check {
        return check::run(cli.root.as_deref());
    }
    if cli.set_api_key {
        return set_api_key();
    }
    if cli.forget_api_key {
        return match jarvis_llm::secrets::forget_api_key() {
            Ok(true) => {
                println!("Ключ API удалён.");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("Ключ API не был сохранён.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Ошибка: {}", jarvis_core::error_chain(&e));
                ExitCode::FAILURE
            }
        };
    }
    if cli.set_search_key {
        return set_search_key();
    }
    if cli.forget_search_key {
        return match jarvis_llm::secrets::forget_search_key() {
            Ok(true) => {
                println!("Ключ поиска удалён.");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("Ключ поиска не был сохранён.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Ошибка: {}", jarvis_core::error_chain(&e));
                ExitCode::FAILURE
            }
        };
    }
    if cli.stop {
        return match jarvis_platform::send_stop_signal(daemon::INSTANCE_NAME) {
            Ok(true) => {
                println!("Джарвису отправлена команда остановки.");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("Джарвис не запущен.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Ошибка: {}", jarvis_core::error_chain(&e));
                ExitCode::FAILURE
            }
        };
    }
    if cli.restart
        && let Err(e) = jarvis_platform::send_stop_signal(daemon::INSTANCE_NAME)
    {
        eprintln!("Ошибка: {}", jarvis_core::error_chain(&e));
        return ExitCode::FAILURE;
    }
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Ошибка: {}", jarvis_core::error_chain(e.as_ref()));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> anyhow::Result<()> {
    let root = root::find_root(cli.root.as_deref())?;
    let config = Config::load(&root).context("конфиг не загружен, запуск отменён")?;
    let _log_guard = logging::init(&config.logging, &root)?;
    install_panic_hook();

    if let Some(files) = &cli.bench {
        return bench::run(&root, &config, files);
    }
    if cli.enroll || cli.voice_test {
        let (mode, default) = if cli.enroll {
            (enroll::Mode::Enroll, enroll::SAMPLES)
        } else {
            (enroll::Mode::Test, enroll::TEST_SAMPLES)
        };
        let count = usize::from(cli.samples.unwrap_or(default));
        return enroll::run_microphone(&root, &config, count, cli.save_samples, mode);
    }
    if let Some(files) = &cli.enroll_from {
        return enroll::run_files(&root, &config, files);
    }
    if let Some(path) = &cli.record {
        return record::run(&config, path, cli.seconds);
    }
    if cli.taste {
        return taste_run::run(
            &root,
            &config,
            &cli.models,
            cli.questions.as_deref(),
            cli.sequential,
        );
    }
    if let Some(question) = &cli.ask {
        return ask::run(&root, &config, question, cli.model.as_deref());
    }
    if cli.sleep {
        return sleep_cli::run(&root, &config);
    }
    if let Some(text) = &cli.say {
        return say::run(
            &root,
            &config,
            text,
            cli.voice.as_deref(),
            cli.out.as_deref(),
        );
    }

    tracing::info!(root = %root.display(), version = %jarvis_app::version_full(), "Джарвис запущен");
    warn_if_elevated();
    if config.general.dry_run {
        tracing::warn!("режим dry-run: команды будут распознаваться, но не выполняться");
    }
    daemon::run(&root, config, cli.restart)
}

/// Паника пишется в лог (а не только в консоль, которой может не быть).
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        tracing::error!(
            thread = thread.name().unwrap_or("?"),
            panic = %info,
            "паника"
        );
        default(info);
    }));
}

fn warn_if_elevated() {
    match jarvis_platform::is_elevated() {
        Ok(true) => tracing::warn!(
            "Джарвис запущен от имени администратора: скрипты и программы из команд \
             тоже получат права администратора. Запускайте от обычного пользователя, \
             если это не нужно."
        ),
        Ok(false) => {}
        Err(e) => tracing::debug!(error = %e, "не удалось проверить права администратора"),
    }
}

/// `jarvis --set-search-key`: ключ Tavily вводится скрыто — в хранилище ОС.
fn set_search_key() -> ExitCode {
    println!("Ключ поиска Tavily: app.tavily.com → API Keys (начинается с tvly-).");
    println!("Вставьте его и нажмите Enter (ввод не отображается).");
    let key = match rpassword::prompt_password("Ключ: ") {
        Ok(key) => key.trim().to_owned(),
        Err(e) => {
            eprintln!("Не удалось прочитать ключ: {e}");
            return ExitCode::FAILURE;
        }
    };
    if !jarvis_llm::secrets::looks_like_search_key(&key) {
        eprintln!("Это не похоже на ключ Tavily (tvly-…, без пробелов). Ничего не сохранено.");
        return ExitCode::FAILURE;
    }
    match jarvis_llm::secrets::save_search_key(&key) {
        Ok(()) => {
            println!("Ключ сохранён. Поиск работает, когда включены «Справки из интернета».");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Ошибка: {}", jarvis_core::error_chain(&e));
            ExitCode::FAILURE
        }
    }
}

/// `jarvis --set-api-key`: ключ вводится скрыто и сохраняется в хранилище ОС.
fn set_api_key() -> ExitCode {
    println!("Ключ API Anthropic: console.anthropic.com → API Keys. Вставьте его и нажмите Enter");
    println!("(ввод не отображается; ключ сохранится в Диспетчере учётных данных Windows).");
    let key = match rpassword::prompt_password("Ключ: ") {
        Ok(key) => key.trim().to_owned(),
        Err(e) => {
            eprintln!("Не удалось прочитать ключ: {e}");
            return ExitCode::FAILURE;
        }
    };
    if !jarvis_llm::secrets::looks_like_key(&key) {
        if !jarvis_llm::secrets::looks_like_server_key(&key) {
            eprintln!(
                "Это не похоже на ключ (только латиница, цифры и знаки, без пробелов). \
                 Ничего не сохранено."
            );
            return ExitCode::FAILURE;
        }
        println!(
            "Это ключ не Anthropic (у них начало sk-ant-), а сервера-посредника: \
             укажите его адрес в config\\user.toml — [llm] server = \"https://…\"."
        );
    }
    match jarvis_llm::secrets::save_api_key(&key) {
        Ok(()) => {
            println!(
                "Ключ сохранён. Включите нейросеть: [llm] enabled = true в config\\user.toml."
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Ошибка: {}", jarvis_core::error_chain(&e));
            ExitCode::FAILURE
        }
    }
}
