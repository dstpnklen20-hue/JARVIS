//! Задача Клоду (команда `claude_task`, 2026-10-22): надиктованное уходит в
//! Claude Code (`claude -p`) — по подписке claude.ai, а не по ключу API.
//!
//! Защита подписки (в режиме `-p` ключ из окружения иначе используется
//! молча):
//! 1. у процесса убираются переменные `ANTHROPIC_*`, `CLAUDE_CODE_*`,
//!    `CLAUDECODE*` ([`env_to_remove`]);
//! 2. перед каждым запуском — `claude auth status`: вход должен быть
//!    через claude.ai ([`check_auth`]);
//! 3. в начале задачи Claude Code сообщает источник ключа — должен быть
//!    `none` ([`TaskEvent::Init`]);
//! 4. флаг `--bare` (только по ключу API) не используется.
//!
//! Текст речи никогда не попадает в командную строку: промт идёт на
//! стандартный ввод процесса. Длинная диктовка сначала превращается в
//! чёткий промт быстрым вызовом Haiku без инструментов ([`refine_args`]);
//! указания Джарвису («скажи голосом, когда закончит») отделяются от
//! задачи и становятся планом уведомлений ([`NotifyPlan`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jarvis_actions::{CancelToken, ClaudeTarget};
use serde_json::Value;

/// Больше стольких слов — промт подтверждается голосом (ваше правило).
pub const CONFIRM_ABOVE_WORDS: usize = 5;
/// Статус по умолчанию — раз в столько (уведомлением Windows).
pub const DEFAULT_STATUS_EVERY: Duration = Duration::from_secs(5 * 60);
/// Модель для превращения диктовки в промт — быстрая.
pub const REFINE_MODEL: &str = "haiku";
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(20);
pub const REFINE_TIMEOUT: Duration = Duration::from_secs(90);
/// Пределы текста — защита от мусора в ответе модели.
const MAX_PROMPT_CHARS: usize = 20_000;
const MAX_SUMMARY_CHARS: usize = 200;
const MAX_INTERVAL_MIN: u64 = 120;
/// Реплика Клода в окне — не длиннее.
const MAX_SAID_CHARS: usize = 2_000;

const REFINE_SYSTEM: &str = "\
Тебе дают голосовую диктовку задачи для Claude Code (агент, работающий с файлами \
и командами на компьютере пользователя). В тексте возможны ошибки распознавания речи.
Обращения к «Джарвису» (голосовой ассистент) — это указания, как и когда уведомлять \
пользователя о ходе задачи, а не часть задачи.
Верни:
- prompt — чёткий промт по-русски: цель, важные детали, что считать готовым. \
Исправь явные ошибки распознавания. Не добавляй требований, которых нет в диктовке, \
кроме очевидных. Без обращений к Джарвису.
- summary — пересказ задачи в 4–12 словах, для озвучки.
- notify — null, если указаний Джарвису нет. Иначе: interval_min — раз во сколько \
минут сообщать о ходе (null — не сообщать в процессе), periodic_voice — сообщать \
о ходе голосом (иначе уведомлением Windows), start_voice — сказать голосом о начале, \
finish_voice — сказать голосом об окончании.";

const REFINE_SCHEMA: &str = r#"{"type":"object","properties":{"prompt":{"type":"string"},"summary":{"type":"string"},"notify":{"type":["object","null"],"properties":{"interval_min":{"type":["integer","null"]},"periodic_voice":{"type":"boolean"},"start_voice":{"type":"boolean"},"finish_voice":{"type":"boolean"}},"required":["interval_min","periodic_voice","start_voice","finish_voice"]}},"required":["prompt","summary","notify"]}"#;

/// Добавка к системному промту задачи: человек не видит процесс.
const TASK_SYSTEM: &str = "\
Задачу продиктовали голосом через ассистента «Джарвис»; в тексте возможны ошибки \
распознавания речи. Пользователь не следит за процессом и не может ответить на \
вопросы — не задавай вопросов, принимай разумные решения сам. Итоговый ответ начни \
с одной короткой фразы по-русски — что сделано; её покажет уведомление.";

// ---------- где Claude Code и с каким окружением ----------

/// `claude.exe`: официальная установка (`%USERPROFILE%\.local\bin`), иначе — PATH.
pub fn find_claude(home: Option<&Path>, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let installed = home.map(|h| h.join(".local").join("bin").join("claude.exe"));
    installed
        .into_iter()
        .chain(
            path_var
                .map(|p| std::env::split_paths(p).map(|dir| dir.join("claude.exe")))
                .into_iter()
                .flatten(),
        )
        .find(|p| p.is_file())
}

/// `claude.exe` этого компьютера.
pub fn locate_claude() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    find_claude(home.as_deref(), std::env::var_os("PATH").as_deref())
}

/// Какие переменные окружения убрать у процесса `claude`: всё, что может
/// переключить оплату на ключ API или выдать его за чужой подпроцесс.
/// Имена в Windows — без учёта регистра.
pub fn env_to_remove(names: impl IntoIterator<Item = String>) -> Vec<String> {
    names
        .into_iter()
        .filter(|name| {
            let upper = name.to_ascii_uppercase();
            upper.starts_with("ANTHROPIC_")
                || upper.starts_with("CLAUDE_CODE_")
                || upper.starts_with("CLAUDECODE")
        })
        .collect()
}

/// [`env_to_remove`] для окружения этого процесса.
pub fn current_env_to_remove() -> Vec<String> {
    env_to_remove(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()))
}

// ---------- проверка подписки ----------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthProblem {
    #[error("Claude Code не вошёл в аккаунт")]
    NotLoggedIn,
    #[error("Claude Code вошёл не через подписку claude.ai, а через «{0}»")]
    NotSubscription(String),
    #[error("ответ claude auth status не разобран")]
    Unreadable,
}

pub fn auth_args() -> Vec<String> {
    vec!["auth".into(), "status".into()]
}

/// Ответ `claude auth status` (JSON): вход через claude.ai — можно.
pub fn check_auth(stdout: &str) -> Result<(), AuthProblem> {
    let v: Value = serde_json::from_str(stdout.trim()).map_err(|_| AuthProblem::Unreadable)?;
    if v.get("loggedIn").and_then(Value::as_bool) != Some(true) {
        return Err(AuthProblem::NotLoggedIn);
    }
    match v.get("authMethod").and_then(Value::as_str) {
        Some("claude.ai") => Ok(()),
        Some(other) => Err(AuthProblem::NotSubscription(other.to_owned())),
        None => Err(AuthProblem::Unreadable),
    }
}

// ---------- диктовка → промт ----------

/// Как обойтись с надиктованным.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submission {
    /// Короткая команда: сразу Клоду, как есть.
    Direct,
    /// Сначала в промт (Haiku); `confirm` — потом спросить «Запускаю?».
    Refine { confirm: bool },
}

pub fn word_count(text: &str) -> usize {
    jarvis_audio::wake::normalize_words(text).len()
}

/// Ваше правило: больше 5 слов — промт и подтверждение; короче — сразу.
/// Есть обращение к Джарвису — через промт (указания об уведомлениях надо
/// отделить), подтверждение — по тому же счёту слов.
pub fn plan_submission(text: &str, mentions_jarvis: bool) -> Submission {
    let confirm = word_count(text) > CONFIRM_ABOVE_WORDS;
    if confirm || mentions_jarvis {
        Submission::Refine { confirm }
    } else {
        Submission::Direct
    }
}

/// Слова, в которых распознаватель записал «Джарвис» по-своему
/// («гарвес»), — заменить на «Джарвис». Второе — было ли такое слово.
pub fn mark_wake_words(text: &str, is_wake: impl Fn(&str) -> bool) -> (String, bool) {
    let mut found = false;
    let words: Vec<String> = text
        .split_whitespace()
        .map(|token| {
            let normalized = jarvis_audio::wake::normalize_words(token);
            match normalized.as_slice() {
                [word] if is_wake(word) => {
                    found = true;
                    let tail: String = token
                        .chars()
                        .rev()
                        .take_while(|c| !c.is_alphabetic())
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    format!("Джарвис{tail}")
                }
                _ => token.to_owned(),
            }
        })
        .collect();
    (words.join(" "), found)
}

/// Аргументы вызова, превращающего диктовку в промт (сама диктовка — на
/// стандартный ввод): без инструментов и подключений, без сохранения сессии.
pub fn refine_args() -> Vec<String> {
    [
        "-p",
        "--model",
        REFINE_MODEL,
        "--tools",
        "",
        "--disallowedTools",
        "mcp__*",
        "--no-session-persistence",
        "--output-format",
        "json",
        "--json-schema",
        REFINE_SCHEMA,
        "--system-prompt",
        REFINE_SYSTEM,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Как сообщать о ходе задачи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotifyPlan {
    pub start_voice: bool,
    /// Статус в процессе — раз в столько; `None` — молчать до конца.
    pub every: Option<Duration>,
    pub periodic_voice: bool,
    pub finish_voice: bool,
}

impl Default for NotifyPlan {
    /// Без ваших указаний: начало и статусы раз в 5 минут — уведомлением
    /// Windows, окончание — голосом и уведомлением.
    fn default() -> Self {
        Self {
            start_voice: false,
            every: Some(DEFAULT_STATUS_EVERY),
            periodic_voice: false,
            finish_voice: true,
        }
    }
}

/// Диктовка, превращённая в промт.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refined {
    pub prompt: String,
    pub summary: String,
    /// Указания Джарвису, если были.
    pub notify: Option<NotifyPlan>,
}

/// Ответ `claude -p --output-format json --json-schema …`.
pub fn parse_refined(stdout: &str) -> Result<Refined, String> {
    let v: Value =
        serde_json::from_str(stdout.trim()).map_err(|e| format!("ответ не JSON: {e}"))?;
    if v.get("is_error").and_then(Value::as_bool) == Some(true) {
        let why = v.get("result").and_then(Value::as_str).unwrap_or("ошибка");
        return Err(format!("Claude Code: {}", clip(why, 300)));
    }
    let out = v
        .get("structured_output")
        .ok_or("в ответе нет structured_output")?;
    let prompt = out
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or("пустой промт")?;
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!("промт длиннее {MAX_PROMPT_CHARS} символов"));
    }
    let summary = out
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| clip(prompt, 80), |s| clip(s, MAX_SUMMARY_CHARS));
    let notify = out
        .get("notify")
        .filter(|n| n.is_object())
        .map(|n| NotifyPlan {
            start_voice: n.get("start_voice").and_then(Value::as_bool) == Some(true),
            every: n
                .get("interval_min")
                .and_then(Value::as_u64)
                .map(|m| Duration::from_secs(m.clamp(1, MAX_INTERVAL_MIN) * 60)),
            periodic_voice: n.get("periodic_voice").and_then(Value::as_bool) == Some(true),
            finish_voice: n.get("finish_voice").and_then(Value::as_bool) == Some(true),
        });
    Ok(Refined {
        prompt: prompt.to_owned(),
        summary,
        notify,
    })
}

// ---------- сама задача ----------

/// Аргументы задачи (промт — на стандартный ввод).
pub fn task_args(target: &ClaudeTarget, name: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        target.permission_mode.as_str(),
        "--name",
        name,
        "--append-system-prompt",
        TASK_SYSTEM,
    ]
    .map(str::to_owned)
    .to_vec();
    if let Some(model) = &target.model {
        args.extend(["--model".to_owned(), model.clone()]);
    }
    if !target.deny.is_empty() {
        args.push("--disallowedTools".to_owned());
        args.extend(target.deny.iter().cloned());
    }
    args
}

/// Имя сессии в списке Claude Code (/resume, Desktop, VS Code).
pub fn session_name(summary: &str) -> String {
    format!("Джарвис: {}", clip(summary, 60))
}

/// Аргументы «открыть сессию в Claude Code» (`claude --resume <id>`).
/// `claude --desktop --resume` сессии из `-p` не принимает (проверено
/// 2026-10-22) — в Claude Desktop и VS Code она есть в списке сессий папки.
pub fn resume_args(session_id: &str) -> Vec<String> {
    vec!["--resume".into(), session_id.to_owned()]
}

/// Номер сессии Claude Code — UUID (только шестнадцатеричные цифры и дефисы).
pub fn is_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Событие из потока `--output-format stream-json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEvent {
    /// Начало: номер сессии и откуда ключ (`none` — подписка).
    Init {
        session_id: Option<String>,
        api_key_source: Option<String>,
    },
    /// Чем Клод занят сейчас («правит main.rs»).
    Activity(String),
    /// Что Клод пишет между действиями («Сейчас создам файл…»).
    Said(String),
    /// Итог.
    Result {
        ok: bool,
        text: String,
        session_id: Option<String>,
    },
}

pub fn parse_event(line: &str) -> Option<TaskEvent> {
    let v: Value = serde_json::from_str(line).ok()?;
    let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    match v.get("type")?.as_str()? {
        "system" if v.get("subtype").and_then(Value::as_str) == Some("init") => {
            Some(TaskEvent::Init {
                session_id: text("session_id"),
                api_key_source: text("apiKeySource"),
            })
        }
        "assistant" => {
            let content = v.pointer("/message/content")?.as_array()?;
            let tool = content
                .iter()
                .rev()
                .find(|c| c.get("type").and_then(Value::as_str) == Some("tool_use"))
                .and_then(|c| {
                    let name = c.get("name")?.as_str()?;
                    Some(TaskEvent::Activity(describe_tool(
                        name,
                        c.get("input").unwrap_or(&Value::Null),
                    )))
                });
            // Без действия — то, что Клод написал (сообщение без инструмента).
            tool.or_else(|| {
                let text: Vec<&str> = content
                    .iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|c| c.get("text").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect();
                (!text.is_empty()).then(|| {
                    TaskEvent::Said(clip(
                        &text.join(
                            "
",
                        ),
                        MAX_SAID_CHARS,
                    ))
                })
            })
        }
        "result" => Some(TaskEvent::Result {
            ok: v.get("is_error").and_then(Value::as_bool) == Some(false)
                && v.get("subtype").and_then(Value::as_str) == Some("success"),
            text: text("result").unwrap_or_default(),
            session_id: text("session_id"),
        }),
        _ => None,
    }
}

/// Инструмент Claude Code → «что делает» для статуса.
pub fn describe_tool(name: &str, input: &Value) -> String {
    let file = || {
        ["file_path", "notebook_path", "path"]
            .iter()
            .find_map(|k| input.get(*k).and_then(Value::as_str))
            .and_then(|p| Path::new(p).file_name())
            .map(|f| f.to_string_lossy().into_owned())
    };
    let with_file = |verb: &str| match file() {
        Some(f) => format!("{verb} {f}"),
        None => verb.to_owned(),
    };
    match name {
        "Edit" | "MultiEdit" | "NotebookEdit" => with_file("правит"),
        "Write" => with_file("создаёт"),
        "Read" => with_file("читает"),
        "Bash" | "PowerShell" => match input.get("description").and_then(Value::as_str) {
            Some(d) if !d.trim().is_empty() => format!("выполняет команду: {}", clip(d, 60)),
            _ => "выполняет команду".into(),
        },
        "Glob" | "Grep" => "ищет в файлах".into(),
        "WebSearch" => "ищет в интернете".into(),
        "WebFetch" => "читает страницу в интернете".into(),
        "Agent" | "Task" => "поручил часть работы помощнику".into(),
        n if n.starts_with("Todo") || n.starts_with("Task") => "планирует работу".into(),
        n if n.starts_with("mcp__") => format!(
            "работает с подключением {}",
            n.trim_start_matches("mcp__")
                .split("__")
                .next()
                .unwrap_or(n)
        ),
        n => format!("работает ({n})"),
    }
}

/// Первая строка итога — для уведомления.
pub fn result_headline(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim().trim_start_matches(['#', '*', '-', ' ']).trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    clip(line, 250)
}

// ---------- запуск: через трейт, чтобы проверять без настоящего claude ----------

/// Что пришло из вывода процесса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Line(String),
    Timeout,
    Closed,
}

/// Запущенный процесс.
pub trait TaskProcess {
    fn next_line(&mut self, timeout: Duration) -> Line;
    fn try_wait(&mut self) -> Result<Option<i32>, String>;
    fn kill(&mut self);
    fn stderr_tail(&self) -> String;
}

/// Запуск `claude` (в работе — `jarvis_platform::spawn_piped` с очищенным
/// окружением, в тестах — подделка).
pub trait Launcher: Send + Sync {
    fn start(
        &self,
        args: &[String],
        working_dir: &Path,
        input: Option<&str>,
    ) -> Result<Box<dyn TaskProcess>, String>;
}

/// Короткий вызов: весь вывод, с тайм-аутом и отменой.
pub fn run_collect(
    launcher: &dyn Launcher,
    args: &[String],
    working_dir: &Path,
    input: Option<&str>,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<String, String> {
    let mut process = launcher.start(args, working_dir, input)?;
    let deadline = Instant::now() + timeout;
    let mut out = String::new();
    loop {
        if cancel.is_cancelled() {
            process.kill();
            return Err("отменено".into());
        }
        if Instant::now() >= deadline {
            process.kill();
            return Err(format!("нет ответа за {} с", timeout.as_secs()));
        }
        match process.next_line(Duration::from_millis(100)) {
            Line::Line(l) => {
                out.push_str(&l);
                out.push('\n');
            }
            Line::Timeout => {}
            Line::Closed => break,
        }
    }
    let code = wait_exit(process.as_mut(), Duration::from_secs(5));
    match code {
        Some(0) => Ok(out),
        _ if !out.trim().is_empty() => Ok(out),
        Some(code) => Err(format!("код {code}: {}", clip(&process.stderr_tail(), 300))),
        None => {
            process.kill();
            Err("процесс не завершился".into())
        }
    }
}

fn wait_exit(process: &mut dyn TaskProcess, limit: Duration) -> Option<i32> {
    let until = Instant::now() + limit;
    loop {
        if let Ok(Some(code)) = process.try_wait() {
            return Some(code);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Проверка подписки (`claude auth status`).
pub fn verify_subscription(
    launcher: &dyn Launcher,
    working_dir: &Path,
    cancel: &CancelToken,
) -> Result<(), TaskEnd> {
    let out = run_collect(
        launcher,
        &auth_args(),
        working_dir,
        None,
        AUTH_TIMEOUT,
        cancel,
    )
    .map_err(|why| TaskEnd::Failed(format!("claude auth status: {why}")))?;
    check_auth(&out).map_err(TaskEnd::NotSubscription)
}

/// Диктовка → промт (сначала — проверка подписки).
pub fn refine(
    launcher: &dyn Launcher,
    working_dir: &Path,
    dictation: &str,
    cancel: &CancelToken,
) -> Result<Refined, TaskEnd> {
    verify_subscription(launcher, working_dir, cancel)?;
    let out = run_collect(
        launcher,
        &refine_args(),
        working_dir,
        Some(dictation),
        REFINE_TIMEOUT,
        cancel,
    )
    .map_err(|why| TaskEnd::Failed(format!("промт не составлен: {why}")))?;
    parse_refined(&out).map_err(|why| TaskEnd::Failed(format!("промт не составлен: {why}")))
}

/// Ход задачи — ядру.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerEvent {
    Started { session_id: Option<String> },
    Activity(String),
    Said(String),
    Finished(TaskEnd),
}

/// Чем кончилась задача.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEnd {
    Done {
        headline: String,
        session_id: Option<String>,
    },
    Failed(String),
    TimedOut,
    Cancelled,
    NotSubscription(AuthProblem),
}

impl TaskEnd {
    /// Для журнала: `ok`, `failed`, `timeout`, `cancelled`.
    pub fn result(&self) -> &'static str {
        match self {
            TaskEnd::Done { .. } => "ok",
            TaskEnd::Failed(_) | TaskEnd::NotSubscription(_) => "failed",
            TaskEnd::TimedOut => "timeout",
            TaskEnd::Cancelled => "cancelled",
        }
    }
}

/// Выполнить задачу: проверка подписки, запуск, ход, итог. Блокирует —
/// звать из своего потока.
pub fn run_task(
    launcher: &dyn Launcher,
    target: &ClaudeTarget,
    prompt: &str,
    name: &str,
    cancel: &CancelToken,
    emit: &mut dyn FnMut(RunnerEvent),
) -> TaskEnd {
    if let Err(end) = verify_subscription(launcher, &target.working_dir, cancel) {
        return end;
    }
    let args = task_args(target, name);
    let mut process = match launcher.start(&args, &target.working_dir, Some(prompt)) {
        Ok(p) => p,
        Err(why) => return TaskEnd::Failed(format!("Claude Code не запустился: {why}")),
    };
    let deadline = Instant::now() + target.timeout;
    let mut result: Option<TaskEvent> = None;
    let mut session: Option<String> = None;
    loop {
        if cancel.is_cancelled() {
            process.kill();
            return TaskEnd::Cancelled;
        }
        if Instant::now() >= deadline {
            process.kill();
            return TaskEnd::TimedOut;
        }
        match process.next_line(Duration::from_millis(250)) {
            Line::Line(line) => match parse_event(&line) {
                Some(TaskEvent::Init {
                    session_id,
                    api_key_source,
                }) => {
                    if let Some(source) = api_key_source.filter(|s| s != "none") {
                        process.kill();
                        return TaskEnd::NotSubscription(AuthProblem::NotSubscription(source));
                    }
                    session.clone_from(&session_id);
                    emit(RunnerEvent::Started { session_id });
                }
                Some(TaskEvent::Activity(what)) => emit(RunnerEvent::Activity(what)),
                Some(TaskEvent::Said(text)) => emit(RunnerEvent::Said(text)),
                Some(r @ TaskEvent::Result { .. }) => result = Some(r),
                None => {}
            },
            Line::Timeout => {}
            Line::Closed => break,
        }
    }
    let code = wait_exit(process.as_mut(), Duration::from_secs(10));
    match result {
        Some(TaskEvent::Result {
            ok: true,
            text,
            session_id,
        }) => TaskEnd::Done {
            headline: result_headline(&text),
            session_id: session_id.or(session),
        },
        Some(TaskEvent::Result { text, .. }) => {
            TaskEnd::Failed(format!("Claude Code: {}", clip(&text, 300)))
        }
        _ => {
            if code.is_none() {
                process.kill();
            }
            let tail = process.stderr_tail();
            TaskEnd::Failed(format!(
                "Claude Code завершился без итога (код {}){}",
                code.map_or("?".to_owned(), |c| c.to_string()),
                if tail.is_empty() {
                    String::new()
                } else {
                    format!(": {}", clip(&tail, 300))
                }
            ))
        }
    }
}

// ---------- что сказать и показать ----------

/// Статус задачи в процессе.
pub fn status_toast(elapsed: Duration, activity: Option<&str>) -> (String, String) {
    (
        format!("Клод работает · {} мин", elapsed.as_secs() / 60),
        activity.map_or_else(|| "Задача в работе".to_owned(), capitalize),
    )
}

pub fn status_speech(elapsed: Duration) -> String {
    format!(
        "Сэр, Клод работает уже {}.",
        minutes_phrase(elapsed.as_secs() / 60)
    )
}

/// Голосом в конце.
pub fn finish_speech(end: &TaskEnd, timeout: Duration) -> String {
    match end {
        TaskEnd::Done { .. } => "Клод закончил, сэр.".into(),
        TaskEnd::Failed(_) => "Клод не справился с задачей, сэр.".into(),
        TaskEnd::TimedOut => format!(
            "Клод не уложился в {}, сэр. Задача остановлена.",
            minutes_phrase(timeout.as_secs() / 60)
        ),
        TaskEnd::Cancelled => "Задача отменена, сэр.".into(),
        TaskEnd::NotSubscription(_) => "Клод не на подписке, сэр. Задачу не отправил.".into(),
    }
}

/// Уведомление в конце: заголовок и текст.
pub fn finish_toast(end: &TaskEnd, summary: &str) -> (String, String) {
    match end {
        TaskEnd::Done { headline, .. } => (
            "Клод закончил задачу".into(),
            if headline.is_empty() {
                summary.to_owned()
            } else {
                headline.clone()
            },
        ),
        TaskEnd::Failed(why) => ("Клод: не удалось".into(), clip(why, 250)),
        TaskEnd::TimedOut => (
            "Клод: время вышло".into(),
            format!("Задача остановлена: {summary}"),
        ),
        TaskEnd::Cancelled => ("Задача Клода отменена".into(), summary.to_owned()),
        TaskEnd::NotSubscription(why) => (
            "Клод не на подписке — задача не отправлена".into(),
            format!("{why}. Войдите: claude auth login"),
        ),
    }
}

/// «одну минуту», «две минуты», «двадцать пять минут» (минута — женского рода).
pub fn minutes_phrase(n: u64) -> String {
    if n == 0 {
        return "меньше минуты".into();
    }
    let word = match (n % 10, n % 100) {
        (_, 11..=14) => "минут",
        (1, _) => "минуту",
        (2..=4, _) => "минуты",
        _ => "минут",
    };
    format!("{} {word}", number_words_fem(n))
}

/// Число словами (до 999), женский род для 1 и 2: «одну», «две».
pub fn number_words_fem(n: u64) -> String {
    const ONES: [&str; 20] = [
        "",
        "одну",
        "две",
        "три",
        "четыре",
        "пять",
        "шесть",
        "семь",
        "восемь",
        "девять",
        "десять",
        "одиннадцать",
        "двенадцать",
        "тринадцать",
        "четырнадцать",
        "пятнадцать",
        "шестнадцать",
        "семнадцать",
        "восемнадцать",
        "девятнадцать",
    ];
    const TENS: [&str; 10] = [
        "",
        "",
        "двадцать",
        "тридцать",
        "сорок",
        "пятьдесят",
        "шестьдесят",
        "семьдесят",
        "восемьдесят",
        "девяносто",
    ];
    const HUNDREDS: [&str; 10] = [
        "",
        "сто",
        "двести",
        "триста",
        "четыреста",
        "пятьсот",
        "шестьсот",
        "семьсот",
        "восемьсот",
        "девятьсот",
    ];
    if n >= 1000 {
        return n.to_string();
    }
    let (h, rest) = ((n / 100) as usize, (n % 100) as usize);
    let mut words = vec![HUNDREDS[h]];
    if rest < 20 {
        words.push(ONES[rest]);
    } else {
        words.push(TENS[rest / 10]);
        words.push(ONES[rest % 10]);
    }
    words
        .into_iter()
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Не длиннее `max` символов (с «…»).
pub fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out = out.trim_end().to_owned();
    out.push('…');
    out
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// ---------- расписание статусов ----------

/// Когда сообщать о ходе задачи.
#[derive(Debug, Clone)]
pub struct StatusClock {
    started: Instant,
    every: Option<Duration>,
    next: Option<Instant>,
}

impl StatusClock {
    pub fn new(started: Instant, every: Option<Duration>) -> Self {
        Self {
            started,
            every,
            next: every.map(|e| started + e),
        }
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    /// Пора сообщить? Следующий раз — через `every` от положенного (статус,
    /// отложенный занятостью Джарвиса, не сдвигает расписание).
    pub fn due(&mut self, now: Instant) -> bool {
        let (Some(next), Some(every)) = (self.next, self.every) else {
            return false;
        };
        if now < next {
            return false;
        }
        let mut upcoming = next + every;
        while upcoming <= now {
            upcoming += every;
        }
        self.next = Some(upcoming);
        true
    }
}

// ---------- настоящий claude.exe ----------

/// `claude.exe` этого компьютера с очищенным окружением.
#[derive(Debug, Clone)]
pub struct ClaudeCli {
    exe: PathBuf,
    env_remove: Vec<String>,
}

impl ClaudeCli {
    /// `None` — Claude Code не установлен.
    pub fn locate() -> Option<Self> {
        locate_claude().map(|exe| Self {
            exe,
            env_remove: current_env_to_remove(),
        })
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// Открыть законченную сессию в окне Claude Code (`claude --resume <id>`);
    /// не ждать — окно живёт само.
    pub fn open_session(&self, session_id: &str, working_dir: &Path) -> Result<(), String> {
        if !is_session_id(session_id) {
            return Err(format!("номер сессии «{session_id}» не похож на настоящий"));
        }
        jarvis_platform::spawn_in_console(&self.exe, &resume_args(session_id), working_dir)
    }
}

struct CliProcess(jarvis_platform::PipedChild);

impl TaskProcess for CliProcess {
    fn next_line(&mut self, timeout: Duration) -> Line {
        match self.0.next_line(timeout) {
            jarvis_platform::LineWait::Line(l) => Line::Line(l),
            jarvis_platform::LineWait::Timeout => Line::Timeout,
            jarvis_platform::LineWait::Closed => Line::Closed,
        }
    }

    fn try_wait(&mut self) -> Result<Option<i32>, String> {
        self.0.try_wait()
    }

    fn kill(&mut self) {
        self.0.kill();
    }

    fn stderr_tail(&self) -> String {
        self.0.stderr_tail()
    }
}

impl Launcher for ClaudeCli {
    fn start(
        &self,
        args: &[String],
        working_dir: &Path,
        input: Option<&str>,
    ) -> Result<Box<dyn TaskProcess>, String> {
        jarvis_platform::spawn_piped(&self.exe, args, working_dir, &self.env_remove, input)
            .map(|child| Box::new(CliProcess(child)) as Box<dyn TaskProcess>)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn env_removal_covers_api_key_switches_case_insensitively() {
        let names = [
            "ANTHROPIC_API_KEY",
            "anthropic_auth_token",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDECODE",
            "PATH",
            "USERPROFILE",
            "CLAUDE_CONFIG_DIR",
        ]
        .map(str::to_owned);
        let removed = env_to_remove(names);
        assert_eq!(
            removed,
            [
                "ANTHROPIC_API_KEY",
                "anthropic_auth_token",
                "ANTHROPIC_BASE_URL",
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_ENTRYPOINT",
                "CLAUDECODE"
            ]
        );
    }

    #[test]
    fn auth_must_be_claude_ai_subscription() {
        assert_eq!(
            check_auth(r#"{"loggedIn": true, "authMethod": "claude.ai"}"#),
            Ok(())
        );
        assert_eq!(
            check_auth(r#"{"loggedIn": true, "authMethod": "api_key"}"#),
            Err(AuthProblem::NotSubscription("api_key".into()))
        );
        assert_eq!(
            check_auth(r#"{"loggedIn": false, "authMethod": "none"}"#),
            Err(AuthProblem::NotLoggedIn)
        );
        assert_eq!(check_auth("не json"), Err(AuthProblem::Unreadable));
    }

    #[test]
    fn five_words_rule() {
        assert_eq!(
            plan_submission("создай файл привет", false),
            Submission::Direct
        );
        assert_eq!(
            plan_submission("раз два три четыре пять", false),
            Submission::Direct
        );
        assert_eq!(
            plan_submission("раз два три четыре пять шесть", false),
            Submission::Refine { confirm: true }
        );
        // Обращение к Джарвису — через промт, но короткое не переспрашивается.
        assert_eq!(
            plan_submission("создай файл джарвис скажи голосом", true),
            Submission::Refine { confirm: false }
        );
    }

    #[test]
    fn wake_word_variants_become_jarvis() {
        let is_wake = |w: &str| ["джарвис", "гарвес", "джарбес"].contains(&w);
        assert_eq!(
            mark_wake_words("создай файл и гарвес, скажи когда готово", is_wake),
            ("создай файл и Джарвис, скажи когда готово".to_owned(), true)
        );
        assert_eq!(
            mark_wake_words("создай файл", is_wake),
            ("создай файл".to_owned(), false)
        );
    }

    #[test]
    fn refine_args_never_carry_the_dictation_and_disable_tools() {
        let args = refine_args();
        assert_eq!(args[0], "-p");
        let tools = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[tools + 1], "");
        assert!(args.iter().any(|a| a == "mcp__*"));
        assert!(args.iter().any(|a| a == "--no-session-persistence"));
        assert!(!args.iter().any(|a| a == "--bare"));
        let schema = args.iter().position(|a| a == "--json-schema").unwrap();
        serde_json::from_str::<Value>(&args[schema + 1]).unwrap();
    }

    #[test]
    fn refined_answer_parsed_with_notify_plan() {
        let out = r#"{"type":"result","subtype":"success","is_error":false,"result":"…",
            "structured_output":{"prompt":"  Создай скрипт  ","summary":"Скрипт курса доллара",
            "notify":{"interval_min":500,"periodic_voice":true,"start_voice":false,"finish_voice":true}}}"#;
        let r = parse_refined(out).unwrap();
        assert_eq!(r.prompt, "Создай скрипт");
        assert_eq!(r.summary, "Скрипт курса доллара");
        let n = r.notify.unwrap();
        assert_eq!(n.every, Some(Duration::from_secs(120 * 60)));
        assert!(n.periodic_voice && n.finish_voice && !n.start_voice);

        let out =
            r#"{"is_error":false,"structured_output":{"prompt":"п","summary":"","notify":null}}"#;
        let r = parse_refined(out).unwrap();
        assert_eq!(r.notify, None);
        assert_eq!(r.summary, "п");

        let quiet = r#"{"is_error":false,"structured_output":{"prompt":"п","summary":"с",
            "notify":{"interval_min":null,"periodic_voice":false,"start_voice":false,"finish_voice":true}}}"#;
        assert_eq!(parse_refined(quiet).unwrap().notify.unwrap().every, None);

        assert!(
            parse_refined(r#"{"is_error":true,"result":"limit"}"#)
                .unwrap_err()
                .contains("limit")
        );
        assert!(parse_refined(r#"{"is_error":false,"structured_output":{"prompt":" "}}"#).is_err());
        assert!(parse_refined("мусор").is_err());
    }

    fn target() -> ClaudeTarget {
        ClaudeTarget {
            working_dir: PathBuf::from(r"F:\ClaudeTasks"),
            timeout: Duration::from_secs(60),
            model: Some("sonnet".into()),
            permission_mode: "bypassPermissions".into(),
            deny: vec!["Bash(git push *)".into(), "Bash(format *)".into()],
        }
    }

    #[test]
    fn task_args_stream_and_restrict_without_prompt() {
        let args = task_args(&target(), "Джарвис: тест");
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert_eq!(args[0], "-p");
        assert_eq!(args[at("--output-format") + 1], "stream-json");
        assert!(args.iter().any(|a| a == "--verbose"));
        assert_eq!(args[at("--permission-mode") + 1], "bypassPermissions");
        assert_eq!(args[at("--name") + 1], "Джарвис: тест");
        assert_eq!(args[at("--model") + 1], "sonnet");
        let deny = at("--disallowedTools");
        assert_eq!(&args[deny + 1..], ["Bash(git push *)", "Bash(format *)"]);
        assert!(!args.iter().any(|a| a == "--bare"));

        let mut t = target();
        t.model = None;
        t.deny.clear();
        let args = task_args(&t, "n");
        assert!(
            !args
                .iter()
                .any(|a| a == "--model" || a == "--disallowedTools")
        );
    }

    #[test]
    fn session_ids_validated() {
        assert!(is_session_id("27da2d66-4c8e-4fc1-8ee5-aaef8755d0ff"));
        assert!(!is_session_id("27da2d66 && calc"));
        assert!(!is_session_id(""));
    }

    #[test]
    fn stream_events_parsed() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s1","cwd":"F:\\ClaudeTasks","apiKeySource":"none"}"#;
        assert_eq!(
            parse_event(init),
            Some(TaskEvent::Init {
                session_id: Some("s1".into()),
                api_key_source: Some("none".into())
            })
        );
        let edit = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Сейчас"},
            {"type":"tool_use","name":"Edit","input":{"file_path":"F:\\ClaudeTasks\\src\\main.rs"}}]}}"#;
        assert_eq!(
            parse_event(edit),
            Some(TaskEvent::Activity("правит main.rs".into()))
        );
        let text_only =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Думаю"}]}}"#;
        assert_eq!(
            parse_event(text_only),
            Some(TaskEvent::Said("Думаю".into()))
        );
        let empty = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"  "}]}}"#;
        assert_eq!(parse_event(empty), None);
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"Готово.","session_id":"s1"}"#;
        assert_eq!(
            parse_event(result),
            Some(TaskEvent::Result {
                ok: true,
                text: "Готово.".into(),
                session_id: Some("s1".into())
            })
        );
        let failed = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"","session_id":"s1"}"#;
        assert!(matches!(
            parse_event(failed),
            Some(TaskEvent::Result { ok: false, .. })
        ));
        assert_eq!(parse_event(r#"{"type":"rate_limit_event"}"#), None);
        assert_eq!(parse_event("не json"), None);
    }

    #[test]
    fn tools_described_for_status() {
        let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        assert_eq!(
            describe_tool("Write", &v(r#"{"file_path":"/a/b/rates.py"}"#)),
            "создаёт rates.py"
        );
        assert_eq!(
            describe_tool(
                "Bash",
                &v(r#"{"command":"pip install x","description":"Установка пакета"}"#)
            ),
            "выполняет команду: Установка пакета"
        );
        assert_eq!(describe_tool("Bash", &Value::Null), "выполняет команду");
        assert_eq!(describe_tool("WebSearch", &Value::Null), "ищет в интернете");
        assert_eq!(
            describe_tool("mcp__claude_ai_Gmail__list_labels", &Value::Null),
            "работает с подключением claude_ai_Gmail"
        );
        assert_eq!(describe_tool("TodoWrite", &Value::Null), "планирует работу");
        assert_eq!(describe_tool("Strange", &Value::Null), "работает (Strange)");
    }

    #[test]
    fn headline_is_first_meaningful_line() {
        assert_eq!(
            result_headline("\n## Создал скрипт rates.py\n\nПодробности…"),
            "Создал скрипт rates.py"
        );
        assert_eq!(result_headline(""), "");
        assert_eq!(result_headline(&"а".repeat(400)).chars().count(), 250);
    }

    #[test]
    fn minutes_in_russian() {
        assert_eq!(minutes_phrase(0), "меньше минуты");
        assert_eq!(minutes_phrase(1), "одну минуту");
        assert_eq!(minutes_phrase(2), "две минуты");
        assert_eq!(minutes_phrase(5), "пять минут");
        assert_eq!(minutes_phrase(11), "одиннадцать минут");
        assert_eq!(minutes_phrase(21), "двадцать одну минуту");
        assert_eq!(minutes_phrase(30), "тридцать минут");
        assert_eq!(minutes_phrase(102), "сто две минуты");
        assert_eq!(minutes_phrase(240), "двести сорок минут");
    }

    #[test]
    fn status_clock_keeps_schedule_when_deferred() {
        let t0 = Instant::now();
        let five = Duration::from_secs(300);
        let mut clock = StatusClock::new(t0, Some(five));
        assert!(!clock.due(t0 + Duration::from_secs(299)));
        assert!(clock.due(t0 + five));
        assert!(!clock.due(t0 + five + Duration::from_secs(1)));
        // Пропустили два срока (Джарвис был занят) — одно сообщение, расписание прежнее.
        assert!(clock.due(t0 + Duration::from_secs(16 * 60)));
        assert!(!clock.due(t0 + Duration::from_secs(19 * 60)));
        assert!(clock.due(t0 + Duration::from_secs(20 * 60)));
        let mut silent = StatusClock::new(t0, None);
        assert!(!silent.due(t0 + Duration::from_secs(3600)));
    }

    #[test]
    fn default_plan_is_toasts_every_five_minutes_and_voice_at_the_end() {
        let p = NotifyPlan::default();
        assert_eq!(p.every, Some(Duration::from_secs(300)));
        assert!(!p.start_voice && !p.periodic_voice && p.finish_voice);
    }

    #[test]
    fn texts() {
        let ten = Duration::from_secs(10 * 60 + 5);
        assert_eq!(
            status_toast(ten, Some("правит main.rs")),
            ("Клод работает · 10 мин".into(), "Правит main.rs".into())
        );
        assert_eq!(status_speech(ten), "Сэр, Клод работает уже десять минут.");
        assert_eq!(
            finish_speech(&TaskEnd::TimedOut, Duration::from_secs(1800)),
            "Клод не уложился в тридцать минут, сэр. Задача остановлена."
        );
        let (title, body) = finish_toast(
            &TaskEnd::Done {
                headline: String::new(),
                session_id: None,
            },
            "Скрипт",
        );
        assert_eq!(
            (title.as_str(), body.as_str()),
            ("Клод закончил задачу", "Скрипт")
        );
        assert_eq!(clip("  абвгд  ", 3), "аб…");
        assert_eq!(session_name("Скрипт курса"), "Джарвис: Скрипт курса");
    }

    // ---------- подделка процесса ----------

    #[derive(Clone, Default)]
    struct Script {
        lines: Vec<String>,
        exit: Option<i32>,
        /// Не закрывать вывод (висит).
        hang: bool,
    }

    struct FakeProcess {
        lines: VecDeque<String>,
        exit: Option<i32>,
        hang: bool,
        killed: Arc<Mutex<bool>>,
    }

    impl TaskProcess for FakeProcess {
        fn next_line(&mut self, timeout: Duration) -> Line {
            if *self.killed.lock().unwrap() {
                return Line::Closed;
            }
            match self.lines.pop_front() {
                Some(l) => Line::Line(l),
                None if self.hang => {
                    std::thread::sleep(timeout.min(Duration::from_millis(5)));
                    Line::Timeout
                }
                None => Line::Closed,
            }
        }
        fn try_wait(&mut self) -> Result<Option<i32>, String> {
            Ok(if self.hang && !*self.killed.lock().unwrap() {
                None
            } else {
                self.exit
            })
        }
        fn kill(&mut self) {
            *self.killed.lock().unwrap() = true;
        }
        fn stderr_tail(&self) -> String {
            "stderr".into()
        }
    }

    /// Запуски по очереди: auth status, затем задача.
    #[derive(Default)]
    struct FakeLauncher {
        scripts: Mutex<VecDeque<Script>>,
        calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
        killed: Arc<Mutex<bool>>,
    }

    impl FakeLauncher {
        fn new(scripts: Vec<Script>) -> Self {
            Self {
                scripts: Mutex::new(scripts.into()),
                ..Self::default()
            }
        }
    }

    impl Launcher for FakeLauncher {
        fn start(
            &self,
            args: &[String],
            _dir: &Path,
            input: Option<&str>,
        ) -> Result<Box<dyn TaskProcess>, String> {
            self.calls
                .lock()
                .unwrap()
                .push((args.to_vec(), input.map(str::to_owned)));
            let s = self
                .scripts
                .lock()
                .unwrap()
                .pop_front()
                .ok_or("нет сценария")?;
            Ok(Box::new(FakeProcess {
                lines: s.lines.into(),
                exit: s.exit,
                hang: s.hang,
                killed: Arc::clone(&self.killed),
            }))
        }
    }

    fn auth_ok() -> Script {
        Script {
            lines: vec![r#"{"loggedIn": true, "authMethod": "claude.ai"}"#.into()],
            exit: Some(0),
            hang: false,
        }
    }

    fn task(lines: &[&str]) -> Script {
        Script {
            lines: lines.iter().map(|l| (*l).to_owned()).collect(),
            exit: Some(0),
            hang: false,
        }
    }

    const INIT: &str =
        r#"{"type":"system","subtype":"init","session_id":"s1","apiKeySource":"none"}"#;
    const EDIT: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Write","input":{"file_path":"a.py"}}]}}"#;
    const DONE: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"Создал a.py\nподробности","session_id":"s1"}"#;

    fn run(launcher: &FakeLauncher, cancel: &CancelToken) -> (TaskEnd, Vec<RunnerEvent>) {
        let mut events = Vec::new();
        let end = run_task(
            launcher,
            &target(),
            "-- промт с дефисами",
            "Джарвис: тест",
            cancel,
            &mut |e| events.push(e),
        );
        (end, events)
    }

    #[test]
    fn task_runs_after_subscription_check_with_prompt_on_stdin() {
        let launcher = FakeLauncher::new(vec![auth_ok(), task(&[INIT, EDIT, DONE])]);
        let (end, events) = run(&launcher, &CancelToken::default());
        assert_eq!(
            end,
            TaskEnd::Done {
                headline: "Создал a.py".into(),
                session_id: Some("s1".into())
            }
        );
        assert_eq!(
            events,
            [
                RunnerEvent::Started {
                    session_id: Some("s1".into())
                },
                RunnerEvent::Activity("создаёт a.py".into())
            ]
        );
        let calls = launcher.calls.lock().unwrap();
        assert_eq!(calls[0].0, ["auth", "status"]);
        assert_eq!(calls[1].1.as_deref(), Some("-- промт с дефисами"));
        // Промт — только на стандартный ввод, не в аргументах.
        assert!(!calls[1].0.iter().any(|a| a.contains("промт")));
    }

    #[test]
    fn api_key_login_stops_before_the_task() {
        let api = Script {
            lines: vec![r#"{"loggedIn": true, "authMethod": "api_key"}"#.into()],
            exit: Some(0),
            hang: false,
        };
        let launcher = FakeLauncher::new(vec![api]);
        let (end, events) = run(&launcher, &CancelToken::default());
        assert_eq!(
            end,
            TaskEnd::NotSubscription(AuthProblem::NotSubscription("api_key".into()))
        );
        assert!(events.is_empty());
        assert_eq!(
            launcher.calls.lock().unwrap().len(),
            1,
            "задача не запускалась"
        );
    }

    #[test]
    fn api_key_source_in_stream_kills_the_task() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s1","apiKeySource":"ANTHROPIC_API_KEY"}"#;
        let launcher = FakeLauncher::new(vec![auth_ok(), task(&[init, EDIT, DONE])]);
        let (end, _) = run(&launcher, &CancelToken::default());
        assert!(matches!(end, TaskEnd::NotSubscription(_)), "{end:?}");
        assert!(*launcher.killed.lock().unwrap());
    }

    #[test]
    fn error_result_and_missing_result_are_failures() {
        let err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"сломалось"}"#;
        let launcher = FakeLauncher::new(vec![auth_ok(), task(&[INIT, err])]);
        let (end, _) = run(&launcher, &CancelToken::default());
        assert_eq!(end, TaskEnd::Failed("Claude Code: сломалось".into()));

        let mut crashed = task(&[INIT]);
        crashed.exit = Some(3);
        let launcher = FakeLauncher::new(vec![auth_ok(), crashed]);
        let (end, _) = run(&launcher, &CancelToken::default());
        match end {
            TaskEnd::Failed(why) => {
                assert!(why.contains("код 3") && why.contains("stderr"), "{why}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hanging_task_times_out_and_is_killed() {
        let mut hang = task(&[INIT]);
        hang.hang = true;
        let launcher = FakeLauncher::new(vec![auth_ok(), hang]);
        let mut t = target();
        t.timeout = Duration::from_millis(50);
        let end = run_task(
            &launcher,
            &t,
            "p",
            "n",
            &CancelToken::default(),
            &mut |_| {},
        );
        assert_eq!(end, TaskEnd::TimedOut);
        assert!(*launcher.killed.lock().unwrap());
    }

    #[test]
    fn cancel_kills_the_task() {
        let mut hang = task(&[INIT]);
        hang.hang = true;
        let launcher = FakeLauncher::new(vec![auth_ok(), hang]);
        let cancel = CancelToken::default();
        let c = cancel.clone();
        let end = run_task(&launcher, &target(), "p", "n", &cancel, &mut |e| {
            if matches!(e, RunnerEvent::Started { .. }) {
                c.cancel();
            }
        });
        assert_eq!(end, TaskEnd::Cancelled);
        assert!(*launcher.killed.lock().unwrap());
    }

    #[test]
    fn refine_checks_subscription_then_parses() {
        let answer = r#"{"is_error":false,"structured_output":{"prompt":"Создай файл","summary":"Файл","notify":null}}"#;
        let launcher = FakeLauncher::new(vec![auth_ok(), task(&[answer])]);
        let r = refine(
            &launcher,
            Path::new("."),
            "ну создай файл",
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(r.prompt, "Создай файл");
        let calls = launcher.calls.lock().unwrap();
        assert_eq!(calls[1].0, refine_args());
        assert_eq!(calls[1].1.as_deref(), Some("ну создай файл"));
    }

    #[test]
    fn refine_without_subscription_is_refused() {
        let launcher = FakeLauncher::new(vec![Script {
            lines: vec![r#"{"loggedIn": false}"#.into()],
            exit: Some(1),
            hang: false,
        }]);
        assert_eq!(
            refine(&launcher, Path::new("."), "т", &CancelToken::default()),
            Err(TaskEnd::NotSubscription(AuthProblem::NotLoggedIn))
        );
    }

    #[test]
    fn find_claude_prefers_official_install() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(find_claude(Some(dir.path()), None), None);
        std::fs::write(bin.join("claude.exe"), "").unwrap();
        assert_eq!(
            find_claude(Some(dir.path()), None),
            Some(bin.join("claude.exe"))
        );
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("claude.exe"), "").unwrap();
        let path = std::env::join_paths([other.path()]).unwrap();
        assert_eq!(
            find_claude(None, Some(&path)),
            Some(other.path().join("claude.exe"))
        );
    }

    /// Вживую, по подписке и безопасно: Haiku в обычном режиме разрешений
    /// (правки и команды без вопроса отклоняются). Нужны Claude Code и
    /// F:\ClaudeTasks: `cargo test -p jarvis-app live_claude -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_claude_refine_and_task() {
        let cli = ClaudeCli::locate().expect("claude.exe");
        let dir = PathBuf::from(r"F:\ClaudeTasks");
        let cancel = CancelToken::default();
        let started = Instant::now();
        let refined = refine(
            &cli,
            &dir,
            "ну короче посмотри какие файлы есть в папке и гарвес скажи голосом когда закончишь",
            &cancel,
        )
        .expect("промт");
        eprintln!("промт за {:?}: {refined:?}", started.elapsed());
        assert!(refined.notify.is_some_and(|n| n.finish_voice));

        let target = ClaudeTarget {
            working_dir: dir,
            timeout: Duration::from_secs(120),
            model: Some("haiku".into()),
            permission_mode: "default".into(),
            deny: vec!["Write".into(), "Edit".into(), "Bash".into()],
        };
        let started = Instant::now();
        let mut events = Vec::new();
        let end = run_task(
            &cli,
            &target,
            "Посмотри, какие файлы есть в текущей папке, и ответь одной фразой.",
            &session_name("проверка Джарвиса"),
            &cancel,
            &mut |e| events.push((started.elapsed(), e)),
        );
        eprintln!("задача за {:?}: {end:?}", started.elapsed());
        for e in &events {
            eprintln!("  {e:?}");
        }
        assert!(
            matches!(
                end,
                TaskEnd::Done {
                    session_id: Some(_),
                    ..
                }
            ),
            "{end:?}"
        );
        assert!(matches!(
            events.first(),
            Some((
                _,
                RunnerEvent::Started {
                    session_id: Some(_)
                }
            ))
        ));
    }
}
