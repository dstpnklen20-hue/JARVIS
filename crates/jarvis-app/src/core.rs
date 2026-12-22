//! Ядро: автомат состояний, команды, разрешения, журнал, звук ответа.
//! Работает в потоке `jarvis-core`; события приходят через канал.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use jarvis_actions::{
    ActionError, CancelToken, ClaudeTarget, NotePlace, NoteTarget, Outcome, Question, Sound, System,
};
use jarvis_app::answer::{SpeechQueue, thinking_cue_due};
use jarvis_app::brain::{
    Brain, BrainEvent, BrainOptions, Failure, ModelFactory, ModelTarget, builtin_slot_values,
    local_now, slot_values, tool_commands,
};
use jarvis_app::claude_task::{
    self, ClaudeCli, NotifyPlan, Refined, RunnerEvent, StatusClock, Submission, TaskEnd,
};
use jarvis_app::day_context::RecentCommands;
use jarvis_app::lookup::tiktak::{self, PlannerRequest};
use jarvis_app::memory::{DayLog, Memory};
use jarvis_app::mic_watch::{MicWatch, SpeakState};
use jarvis_app::notify;
use jarvis_app::phrasing::{self, Phrasing};
use jarvis_app::resolver::{
    BUILTIN_CLAUDE_CANCEL, BUILTIN_CLAUDE_OPEN, BUILTIN_CLAUDE_STATUS, BUILTIN_CLOSE_ANSWER,
    BUILTIN_DIALOG_OFF, BUILTIN_DIALOG_ON, BUILTIN_FORGET_PERMISSIONS, BUILTIN_MEMORY_FORGET,
    BUILTIN_NEW_TOPIC, BUILTIN_PLANNER_ADD, BUILTIN_QUIET_OFF, BUILTIN_QUIET_ON,
    BUILTIN_RELOAD_COMMANDS, BUILTIN_SLEEP, BUILTIN_STOP, BUILTIN_TIMER_CANCEL, BUILTIN_TIMER_SET,
    BUILTIN_TIMER_STATUS, CommandResolver, EXACT_SCORE, EarlyDecider, Resolution, TIMER_SLOT,
    hotword_phrases, is_builtin, is_dialog_pair, is_quiet_pair, spoken_phrase,
};
use jarvis_app::selfcheck::{Issue, Report, ReportMode, StartupCheck};
use jarvis_app::sleep::{self as dream_sleep, Dream, SleepState, Task as SleepTask};
use jarvis_app::speech::{self, Speech, SpeechEvent};
use jarvis_app::spend::{
    Ledger, LimitLevel, Spend, daily_limit_usd, limit_level, money, today_text,
};
use jarvis_app::system::PlatformSystem;
use jarvis_app::task_panel::{Stage, TaskPanel};
use jarvis_app::timer::{self, Timers};
use jarvis_audio::pack::{DayPart, VoicePack};
use jarvis_audio::pipeline::{MuteGate, Pipeline, PipelineEvent, PipelineSettings, WakeEvent};
use jarvis_audio::player::Player;
use jarvis_audio::stt::Transcript;
use jarvis_audio::tts::{SynthParams, VoiceModel};
use jarvis_audio::wake::WakeMatcher;
use jarvis_audio::wav::Clip;
use jarvis_core::Config;
use jarvis_core::commands::{ActionSpec, Command, Registry, ReplyChoice};
use jarvis_core::journal::{self, ActionJournal, AnswerSource, Entry, PermissionNote};
use jarvis_core::permissions::{Answer, PermissionStore, Verdict};
use jarvis_core::slots::SlotValues;
use jarvis_core::state::{Effect, Event, Reply, State, Timings, transition};
use jarvis_llm::conversation::ToolOutcome;
use jarvis_llm::tools::{CommandRequest, MemoryOp, MemoryRequest};
use jarvis_nlu::answers::{PermissionReply, parse_reply};
use jarvis_nlu::{CommandMatcher, CommandPhrases, MatchResult, Thresholds};
use jarvis_platform::{
    AnswerStatus, AnswerView, AnswerWindow, DialogButton, DialogHandle, DialogSpec, Waker,
};

use crate::tray::{Indicator, UiMsg};

/// Как часто ядро проверяет таймауты и раннее решение.
const CORE_TICK: Duration = Duration::from_millis(50);
/// После своей фразы ещё немного не слушаем: эхо комнаты.
const ECHO_TAIL: Duration = Duration::from_millis(150);
/// Сколько ждём действие, прежде чем сказать «не удалось».
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Сколько ждём ответа на вопрос-разрешение (раздел 2.1 ТЗ).
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// Номера предложений ответа нейросети — отдельно от номеров обычных фраз.
const SENTENCE_ID_BASE: u64 = 1 << 48;
/// Нейросеть молчит дольше — считать ответ сорвавшимся.
const ANSWER_DEADLINE: Duration = Duration::from_secs(120);

const BUTTON_YES: i32 = 100;
const BUTTON_ALWAYS: i32 = 101;
const BUTTON_NO: i32 = 102;
const BUTTON_NEVER: i32 = 103;

pub enum CoreMsg {
    Pipeline(PipelineEvent),
    ActionDone {
        generation: u64,
        result: Result<Outcome, ActionError>,
    },
    /// Нажата кнопка в окне-вопросе (`None` — окно закрыли).
    DialogAnswer {
        generation: u64,
        button: Option<i32>,
    },
    /// Звук из шага цепочки (`say` внутри `sequence`).
    PlaySound(Sound),
    /// Поток синтеза речи.
    Speech(SpeechEvent),
    /// Поток нейросети.
    Brain(BrainEvent),
    /// «Сон» закончил разбор журнала (или не смог — почему).
    Sleep(Result<(Dream, jarvis_llm::AssistantTurn), String>),
    /// Заметка для диктовки открыта и видна (или нет — почему).
    NoteReady(Result<(), String>),
    /// Надиктованное записано в заметку (или нет — почему).
    NoteDone(Result<(), String>),
    /// Задача Клоду: промт составлен, ход задачи.
    Claude {
        generation: u64,
        event: ClaudeMsg,
    },
    TogglePause,
    /// Пункт «Тихий режим» в трее.
    ToggleQuiet,
    EmergencyStop,
    ForgetPermissions,
    ReloadCommands,
    /// Главное окно просит список команд с разрешениями.
    WindowCommands,
    /// Главное окно просит раздел «Память».
    WindowMemory,
    /// Кнопка раздела «Память» (см. `PageMsg::MemoryEdit`).
    MemoryEdit {
        action: String,
        id: Option<u32>,
    },
    /// Редактор команд изменил личный пакет — перечитать команды.
    CommandsChanged,
    /// Главное окно: «ask» (сбросить решение), «always» или «never».
    SetPermission {
        id: String,
        value: String,
    },
    /// Кнопки панелей главного окна (задача Клоду, таймеры).
    Panel(PanelAction),
    Shutdown,
}

/// Кнопка на главной странице окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    ClaudeCancel,
    /// Ответ на «Запускаю, сэр?» кнопкой.
    ClaudeConfirm(bool),
    /// Открыть сессию законченной задачи в Claude Code.
    ClaudeOpen,
    /// Убрать законченную задачу с панели.
    ClaudeHide,
    TimerCancel(u64),
}

/// События задачи Клоду из её потоков.
pub enum ClaudeMsg {
    Refined(Result<Refined, TaskEnd>),
    Runner(RunnerEvent),
}

/// Всё, что ядру нужно для старта.
pub struct CoreParams {
    pub settings: PipelineSettings,
    pub registry: Registry,
    pub resolver: CommandResolver,
    pub pack: VoicePack,
    pub permissions: PermissionStore,
    pub journal: Option<ActionJournal>,
    pub config: Config,
    /// Папка данных: журнал расхода нейросети.
    pub data_dir: PathBuf,
    /// Для перезагрузки команд: папка команд, слова активации.
    pub commands_dir: PathBuf,
    pub wake_matcher: WakeMatcher,
    /// Голос синтеза; `None` — только звуковой пакет.
    pub voice: Option<VoiceSetup>,
    /// Запущены от администратора — предупредить голосом (раздел 2.5 ТЗ).
    pub elevated: bool,
    /// Значок для уведомлений Windows (.ico); `None` — без значка.
    pub toast_icon: Option<PathBuf>,
    pub ui: Sender<UiMsg>,
    pub waker: Waker,
}

pub struct VoiceSetup {
    pub name: String,
    pub model: VoiceModel,
    pub params: SynthParams,
    /// Ударения и «ё» по словарю: ваши слова (`voice.stress_words`); `None` — выключено.
    pub stress: Option<Vec<String>>,
}

/// Зачем синтезируется фраза — от этого зависит, нужна ли она ещё, когда
/// будет готова, и чем её заменить, если синтез не удался.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Вопрос-разрешение для окна с этим номером.
    Ask(u64),
    /// «Вы имели в виду X или Y?»
    Clarify,
    /// Предупреждение без ожидания ответа.
    Notice,
}

/// Команда спросила (`ask`) и ждёт ответа: варианты → команды.
struct Choice {
    matcher: CommandMatcher,
    /// id команды по индексу в `matcher`.
    ids: Vec<String>,
}

impl Choice {
    fn new(question: &Question, thresholds: Thresholds) -> Self {
        let mut ids: Vec<String> = Vec::new();
        let mut entries: Vec<CommandPhrases> = Vec::new();
        for (answer, id) in &question.choices {
            match ids.iter().position(|known| known == id) {
                Some(i) => entries[i].phrases.push(answer.clone()),
                None => {
                    ids.push(id.clone());
                    entries.push(CommandPhrases {
                        phrases: vec![answer.clone()],
                        slots: Vec::new(),
                    });
                }
            }
        }
        Self {
            matcher: CommandMatcher::with_slots(&entries, thresholds),
            ids,
        }
    }

    /// Команда по ответу и уверенность.
    fn resolve(&self, text: &str) -> Option<(String, f32)> {
        match self.matcher.find(text) {
            MatchResult::Matched(c) => Some((self.ids.get(c.command)?.clone(), c.score)),
            _ => None,
        }
    }
}

/// Почему не выполнено — Джарвиса поставили на паузу.
const PAUSED: &str = "Джарвис поставлен на паузу";

/// Вопрос-разрешение закрылся, а ответа не было: как записать в журнал.
/// `None` — вопроса не было или он ещё задан. (Ответ и аварийная остановка
/// забирают вопрос раньше — им это не мешает.)
fn unanswered(before: State, after: State) -> Option<(PermissionNote, Option<String>)> {
    if !matches!(before, State::AskingPermission { .. }) {
        return None;
    }
    match after {
        State::AskingPermission { .. } => None,
        State::Paused => Some((PermissionNote::No, Some(PAUSED.to_owned()))),
        _ => Some((PermissionNote::Timeout, None)),
    }
}

/// Однословные переспросы после ответа нейросети — ей, хотя короче
/// `llm.min_words`: «подробнее», «почему».
/// Не «дальше» и не «продолжай»: это команды музыки (следующий трек, плей).
const SHORT_FOLLOW_UPS: &[&str] = &[
    "подробнее",
    "поподробнее",
    "почему",
    "зачем",
    "ещё",
    "еще",
    "например",
    "серьезно",
    "серьёзно",
    "правда",
    "точно",
    "спасибо",
    "объясни",
    "уточни",
];

fn is_short_follow_up(text: &str) -> bool {
    let word = text
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    SHORT_FOLLOW_UPS.contains(&word.as_str())
}

/// Сколько после ответа нейросети фраза без «Джарвис» ещё идёт ей (в окне
/// продолжения и в режиме диалога): дольше — это уже не продолжение, а,
/// скорее всего, чужая речь.
const LLM_CONTINUE: Duration = Duration::from_secs(45);
/// Не ответ на вопрос нейросети, а шум или слово-паразит.
const NOT_A_REPLY: &[&str] = &["а", "ну", "э", "эм", "м", "о", "и"];

/// Фраза кончилась на предлоге или союзе («…завтра в», «…и») — человек
/// задумался, а не договорил: столько ждём продолжения (меньше
/// `SPEAKING_GRACE`, чтобы ожидание команды не кончилось раньше).
const PHRASE_HOLD: Duration = Duration::from_millis(2000);
/// Слова, на которых фраза не кончается.
const HANGING_WORDS: &[&str] = &[
    "и",
    "а",
    "но",
    "или",
    "либо",
    "что",
    "чтобы",
    "про",
    "на",
    "в",
    "во",
    "с",
    "со",
    "к",
    "ко",
    "по",
    "о",
    "об",
    "обо",
    "для",
    "от",
    "из",
    "за",
    "у",
    "до",
    "без",
    "над",
    "под",
    "при",
    "через",
    "между",
    "перед",
    "после",
    "около",
];

/// Фраза оборвана на служебном слове (см. [`HANGING_WORDS`]).
fn hangs(text: &str) -> bool {
    let words = jarvis_audio::wake::normalize_words(text);
    words.len() >= 2
        && words
            .last()
            .is_some_and(|w| HANGING_WORDS.contains(&w.as_str()))
}

/// Как часто пересчитывать настроение для окна (оно меняется и со временем).
const MOOD_CHECK_EVERY: Duration = Duration::from_secs(300);
/// Как часто проверять, не пора ли заговорить самому.
const INITIATIVE_CHECK_EVERY: Duration = Duration::from_secs(60);
/// Играет музыка или идёт звонок — следующая проверка не раньше чем через
/// столько (к `INITIATIVE_CHECK_EVERY`).
const INITIATIVE_BUSY_PAUSE: Duration = Duration::from_secs(9 * 60);

/// Оборванная фраза, ждущая продолжения ([`PHRASE_HOLD`]).
struct HeldPhrase {
    text: String,
    until: Instant,
}

/// Текущий ответ нейросети.
struct AnswerTurn {
    generation: u64,
    question: String,
    asked: Instant,
    queue: SpeechQueue<Arc<Clip>>,
    next_sentence: u64,
    /// Уже зазвучало хоть что-то (ответ или «Секунду, сэр»).
    spoken: bool,
    cue_played: bool,
    /// Пришёл первый текст ответа (дальше «Секунду, сэр» не нужна).
    text_arrived: bool,
    /// Зазвучало первое предложение самого ответа (для замера задержки).
    answer_started: bool,
    /// Нейросеть закончила (ответом или ошибкой).
    done: bool,
    /// Ответ кончается вопросом — следующая короткая фраза будет ответом на него.
    asks: bool,
    failure: Option<Failure>,
    commands: Vec<CommandRequest>,
    memory: Vec<MemoryRequest>,
    planner: Vec<PlannerRequest>,
    /// Джарвис заговорил сам: сбой — молча, просьбы о командах не выполнять.
    initiative: bool,
}

/// Откуда аварийная остановка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Горячая клавиша: всё остановить и выключить микрофон (пауза).
    Hotkey,
    /// «Джарвис, стоп»: всё остановить, но слушать дальше — иначе голосом
    /// из паузы не выйти, и Джарвис «глохнет» до перезапуска.
    Voice,
}

impl Stop {
    fn source(self) -> &'static str {
        match self {
            Stop::Hotkey => "горячая клавиша",
            Stop::Voice => "голос",
        }
    }
}

/// Что услышали — для журнала и подстановки слотов.
#[derive(Debug, Clone)]
struct Heard {
    text: String,
    score: f32,
    slots: SlotValues,
    at: Instant,
}

/// Диктовка в заметку: части текста по фразам; пауза после последней —
/// записать.
///
/// Порядок (ваш, 2026-10-15): заметка открывается и проверяется (не меньше
/// [`NOTE_MIN_WAIT`]) → ещё [`NOTE_SETTLE`] → «Слушаю, сэр» → диктовка →
/// [`DICTATION_PAUSE`] тишины → запись → «Записал, сэр».
struct Dictation {
    target: DictationTarget,
    started: Instant,
    /// Заметка готова — когда сказать «Слушаю, сэр».
    listen_at: Option<Instant>,
    /// «Слушаю, сэр» сказано, ждём текст.
    listening: Option<Instant>,
    /// Фразы с этими номерами и раньше — не диктовка (сама команда «запиши
    /// идею» дописывается распознавателем уже после её выполнения).
    ignore_upto: Option<u64>,
    parts: Vec<String>,
    /// Когда человек последний раз говорил.
    heard_at: Option<Instant>,
    commit_at: Option<Instant>,
}

/// Куда идёт надиктованное.
enum DictationTarget {
    Note(NoteTarget),
    Claude(ClaudeRequest),
}

/// «Дай задачу Клоду»: где выполнять и как команда получила разрешение
/// (для журнала итога задачи).
struct ClaudeRequest {
    target: ClaudeTarget,
    command: String,
    note: PermissionNote,
    answered_by: Option<AnswerSource>,
}

/// Задача Клоду — от диктовки до итога. Одновременно — одна.
struct ClaudeJob {
    generation: u64,
    request: ClaudeRequest,
    /// Что надиктовали.
    dictation: String,
    /// Что уходит Клоду (после Haiku — чёткий промт).
    prompt: String,
    /// Коротко — для озвучки и уведомлений.
    summary: String,
    plan: NotifyPlan,
    phase: ClaudePhase,
}

enum ClaudePhase {
    /// Haiku составляет промт; `confirm` — потом спросить «Запускаю?».
    Refining { confirm: bool, cancel: CancelToken },
    /// Спросили «Запускаю, сэр?» — ждём ответ.
    Confirming { asked: Instant },
    /// Ответили «да» — сейчас запустится.
    Approved,
    Running {
        cancel: CancelToken,
        clock: StatusClock,
        session_id: Option<String>,
        activity: Option<String>,
    },
}

/// Сколько ждать ответа на «Запускаю, сэр?» (с самим вопросом).
const CLAUDE_CONFIRM_WAIT: Duration = Duration::from_secs(14);

/// Сообщение о задаче голосом — ждёт, пока Джарвис свободен.
enum VoiceNote {
    /// Фраза и чем её заменить без синтеза.
    Text(String, Option<Reply>),
    /// «Клод работает уже N минут» — время считается в момент речи.
    Status,
}

/// «Сон» не удался — следующая попытка не раньше.
const SLEEP_RETRY: Duration = Duration::from_secs(60 * 60);
/// Разбирать нечего — проверить снова не раньше.
const SLEEP_NOTHING_PAUSE: Duration = Duration::from_secs(30 * 60);
/// «Разобрать сейчас»: не больше стольких частей журнала за раз.
const MANUAL_SLEEP_ROUNDS: u32 = 20;

/// Итог «Разобрать сейчас» по всем частям.
#[derive(Debug, Default)]
struct ManualSleep {
    rounds: u32,
    added: usize,
    updated: usize,
    archived: usize,
    diary: usize,
}

impl ManualSleep {
    fn add(&mut self, stats: &jarvis_app::memory::DreamStats) {
        self.rounds += 1;
        self.added += stats.added;
        self.updated += stats.updated + stats.confirmed;
        self.archived += stats.archived;
        self.diary += usize::from(stats.diary);
    }

    fn summary(&self) -> String {
        if self.rounds == 0 {
            return "Разбирать нечего: весь журнал уже разобран".into();
        }
        format!(
            "Разобрано: новых фактов {}, обновлено {}, убрано {}, записей дневника {}",
            self.added, self.updated, self.archived, self.diary
        )
    }
}

/// Не меньше стольких секунд ждать открытия заметки (браузер, страница Keep).
const NOTE_MIN_WAIT: Duration = Duration::from_secs(5);
/// После того как заметка точно готова — ещё столько до «Слушаю, сэр».
const NOTE_SETTLE: Duration = Duration::from_millis(500);
/// Сколько тишины после последней фразы считать концом диктовки.
const DICTATION_PAUSE: Duration = Duration::from_secs(3);
/// Сколько ждать начала диктовки после «Слушаю, сэр».
const DICTATION_START_WAIT: Duration = Duration::from_secs(10);

/// Команда ждёт ответа на вопрос-разрешение.
struct Pending {
    id: String,
    heard: Heard,
    offer_always: bool,
}

/// Как команда получила право выполниться — переходит в `Running`.
struct Approval {
    heard: Heard,
    note: PermissionNote,
    answered_by: Option<AnswerSource>,
}

struct Running {
    id: String,
    /// `None` — встроенная команда.
    command: Option<Command>,
    started: Instant,
    /// Дольше — действие считается зависшим.
    deadline: Duration,
    approval: Approval,
}

/// Сколько действие может длиться законно (плюс запас) — для сторожа ядра.
fn expected_duration(action: &ActionSpec) -> Duration {
    use jarvis_core::commands::DEFAULT_SCRIPT_TIMEOUT_SEC;
    match action {
        ActionSpec::RunScript { timeout_sec, .. } => {
            Duration::from_secs(timeout_sec.unwrap_or(DEFAULT_SCRIPT_TIMEOUT_SEC) + 5)
        }
        ActionSpec::Wait { ms } => Duration::from_millis(*ms) + ACTION_TIMEOUT,
        ActionSpec::KeyPress {
            hold_ms,
            repeat,
            interval_ms,
            ..
        } => {
            let per = hold_ms.unwrap_or(30) + interval_ms.unwrap_or(50);
            Duration::from_millis(per * u64::from(repeat.unwrap_or(1))) + ACTION_TIMEOUT
        }
        ActionSpec::Hotkey { hold_ms, .. } => {
            Duration::from_millis(hold_ms.unwrap_or(30)) + ACTION_TIMEOUT
        }
        ActionSpec::Sequence { steps } => steps.iter().map(expected_duration).sum(),
        ActionSpec::WaitProcess { timeout_sec, .. } => {
            Duration::from_secs(*timeout_sec) + ACTION_TIMEOUT
        }
        _ => ACTION_TIMEOUT,
    }
}

pub struct Core {
    state: State,
    timings: Timings,
    pipeline: Pipeline,
    player: Player,
    pack: VoicePack,
    gate: Arc<MuteGate>,
    registry: Registry,
    resolver: CommandResolver,
    early: EarlyDecider,
    system: Arc<dyn System>,
    dry_run: bool,
    permissions: PermissionStore,
    journal: Option<ActionJournal>,
    config: Config,
    commands_dir: PathBuf,
    wake_matcher: WakeMatcher,
    /// Отмена текущего действия (аварийная остановка).
    cancel: Option<CancelToken>,
    events: Sender<CoreMsg>,
    /// Номер текущего действия: поздний результат старого игнорируется.
    generation: u64,
    executing: Option<Running>,
    /// Одобрение для команды, которую автомат сейчас отправит на выполнение.
    approval: Option<Approval>,
    pending: Option<Pending>,
    dialog: Option<DialogHandle>,
    /// Номер окна-вопроса: ответ из закрытого окна игнорируется.
    ask_generation: u64,
    ui: Sender<UiMsg>,
    waker: Waker,
    /// Слух сообщил о проблеме — показываем её, пока не наладится.
    problem: Option<String>,
    /// Немой микрофон: неполадка в трее (переоткрытие микрофона её не снимает,
    /// в отличие от `problem`), фраза голосом, ожидание «всё в норме».
    mic: MicWatch,
    ready: bool,
    speech: Option<Speech>,
    /// Голос загружен — вопрос звучит синтезом, а не фразой из пакета.
    speech_ready: bool,
    /// Номер последнего запроса синтеза: старые результаты не нужны.
    speech_id: u64,
    speaking: Option<Purpose>,
    /// Вопрос-разрешение звучит до этого момента (ответ кнопкой его обрывает).
    asking_aloud_until: Option<Instant>,
    /// Ответ «не понял» заменён уточняющим вопросом.
    clarifying: bool,
    /// Сколько Джарвис проговорил с прошлого `apply` (см. `flush_spoke`).
    spoke_pending: Duration,
    /// Приветствие при запуске уже прозвучало (слух может перезапуститься).
    greeted: bool,
    /// Самопроверка при запуске: сведения до отчёта (потом `None`).
    startup: Option<StartupCheck>,
    /// Отчёт самопроверки ждёт, пока Джарвис освободится, — и время запуска.
    startup_report: Option<(Report, Instant)>,
    /// Ждём ответ на вопрос команды (`ask`).
    choice: Option<Choice>,
    warn_elevated: bool,
    /// Нейросеть (`llm.enabled`).
    brain: Option<Brain>,
    answer: Option<AnswerTurn>,
    /// Номер вопроса: события старого ответа — в никуда.
    llm_generation: u64,
    /// Сразу после ответа нейросети фраза без «Джарвис» — тоже вопрос (до IDLE).
    /// Когда договорён последний ответ нейросети: недавно — фразы без
    /// «Джарвис» идут ей (см. `LLM_CONTINUE`).
    llm_answered: Option<Instant>,
    /// Последний ответ нейросети кончился вопросом, и с тех пор не было ни
    /// команды, ни ответа на вопрос-разрешение.
    llm_asked: bool,
    /// Фраза, оборванная на предлоге или союзе: продолжение склеится с ней.
    held: Option<HeldPhrase>,
    /// «Джарвис» прозвучал, первой фразы после него ещё не было.
    after_wake: bool,
    /// Идёт диктовка в заметку («запиши идею» → «Слушаю, сэр»).
    dictation: Option<Dictation>,
    /// Номер последней распознанной фразы.
    last_utterance: Option<u64>,
    /// Номер первой фразы после «Джарвис»: она начинается с самого слова
    /// активации (см. `CommandResolver::strip_wake_lead`).
    wake_utterance: Option<u64>,
    /// Команды, которые попросила нейросеть, — по одной.
    llm_commands: VecDeque<CommandRequest>,
    /// Долгая память (`memory.enabled` и нейросеть включена, файл читается).
    memory: Option<Memory>,
    /// «Забудь» от нейросети, ждущие подтверждения, — по одному.
    memory_forget: VecDeque<MemoryRequest>,
    /// День, когда блок памяти отправлен нейросети: наступил новый — перед
    /// вопросом отправить заново (факты с прошедшим сроком — в архив).
    memory_day: Option<time::Date>,
    /// «Забудь», о котором сейчас спрашиваем.
    memory_pending: Option<MemoryRequest>,
    /// Предложения нейросети записать в Tik Tak — по одному вопросу.
    planner_queue: VecDeque<PlannerRequest>,
    planner_pending: Option<PlannerRequest>,
    /// Папка данных (память, журнал разговоров).
    data_dir: PathBuf,
    /// Последнее обращение к Джарвису — «сон» ждёт тишины.
    last_activity: Instant,
    /// Идёт «сон»: что разбирается и как прервать.
    sleep_job: Option<(SleepTask, Arc<AtomicBool>)>,
    /// Раньше этого «сон» не проверять (после неудачи — через час).
    sleep_next: Instant,
    /// «Разобрать сейчас» из окна: итог копится по частям и уходит окну.
    sleep_manual: Option<ManualSleep>,
    /// Расход нейросети за день (из потока нейросети) — для лимита.
    llm_today: Option<(time::Date, Spend)>,
    /// До какого уровня лимита уже предупредили сегодня.
    limit_warned: Option<(time::Date, LimitLevel)>,
    /// Номер вызова команды нейросети, которая сейчас выполняется: её итог
    /// (из журнала) уходит нейросети.
    llm_tool: RefCell<Option<String>>,
    /// Голосовые команды последних минут — в сведения вопроса нейросети.
    recent_commands: RefCell<RecentCommands>,
    /// Настроение Джарвиса (`[character] mood`, нужна нейросеть).
    mood: RefCell<Option<jarvis_app::character::MoodKeeper>>,
    /// Что показано в окне и когда проверялось.
    mood_shown: Cell<Option<&'static str>>,
    mood_checked: Cell<Option<Instant>>,
    /// Инициатива (`[character] initiative`, нужна нейросеть) и когда проверялась.
    initiative: Option<jarvis_app::initiative::Initiative>,
    initiative_checked: Instant,
    /// Окно с вопросом и ответом (`llm.show_window`) и когда его закрыть.
    text_window: Option<AnswerWindow>,
    text_window_close_at: Option<Instant>,
    /// Задача Клоду (одна) и номер последней: события старой — в никуда.
    claude: Option<ClaudeJob>,
    claude_generation: u64,
    /// Сообщения о задаче голосом, ждущие, пока Джарвис освободится.
    claude_voice: VecDeque<VoiceNote>,
    /// Сессия последней задачи и её папка — «покажи задачу».
    claude_last: Option<(String, PathBuf)>,
    /// Ход последней задачи для главного окна.
    task_panel: Option<TaskPanel>,
    timers: Timers,
    /// Сработавшие таймеры, ждущие сигнала (фраза после сигнала).
    alarms: VecDeque<String>,
    /// Сигнал прозвучал — эта фраза следом.
    alarm_speech: Option<String>,
    /// Тихий режим: команды выполняются, но ни звука — ни ответов пакета, ни
    /// синтеза, ни сигнала таймера (ответ нейросети — в окне).
    quiet: bool,
    alarm_clip: Clip,
    toast_icon: Option<PathBuf>,
    /// Варианты фраз синтеза (не повторять последние, иногда — с шуткой).
    phrasing: Phrasing,
}

impl Core {
    pub fn start(p: CoreParams, events: Sender<CoreMsg>) -> anyhow::Result<Self> {
        // Player создаётся здесь: поток вывода звука нельзя передавать между потоками.
        let player =
            Player::new(&p.pack, p.config.voice.volume).context("вывод звука не открылся")?;
        let gate = Arc::new(MuteGate::default());
        let pipeline_events = events.clone();
        let pipeline = Pipeline::spawn(
            p.settings,
            Box::new(move |event| {
                let _ = pipeline_events.send(CoreMsg::Pipeline(event));
            }),
            Arc::clone(&gate),
        )
        .context("не удалось запустить поток слуха")?;
        // Самопроверка: что известно уже сейчас; слух, микрофон и голос
        // сообщат о себе событиями.
        let voice_missing = p.config.voice.tts_voice().is_some() && p.voice.is_none();
        let mut startup = StartupCheck::new(Instant::now(), p.voice.is_some());
        startup.add_commands(&p.registry.errors);
        if voice_missing {
            startup.voice(Some(format!(
                "голоса «{}» нет в папке моделей",
                p.config.voice.tts.trim()
            )));
        }
        if p.config.llm.enabled && !matches!(jarvis_llm::secrets::api_key(), Ok(Some(_))) {
            startup.add(Issue::NoLlmKey);
        }
        let speech = p.voice.and_then(|voice| {
            let speech_events = events.clone();
            Speech::spawn(
                voice.name,
                voice.model,
                voice.params,
                voice.stress,
                Box::new(move |event| {
                    let _ = speech_events.send(CoreMsg::Speech(event));
                }),
            )
            .inspect_err(|e| tracing::error!(error = %e, "не удалось запустить поток синтеза"))
            .ok()
        });
        let memory = (p.config.llm.enabled && p.config.memory.enabled)
            .then(|| {
                let m = &p.config.memory;
                Memory::open(&p.data_dir, m.encrypt, m.max_facts)
                    .inspect(|memory| {
                        tracing::info!(facts = memory.facts().len(), "долгая память открыта")
                    })
                    .map_err(|e| {
                        let why = jarvis_core::error_chain(&e);
                        tracing::error!(error = %why, "долгая память не открылась — работаю без неё");
                        startup.add(Issue::Memory(why));
                    })
                    .ok()
            })
            .flatten();
        let brain = p
            .config
            .llm
            .enabled
            .then(|| {
                spawn_brain(
                    &p.config,
                    &p.registry,
                    &p.data_dir,
                    memory.is_some(),
                    events.clone(),
                )
            })
            .flatten();
        if let (Some(brain), Some(memory)) = (&brain, &memory) {
            brain.set_memory(memory.prompt_block_with_notes(&p.registry.note_files()));
        }
        let nlu = &p.config.nlu;
        Ok(Self {
            state: State::Idle,
            timings: Timings {
                listen: Duration::from_secs_f32(p.config.wake.listen_secs),
                follow_up: Duration::from_secs(u64::from(p.config.session.follow_up_secs)),
                ask: ASK_TIMEOUT,
                dialog: None,
            },
            pipeline,
            player,
            pack: p.pack,
            gate,
            registry: p.registry,
            resolver: p.resolver,
            early: EarlyDecider::new(
                nlu.early_score,
                Duration::from_millis(u64::from(nlu.early_stable_ms)),
            ),
            system: Arc::new(PlatformSystem),
            dry_run: p.config.general.dry_run,
            permissions: p.permissions,
            journal: p.journal,
            config: p.config.clone(),
            commands_dir: p.commands_dir,
            wake_matcher: p.wake_matcher,
            cancel: None,
            events,
            generation: 0,
            executing: None,
            approval: None,
            pending: None,
            dialog: None,
            ask_generation: 0,
            ui: p.ui,
            waker: p.waker,
            problem: None,
            mic: MicWatch::new(p.config.audio.warn_silent_mic),
            ready: false,
            speech,
            speech_ready: false,
            speech_id: 0,
            speaking: None,
            asking_aloud_until: None,
            clarifying: false,
            spoke_pending: Duration::ZERO,
            greeted: false,
            startup: Some(startup),
            startup_report: None,
            choice: None,
            warn_elevated: p.elevated,
            brain,
            answer: None,
            llm_generation: 0,
            llm_answered: None,
            llm_asked: false,
            held: None,
            after_wake: false,
            dictation: None,
            last_utterance: None,
            wake_utterance: None,
            llm_commands: VecDeque::new(),
            memory,
            memory_forget: VecDeque::new(),
            memory_day: None,
            memory_pending: None,
            planner_queue: VecDeque::new(),
            planner_pending: None,
            data_dir: p.data_dir.clone(),
            last_activity: Instant::now(),
            sleep_job: None,
            sleep_next: Instant::now(),
            sleep_manual: None,
            llm_today: None,
            limit_warned: None,
            llm_tool: RefCell::new(None),
            recent_commands: RefCell::new(RecentCommands::default()),
            mood: RefCell::new(
                (p.config.llm.enabled && p.config.character.mood).then(|| {
                    jarvis_app::character::MoodKeeper::open(&p.data_dir.join("mood.json"))
                }),
            ),
            mood_shown: Cell::new(None),
            mood_checked: Cell::new(None),
            initiative: (p.config.llm.enabled && p.config.character.initiative)
                .then(jarvis_app::initiative::Initiative::default),
            initiative_checked: Instant::now(),
            text_window: None,
            text_window_close_at: None,
            claude: None,
            claude_generation: 0,
            claude_voice: VecDeque::new(),
            claude_last: None,
            task_panel: None,
            timers: Timers::default(),
            alarms: VecDeque::new(),
            alarm_speech: None,
            quiet: false,
            alarm_clip: timer::alarm_clip(),
            toast_icon: p.toast_icon,
            phrasing: Phrasing::new(),
        })
    }

    pub fn run(&mut self, rx: Receiver<CoreMsg>) {
        loop {
            match rx.recv_timeout(CORE_TICK) {
                Ok(CoreMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(CoreMsg::TogglePause) => self.apply(Event::TogglePause),
                Ok(CoreMsg::ToggleQuiet) => {
                    let on = !self.quiet;
                    self.set_quiet(on);
                }
                Ok(CoreMsg::EmergencyStop) => self.emergency_stop(Stop::Hotkey),
                Ok(CoreMsg::ForgetPermissions) => self.forget_permissions("трей"),
                Ok(CoreMsg::WindowCommands) => self.send_window_commands(),
                Ok(CoreMsg::WindowMemory) => self.send_window_memory(None),
                Ok(CoreMsg::MemoryEdit { action, id }) => self.memory_edit(&action, id),
                Ok(CoreMsg::CommandsChanged) => {
                    self.reload_commands("редактор команд");
                    self.send_window_commands();
                }
                Ok(CoreMsg::SetPermission { id, value }) => {
                    self.set_permission(&id, &value);
                    self.send_window_commands();
                }
                Ok(CoreMsg::Panel(action)) => self.on_panel(action),
                Ok(CoreMsg::ReloadCommands) => {
                    let ok = self.reload_commands("трей");
                    self.play(if ok { Reply::Done } else { Reply::Failed });
                }
                Ok(CoreMsg::PlaySound(sound)) => self.play_sound(&sound),
                Ok(CoreMsg::Speech(event)) => self.on_speech(event),
                Ok(CoreMsg::Brain(event)) => self.on_brain(event),
                Ok(CoreMsg::Sleep(result)) => self.on_sleep(result),
                Ok(CoreMsg::NoteReady(result)) => self.on_note_ready(result),
                Ok(CoreMsg::NoteDone(result)) => self.on_note_done(result),
                Ok(CoreMsg::Claude { generation, event }) => self.on_claude(generation, event),
                Ok(CoreMsg::Pipeline(event)) => self.on_pipeline(event),
                Ok(CoreMsg::ActionDone { generation, result }) => {
                    self.on_action_done(generation, result)
                }
                Ok(CoreMsg::DialogAnswer { generation, button }) => {
                    self.on_dialog(generation, button)
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.on_tick();
        }
        if let Some(mut dialog) = self.dialog.take() {
            dialog.close();
        }
        // Выход — задача Клоду завершается (и сама — Job Object закроется с процессом).
        self.cancel_claude("выход");
        self.player.stop();
        // Pipeline при удалении останавливает поток и освобождает микрофон.
    }

    fn on_tick(&mut self) {
        // Сменилось устройство вывода — переоткрыть, не дожидаясь ответа.
        self.player.maintain();
        let now = Instant::now();
        if self.state.accepts_commands()
            && let Some((utterance, id)) = self.early.poll(now)
        {
            tracing::debug!(utterance, %id, "раннее решение по частичному тексту");
            let score = self.early_score();
            self.command(id, String::new(), score, SlotValues::new(), now);
        }
        self.tick_held(now);
        if self
            .mood_checked
            .get()
            .is_none_or(|at| now.duration_since(at) >= MOOD_CHECK_EVERY)
        {
            self.show_mood();
            // Запись — здесь, а не на каждой фразе: не задерживает команды.
            if let Some(mood) = self.mood.borrow_mut().as_mut() {
                mood.flush();
            }
        }
        self.tick_answer(now);
        self.next_llm_command(now);
        self.tick_dictation(now);
        self.tick_claude(now);
        self.tick_timers(now);
        self.tick_startup(now);
        self.tick_mic_notice();
        self.tick_sleep(now);
        self.tick_initiative(now);
        if self.text_window_close_at.is_some_and(|at| now >= at) {
            self.text_window_close_at = None;
            if let Some(window) = self.text_window.take() {
                window.close();
            }
        }
        if let Some(running) = &self.executing
            && running.started.elapsed() > running.deadline
        {
            tracing::error!(command = %running.id, deadline = ?running.deadline, "действие не ответило вовремя");
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            }
            if let Some(running) = self.executing.take() {
                self.write_journal(
                    &running.approval,
                    &running.id,
                    "failed",
                    Some("тайм-аут".into()),
                );
            }
            self.generation += 1;
            self.apply(Event::ActionFinished {
                reply: Some(Reply::Failed),
            });
        }
        self.apply(Event::Tick);
    }

    fn early_score(&self) -> f32 {
        1.0
    }

    // ---------- события слуха ----------

    fn on_pipeline(&mut self, event: PipelineEvent) {
        match event {
            PipelineEvent::Ready { load_time } => {
                tracing::info!(
                    ms = load_time.as_millis() as u64,
                    "модели загружены и прогреты"
                );
                self.ready = true;
                // Поток слуха (заново после сбоя) — его сторож прежнего не помнит.
                self.mic.on_restart();
                if let Some(check) = self.startup.as_mut() {
                    check.models_ready();
                }
                self.refresh_ui();
                if !std::mem::replace(&mut self.greeted, true) && self.config.general.greet_on_start
                {
                    self.greet();
                }
            }
            PipelineEvent::Listening {
                device,
                sample_rate,
            } => {
                tracing::info!(%device, sample_rate, "слушаю");
                self.mic.on_listening();
                if let Some(check) = self.startup.as_mut() {
                    check.mic(None);
                }
                self.problem = None;
                self.send_ui(UiMsg::Mic(device));
                self.refresh_ui();
            }
            PipelineEvent::Wake(wake) => self.on_wake(wake),
            PipelineEvent::Transcript(t) => self.on_transcript(t),
            // Человек начал говорить — ожидание команды не обрывается, пока
            // слова ещё не распознаны.
            PipelineEvent::Voice => {
                if self.state.accepts_commands() {
                    self.apply(Event::UserSpeaking);
                }
            }
            PipelineEvent::Rejected {
                heard,
                similarity,
                threshold,
                level_db,
            } => {
                tracing::info!(
                    %heard,
                    similarity,
                    threshold,
                    level_db = format_args!("{level_db:.0}"),
                    "«Джарвис» сказал не ваш голос — игнорирую"
                );
            }
            PipelineEvent::CaptureLost(why) => {
                tracing::warn!(%why, "микрофон недоступен, пробую снова");
                if let Some(check) = self.startup.as_mut() {
                    check.mic(Some(why.clone()));
                }
                self.problem = Some(why);
                self.refresh_ui();
            }
            PipelineEvent::MicAlive => {
                tracing::debug!("микрофон прислал звук");
                self.mic.on_alive();
            }
            PipelineEvent::MicSilent { device, secs } => {
                tracing::warn!(%device, secs, "микрофон присылает полную тишину — выключен на гарнитуре?");
                if let Some(warning) = self.mic.on_silent(&device, secs, self.quiet) {
                    // Без звука — только если следом прозвучит фраза.
                    let silent = !self.quiet && self.speech.is_some();
                    notify::notify(
                        self.toast_icon.clone(),
                        warning.title,
                        warning.body,
                        notify::MIC_TAG,
                        silent,
                    );
                }
                self.refresh_ui();
            }
            PipelineEvent::MicRestored => {
                tracing::info!("микрофон снова слышит звук");
                self.mic.on_restored();
                self.refresh_ui();
            }
            PipelineEvent::Fatal(why) => {
                tracing::error!(%why, "слух не работает");
                if let Some(check) = self.startup.as_mut() {
                    check.mic(Some(why.clone()));
                }
                self.problem = Some(why);
                self.refresh_ui();
            }
        }
    }

    /// Продолжения оборванной фразы не было — понять её как есть.
    fn tick_held(&mut self, now: Instant) {
        if self.held.as_ref().is_none_or(|h| now < h.until) {
            return;
        }
        let Some(held) = self.held.take() else {
            return;
        };
        if !self.state.accepts_commands() {
            return;
        }
        tracing::info!(text = %held.text, "продолжения не было — понимаю фразу как есть");
        let best = match self.resolver.resolve(&held.text) {
            Resolution::NotUnderstood { best } => best,
            _ => None,
        };
        if self.wants_llm(&held.text) {
            self.ask_llm(&held.text, best, now);
        } else {
            tracing::info!(?best, "не понял");
            self.apply(Event::NotUnderstood);
        }
    }

    fn on_wake(&mut self, wake: WakeEvent) {
        // Диктовка и «Запускаю, сэр?»: «Джарвис» — часть сказанного (указание
        // Джарвису в задаче Клоду, «Джарвис, да»), а не новый разговор — без
        // «Да, сэр» посреди фразы, слово остаётся в тексте.
        let dictating = self
            .dictation
            .as_ref()
            .is_some_and(|d| d.listening.is_some());
        if (dictating || self.claude_confirming()) && matches!(self.state, State::Listening { .. })
        {
            tracing::info!(heard = %wake.heard, "«Джарвис» внутри диктовки — не прерываю");
            return;
        }
        // Джарвис собрался заговорить сам, но ещё молчит — человек позвал
        // первым: его слово важнее.
        if self
            .answer
            .as_ref()
            .is_some_and(|a| a.initiative && !a.spoken && !a.text_arrived)
        {
            tracing::info!("инициатива отменена: позвали первым");
            if let Some(brain) = &self.brain {
                brain.cancel();
            }
            self.answer = None;
            self.pipeline.set_barge_in(false);
            if let Some(window) = self.text_window.take() {
                window.close();
            }
            self.apply(Event::InitiativeDropped);
        }
        let answering = matches!(
            self.state,
            State::Idle
                | State::Listening { .. }
                | State::FollowUp { .. }
                | State::Conversation { .. }
        );
        if !answering {
            // Промолчит — пусть в логе будет видно почему.
            tracing::info!(heard = %wake.heard, state = ?self.state, "«Джарвис» услышан, но сейчас не отвечаю");
        }
        self.apply(Event::WakeWord);
        if answering {
            self.last_activity = Instant::now();
            self.refresh_canon();
            self.after_wake = true;
            self.wake_utterance = None;
            self.held = None;
            // Пока человек договаривает команду, голос успеет загрузиться —
            // вдруг понадобится вопрос-разрешение с подробностями.
            if let Some(speech) = &self.speech
                && self.config.voice.spoken_details
            {
                speech.prepare();
            }
            tracing::info!(
                heard = %wake.heard,
                voice = ?wake.similarity,
                verify_ms = wake.verify_time.as_millis() as u64,
                reply_ms = wake.detected_at.elapsed().as_millis() as u64,
                level_db = format_args!("{:.0}", wake.level_db),
                "«Джарвис» — отвечаю"
            );
        }
    }

    fn on_transcript(&mut self, mut t: Transcript) {
        self.last_utterance = Some(t.utterance);
        if matches!(self.state, State::Idle | State::Paused) {
            self.early.clear();
            return;
        }
        // Первая фраза после «Джарвис» начинается с него самого — как бы его
        // ни записал распознаватель («гарвес», «с»), это не команда.
        if std::mem::take(&mut self.after_wake) {
            self.wake_utterance = Some(t.utterance);
        }
        if self.wake_utterance == Some(t.utterance) {
            t.text = self.resolver.strip_wake_lead(&t.text);
        }
        let now = Instant::now();
        let mut resolution = self.resolver.resolve(&t.text);

        // «Стоп» — в любом активном состоянии, даже во время вопроса и действия.
        // По частичному тексту — только точное слово: «сто…» ещё может
        // оказаться «столом», а не «стопом».
        // Пока Джарвис отвечает, распознаватель может слышать и его голос из
        // колонок — «стоп» тогда в конце чужой фразы: проверяем и хвост.
        let stop_in_tail = matches!(self.state, State::Executing) && {
            let words = jarvis_audio::wake::normalize_words(&t.text);
            (1..=2.min(words.len())).any(|n| {
                let tail = words[words.len() - n..].join(" ");
                matches!(self.resolver.resolve(&tail), Resolution::Command { id, score, .. }
                    if id == BUILTIN_STOP && score >= EXACT_SCORE)
            })
        };
        if stop_in_tail
            || matches!(&resolution, Resolution::Command { id, score, .. }
            if id == BUILTIN_STOP && (t.is_final || *score >= EXACT_SCORE))
        {
            self.emergency_stop(Stop::Voice);
            return;
        }

        if matches!(self.state, State::AskingPermission { .. }) {
            if let Some(reply) = parse_reply(&t.text) {
                tracing::info!(text = %t.text, ?reply, "ответ голосом");
                let offer_always = self.pending.as_ref().is_some_and(|p| p.offer_always);
                let answer = match reply {
                    PermissionReply::Yes => Answer::Once,
                    PermissionReply::Always if offer_always => Answer::Always,
                    PermissionReply::Always => Answer::Once,
                    PermissionReply::No => Answer::No,
                    PermissionReply::Never => Answer::Never,
                };
                self.answer(answer, AnswerSource::Voice);
            }
            return;
        }

        // «Запускаю, сэр?» — ждём только «да» или «нет».
        if self.claude_confirming() && matches!(self.state, State::Listening { .. }) {
            if !t.text.trim().is_empty() {
                self.send_ui(UiMsg::Heard(t.text.clone()));
                self.apply(Event::UserSpeaking);
            }
            if t.is_final
                && let Some(reply) = parse_reply(&t.text)
            {
                tracing::info!(text = %t.text, ?reply, "задача Клоду — ответ на «Запускаю?»");
                self.on_claude_confirm(matches!(
                    reply,
                    PermissionReply::Yes | PermissionReply::Always
                ));
            }
            return;
        }

        // Диктовка: всё сказанное — текст заметки, не команды.
        if self.dictation.is_some() && matches!(self.state, State::Listening { .. }) {
            self.on_dictation(&t, now);
            return;
        }

        if !self.state.accepts_commands() {
            return;
        }
        if !t.is_final {
            tracing::trace!(text = %t.text, ?resolution, "частичный текст");
            if !t.text.trim().is_empty() {
                self.send_ui(UiMsg::Heard(t.text.clone()));
                self.apply(Event::UserSpeaking);
                // Продолжение оборванной фразы ещё звучит — ждать его конца.
                if let Some(held) = &mut self.held {
                    held.until = held.until.max(now + PHRASE_HOLD);
                }
            }
            // Ответ на вопрос — только по итогу фразы: короткое «кс» по началу
            // фразы не отличить, а чужая команда не должна сработать раньше ответа.
            // Так же — продолжение оборванной фразы: решать по склеенной.
            if self.choice.is_some() || self.held.is_some() {
                return;
            }
            let instant = self.resolver.instant(&t.text, &resolution);
            let score = match &resolution {
                Resolution::Command { score, .. } => *score,
                _ => 1.0,
            };
            if let Some(id) = self
                .early
                .on_partial(t.utterance, &t.text, &resolution, instant, now)
            {
                tracing::debug!(text = %t.text, %id, "решение по началу фразы");
                // Решение по началу фразы бывает только у команд без слотов.
                self.command(id, t.text, score, SlotValues::new(), now);
            }
            return;
        }
        if !t.text.trim().is_empty() {
            self.send_ui(UiMsg::Heard(t.text.clone()));
        }
        if !self.early.on_final(t.utterance) {
            return; // по этой фразе команда уже выполнена раньше
        }
        if let Some(choice) = &self.choice
            && let Some((id, score)) = choice.resolve(&self.resolver.strip_wake(&t.text))
        {
            tracing::info!(text = %t.text, %id, score, "ответ на вопрос");
            self.choice = None;
            self.command(id, t.text, score, SlotValues::new(), now);
            return;
        }
        // Продолжение фразы, оборванной на «…завтра в»: склеить и понять заново
        // (и команду: «поставь таймер на» + «пять минут»).
        if !t.text.trim().is_empty()
            && let Some(held) = self.held.take()
        {
            t.text = format!("{} {}", held.text, t.text);
            resolution = self.resolver.resolve(&t.text);
            tracing::info!(text = %t.text, "продолжение оборванной фразы");
        }
        tracing::info!(text = %t.text, ?resolution, "фраза");
        match resolution {
            Resolution::Command { id, score, slots } => self.command(id, t.text, score, slots, now),
            Resolution::Ambiguous { first, second } if is_dialog_pair(&first, &second) => {
                // «Включи / выключи режим диалога» — решает состояние, не вопрос.
                tracing::info!("режим диалога: включи или выключи — решаю по состоянию");
                self.command(
                    BUILTIN_DIALOG_ON.to_owned(),
                    t.text,
                    1.0,
                    SlotValues::new(),
                    now,
                );
            }
            Resolution::Ambiguous { first, second } if is_quiet_pair(&first, &second) => {
                let id = if self.quiet {
                    BUILTIN_QUIET_OFF
                } else {
                    BUILTIN_QUIET_ON
                };
                tracing::info!(%id, "тихий режим: включи или выключи — решаю по состоянию");
                self.command(id.to_owned(), t.text, 1.0, SlotValues::new(), now);
            }
            Resolution::Ambiguous { first, second } => {
                tracing::info!(%first, %second, "неоднозначно — переспрашиваю");
                // Уточняющий вопрос — только после «Джарвис»: в FOLLOW_UP
                // непонятная фраза — скорее посторонний разговор.
                if matches!(self.state, State::Listening { .. }) {
                    let text = speech::clarify_text(
                        &spoken_phrase(&self.registry, &first),
                        &spoken_phrase(&self.registry, &second),
                    );
                    self.clarifying = self.speak(text, Purpose::Clarify);
                }
                self.apply(Event::NotUnderstood);
                self.clarifying = false;
            }
            Resolution::NotUnderstood { best } => {
                if hangs(&t.text)
                    && (matches!(self.state, State::Listening { .. }) || self.wants_llm(&t.text))
                {
                    tracing::info!(text = %t.text, "фраза оборвана на служебном слове — жду продолжения");
                    self.held = Some(HeldPhrase {
                        text: t.text,
                        until: now + PHRASE_HOLD,
                    });
                    self.apply(Event::UserSpeaking);
                    return;
                }
                if self.wants_llm(&t.text) {
                    self.ask_llm(&t.text, best, now);
                    return;
                }
                tracing::info!(?best, "не понял");
                self.apply(Event::NotUnderstood);
            }
            Resolution::OutOfRange { id } => {
                tracing::info!(%id, text = %t.text, "значение вне допустимого диапазона");
                self.apply(Event::InvalidValue);
            }
            Resolution::Empty => {}
        }
    }

    // ---------- команды и разрешения ----------

    fn command(&mut self, id: String, text: String, score: f32, slots: SlotValues, at: Instant) {
        self.early.clear();
        self.held = None;
        // Команда, которую попросила нейросеть, — не слова пользователя.
        if self.llm_tool.borrow().is_none() {
            self.mood_user(&text);
        }
        // Команда — значит, вопрос нейросети уже не ждёт ответа.
        self.llm_asked = false;
        self.last_activity = Instant::now();
        let heard = Heard {
            text,
            score,
            slots,
            at,
        };

        if id == BUILTIN_STOP {
            self.emergency_stop(Stop::Voice);
            return;
        }
        if id == BUILTIN_SLEEP {
            // Безвредная встроенная — без вопроса. Включить снова — щелчок по
            // реактору или «Пауза» в трее (голосом нельзя: микрофон выключен).
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            self.write_journal(&approval, &id, "ok", None);
            if !self.speak("Отключаюсь, сэр.".into(), Purpose::Notice) {
                self.play(Reply::Done);
            }
            self.apply(Event::Pause);
            return;
        }
        if id == BUILTIN_QUIET_ON || id == BUILTIN_QUIET_OFF {
            // Безвредные встроенные — без вопроса; дальше — как выполненная
            // команда (ожидание следующей), но без «Запрос выполнен».
            let on = id == BUILTIN_QUIET_ON;
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            let changed = on != self.quiet;
            self.write_journal(&approval, &id, if changed { "ok" } else { "nothing" }, None);
            self.apply(Event::Question);
            self.apply(Event::ActionFinished { reply: None });
            if changed {
                self.set_quiet(on);
            }
            return;
        }
        if id == BUILTIN_CLOSE_ANSWER {
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            let closed = self.text_window.take().is_some_and(|w| {
                w.close();
                true
            });
            self.text_window_close_at = None;
            self.write_journal(&approval, &id, if closed { "ok" } else { "nothing" }, None);
            // Молча, как выполненная команда: дальше — ожидание следующей.
            self.apply(Event::Question);
            self.apply(Event::ActionFinished { reply: None });
            return;
        }
        if id == BUILTIN_NEW_TOPIC {
            // Безвредная встроенная — без вопроса. Долгая память не трогается.
            tracing::info!(
                had_brain = self.brain.is_some(),
                "новая тема — разговор забыт"
            );
            if let Some(brain) = &self.brain {
                brain.forget();
            }
            self.recent_commands.borrow_mut().clear();
            // Следующий вопрос — уже на новую тему, можно без «Джарвис».
            self.llm_answered = Some(Instant::now());
            self.llm_asked = false;
            self.apply(Event::Question);
            let text = self.phrasing.say(&phrasing::NEW_TOPIC, &[]);
            self.say_or(Some(Reply::Done), &text);
            self.apply(Event::ActionFinished { reply: None });
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            self.write_journal(&approval, &id, "ok", None);
            return;
        }
        if id == BUILTIN_TIMER_SET || id == BUILTIN_TIMER_STATUS || id == BUILTIN_TIMER_CANCEL {
            let result = self.timer_builtin(&id, &heard.slots);
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            self.write_journal(&approval, &id, result, None);
            return;
        }
        if id == BUILTIN_CLAUDE_STATUS || id == BUILTIN_CLAUDE_CANCEL || id == BUILTIN_CLAUDE_OPEN {
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            let result = self.claude_builtin(&id);
            self.write_journal(&approval, &id, result, None);
            return;
        }
        if id == BUILTIN_RELOAD_COMMANDS {
            // Безвредная встроенная команда — без вопроса.
            let ok = self.reload_commands("голос");
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            self.write_journal(&approval, &id, if ok { "ok" } else { "failed" }, None);
            self.play(if ok { Reply::Done } else { Reply::Failed });
            return;
        }
        if id == BUILTIN_DIALOG_ON || id == BUILTIN_DIALOG_OFF {
            // Безвредные встроенные — без вопроса. В режиме диалога любая из
            // фраз — выход: включать включённое незачем, а «включи» и
            // «выключи» распознаватель путает (две буквы разницы).
            let on = id == BUILTIN_DIALOG_ON && self.timings.dialog.is_none();
            tracing::info!(on, "режим диалога");
            self.timings.dialog = on
                .then(|| Duration::from_secs(u64::from(self.config.session.dialog_idle_mins) * 60));
            let approval = Approval {
                heard,
                note: PermissionNote::Builtin,
                answered_by: None,
            };
            self.write_journal(&approval, &id, "ok", None);
            self.apply(if on {
                Event::DialogStart
            } else {
                Event::DialogEnd
            });
            return;
        }
        if id == BUILTIN_MEMORY_FORGET {
            // Сюда не попадает: вопрос задаёт `next_memory_forget`.
            tracing::warn!("«забыть из памяти» без просьбы нейросети — пропускаю");
            return;
        }
        if id == BUILTIN_FORGET_PERMISSIONS {
            // Встроенная, но необратимая — с подтверждением (раздел 2.2).
            self.pending = Some(Pending {
                id: id.clone(),
                heard,
                offer_always: false,
            });
            self.apply(Event::NeedPermission(id));
            return;
        }
        let Some(command) = self.registry.get(&id) else {
            tracing::error!(%id, "команды нет в реестре");
            return;
        };

        if self.dry_run {
            self.approval = Some(Approval {
                heard,
                note: PermissionNote::DryRun,
                answered_by: None,
            });
            self.apply(Event::Command(id));
            return;
        }

        match self.permissions.verdict(command) {
            Verdict::Allowed => {
                self.approval = Some(Approval {
                    heard,
                    note: PermissionNote::Saved,
                    answered_by: None,
                });
                self.apply(Event::Command(id));
            }
            Verdict::Denied => {
                tracing::info!(%id, "запрещено вами («никогда») — не выполняю");
                let approval = Approval {
                    heard,
                    note: PermissionNote::SavedNever,
                    answered_by: None,
                };
                self.write_journal(&approval, &id, "not_executed", None);
                self.play(Reply::Denied);
            }
            Verdict::Ask { offer_always } => {
                tracing::info!(%id, offer_always, "спрашиваю разрешение");
                self.pending = Some(Pending {
                    id: id.clone(),
                    heard,
                    offer_always,
                });
                self.apply(Event::NeedPermission(id));
            }
        }
    }

    fn on_dialog(&mut self, generation: u64, button: Option<i32>) {
        if generation != self.ask_generation
            || !matches!(self.state, State::AskingPermission { .. })
        {
            return; // окно уже закрыто ответом голосом или тайм-аутом
        }
        let answer = match button {
            Some(BUTTON_YES) => Answer::Once,
            Some(BUTTON_ALWAYS) => Answer::Always,
            Some(BUTTON_NEVER) => Answer::Never,
            // «Нет», крестик, Esc.
            _ => Answer::No,
        };
        tracing::info!(?answer, "ответ кнопкой");
        self.answer(answer, AnswerSource::Button);
    }

    fn answer(&mut self, answer: Answer, source: AnswerSource) {
        self.llm_asked = false;
        let Some(pending) = self.pending.take() else {
            return;
        };
        let note = match answer {
            Answer::Once => PermissionNote::Once,
            Answer::Always => PermissionNote::Always,
            Answer::No => PermissionNote::No,
            Answer::Never => PermissionNote::Never,
        };
        if !is_builtin(&pending.id)
            && let Some(command) = self.registry.get(&pending.id)
            && let Err(e) = self.permissions.record(command, answer)
        {
            tracing::error!(error = %jarvis_core::error_chain(&e), "не удалось сохранить разрешение");
        }
        let approval = Approval {
            heard: pending.heard,
            note: if is_builtin(&pending.id) && answer.allows() {
                PermissionNote::Builtin
            } else {
                note
            },
            answered_by: Some(source),
        };
        if answer.allows() {
            self.approval = Some(approval);
            self.apply(Event::PermissionGranted(pending.id));
        } else {
            self.write_journal(&approval, &pending.id, "not_executed", None);
            self.apply(Event::PermissionDenied);
        }
    }

    fn ask_user(&mut self, id: &str) {
        self.ask_generation += 1;
        let generation = self.ask_generation;
        let offer_always = self.pending.as_ref().is_some_and(|p| p.offer_always);
        let slots = self
            .pending
            .as_ref()
            .map(|p| p.heard.slots.clone())
            .unwrap_or_default();
        let memory_question = if id == BUILTIN_MEMORY_FORGET {
            match self.memory_forget_question() {
                Some(question) => Some(question),
                None => return,
            }
        } else if id == BUILTIN_PLANNER_ADD {
            match self.planner_question() {
                Some(question) => Some(question),
                None => return,
            }
        } else {
            None
        };
        let question = if let Some((text, _)) = &memory_question {
            text.clone()
        } else if id == BUILTIN_FORGET_PERMISSIONS {
            speech::ask_forget_permissions_text()
        } else {
            match self.registry.get(id) {
                Some(command) => speech::ask_text(command, &slots),
                None => return,
            }
        };
        // Без голоса синтеза звучит «ask» из звукового пакета (см. `apply`).
        self.speak(question, Purpose::Ask(generation));
        let spec = if let Some((_, spec)) = memory_question {
            spec
        } else if id == BUILTIN_FORGET_PERMISSIONS {
            DialogSpec {
                title: "Джарвис — подтверждение".into(),
                heading: "Забыть все разрешения?".into(),
                text: "Джарвис снова будет спрашивать перед каждой командой.\n\nОтветьте голосом («да» / «нет») или кнопкой."
                    .into(),
                buttons: vec![
                    DialogButton { id: BUTTON_YES, label: "Да, забыть".into() },
                    DialogButton { id: BUTTON_NO, label: "Нет".into() },
                ],
                default_button: BUTTON_NO,
            }
        } else {
            let Some(command) = self.registry.get(id) else {
                return;
            };
            permission_dialog(command, offer_always, &slots)
        };
        let events = self.events.clone();
        match jarvis_platform::show_dialog(spec, move |button| {
            let _ = events.send(CoreMsg::DialogAnswer { generation, button });
        }) {
            Ok(handle) => self.dialog = Some(handle),
            // Без окна остаётся ответ голосом — работаем дальше.
            Err(e) => tracing::error!(error = %e, "не удалось показать окно-вопрос"),
        }
    }

    fn close_dialog(&mut self) {
        self.ask_generation += 1;
        // Ответили кнопкой, пока вопрос ещё звучит, — договаривать незачем.
        if self
            .asking_aloud_until
            .take()
            .is_some_and(|until| Instant::now() < until)
        {
            self.player.stop();
        }
        if let Some(mut dialog) = self.dialog.take() {
            dialog.close();
        }
    }

    // ---------- выполнение ----------

    fn execute(&mut self, id: &str) {
        self.generation += 1;
        let generation = self.generation;
        let approval = self.approval.take().unwrap_or(Approval {
            heard: Heard {
                text: String::new(),
                score: 0.0,
                slots: SlotValues::new(),
                at: Instant::now(),
            },
            note: PermissionNote::Saved,
            answered_by: None,
        });

        if id == BUILTIN_PLANNER_ADD {
            self.execute_planner_add(generation, approval);
            return;
        }
        if id == BUILTIN_MEMORY_FORGET {
            self.executing = Some(Running {
                id: id.to_owned(),
                command: None,
                started: Instant::now(),
                deadline: ACTION_TIMEOUT,
                approval,
            });
            let result = self.execute_memory_forget();
            let _ = self.events.send(CoreMsg::ActionDone { generation, result });
            return;
        }
        if id == BUILTIN_FORGET_PERMISSIONS {
            self.executing = Some(Running {
                id: id.to_owned(),
                command: None,
                started: Instant::now(),
                deadline: ACTION_TIMEOUT,
                approval,
            });
            let result = match self.permissions.forget_all() {
                Ok(n) => {
                    tracing::info!(forgotten = n, "разрешения забыты (голосом)");
                    Ok(Outcome::Done)
                }
                Err(e) => Err(ActionError::Invalid(jarvis_core::error_chain(&e))),
            };
            let _ = self.events.send(CoreMsg::ActionDone { generation, result });
            return;
        }

        let Some(command) = self.registry.get(id).cloned() else {
            return;
        };
        // Слоты подставляются только сейчас — в манифесте и разрешении шаблон.
        let action = command.action.with_slots(&approval.heard.slots);
        tracing::info!(
            command = %command.id,
            action = %action.summary(),
            permission = ?approval.note,
            "выполняю"
        );
        let dry_run = approval.note == PermissionNote::DryRun;
        self.executing = Some(Running {
            id: command.id.clone(),
            command: Some(command.clone()),
            started: Instant::now(),
            deadline: expected_duration(&action),
            approval,
        });

        if dry_run {
            let _ = self.events.send(CoreMsg::ActionDone {
                generation,
                result: Ok(Outcome::Done),
            });
            return;
        }
        let cancel = CancelToken::default();
        self.cancel = Some(cancel.clone());
        let system = Arc::clone(&self.system);
        let events = self.events.clone();
        let dir = command.dir.clone();
        let spawned = std::thread::Builder::new()
            .name("jarvis-action".into())
            .spawn(move || {
                let play_events = events.clone();
                let play = move |sound: Sound| {
                    let _ = play_events.send(CoreMsg::PlaySound(sound));
                };
                let ctx = jarvis_actions::Context {
                    dir: &dir,
                    system: system.as_ref(),
                    cancel: &cancel,
                    play: &play,
                };
                // Паника в действии не должна ронять ядро (раздел 2.5 ТЗ).
                let result =
                    catch_unwind(AssertUnwindSafe(|| jarvis_actions::execute(&action, &ctx)))
                        .unwrap_or_else(|_| {
                            Err(ActionError::Invalid("действие завершилось паникой".into()))
                        });
                let _ = events.send(CoreMsg::ActionDone { generation, result });
            });
        if let Err(e) = spawned {
            let _ = self.events.send(CoreMsg::ActionDone {
                generation,
                result: Err(ActionError::Invalid(format!(
                    "не удалось запустить поток: {e}"
                ))),
            });
        }
    }

    fn on_action_done(&mut self, generation: u64, result: Result<Outcome, ActionError>) {
        if generation != self.generation {
            return; // опоздавший результат уже отменённого действия
        }
        let Some(running) = self.executing.take() else {
            return;
        };
        let reply_choice = running
            .command
            .as_ref()
            .map_or(ReplyChoice::Reply(Reply::Done), |c| c.reply);
        let reply = match result {
            Ok(outcome) => {
                tracing::info!(
                    command = %running.id,
                    action_ms = running.started.elapsed().as_millis() as u64,
                    since_heard_ms = running.approval.heard.at.elapsed().as_millis() as u64,
                    "готово"
                );
                self.write_journal(&running.approval, &running.id, "ok", None);
                match outcome {
                    Outcome::Ask(question) => {
                        self.ask_question(&question);
                        return;
                    }
                    Outcome::Dictate(target) => {
                        self.start_dictation(target);
                        return;
                    }
                    Outcome::ClaudeTask(target) => {
                        self.start_claude_dictation(ClaudeRequest {
                            target,
                            command: running.id.clone(),
                            note: running.approval.note,
                            answered_by: running.approval.answered_by,
                        });
                        return;
                    }
                    Outcome::Play(sound) => {
                        self.play_sound(&sound);
                        None
                    }
                    Outcome::Speak(text) => {
                        // Голоса нет или тихий режим — текст уведомлением.
                        if !self.speak(text.clone(), Purpose::Notice) {
                            notify::notify(
                                self.toast_icon.clone(),
                                "Заметки".into(),
                                text,
                                notify::NOTES_TAG,
                                true,
                            );
                        }
                        None
                    }
                    Outcome::Done => match reply_choice {
                        ReplyChoice::Reply(r) => Some(r),
                        ReplyChoice::Silent => None,
                    },
                }
            }
            Err(e) => {
                tracing::error!(command = %running.id, error = %e, "не удалось");
                self.write_journal(
                    &running.approval,
                    &running.id,
                    "failed",
                    Some(e.to_string()),
                );
                Some(Reply::Failed)
            }
        };
        self.apply(Event::ActionFinished { reply });
    }

    /// «Запиши идею»: открыть заметку и дождаться, пока она точно готова;
    /// «Слушаю, сэр» — позже, в `tick_dictation`. Пока ждём — состояние
    /// «выполняется»: команды не принимаются, «стоп» — да.
    fn start_dictation(&mut self, target: NoteTarget) {
        let (url, title) = match &target.place {
            NotePlace::Keep { url, title } => (url.clone(), title.clone()),
            NotePlace::File(file) => {
                // Файл открывать не нужно: сразу «Слушаю, сэр» (как у задачи Клоду).
                tracing::info!(note = %file.display(), "диктовка в файл заметки — слушаю");
                let now = Instant::now();
                self.dictation = Some(Dictation {
                    target: DictationTarget::Note(target),
                    started: now,
                    listen_at: Some(now + NOTE_SETTLE),
                    listening: None,
                    ignore_upto: None,
                    parts: Vec::new(),
                    heard_at: None,
                    commit_at: None,
                });
                return;
            }
        };
        tracing::info!(note = %title, "диктовка в заметку — открываю заметку");
        let events = self.events.clone();
        let opened = std::thread::Builder::new()
            .name("jarvis-note-open".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(|| jarvis_platform::keep_open_note(&url, &title))
                        .unwrap_or_else(|_| Err("открытие заметки завершилось паникой".into()));
                let _ = events.send(CoreMsg::NoteReady(result));
            });
        if let Err(e) = opened {
            let _ = self.events.send(CoreMsg::NoteReady(Err(format!(
                "не удалось запустить поток: {e}"
            ))));
        }
        self.dictation = Some(Dictation {
            target: DictationTarget::Note(target),
            started: Instant::now(),
            listen_at: None,
            listening: None,
            ignore_upto: None,
            parts: Vec::new(),
            heard_at: None,
            commit_at: None,
        });
    }

    fn on_note_ready(&mut self, result: Result<(), String>) {
        let Some(d) = self.dictation.as_mut() else {
            return; // диктовку уже отменили («стоп»)
        };
        match result {
            Ok(()) => {
                tracing::info!(
                    open_ms = d.started.elapsed().as_millis() as u64,
                    "заметка готова"
                );
                let ready = Instant::now().max(d.started + NOTE_MIN_WAIT);
                d.listen_at = Some(ready + NOTE_SETTLE);
            }
            Err(e) => {
                tracing::warn!(error = %e, "заметка не открылась — диктовки не будет");
                self.dictation = None;
                self.apply(Event::ActionFinished {
                    reply: Some(Reply::Failed),
                });
            }
        }
    }

    fn tick_dictation(&mut self, now: Instant) {
        let Some(d) = self.dictation.as_ref() else {
            return;
        };
        match d.listening {
            None if d.listen_at.is_some_and(|at| now >= at) => self.begin_dictation(),
            None => {}
            Some(_) if d.commit_at.is_some_and(|at| now >= at) => self.commit_dictation(),
            // Пока человек диктует (и первые секунды после «Слушаю, сэр») —
            // не отпускать ожидание: паузы в мысли длиннее обычного.
            Some(since)
                if d.heard_at.is_some() || now.duration_since(since) < DICTATION_START_WAIT =>
            {
                if matches!(self.state, State::Listening { .. }) {
                    self.apply(Event::UserSpeaking);
                }
            }
            Some(_) => {} // молчание — ожидание кончится само («Не расслышал, сэр»)
        }
    }

    /// Заметка готова: распознавание — с чистого листа, «Слушаю, сэр».
    fn begin_dictation(&mut self) {
        let ignore_upto = self.last_utterance;
        if let Some(d) = self.dictation.as_mut() {
            d.listening = Some(Instant::now());
            d.ignore_upto = ignore_upto;
        }
        // Новая фраза: недослушанное до сих пор (хвост «запиши идею») — не текст.
        self.pipeline.set_transcribing(false);
        self.pipeline.set_transcribing(true);
        self.apply(Event::Asked);
        tracing::info!("диктовка — слушаю");
        let text = self.phrasing.say(&phrasing::LISTENING, &[]);
        if !self.speak(text, Purpose::Notice) {
            self.play(Reply::Wake);
        }
    }

    /// Фраза диктовки: копится; пока человек говорит — запись откладывается.
    fn on_dictation(&mut self, t: &Transcript, now: Instant) {
        let Some(d) = self.dictation.as_mut() else {
            return;
        };
        if d.listening.is_none() || d.ignore_upto.is_some_and(|n| t.utterance <= n) {
            return;
        }
        let text = t.text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        d.heard_at = Some(now);
        if t.is_final {
            d.parts.push(text.clone());
            d.commit_at = Some(now + DICTATION_PAUSE);
        } else {
            d.commit_at = None;
        }
        self.send_ui(UiMsg::Heard(text));
        self.apply(Event::UserSpeaking);
    }

    /// Диктовка кончилась — дописать строку с датой и временем в заметку
    /// (в своём потоке).
    fn commit_dictation(&mut self) {
        let Some(d) = self.dictation.take() else {
            return;
        };
        let text = d.parts.join(" ");
        if text.trim().is_empty() {
            return;
        }
        let target = match d.target {
            DictationTarget::Note(target) => target,
            DictationTarget::Claude(request) => {
                self.submit_claude(text.trim().to_owned(), request);
                return;
            }
        };
        let line = format!(
            "{}{} — {}",
            target.prefix,
            jarvis_core::journal::note_stamp(),
            text.trim()
        );
        tracing::info!(note = %target.name(), chars = line.chars().count(), "диктовка — записываю в заметку");
        self.apply(Event::Question);
        let events = self.events.clone();
        let spawned = std::thread::Builder::new()
            .name("jarvis-note".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| match &target.place {
                    NotePlace::Keep { url, title } => {
                        jarvis_platform::keep_append_line(url, title, &line)
                    }
                    NotePlace::File(file) => jarvis_actions::notes::append_entry(file, &line)
                        .map_err(|e| format!("{}: {e}", file.display())),
                })
                .unwrap_or_else(|_| Err("запись завершилась паникой".into()));
                let _ = events.send(CoreMsg::NoteDone(result));
            });
        if let Err(e) = spawned {
            let _ = self.events.send(CoreMsg::NoteDone(Err(format!(
                "не удалось запустить поток: {e}"
            ))));
        }
    }

    fn on_note_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                tracing::info!("записал в заметку");
                // Нейросеть видит последние записи — обновить.
                self.send_memory_block();
                let text = self.phrasing.say(&phrasing::NOTE_SAVED, &[]);
                if !self.speak(text, Purpose::Notice) {
                    self.play(Reply::Done);
                }
                self.apply(Event::ActionFinished { reply: None });
            }
            Err(e) => {
                tracing::warn!(error = %e, "не записал в заметку");
                self.apply(Event::ActionFinished {
                    reply: Some(Reply::Failed),
                });
            }
        }
    }

    // ---------- задача Клоду ----------

    /// «Дай задачу Клоду»: занят — сказать; иначе «Слушаю, сэр» через полсекунды
    /// и диктовка (как у заметки, только без браузера).
    fn start_claude_dictation(&mut self, request: ClaudeRequest) {
        if self.claude.is_some() {
            tracing::info!("задача Клоду уже идёт — новую не принимаю");
            self.say_or(Some(Reply::Failed), "Клод ещё занят прошлой задачей, сэр.");
            self.apply(Event::ActionFinished { reply: None });
            return;
        }
        if ClaudeCli::locate().is_none() {
            tracing::error!("Claude Code (claude.exe) не найден — задачу не принять");
            self.say_or(Some(Reply::Failed), "Не нашёл Claude Code, сэр.");
            self.apply(Event::ActionFinished { reply: None });
            return;
        }
        tracing::info!(dir = %request.target.working_dir.display(), "задача Клоду — слушаю задачу");
        let now = Instant::now();
        self.dictation = Some(Dictation {
            target: DictationTarget::Claude(request),
            started: now,
            listen_at: Some(now + NOTE_SETTLE),
            listening: None,
            ignore_upto: None,
            parts: Vec::new(),
            heard_at: None,
            commit_at: None,
        });
    }

    /// Задача надиктована: короткую — сразу Клоду, длинную (или с
    /// указаниями Джарвису) — сначала в промт.
    fn submit_claude(&mut self, text: String, request: ClaudeRequest) {
        // «гарвес», «джарбес» — это «Джарвис»: так Haiku узнает указания ему.
        let (text, mentions) =
            claude_task::mark_wake_words(&text, |w| self.wake_matcher.matches(w));
        let submission = claude_task::plan_submission(&text, mentions);
        tracing::info!(
            words = claude_task::word_count(&text),
            mentions,
            ?submission,
            "задача Клоду — надиктовано"
        );
        self.claude_generation += 1;
        self.task_panel = Some(TaskPanel::new(&text, Instant::now()));
        let mut job = ClaudeJob {
            generation: self.claude_generation,
            request,
            summary: claude_task::clip(&text, 80),
            prompt: text.clone(),
            dictation: text,
            plan: NotifyPlan::default(),
            phase: ClaudePhase::Approved,
        };
        self.apply(Event::Question);
        match submission {
            Submission::Direct => {
                self.claude = Some(job);
                self.launch_claude();
            }
            Submission::Refine { confirm } => {
                let cancel = CancelToken::default();
                let dir = job.request.target.working_dir.clone();
                let dictation = job.dictation.clone();
                let generation = job.generation;
                job.phase = ClaudePhase::Refining {
                    confirm,
                    cancel: cancel.clone(),
                };
                self.claude = Some(job);
                self.update_panel(|p| p.set_stage(Stage::Refining, Instant::now()));
                let text = self.phrasing.say(&phrasing::CLAUDE_COMPOSING, &[]);
                self.say_or(None, &text);
                let events = self.events.clone();
                let spawned = std::thread::Builder::new()
                    .name("jarvis-claude-refine".into())
                    .spawn(move || {
                        let started = Instant::now();
                        let result = match ClaudeCli::locate() {
                            Some(cli) => catch_unwind(AssertUnwindSafe(|| {
                                claude_task::refine(&cli, &dir, &dictation, &cancel)
                            }))
                            .unwrap_or_else(|_| {
                                Err(TaskEnd::Failed("составление промта: паника".into()))
                            }),
                            None => Err(TaskEnd::Failed("claude.exe не найден".into())),
                        };
                        tracing::info!(
                            ms = started.elapsed().as_millis() as u64,
                            ok = result.is_ok(),
                            "задача Клоду — промт"
                        );
                        let _ = events.send(CoreMsg::Claude {
                            generation,
                            event: ClaudeMsg::Refined(result),
                        });
                    });
                if let Err(e) = spawned {
                    let _ = self.events.send(CoreMsg::Claude {
                        generation,
                        event: ClaudeMsg::Refined(Err(TaskEnd::Failed(format!(
                            "не удалось запустить поток: {e}"
                        )))),
                    });
                }
            }
        }
    }

    /// Запустить задачу (состояние — «выполняется»): «Передаю Клоду, сэр»,
    /// дальше Джарвис свободен, задача идёт в своём потоке.
    fn launch_claude(&mut self) {
        let Some(cli) = ClaudeCli::locate() else {
            if let Some(job) = self.claude.take() {
                self.journal_claude(&job, "failed", Some("claude.exe не найден".into()));
            }
            self.update_panel(|p| {
                p.not_started("Claude Code (claude.exe) не найден", Instant::now())
            });
            self.say_or(Some(Reply::Failed), "Не нашёл Claude Code, сэр.");
            self.apply(Event::ActionFinished { reply: None });
            return;
        };
        let Some(job) = self.claude.as_mut() else {
            return;
        };
        let cancel = CancelToken::default();
        job.phase = ClaudePhase::Running {
            cancel: cancel.clone(),
            clock: StatusClock::new(Instant::now(), job.plan.every),
            session_id: None,
            activity: None,
        };
        let target = job.request.target.clone();
        let prompt = job.prompt.clone();
        let name = claude_task::session_name(&job.summary);
        let generation = job.generation;
        tracing::info!(
            summary = %job.summary,
            prompt_chars = prompt.chars().count(),
            mode = %target.permission_mode,
            model = target.model.as_deref().unwrap_or("по умолчанию"),
            timeout_min = target.timeout.as_secs() / 60,
            plan = ?job.plan,
            "задача Клоду — запускаю"
        );
        let summary = job.summary.clone();
        self.update_panel(|p| {
            p.set_text(&summary, &prompt);
            p.set_stage(Stage::Starting, Instant::now());
        });
        let events = self.events.clone();
        let spawned = std::thread::Builder::new()
            .name("jarvis-claude-task".into())
            .spawn(move || {
                let send = |event: RunnerEvent| {
                    let _ = events.send(CoreMsg::Claude {
                        generation,
                        event: ClaudeMsg::Runner(event),
                    });
                };
                let end = catch_unwind(AssertUnwindSafe(|| {
                    claude_task::run_task(&cli, &target, &prompt, &name, &cancel, &mut |e| send(e))
                }))
                .unwrap_or_else(|_| TaskEnd::Failed("задача: паника".into()));
                send(RunnerEvent::Finished(end));
            });
        if let Err(e) = spawned {
            let _ = self.events.send(CoreMsg::Claude {
                generation,
                event: ClaudeMsg::Runner(RunnerEvent::Finished(TaskEnd::Failed(format!(
                    "не удалось запустить поток: {e}"
                )))),
            });
        }
        let text = self.phrasing.say(&phrasing::CLAUDE_HANDOFF, &[]);
        self.say_or(Some(Reply::Done), &text);
        self.apply(Event::ActionFinished { reply: None });
    }

    fn on_claude(&mut self, generation: u64, event: ClaudeMsg) {
        let Some(job) = self.claude.as_mut().filter(|j| j.generation == generation) else {
            return; // задачу уже отменили
        };
        match event {
            ClaudeMsg::Refined(result) => {
                let ClaudePhase::Refining { confirm, .. } = job.phase else {
                    return;
                };
                match result {
                    Ok(refined) => {
                        job.prompt = refined.prompt;
                        job.summary = refined.summary;
                        if let Some(plan) = refined.notify {
                            job.plan = plan;
                        }
                        tracing::info!(summary = %job.summary, plan = ?job.plan, confirm, "задача Клоду — промт готов");
                        let (summary, prompt) = (job.summary.clone(), job.prompt.clone());
                        if let Some(panel) = self.task_panel.as_mut() {
                            panel.set_text(&summary, &prompt);
                        }
                        let Some(job) = self.claude.as_mut() else {
                            return;
                        };
                        if !confirm {
                            job.phase = ClaudePhase::Approved;
                            self.launch_claude();
                            return;
                        }
                        job.phase = ClaudePhase::Confirming {
                            asked: Instant::now(),
                        };
                        let question = format!("{} Запускаю, сэр?", sentence(&job.summary));
                        let body = claude_task::clip(&job.prompt, 600);
                        self.update_panel(|p| p.set_stage(Stage::Confirming, Instant::now()));
                        self.claude_toast("Задача для Клода — запускаю?".into(), body, true);
                        if !self.speak(question, Purpose::Notice) {
                            self.play(Reply::Ask);
                        }
                        self.apply(Event::Asked);
                    }
                    Err(end) => {
                        tracing::warn!(?end, "задача Клоду — промт не составлен");
                        self.update_panel(|p| p.finish(&end, Instant::now()));
                        if let Some(job) = self.claude.take() {
                            self.journal_claude(&job, end.result(), Some(format!("{end:?}")));
                            let (title, body) = claude_task::finish_toast(&end, &job.summary);
                            self.claude_toast(title, body, false);
                        }
                        match end {
                            TaskEnd::NotSubscription(_) => self.say_or(
                                Some(Reply::Failed),
                                &claude_task::finish_speech(&end, Duration::ZERO),
                            ),
                            _ => self
                                .say_or(Some(Reply::Failed), "Не удалось составить задачу, сэр."),
                        }
                        self.apply(Event::ActionFinished { reply: None });
                    }
                }
            }
            ClaudeMsg::Runner(RunnerEvent::Started { session_id }) => {
                tracing::info!(session = ?session_id, "задача Клоду — Клод приступил");
                let has_session = session_id.is_some();
                if let ClaudePhase::Running { session_id: s, .. } = &mut job.phase {
                    s.clone_from(&session_id);
                }
                if let Some(id) = session_id {
                    self.claude_last = Some((id, job.request.target.working_dir.clone()));
                }
                let (summary, start_voice) = (job.summary.clone(), job.plan.start_voice);
                // Claude Code иногда повторяет начало (лог 2026-10-22: через 7 мин) —
                // сообщать только о первом.
                let first = self
                    .task_panel
                    .as_ref()
                    .is_none_or(|p| p.stage() != Stage::Running);
                self.update_panel(|p| p.started(has_session, Instant::now()));
                if !first {
                    return;
                }
                self.claude_toast(
                    "Клод начал задачу".into(),
                    format!("{summary}\nХод — в окне Джарвиса («покажи задачу»)"),
                    true,
                );
                if start_voice {
                    let text = self.phrasing.say(&phrasing::CLAUDE_STARTED, &[]);
                    self.claude_voice.push_back(VoiceNote::Text(text, None));
                }
            }
            ClaudeMsg::Runner(RunnerEvent::Activity(what)) => {
                tracing::debug!(%what, "задача Клоду — ход");
                if let ClaudePhase::Running { activity, .. } = &mut job.phase {
                    *activity = Some(what.clone());
                }
                self.update_panel(|p| p.activity(&what, Instant::now()));
            }
            ClaudeMsg::Runner(RunnerEvent::Said(text)) => {
                tracing::debug!(chars = text.chars().count(), "задача Клоду — Клод пишет");
                self.update_panel(|p| p.said(&text, Instant::now()));
            }
            ClaudeMsg::Runner(RunnerEvent::Finished(end)) => {
                let Some(job) = self.claude.take() else {
                    return;
                };
                let elapsed = match &job.phase {
                    ClaudePhase::Running { clock, .. } => clock.started().elapsed(),
                    _ => Duration::ZERO,
                };
                tracing::info!(?end, secs = elapsed.as_secs(), "задача Клоду — итог");
                self.update_panel(|p| p.finish(&end, Instant::now()));
                if let TaskEnd::Done {
                    session_id: Some(id),
                    ..
                } = &end
                {
                    self.claude_last = Some((id.clone(), job.request.target.working_dir.clone()));
                }
                let error = match &end {
                    TaskEnd::Done { .. } => None,
                    other => Some(format!("{other:?}")),
                };
                self.journal_claude(&job, end.result(), error);
                let (title, body) = claude_task::finish_toast(&end, &job.summary);
                self.claude_toast(title, body, false);
                // Отмену голосом уже подтвердила сама команда «отмени задачу».
                let done = matches!(end, TaskEnd::Done { .. });
                if !matches!(end, TaskEnd::Cancelled) && (job.plan.finish_voice || !done) {
                    self.claude_voice.push_back(VoiceNote::Text(
                        claude_task::finish_speech(&end, job.request.target.timeout),
                        Some(if done { Reply::Done } else { Reply::Failed }),
                    ));
                }
            }
        }
    }

    /// Ответ на «Запускаю, сэр?».
    fn on_claude_confirm(&mut self, yes: bool) {
        if yes {
            tracing::info!("задача Клоду — подтверждено");
            if let Some(job) = self.claude.as_mut() {
                job.phase = ClaudePhase::Approved;
            }
            self.apply(Event::Question);
            self.launch_claude();
        } else {
            tracing::info!("задача Клоду — отказ");
            if let Some(job) = self.claude.take() {
                self.journal_claude(&job, "not_executed", Some("отказ голосом".into()));
            }
            self.update_panel(|p| p.not_started("вы отказались", Instant::now()));
            self.apply(Event::Question);
            self.apply(Event::ActionFinished {
                reply: Some(Reply::Denied),
            });
        }
    }

    fn claude_confirming(&self) -> bool {
        self.claude
            .as_ref()
            .is_some_and(|j| matches!(j.phase, ClaudePhase::Confirming { .. }))
    }

    /// Задача ещё не запущена (промт, вопрос) — забыть.
    fn drop_unstarted_claude(&mut self, why: &str) {
        if self
            .claude
            .as_ref()
            .is_some_and(|j| !matches!(j.phase, ClaudePhase::Running { .. }))
            && let Some(job) = self.claude.take()
        {
            tracing::info!(why, "задача Клоду не запущена");
            if let ClaudePhase::Refining { cancel, .. } = &job.phase {
                cancel.cancel();
            }
            self.journal_claude(&job, "not_executed", Some(why.to_owned()));
            self.update_panel(|p| p.not_started(why, Instant::now()));
        }
    }

    /// Отменить задачу, если идёт (итог придёт из её потока). `true` — было что отменять.
    fn cancel_claude(&mut self, why: &str) -> bool {
        match self.claude.as_ref().map(|j| &j.phase) {
            Some(ClaudePhase::Running { cancel, .. }) => {
                tracing::info!(why, "задача Клоду — отменяю");
                cancel.cancel();
                true
            }
            Some(_) => {
                self.drop_unstarted_claude(why);
                true
            }
            None => false,
        }
    }

    fn tick_claude(&mut self, now: Instant) {
        // Пока ждём ответ на «Запускаю?» — не отпускать ожидание.
        if let Some(ClaudeJob {
            phase: ClaudePhase::Confirming { asked },
            ..
        }) = &self.claude
            && now.duration_since(*asked) < CLAUDE_CONFIRM_WAIT
            && matches!(self.state, State::Listening { .. })
        {
            self.apply(Event::UserSpeaking);
        }
        // Статус по расписанию: уведомление сразу, голос — в очередь.
        let mut status = None;
        if let Some(job) = self.claude.as_mut()
            && let ClaudePhase::Running {
                clock, activity, ..
            } = &mut job.phase
            && clock.due(now)
        {
            status = Some((
                claude_task::status_toast(clock.started().elapsed(), activity.as_deref()),
                job.plan.periodic_voice,
            ));
        }
        if let Some(((title, body), voice)) = status {
            tracing::info!(%title, %body, "задача Клоду — статус");
            self.claude_toast(title, body, true);
            if voice
                && !self
                    .claude_voice
                    .iter()
                    .any(|n| matches!(n, VoiceNote::Status))
            {
                self.claude_voice.push_back(VoiceNote::Status);
            }
        }
        // Голосом — только когда Джарвис свободен: сначала ваше, потом статус.
        let free = self.state == State::Idle
            && self.speaking.is_none()
            && !self.gate.is_muted()
            && self.answer.is_none()
            && self.dictation.is_none();
        if free && let Some(note) = self.claude_voice.pop_front() {
            let (text, fallback) = match note {
                VoiceNote::Text(text, fallback) => (text, fallback),
                VoiceNote::Status => match &self.claude {
                    Some(ClaudeJob {
                        phase: ClaudePhase::Running { clock, .. },
                        ..
                    }) => (claude_task::status_speech(clock.started().elapsed()), None),
                    _ => return, // задача уже кончилась — итог скажется сам
                },
            };
            tracing::info!(%text, "задача Клоду — говорю");
            self.say_or(fallback, &text);
        }
    }

    /// «Как там задача», «отмени задачу», «покажи задачу» — без вопросов.
    fn claude_builtin(&mut self, id: &str) -> &'static str {
        // Отвечает как выполненная команда: дальше — ожидание следующей.
        self.apply(Event::Question);
        let result = if id == BUILTIN_CLAUDE_STATUS {
            match &self.claude {
                Some(ClaudeJob {
                    phase:
                        ClaudePhase::Running {
                            clock, activity, ..
                        },
                    summary,
                    ..
                }) => {
                    let elapsed = clock.started().elapsed();
                    let (title, body) = claude_task::status_toast(elapsed, activity.as_deref());
                    let text = format!(
                        "Клод работает уже {}. Задача: {}",
                        claude_task::minutes_phrase(elapsed.as_secs() / 60),
                        sentence(summary)
                    );
                    self.claude_toast(title, body, true);
                    self.say_or(Some(Reply::Done), &text);
                    "ok"
                }
                _ => {
                    self.say_or(Some(Reply::Done), "Задач у Клода нет, сэр.");
                    "nothing"
                }
            }
        } else if id == BUILTIN_CLAUDE_CANCEL {
            if self.cancel_claude("голосом") {
                self.say_or(Some(Reply::Done), "Отменяю задачу, сэр.");
                "ok"
            } else {
                self.say_or(Some(Reply::Done), "Задач у Клода нет, сэр.");
                "nothing"
            }
        } else if self.task_panel.is_some() {
            // Ход задачи (и итог) — в главном окне; оттуда же — сессия в Claude Code.
            tracing::info!("задача Клоду — показываю окно");
            self.send_ui(UiMsg::ShowWindow);
            self.say_or(Some(Reply::Done), "Показываю, сэр.");
            "ok"
        } else {
            match (self.claude_last.clone(), ClaudeCli::locate()) {
                (Some((session, dir)), Some(cli)) => match cli.open_session(&session, &dir) {
                    Ok(()) => {
                        tracing::info!(%session, "задача Клоду — открываю сессию в Claude Code");
                        self.say_or(Some(Reply::Done), "Открываю задачу, сэр.");
                        "ok"
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "не открыл сессию задачи");
                        self.play(Reply::Failed);
                        "failed"
                    }
                },
                _ => {
                    self.say_or(Some(Reply::Done), "Задач у Клода ещё не было, сэр.");
                    "nothing"
                }
            }
        };
        self.apply(Event::ActionFinished { reply: None });
        result
    }

    /// Изменить панель задачи и показать окну.
    fn update_panel(&mut self, change: impl FnOnce(&mut TaskPanel)) {
        let Some(panel) = self.task_panel.as_mut() else {
            return;
        };
        change(panel);
        let snapshot = Box::new(panel.clone());
        self.send_ui(UiMsg::Task(Some(snapshot)));
    }

    fn show_timers(&self) {
        self.send_ui(UiMsg::Timers(self.timers.list().to_vec()));
    }

    /// Кнопки главной страницы окна.
    fn on_panel(&mut self, action: PanelAction) {
        tracing::info!(?action, "кнопка в окне");
        match action {
            PanelAction::ClaudeCancel => {
                self.cancel_claude("кнопкой в окне");
            }
            PanelAction::ClaudeConfirm(yes) => {
                if self.claude_confirming() {
                    self.on_claude_confirm(yes);
                }
            }
            PanelAction::ClaudeOpen => {
                if self.claude.is_none()
                    && let (Some((session, dir)), Some(cli)) =
                        (self.claude_last.clone(), ClaudeCli::locate())
                    && let Err(e) = cli.open_session(&session, &dir)
                {
                    tracing::warn!(error = %e, "не открыл сессию задачи");
                }
            }
            PanelAction::ClaudeHide => {
                if self
                    .task_panel
                    .as_ref()
                    .is_some_and(|p| !p.stage().active())
                {
                    self.task_panel = None;
                    self.send_ui(UiMsg::Task(None));
                }
            }
            PanelAction::TimerCancel(id) => {
                if self.timers.cancel(id) {
                    tracing::info!(id, "таймер отменён в окне");
                    self.show_timers();
                }
            }
        }
    }

    // ---------- таймеры ----------

    /// «Поставь таймер на …», «сколько осталось», «отмени таймер» — без вопросов.
    fn timer_builtin(&mut self, id: &str, slots: &SlotValues) -> &'static str {
        // Отвечает как выполненная команда: дальше — ожидание следующей.
        self.apply(Event::Question);
        let now = Instant::now();
        let result = if id == BUILTIN_TIMER_SET {
            let secs = slots
                .get(TIMER_SLOT)
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|s| (timer::MIN_SECS..=timer::MAX_SECS).contains(s));
            match secs.map(|secs| (secs, self.timers.add(secs, now))) {
                Some((secs, Some(_))) => {
                    tracing::info!(secs, "таймер поставлен");
                    self.show_timers();
                    let text = timer::set_speech(&mut self.phrasing, secs);
                    self.say_or(Some(Reply::Done), &text);
                    "ok"
                }
                Some((_, None)) => {
                    self.say_or(Some(Reply::Failed), "Сэр, таймеров уже десять.");
                    "failed"
                }
                None => {
                    self.play(Reply::OutOfRange);
                    "failed"
                }
            }
        } else if id == BUILTIN_TIMER_STATUS {
            let left = self.timers.left(now);
            let text = timer::status_speech(&mut self.phrasing, &left);
            self.say_or(Some(Reply::Done), &text);
            if left.is_empty() { "nothing" } else { "ok" }
        } else {
            let cancelled = self.timers.cancel_all();
            tracing::info!(cancelled, "таймеры отменены");
            self.show_timers();
            let text = timer::cancel_speech(&mut self.phrasing, cancelled);
            self.say_or(Some(Reply::Done), &text);
            if cancelled == 0 { "nothing" } else { "ok" }
        };
        self.apply(Event::ActionFinished { reply: None });
        result
    }

    /// Сработавшие таймеры: уведомление сразу, сигнал и фраза — как только
    /// Джарвис не слушает и не говорит (в паузе и в диалоге — тоже).
    fn tick_timers(&mut self, now: Instant) {
        let fired = self.timers.take_due(now);
        if !fired.is_empty() {
            for t in &fired {
                tracing::info!(secs = t.secs, "таймер сработал");
                // В тихом режиме сигнала и фразы не будет — уведомление со звуком.
                notify::notify(
                    self.toast_icon.clone(),
                    "Время вышло".into(),
                    format!("Таймер на {}", timer::duration_words(t.secs)),
                    notify::TIMER_TAG,
                    !self.quiet,
                );
                if !self.quiet {
                    let text = timer::fired_speech(&mut self.phrasing, t.secs);
                    self.alarms.push_back(text);
                }
            }
            self.show_timers();
        }
        if !self.free_to_speak() {
            return;
        }
        if let Some(text) = self.alarm_speech.take() {
            self.say_or(None, &text);
        } else if let Some(text) = self.alarms.pop_front() {
            match self.player.play_clip(&self.alarm_clip) {
                Ok(d) => self.muted_for(d),
                Err(e) => {
                    tracing::warn!(error = %jarvis_core::error_chain(&e), "сигнал таймера не проиграть");
                }
            }
            // Фраза — после сигнала (пока он звучит, микрофон заглушён).
            self.alarm_speech = Some(text);
        }
    }

    /// Джарвис не слушает команду, не говорит и не ждёт ответа — можно
    /// сказать своё (таймер, самопроверка); в паузе и в диалоге — тоже.
    fn free_to_speak(&self) -> bool {
        matches!(
            self.state,
            State::Idle | State::Paused | State::FollowUp { .. } | State::Conversation { .. }
        ) && self.speaking.is_none()
            && !self.gate.is_muted()
            && self.answer.is_none()
            && self.dictation.is_none()
    }

    /// Самопроверка при запуске: отчёт готов — в лог и (неполадки)
    /// уведомлением; голосом — после приветствия, когда Джарвис свободен.
    fn tick_startup(&mut self, now: Instant) {
        if let Some(report) = self.startup.as_ref().and_then(|c| c.finish(now)) {
            let started = self.startup.take().map_or(now, |c| c.started());
            if report.is_ok() {
                tracing::info!("самопроверка: все системы в норме");
            } else {
                tracing::warn!(issues = ?report.issues, "самопроверка: есть неполадки");
            }
            if let Some((title, body)) = report.toast() {
                notify::notify(
                    self.toast_icon.clone(),
                    title,
                    body,
                    notify::STARTUP_TAG,
                    true,
                );
            }
            let aloud = match ReportMode::from_config(&self.config.general.startup_report) {
                ReportMode::Off => false,
                ReportMode::Problems => !report.is_ok(),
                ReportMode::Always => true,
            };
            if aloud {
                self.startup_report = Some((report, started));
            }
        }
        if self.startup_report.is_none() || !self.free_to_speak() {
            return;
        }
        // «Все системы в норме» — когда микрофон прислал хоть звук (или стало
        // ясно, что молчит): иначе «всё в норме», а следом «микрофон молчит».
        if let Some((report, started)) = &self.startup_report
            && report.is_ok()
            && self.mic.hold_all_ok()
            && now.saturating_duration_since(*started) <= jarvis_app::selfcheck::ALL_OK_LATEST
        {
            return;
        }
        let Some((report, started)) = self.startup_report.take() else {
            return;
        };
        if !report.is_ok() {
            let text = report.speech();
            tracing::info!(%text, "самопроверка — вслух");
            self.say_or(Some(Reply::Failed), &text);
        } else if self.mic.is_silent() {
            tracing::info!("самопроверка: «всё в норме» не говорю — микрофон молчит");
        } else if now.saturating_duration_since(started) <= jarvis_app::selfcheck::ALL_OK_LATEST {
            tracing::info!("самопроверка — вслух: все системы в норме");
            if self.pack.variants(Reply::AllOk).is_empty() {
                self.say_or(None, "Все системы в норме.");
            } else {
                self.play(Reply::AllOk);
            }
        }
    }

    /// Предупреждение о немом микрофоне — вслух, когда Джарвис свободен и
    /// голос загружен (уведомление уже показано). Самопроверка при запуске — раньше.
    fn tick_mic_notice(&mut self) {
        let state = SpeakState {
            free: self.free_to_speak(),
            voice_loading: self.speech.is_some() && !self.speech_ready,
            startup_pending: self.startup.is_some() || self.startup_report.is_some(),
        };
        if let Some(text) = self.mic.take_notice(state) {
            tracing::info!(%text, "немой микрофон — вслух");
            self.say_or(None, text);
        }
    }

    /// Сказать синтезом; нет голоса — ответ из звукового пакета (если задан).
    fn say_or(&mut self, fallback: Option<Reply>, text: &str) {
        if !self.speak(text.to_owned(), Purpose::Notice)
            && let Some(reply) = fallback
        {
            self.play(reply);
        }
    }

    fn claude_toast(&self, title: String, body: String, silent: bool) {
        notify::notify(
            self.toast_icon.clone(),
            title,
            body,
            notify::CLAUDE_TAG,
            silent,
        );
    }

    /// Итог задачи — отдельной записью журнала действий.
    fn journal_claude(&self, job: &ClaudeJob, result: &'static str, error: Option<String>) {
        let Some(journal) = &self.journal else {
            return;
        };
        journal.write(&Entry {
            time: journal::now(),
            heard: job.dictation.clone(),
            command: format!("{}:итог", job.request.command),
            slots: SlotValues::new(),
            score: 1.0,
            permission: job.request.note,
            answered_by: job.request.answered_by,
            result,
            error,
        });
    }

    /// Команда спросила: ждать ответ (как команду после «Джарвис»), затем
    /// задать вопрос — время вопроса продлит ожидание (`flush_spoke`).
    fn ask_question(&mut self, question: &Question) {
        tracing::info!(choices = question.choices.len(), "вопрос — жду ответ");
        self.apply(Event::Asked);
        let nlu = &self.config.nlu;
        self.choice = Some(Choice::new(
            question,
            Thresholds {
                min_score: nlu.min_score,
                ambiguity_margin: nlu.ambiguity_margin,
            },
        ));
        self.play_sound(&Sound::File(question.sound.clone()));
    }

    // ---------- нейросеть ----------

    /// Отдать ли фразу нейросети: она включена и фраза прозвучала после
    /// «Джарвис» (не короче `min_words`) или после её ответа — в окне
    /// продолжения или в режиме диалога. После ответа хватает и одного слова,
    /// если нейросеть сама спросила («В каком городе?» — «Казань») или это
    /// короткий переспрос («подробнее», «почему»).
    fn wants_llm(&self, text: &str) -> bool {
        if self.brain.is_none() {
            return false;
        }
        let stripped = self.resolver.strip_wake(text);
        let words = stripped.split_whitespace().count();
        let enough = words >= self.config.llm.min_words as usize;
        let continues = self
            .llm_answered
            .is_some_and(|at| at.elapsed() < LLM_CONTINUE);
        match self.state {
            State::Listening { .. } => enough,
            State::FollowUp { .. } | State::Conversation { .. } if continues => {
                let reply = self.llm_asked && !NOT_A_REPLY.contains(&stripped.trim());
                enough || (words == 1 && (reply || is_short_follow_up(&stripped)))
            }
            _ => false,
        }
    }

    /// `best` — на какую команду фраза похожа больше всего (догадка
    /// распознавателя): модели — подсказкой, если эту команду ей можно дать.
    fn ask_llm(&mut self, text: &str, best: Option<(String, f32)>, now: Instant) {
        self.last_activity = now;
        self.llm_asked = false;
        let question = self.resolver.strip_wake(text);
        self.mood_user(&question);
        if self.memory.is_some() && self.memory_day != Some(local_now().date()) {
            self.send_memory_block();
        }
        if self.brain.is_none() {
            return;
        }
        self.llm_generation += 1;
        let generation = self.llm_generation;
        // Окно — до того, как появится окно ответа (оно фокус не берёт, но
        // так надёжнее): пользователь спрашивает о том, с чем работал.
        let window = if self.config.llm.share_window {
            jarvis_platform::foreground_window()
        } else {
            None
        };
        // Только команды пакетов (таймер разбирается своим разбором) и только
        // с тем же глаголом: «закрой телеграм» не должно подсказывать
        // «открой телеграм».
        let near = best
            .filter(|(id, score)| {
                *score >= jarvis_app::brain::NEAR_COMMAND_MIN
                    && !is_builtin(id)
                    && tool_commands(&self.registry).iter().any(|c| c.id == *id)
            })
            // Глагол сверяется со всеми фразами команды («запусти телегу» —
            // с «запусти телеграм», а не только с первой «открой телеграм»).
            .filter(|(id, _)| {
                self.registry.get(id).is_some_and(|c| {
                    c.phrases
                        .iter()
                        .any(|p| jarvis_app::brain::same_lead_word(&question, p))
                })
            })
            .map(|(id, score)| (spoken_phrase(&self.registry, &id), id, score));
        let context = jarvis_app::brain::with_near_command(
            jarvis_app::brain::with_recent_commands(
                jarvis_app::brain::question_context(
                    jarvis_app::brain::local_now(),
                    window.as_ref().map(|w| (w.title.as_str(), w.exe.as_str())),
                ),
                &self.recent_commands.borrow().lines(now),
            ),
            near.as_ref()
                .map(|(phrase, id, score)| (phrase.as_str(), id.as_str(), *score)),
        );
        tracing::info!(
            %question,
            window = window.is_some(),
            near = ?near.as_ref().map(|(_, id, score)| (id, score)),
            "вопрос нейросети"
        );
        self.begin_answer(generation, question.clone(), question, context, false, now);
        self.apply(Event::Question);
        // Ответ бывает длинным — «стоп» должен слышаться и пока Джарвис говорит.
        self.pipeline.set_barge_in(true);
    }

    /// Отправить вопрос нейросети и завести ход ответа. `shown` — что показать
    /// в окне и в журнале, `prompt` — что уходит модели.
    fn begin_answer(
        &mut self,
        generation: u64,
        shown: String,
        prompt: String,
        context: String,
        initiative: bool,
        now: Instant,
    ) {
        let Some(brain) = &self.brain else {
            return;
        };
        // Настроение — в подсказку, если разговор начнётся заново.
        brain.set_mood(self.mood.borrow().as_ref().map(|m| m.mood().prompt_line()));
        brain.ask(generation, prompt, Some(context));
        if let Some(speech) = &self.speech {
            speech.prepare();
        }
        self.show_answer_text(&shown, "", AnswerStatus::Thinking);
        self.answer = Some(AnswerTurn {
            generation,
            question: shown,
            asked: now,
            queue: SpeechQueue::default(),
            next_sentence: SENTENCE_ID_BASE,
            spoken: false,
            // Сам заговорил — «Секунду, сэр» ни к чему: его никто не ждёт.
            cue_played: initiative,
            text_arrived: false,
            answer_started: false,
            asks: false,
            done: false,
            failure: None,
            commands: Vec::new(),
            memory: Vec::new(),
            planner: Vec::new(),
            initiative,
        });
    }

    /// Не пора ли заговорить самому ([`jarvis_app::initiative`]). Только когда
    /// Джарвис ничем не занят, не в тихом режиме и лимит не исчерпан.
    fn tick_initiative(&mut self, now: Instant) {
        if self.initiative.is_none()
            || now.duration_since(self.initiative_checked) < INITIATIVE_CHECK_EVERY
        {
            return;
        }
        self.initiative_checked = now;
        // Простой клавиатуры читается на каждой проверке: иначе «вернулся»
        // не отличить от «и не уходил».
        let Some(input_idle) = jarvis_platform::user_idle() else {
            return;
        };
        let free = self.state == State::Idle
            && !self.quiet
            && self.brain.is_some()
            && self.speech_ready
            && self.answer.is_none()
            && self.executing.is_none()
            && self.pending.is_none()
            && self.speaking.is_none()
            && self.dictation.is_none()
            && self.claude_voice.is_empty()
            && !self.gate.is_muted()
            && !self.limit_reached();
        let local = local_now();
        let sense = jarvis_app::initiative::Sense {
            hour: local.hour(),
            day: local.date().to_julian_day(),
            input_idle,
            since_talk: now.duration_since(self.last_activity),
        };
        let Some(initiative) = self.initiative.as_mut() else {
            return;
        };
        // Что-то играет или идёт звонок — это надолго: не спрашивать систему
        // каждую минуту (вызовы идут в потоке ядра).
        let mut busy_for_long = false;
        let reason = initiative.decide(now, sense, || {
            if !free || !jarvis_platform::can_disturb() {
                return false;
            }
            busy_for_long = jarvis_platform::mic_busy_elsewhere() || something_plays();
            !busy_for_long
        });
        if busy_for_long {
            self.initiative_checked = now + INITIATIVE_BUSY_PAUSE;
        }
        let Some(reason) = reason else {
            return;
        };
        initiative.spoke(now);
        tracing::info!(?reason, "инициатива: заговариваю сам");
        self.last_activity = now;
        self.llm_generation += 1;
        let generation = self.llm_generation;
        let window = if self.config.llm.share_window {
            jarvis_platform::foreground_window()
        } else {
            None
        };
        let context = jarvis_app::brain::question_context(
            local,
            window.as_ref().map(|w| (w.title.as_str(), w.exe.as_str())),
        );
        self.apply(Event::Initiative);
        self.begin_answer(
            generation,
            "(Джарвис заговорил сам)".to_owned(),
            jarvis_app::initiative::question(reason),
            context,
            true,
            now,
        );
        self.pipeline.set_barge_in(true);
    }

    fn on_brain(&mut self, event: BrainEvent) {
        let current = |generation: u64, answer: &Option<AnswerTurn>| {
            answer.as_ref().is_some_and(|a| a.generation == generation)
        };
        match event {
            BrainEvent::Sentence { generation, text } if current(generation, &self.answer) => {
                if self.quiet {
                    return; // тихий режим — ответ только в окне
                }
                let Some(speech) = self.speech.as_ref().filter(|_| self.speech_ready) else {
                    tracing::warn!("голоса синтеза нет — ответ только текстом в журнале");
                    return;
                };
                if let Some(answer) = self.answer.as_mut() {
                    answer.next_sentence += 1;
                    answer.queue.expect(answer.next_sentence);
                    speech.say_sentence(answer.next_sentence, text);
                }
            }
            BrainEvent::Text { generation, text } if current(generation, &self.answer) => {
                if let Some(answer) = self.answer.as_mut() {
                    answer.text_arrived = true;
                    answer.asks = text.trim_end().ends_with('?');
                }
                if let Some(question) = self.answer.as_ref().map(|a| a.question.clone()) {
                    self.show_answer_text(&question, &text, AnswerStatus::Answering);
                }
            }
            BrainEvent::Done {
                generation,
                commands,
                memory,
                planner,
            } if current(generation, &self.answer) => {
                if let Some(answer) = self.answer.as_mut() {
                    answer.done = true;
                    answer.commands = commands;
                    answer.memory = memory;
                    answer.planner = planner;
                }
            }
            BrainEvent::Failed {
                generation,
                failure,
            } if current(generation, &self.answer) => {
                tracing::warn!(?failure, "нейросеть не ответила");
                let initiative = self.answer.as_ref().is_some_and(|a| a.initiative);
                if initiative {
                    // Сам заговорил и не смог — молча: его никто не спрашивал.
                    if let Some(answer) = self.answer.as_mut() {
                        answer.done = true;
                        answer.failure = Some(failure);
                    }
                    return;
                }
                if let Some(question) = self.answer.as_ref().map(|a| a.question.clone()) {
                    self.show_answer_text(&question, &failure_text(&failure), AnswerStatus::Failed);
                }
                self.say_failure(&failure);
                if let Some(answer) = self.answer.as_mut() {
                    answer.done = true;
                    answer.failure = Some(failure);
                }
            }
            BrainEvent::Spent { answer, today } => {
                self.llm_today = Some((local_now().date(), today));
                self.send_ui(UiMsg::LlmSpend(today_text(
                    &today,
                    self.config.llm.rub_per_usd,
                    self.limit_usd(),
                )));
                // При запуске — молча: предупреждают только новые расходы.
                if answer.is_some() {
                    self.warn_limit(&today);
                }
            }
            BrainEvent::Looking { generation, what } if current(generation, &self.answer) => {
                let Some(answer) = self.answer.as_ref() else {
                    return;
                };
                let question = answer.question.clone();
                let quiet_so_far = !answer.text_arrived && !answer.spoken && !answer.cue_played;
                if !answer.text_arrived {
                    self.show_answer_text(
                        &question,
                        &format!("Справка — {what}…"),
                        AnswerStatus::Thinking,
                    );
                }
                // Справка — это ещё пара секунд: «Секунду, сэр» сразу, а не через 2,5 с.
                if quiet_so_far {
                    if let Some(answer) = self.answer.as_mut() {
                        answer.cue_played = true;
                    }
                    self.play_in_answer(Reply::Thinking);
                }
            }
            // Запрос сервису уже ушёл — в журнал, даже если ответ устарел.
            BrainEvent::Looked {
                question, record, ..
            } => self.journal_lookup(&question, &record),
            _ => {} // устаревший ответ
        }
    }

    /// Справка из интернета — в журнал действий (разрешена настройкой).
    fn journal_lookup(&self, question: &str, record: &jarvis_app::lookup::LookupRecord) {
        let Some(journal) = &self.journal else {
            return;
        };
        journal.write(&Entry {
            time: journal::now(),
            heard: question.to_owned(),
            command: format!("lookup:{}", record.tool),
            slots: record.args.clone(),
            score: 1.0,
            permission: PermissionNote::Setting,
            answered_by: None,
            result: if record.error.is_none() {
                "ok"
            } else {
                "failed"
            },
            error: record.error.clone(),
        });
    }

    /// Дневной лимит в долларах (`None` — без лимита).
    fn limit_usd(&self) -> Option<f64> {
        daily_limit_usd(self.config.llm.daily_limit, self.config.llm.rub_per_usd)
    }

    /// Лимит на сегодня исчерпан (по последнему итогу потока нейросети).
    fn limit_reached(&self) -> bool {
        self.llm_today.is_some_and(|(day, today)| {
            day == local_now().date()
                && limit_level(&today, self.limit_usd()) == LimitLevel::Reached
        })
    }

    /// Уведомление на 80 % лимита и при исчерпании — по разу в день.
    fn warn_limit(&mut self, today: &Spend) {
        let Some(limit) = self.limit_usd() else {
            return;
        };
        let level = limit_level(today, Some(limit));
        let day = local_now().date();
        let warned = self
            .limit_warned
            .filter(|(d, _)| *d == day)
            .map_or(LimitLevel::Below, |(_, l)| l);
        if level <= warned {
            return;
        }
        self.limit_warned = Some((day, level));
        let rub = self.config.llm.rub_per_usd;
        let spent = format!(
            "Сегодня {} из {}.",
            money(today.usd, rub),
            money(limit, rub)
        );
        let (title, body) = match level {
            LimitLevel::Below => return,
            LimitLevel::Near => (
                "Нейросеть: потрачено 80 % дневного лимита",
                format!("{spent} Дойдёт до лимита — до полуночи нейросеть не отвечает."),
            ),
            LimitLevel::Reached => (
                "Нейросеть: дневной лимит исчерпан",
                format!(
                    "{spent} Вопросы нейросети и «сон» — после полуночи. Лимит меняется в \
                     настройках Джарвиса."
                ),
            ),
        };
        tracing::info!(
            ?level,
            today_usd = today.usd,
            limit_usd = limit,
            "дневной лимит нейросети"
        );
        notify::notify(
            self.toast_icon.clone(),
            title.to_owned(),
            body,
            notify::LIMIT_TAG,
            level == LimitLevel::Near,
        );
    }

    /// Включить или выключить тихий режим (голосом или из трея).
    fn set_quiet(&mut self, on: bool) {
        if self.quiet == on {
            return;
        }
        tracing::info!(on, "тихий режим");
        if on {
            // Звучащее — оборвать, очередь сигналов таймера — забыть.
            self.player.stop();
            self.gate.cut_to(ECHO_TAIL);
            self.speaking = None;
            self.alarms.clear();
            self.alarm_speech = None;
            self.mic.drop_notice();
            self.quiet = true;
            notify::notify(
                self.toast_icon.clone(),
                "Тихий режим".into(),
                "Команды выполняю молча, ответы нейросети — в окне, таймеры — уведомлением. \
                 Выключить: «Джарвис, говори» или «Тихий режим» в меню трея."
                    .into(),
                notify::QUIET_TAG,
                true,
            );
        } else {
            self.quiet = false;
            let text = self.phrasing.say(&phrasing::BACK_ONLINE, &[]);
            if !self.speak(text, Purpose::Notice) {
                self.play(Reply::Done);
            }
        }
        self.send_ui(UiMsg::Quiet(on));
    }

    /// Что сказать, если ответа нет.
    fn say_failure(&mut self, failure: &Failure) {
        match failure {
            Failure::Offline => self.play_in_answer(Reply::Offline),
            Failure::Other(_) => self.play_in_answer(Reply::Failed),
            _ => {
                if !self.speak(failure_text(failure), Purpose::Notice) {
                    self.play_in_answer(Reply::Failed);
                }
            }
        }
    }

    /// Показать (или обновить) окно с вопросом и ответом.
    fn show_answer_text(&mut self, question: &str, answer: &str, status: AnswerStatus) {
        // В тихом режиме окно — единственный способ узнать ответ.
        if !self.config.llm.show_window && !self.quiet {
            return;
        }
        let view = AnswerView {
            question: question.to_owned(),
            answer: answer.to_owned(),
            status,
        };
        self.text_window_close_at = None;
        match &self.text_window {
            Some(window) if window.is_open() => window.set(view),
            _ => match jarvis_platform::show_answer_window(view, Some(crate::tray::answer_logo)) {
                Ok(window) => self.text_window = Some(window),
                Err(e) => tracing::warn!(error = %e, "окно ответа не открылось"),
            },
        }
    }

    /// Окно ответа закроется само через `llm.window_secs`.
    fn close_answer_text_later(&mut self) {
        if self.text_window.is_some() {
            self.text_window_close_at =
                Some(Instant::now() + Duration::from_secs(u64::from(self.config.llm.window_secs)));
        }
    }

    /// Ответ из пакета внутри ответа нейросети: следующее предложение
    /// подождёт, пока он прозвучит.
    fn play_in_answer(&mut self, reply: Reply) {
        if self.quiet {
            return;
        }
        let reply = match reply.fallback() {
            Some(fallback) if self.pack.variants(reply).is_empty() => fallback,
            _ => reply,
        };
        if self.pack.variants(reply).is_empty() {
            return;
        }
        if let Some(duration) = self.player.play(reply) {
            self.muted_for(duration);
            if let Some(answer) = self.answer.as_mut() {
                answer.queue.playing(Instant::now(), duration);
                answer.spoken = true;
            }
        }
    }

    /// Такт ответа: «Секунду, сэр», следующее предложение, конец ответа.
    fn tick_answer(&mut self, now: Instant) {
        let Some(answer) = self.answer.as_ref() else {
            return;
        };
        if !answer.done && now.duration_since(answer.asked) > ANSWER_DEADLINE {
            // Мозг бросить тоже: иначе он продолжит (ходы, справки — за деньги)
            // ответ, которого уже никто не ждёт.
            if let Some(brain) = &self.brain {
                brain.cancel();
            }
            self.on_brain(BrainEvent::Failed {
                generation: answer.generation,
                failure: Failure::Other("нейросеть не ответила вовремя".into()),
            });
            return;
        }
        if !answer.cue_played
            && !answer.spoken
            && thinking_cue_due(answer.asked, now, answer.text_arrived, answer.done)
        {
            if let Some(answer) = self.answer.as_mut() {
                answer.cue_played = true;
            }
            self.play_in_answer(Reply::Thinking);
        }
        let Some(answer) = self.answer.as_mut() else {
            return;
        };
        if let Some(clip) = answer.queue.next(now) {
            // Озвучено до тихого режима — не проигрывать, очередь — пропустить.
            if self.quiet {
                answer.queue.playing(now, Duration::ZERO);
            } else {
                match self.player.play_clip(&clip) {
                    Ok(duration) => {
                        self.gate.mute_for(duration + ECHO_TAIL);
                        self.spoke_pending += duration + ECHO_TAIL;
                        answer.queue.playing(now, duration);
                        answer.spoken = true;
                        // Отдельный флаг: после «Секунду, сэр» `spoken` уже
                        // стоит, а замер нужен и тогда.
                        if !std::mem::replace(&mut answer.answer_started, true) {
                            tracing::info!(
                                ms = now.duration_since(answer.asked).as_millis() as u64,
                                cue = answer.cue_played,
                                "ответ нейросети зазвучал"
                            );
                        }
                    }
                    Err(e) => {
                        tracing::error!(error = %jarvis_core::error_chain(&e), "не удалось проиграть ответ")
                    }
                }
            }
        }
        if answer.done && answer.queue.idle(now) {
            self.finish_answer();
        }
    }

    fn finish_answer(&mut self) {
        let Some(answer) = self.answer.take() else {
            return;
        };
        let error = answer.failure.as_ref().map(|f| format!("{f:?}"));
        self.journal_answer(&answer, error);
        self.pipeline.set_barge_in(false);
        // Ответ договорён — бегущая полоса в окне останавливается.
        if answer.failure.is_none()
            && let Some(window) = &self.text_window
        {
            window.set_status(AnswerStatus::Done);
        }
        self.close_answer_text_later();
        if answer.failure.is_none() {
            self.llm_answered = Some(Instant::now());
            self.llm_asked = answer.asks;
            // Заговорив сам, Джарвис ничего не делает без просьбы.
            if !answer.initiative {
                self.llm_commands.extend(answer.commands);
                self.planner_queue.extend(answer.planner);
            }
        }
        if answer.initiative {
            // Сам заговорил: не вышло — молча в ожидание; память на таком ходе
            // не меняется (инструментов у модели нет, это на всякий случай).
            if answer.failure.is_some() {
                self.apply(Event::InitiativeDropped);
            } else {
                self.apply(Event::ActionFinished { reply: None });
            }
            for request in answer.memory {
                self.memory_outcome(
                    &request.tool_use_id,
                    Err("Джарвис заговорил сам — память не меняется".into()),
                );
            }
            return;
        }
        self.apply(Event::ActionFinished { reply: None });
        if answer.failure.is_none() {
            self.apply_memory(answer.memory);
        }
    }

    /// Просьбы нейросети к памяти: «запомни» — сразу, «забудь» — в очередь
    /// на подтверждение.
    fn apply_memory(&mut self, requests: Vec<MemoryRequest>) {
        for request in requests {
            let MemoryOp::Remember {
                text,
                importance,
                replaces,
                until,
            } = &request.op
            else {
                self.memory_forget.push_back(request);
                continue;
            };
            let Some(memory) = self.memory.as_mut() else {
                self.memory_outcome(&request.tool_use_id, Err("память выключена".into()));
                continue;
            };
            let today = local_now().date();
            let until = match until.as_deref().map(jarvis_app::memory::parse_day) {
                None => None,
                Some(Some(day)) if day >= today => Some(day),
                Some(Some(_)) => {
                    self.memory_outcome(
                        &request.tool_use_id,
                        Err(format!(
                            "срок until уже прошёл (сегодня {today}) — проверь год"
                        )),
                    );
                    continue;
                }
                Some(None) => {
                    self.memory_outcome(
                        &request.tool_use_id,
                        Err("until — не настоящая дата".into()),
                    );
                    continue;
                }
            };
            let outcome =
                match memory.remember_until(text, *importance, *replaces, until, local_now()) {
                    Ok(Ok(done)) => {
                        tracing::info!(id = done.id, updated = done.updated, "запомнено");
                        Ok(format!(
                            "{} как f{}.",
                            if done.updated {
                                "Обновлено"
                            } else {
                                "Запомнено"
                            },
                            done.id
                        ))
                    }
                    Ok(Err(why)) => {
                        tracing::info!(reason = %why.reason(), "не запомнено");
                        if !self.speak(why.spoken().into(), Purpose::Notice) {
                            self.play(Reply::Failed);
                        }
                        Err(why.reason())
                    }
                    Err(e) => {
                        let why = jarvis_core::error_chain(&e);
                        tracing::error!(error = %why, "память не записана");
                        self.play(Reply::Failed);
                        Err(why)
                    }
                };
            self.memory_outcome(&request.tool_use_id, outcome);
            self.send_memory_block();
        }
    }

    /// Итог действия с памятью — нейросети (придёт с её следующим вопросом).
    fn memory_outcome(&self, tool_use_id: &str, outcome: Result<String, String>) {
        if let Some(brain) = &self.brain {
            brain.outcome(ToolOutcome {
                tool_use_id: tool_use_id.to_owned(),
                is_error: outcome.is_err(),
                text: outcome.unwrap_or_else(|why| format!("Не выполнено: {why}.")),
            });
        }
    }

    fn send_memory_block(&mut self) {
        // Факты с прошедшим сроком — в архив, прежде чем блок уйдёт нейросети.
        self.memory_day = Some(local_now().date());
        if let Some(memory) = self.memory.as_mut() {
            match memory.expire(local_now().date()) {
                Ok(0) => {}
                Ok(n) => tracing::info!(expired = n, "факты с прошедшим сроком — в архив"),
                Err(e) => tracing::warn!(
                    error = %jarvis_core::error_chain(&e),
                    "факты с прошедшим сроком не убраны"
                ),
            }
        }
        if let (Some(brain), Some(memory)) = (&self.brain, &self.memory) {
            brain.set_memory(memory.prompt_block_with_notes(&self.registry.note_files()));
        }
    }

    /// Следующее «забудь» — вопрос-подтверждение. `true` — вопрос задан.
    fn next_memory_forget(&mut self, now: Instant) -> bool {
        let Some(request) = self.memory_forget.pop_front() else {
            return false;
        };
        let checked = match (&request.op, self.memory.as_ref()) {
            (_, None) => Err("память выключена".to_owned()),
            (MemoryOp::Forget { ids }, Some(memory)) => {
                memory.describe(ids).map(|_| ()).map_err(|why| why.reason())
            }
            (MemoryOp::ForgetAll, Some(memory)) if memory.facts().is_empty() => {
                Err("память и так пуста".to_owned())
            }
            _ => Ok(()),
        };
        if let Err(why) = checked {
            tracing::info!(%why, "«забудь» не к чему применить");
            self.memory_outcome(&request.tool_use_id, Err(why));
            return false;
        }
        tracing::info!(op = ?request.op, "спрашиваю, забыть ли");
        *self.llm_tool.borrow_mut() = Some(request.tool_use_id.clone());
        let heard = Heard {
            text: "нейросеть: забыть из памяти".into(),
            score: 1.0,
            slots: SlotValues::new(),
            at: now,
        };
        self.memory_pending = Some(request);
        self.pending = Some(Pending {
            id: BUILTIN_MEMORY_FORGET.to_owned(),
            heard,
            offer_always: false,
        });
        self.apply(Event::NeedPermission(BUILTIN_MEMORY_FORGET.to_owned()));
        true
    }

    /// Следующее предложение записать в Tik Tak — вопрос. `true` — задан.
    fn next_planner_add(&mut self, now: Instant) -> bool {
        let Some(request) = self.planner_queue.pop_front() else {
            return false;
        };
        tracing::info!(
            event = request.item.event,
            "спрашиваю, добавить ли в Tik Tak"
        );
        *self.llm_tool.borrow_mut() = Some(request.tool_use_id.clone());
        let heard = Heard {
            text: format!("нейросеть: добавить в Tik Tak «{}»", request.item.title),
            score: 1.0,
            slots: SlotValues::new(),
            at: now,
        };
        self.planner_pending = Some(request);
        self.pending = Some(Pending {
            id: BUILTIN_PLANNER_ADD.to_owned(),
            heard,
            offer_always: false,
        });
        self.apply(Event::NeedPermission(BUILTIN_PLANNER_ADD.to_owned()));
        true
    }

    /// Вопрос и окно для «добавить в Tik Tak».
    fn planner_question(&self) -> Option<(String, DialogSpec)> {
        let item = &self.planner_pending.as_ref()?.item;
        let today = local_now().date();
        let speech = tiktak::question(item, today);
        let when = tiktak::spoken_when(item, today);
        let text = format!(
            "{}: {}{}\n\nОтветьте голосом («да» / «нет») или кнопкой.",
            if item.event {
                "Событие"
            } else {
                "Задача"
            },
            item.title,
            if when.is_empty() {
                String::new()
            } else {
                format!("\nКогда:{}", when.trim_start_matches(" на"))
            }
        );
        let spec = DialogSpec {
            title: "Джарвис — Tik Tak".into(),
            heading: "Добавить в Tik Tak?".into(),
            text,
            buttons: vec![
                DialogButton {
                    id: BUTTON_YES,
                    label: "Да, добавить".into(),
                },
                DialogButton {
                    id: BUTTON_NO,
                    label: "Нет".into(),
                },
            ],
            default_button: BUTTON_NO,
        };
        Some((speech, spec))
    }

    /// Записать в Tik Tak (подтверждено) — в своём потоке: коннектор
    /// отвечает около секунды, ядро в это время не ждёт.
    fn execute_planner_add(&mut self, generation: u64, approval: Approval) {
        self.executing = Some(Running {
            id: BUILTIN_PLANNER_ADD.to_owned(),
            command: None,
            started: Instant::now(),
            deadline: ACTION_TIMEOUT,
            approval,
        });
        let events = self.events.clone();
        let Some(request) = self.planner_pending.take() else {
            let _ = events.send(CoreMsg::ActionDone {
                generation,
                result: Err(ActionError::Invalid("нечего добавлять".into())),
            });
            return;
        };
        let connector = self.config.tiktak.connector.clone();
        let spawned = std::thread::Builder::new()
            .name("jarvis-tiktak-add".into())
            .spawn(move || {
                let result =
                    catch_unwind(AssertUnwindSafe(|| tiktak::add(&connector, &request.item)))
                        .unwrap_or_else(|_| Err("паника".into()));
                let result = match result {
                    Ok(_) => {
                        tracing::info!(event = request.item.event, "добавлено в Tik Tak");
                        Ok(Outcome::Done)
                    }
                    Err(why) => {
                        tracing::warn!(%why, "в Tik Tak не добавлено");
                        Err(ActionError::Invalid(why))
                    }
                };
                let _ = events.send(CoreMsg::ActionDone { generation, result });
            });
        if let Err(e) = spawned {
            let _ = self.events.send(CoreMsg::ActionDone {
                generation,
                result: Err(ActionError::Invalid(format!(
                    "не удалось запустить поток: {e}"
                ))),
            });
        }
    }

    /// Вопрос и окно для «забудь».
    fn memory_forget_question(&self) -> Option<(String, DialogSpec)> {
        let request = self.memory_pending.as_ref()?;
        let memory = self.memory.as_ref()?;
        let (speech, heading, text) = match &request.op {
            MemoryOp::Forget { ids } => {
                let texts = memory.describe(ids).ok()?;
                let speech = match texts.as_slice() {
                    [one] => format!("Забыть, что {}?", lower_first(one)),
                    _ => format!("Забыть {} записи из памяти?", texts.len()),
                };
                let list: Vec<String> = texts.iter().map(|t| format!("• {t}")).collect();
                (speech, "Забыть из памяти?".to_owned(), list.join("\n"))
            }
            MemoryOp::ForgetAll => (
                "Забыть всё, что я о вас помню?".to_owned(),
                "Забыть всю память?".to_owned(),
                format!(
                    "Фактов в памяти: {}. Копия останется в data\\backups.",
                    memory.facts().len()
                ),
            ),
            MemoryOp::Remember { .. } => return None,
        };
        let spec = DialogSpec {
            title: "Джарвис — подтверждение".into(),
            heading,
            text: format!("{text}\n\nОтветьте голосом («да» / «нет») или кнопкой."),
            buttons: vec![
                DialogButton {
                    id: BUTTON_YES,
                    label: "Да, забыть".into(),
                },
                DialogButton {
                    id: BUTTON_NO,
                    label: "Нет".into(),
                },
            ],
            default_button: BUTTON_NO,
        };
        Some((speech, spec))
    }

    /// Забыть (подтверждено).
    fn execute_memory_forget(&mut self) -> Result<Outcome, ActionError> {
        let request = self
            .memory_pending
            .take()
            .ok_or_else(|| ActionError::Invalid("нечего забывать".into()))?;
        let memory = self
            .memory
            .as_mut()
            .ok_or_else(|| ActionError::Invalid("память выключена".into()))?;
        let result = match &request.op {
            MemoryOp::Forget { ids } => memory.forget(ids).map(|r| r.map_err(|why| why.reason())),
            MemoryOp::ForgetAll => memory.forget_all().map(Ok),
            MemoryOp::Remember { .. } => Ok(Err("не «забудь»".to_owned())),
        };
        let outcome = match result {
            Ok(Ok(n)) => {
                tracing::info!(forgotten = n, "забыто из памяти");
                self.hide_today_talk();
                Ok(Outcome::Done)
            }
            Ok(Err(why)) => Err(ActionError::Invalid(why)),
            Err(e) => Err(ActionError::Invalid(jarvis_core::error_chain(&e))),
        };
        self.send_memory_block();
        outcome
    }

    /// Забыто из памяти — и сегодняшние разговоры, где это звучало, больше не
    /// попадут нейросети в «сегодня ранее».
    fn hide_today_talk(&self) {
        if let Some(brain) = &self.brain {
            brain.hide_day_log();
        }
    }

    // ---------- «сон» ----------

    /// Пора ли разобрать журнал: Джарвис простаивает `memory.sleep_idle_mins`
    /// и есть неразобранные прошедшие дни. Разбор — в своём потоке.
    fn tick_sleep(&mut self, now: Instant) {
        let config = &self.config.memory;
        if self.sleep_job.is_some()
            || now < self.sleep_next
            || !config.sleep
            || self.memory.is_none()
            || self.brain.is_none()
        {
            return;
        }
        let idle = Duration::from_secs(u64::from(config.sleep_idle_mins) * 60);
        let quiet = matches!(self.state, State::Idle | State::Paused)
            && self.answer.is_none()
            && self.executing.is_none()
            && self.pending.is_none();
        if !quiet || now.duration_since(self.last_activity) < idle {
            return;
        }
        match self.start_sleep(false) {
            Ok(true) => {}
            // Новое появится только после разговора — он сбросит тишину.
            Ok(false) => self.sleep_next = now + SLEEP_NOTHING_PAUSE,
            Err(why) => {
                tracing::warn!(error = %why, "«сон» не начат");
                self.sleep_next = now + SLEEP_RETRY;
            }
        }
    }

    /// Запустить разбор следующей части журнала в своём потоке.
    /// `Ok(false)` — разбирать нечего. `include_today` — и сегодняшний день
    /// («Разобрать сейчас»).
    fn start_sleep(&mut self, include_today: bool) -> Result<bool, String> {
        if self.limit_reached() {
            return Err("дневной лимит на нейросеть исчерпан".into());
        }
        let config = &self.config.memory;
        let log = DayLog::open(&self.data_dir, config.encrypt);
        let task = SleepState::load(&self.data_dir)
            .and_then(|state| {
                dream_sleep::next_task(&log, &state, local_now().date(), include_today)
            })
            .map_err(|e| format!("журнал не прочитан: {}", jarvis_core::error_chain(&e)))?;
        let Some(task) = task else {
            return Ok(false);
        };
        let memory = self.memory.as_ref().ok_or("память выключена")?;
        let message = dream_sleep::task_message(&task, memory);
        tracing::info!(
            day = %task.day,
            from = task.start + 1,
            to = task.end,
            model = %config.model,
            "«сон»: разбираю журнал"
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let events = self.events.clone();
        let full_config = self.config.clone();
        std::thread::Builder::new()
            .name("jarvis-sleep".into())
            .spawn(move || {
                let result = dream_sleep::sleep_model(&full_config)
                    .map_err(dream_sleep::SleepError::Llm)
                    .and_then(|model| dream_sleep::dream(model.as_ref(), &message, &flag))
                    .map_err(|e| jarvis_core::error_chain(&e));
                let _ = events.send(CoreMsg::Sleep(result));
            })
            .map_err(|e| format!("поток не запустился: {e}"))?;
        self.sleep_job = Some((task, cancel));
        Ok(true)
    }

    fn on_sleep(&mut self, result: Result<(Dream, jarvis_llm::AssistantTurn), String>) {
        let Some((task, _)) = self.sleep_job.take() else {
            return;
        };
        let now = Instant::now();
        let (dream, turn) = match result {
            Ok(done) => done,
            Err(why) => {
                tracing::warn!(error = %why, "«сон» не удался — попробую позже");
                self.sleep_next = now + SLEEP_RETRY;
                self.finish_manual_sleep(Some(format!("Не удалось: {why}")));
                return;
            }
        };
        if let Some(brain) = &self.brain {
            brain.record_spend(turn.model.clone(), turn.usage);
        }
        let Some(memory) = self.memory.as_mut() else {
            return;
        };
        let config = &self.config.memory;
        let log = DayLog::open(&self.data_dir, config.encrypt);
        match dream_sleep::finish(
            memory,
            &log,
            &self.data_dir,
            config.encrypt,
            &task,
            &dream,
            local_now(),
            config.keep_days,
        ) {
            Ok(done) => {
                let s = &done.stats;
                tracing::info!(
                    day = %task.day,
                    exchanges = task.end - task.start,
                    added = s.added,
                    updated = s.updated,
                    confirmed = s.confirmed,
                    archived = s.archived,
                    diary = s.diary,
                    skipped = s.skipped.len(),
                    removed_days = done.removed_days,
                    "«сон»: память обновлена"
                );
                for why in &s.skipped {
                    tracing::info!(%why, "«сон»: действие пропущено");
                }
                // Есть ещё дни — следующий сразу (тишина та же).
                self.sleep_next = now;
                self.send_memory_block();
                if let Some(manual) = self.sleep_manual.as_mut() {
                    manual.add(&done.stats);
                    self.continue_manual_sleep();
                }
            }
            Err(e) => {
                let why = jarvis_core::error_chain(&e);
                tracing::error!(error = %why, "«сон»: память не записана");
                self.sleep_next = now + SLEEP_RETRY;
                self.finish_manual_sleep(Some(format!("Память не записана: {why}")));
            }
        }
    }

    /// «Разобрать сейчас»: следующая часть журнала или итог окну.
    fn continue_manual_sleep(&mut self) {
        let rounds = self.sleep_manual.as_ref().map_or(0, |m| m.rounds);
        if rounds >= MANUAL_SLEEP_ROUNDS {
            self.finish_manual_sleep(Some(
                "Разобрана часть журнала — остальное разберётся позже".into(),
            ));
            return;
        }
        match self.start_sleep(true) {
            Ok(true) => self.send_window_memory(None),
            Ok(false) => self.finish_manual_sleep(None),
            Err(why) => self.finish_manual_sleep(Some(format!("Не удалось: {why}"))),
        }
    }

    /// Итог «Разобрать сейчас» — окну (`note` — особый итог вместо счёта).
    fn finish_manual_sleep(&mut self, note: Option<String>) {
        let Some(manual) = self.sleep_manual.take() else {
            return;
        };
        let note = note.unwrap_or_else(|| manual.summary());
        tracing::info!(%note, "«сон» из окна закончен");
        self.send_window_memory(Some(note));
    }

    // ---------- раздел «Память» в окне ----------

    fn send_window_memory(&self, note: Option<String>) {
        let config = &self.config;
        let off_reason = match (&self.memory, config.llm.enabled, config.memory.enabled) {
            (Some(_), _, _) => None,
            (None, false, _) => Some("нейросеть выключена — память работает только с ней".into()),
            (None, _, false) => Some("память выключена ([memory] enabled = false)".into()),
            (None, true, true) => Some("файл памяти не открылся — подробности в логе".into()),
        };
        let pending_days = self.memory.as_ref().and_then(|_| {
            let log = DayLog::open(&self.data_dir, config.memory.encrypt);
            SleepState::load(&self.data_dir)
                .and_then(|state| dream_sleep::pending_days(&log, &state))
                .inspect_err(|e| {
                    tracing::warn!(error = %jarvis_core::error_chain(e), "окно: журнал не прочитан")
                })
                .ok()
        });
        let view = crate::main_window::MemoryView {
            memory: self.memory.as_ref(),
            off_reason,
            pending_days,
            sleeping: self.sleep_job.is_some(),
            can_sleep: config.memory.sleep && self.brain.is_some(),
            note,
        };
        self.send_ui(UiMsg::Page(crate::main_window::memory_json(&view)));
    }

    /// Кнопка раздела «Память». Удаление уже подтверждено на странице
    /// (вторым нажатием); перед ним — копия файла фактов.
    fn memory_edit(&mut self, action: &str, id: Option<u32>) {
        let note = match self.memory_edit_inner(action, id) {
            Ok(note) => note,
            Err(why) => Some(format!("Не удалось: {why}")),
        };
        self.send_window_memory(note);
    }

    fn memory_edit_inner(
        &mut self,
        action: &str,
        id: Option<u32>,
    ) -> Result<Option<String>, String> {
        if action == "sleep_now" {
            return self.manual_sleep();
        }
        let memory = self.memory.as_mut().ok_or("память выключена")?;
        let error = |e: jarvis_app::memory::MemoryError| jarvis_core::error_chain(&e);
        let note = match (action, id) {
            ("confirm", Some(id)) => {
                memory
                    .confirm(id, local_now())
                    .map_err(error)?
                    .map_err(|why| why.reason())?;
                tracing::info!(id, "окно: факт подтверждён");
                "Подтверждено"
            }
            ("forget", Some(id)) => {
                memory
                    .forget(&[id])
                    .map_err(error)?
                    .map_err(|why| why.reason())?;
                tracing::info!(id, "окно: факт забыт");
                if let Some(brain) = &self.brain {
                    brain.hide_day_log();
                }
                "Забыто (копия — в data\\backups)"
            }
            ("forget_all", _) => {
                let n = memory.forget_all().map_err(error)?;
                tracing::info!(forgotten = n, "окно: вся память забыта");
                if let Some(brain) = &self.brain {
                    brain.hide_day_log();
                }
                "Память очищена (копия — в data\\backups)"
            }
            ("canon", _) => {
                let path = memory.ensure_canon_file().map_err(error)?;
                std::process::Command::new("notepad.exe")
                    .arg(&path)
                    .spawn()
                    .map_err(|e| format!("Блокнот не открылся: {e}"))?;
                tracing::info!(path = %path.display(), "окно: канон открыт");
                "Канон открыт в Блокноте — сохраните (Ctrl+S), и Джарвис учтёт его со следующего разговора"
            }
            _ => {
                tracing::warn!(%action, ?id, "окно: непонятное действие с памятью");
                return Ok(None);
            }
        };
        self.send_memory_block();
        Ok(Some(note.to_owned()))
    }

    /// «Разобрать сейчас»: весь журнал, с сегодняшним днём, по частям.
    fn manual_sleep(&mut self) -> Result<Option<String>, String> {
        if self.memory.is_none() || self.brain.is_none() {
            return Err("нужны нейросеть и память".into());
        }
        if !self.config.memory.sleep {
            return Err("«сон» выключен ([memory] sleep = false)".into());
        }
        if self.sleep_job.is_some() {
            if self.sleep_manual.is_none() {
                self.sleep_manual = Some(ManualSleep::default());
            }
            return Ok(Some("Уже разбираю — итог появится здесь".into()));
        }
        self.sleep_manual = Some(ManualSleep::default());
        match self.start_sleep(true) {
            Ok(true) => Ok(Some("Разбираю журнал…".into())),
            Ok(false) => {
                self.sleep_manual = None;
                Ok(Some("Разбирать нечего: весь журнал уже разобран".into()))
            }
            Err(why) => {
                self.sleep_manual = None;
                Err(why)
            }
        }
    }

    /// Канон изменили руками — новый текст со следующего разговора.
    fn refresh_canon(&mut self) {
        if self.memory.as_mut().is_some_and(Memory::reload_canon) {
            tracing::info!("канон изменён — учту со следующего разговора");
            self.send_memory_block();
        }
    }

    fn journal_answer(&self, answer: &AnswerTurn, error: Option<String>) {
        let approval = Approval {
            heard: Heard {
                text: answer.question.clone(),
                score: 1.0,
                slots: SlotValues::new(),
                at: answer.asked,
            },
            note: PermissionNote::Builtin,
            answered_by: None,
        };
        let result = if error.is_some() { "failed" } else { "ok" };
        self.write_journal(&approval, LLM_JOURNAL_ID, result, error);
    }

    /// Следующая команда, которую попросила нейросеть, — когда Джарвис свободен.
    fn next_llm_command(&mut self, now: Instant) {
        // И пока Джарвис договаривает итог прошлой команды: фраза таймера
        // звучит сразу, и следующая команда оборвала бы её («поставь таймеры
        // на три и на пять минут» — было слышно только про пять).
        // На паузе просьбы нейросети забываются: спрашивать о них после
        // паузы, может быть через час, — неожиданно.
        if self.state == State::Paused {
            self.drop_llm_requests(PAUSED);
            return;
        }
        let free = self.answer.is_none()
            && self.executing.is_none()
            && self.pending.is_none()
            && self.speaking.is_none()
            && !self.gate.is_muted()
            && self.state.accepts_commands();
        if !free {
            return;
        }
        if self.next_memory_forget(now) || self.next_planner_add(now) {
            return;
        }
        let Some(request) = self.llm_commands.pop_front() else {
            return;
        };
        // Встроенные — только из `LLM_BUILTINS` (таймер), слоты проверяются там же.
        let checked = if is_builtin(&request.command) {
            builtin_slot_values(&request.command, request.value.as_deref())
        } else {
            self.registry
                .get(&request.command)
                .ok_or_else(|| "такой команды больше нет".to_owned())
                .and_then(|c| slot_values(c, request.value.as_deref()))
        };
        match checked {
            Ok(slots) => {
                tracing::info!(command = %request.command, "команда по просьбе нейросети");
                *self.llm_tool.borrow_mut() = Some(request.tool_use_id);
                let text = format!(
                    "нейросеть: {}",
                    spoken_phrase(&self.registry, &request.command)
                );
                self.command(request.command, text, 1.0, slots, now);
            }
            Err(why) => {
                tracing::warn!(command = %request.command, %why, "команда нейросети отклонена");
                // Модели велено не объявлять команду — значит, пользователь
                // ждёт итога от Джарвиса: отказ должен быть слышен.
                self.play(if is_builtin(&request.command) {
                    Reply::OutOfRange
                } else {
                    Reply::Failed
                });
                if let Some(brain) = &self.brain {
                    brain.outcome(ToolOutcome {
                        tool_use_id: request.tool_use_id,
                        text: format!("Не выполнено: {why}."),
                        is_error: true,
                    });
                }
            }
        }
    }

    /// Забыть просьбы нейросети, до которых не дошло (команды, «забудь»,
    /// записи в Tik Tak), и сообщить ей об этом.
    fn drop_llm_requests(&mut self, why: &str) {
        let ids: Vec<String> = (self.llm_commands.drain(..).map(|r| r.tool_use_id))
            .chain(self.memory_forget.drain(..).map(|r| r.tool_use_id))
            .chain(self.planner_queue.drain(..).map(|r| r.tool_use_id))
            .collect();
        if !ids.is_empty() {
            tracing::info!(count = ids.len(), why, "просьбы нейросети забыты");
        }
        for id in ids {
            self.memory_outcome(&id, Err(why.to_owned()));
        }
    }

    // ---------- аварийная остановка и прочее ----------

    fn emergency_stop(&mut self, stop: Stop) {
        tracing::warn!(source = stop.source(), "аварийная остановка");
        self.held = None;
        if let Some((_, cancel)) = &self.sleep_job {
            cancel.store(true, Ordering::Release);
        }
        // Горячая клавиша — всё, включая задачу Клоду; «стоп» голосом её не
        // трогает (для этого «отмени задачу»): им часто прерывают речь.
        if stop == Stop::Hotkey {
            self.cancel_claude("аварийная остановка");
        }
        if let Some(pending) = self.pending.take() {
            let approval = Approval {
                heard: pending.heard,
                note: PermissionNote::No,
                answered_by: None,
            };
            self.write_journal(
                &approval,
                &pending.id,
                "not_executed",
                Some("аварийная остановка".into()),
            );
        }
        if let Some(running) = self.executing.take() {
            self.write_journal(
                &running.approval,
                &running.id,
                "failed",
                Some("аварийная остановка".into()),
            );
        }
        self.apply(match stop {
            Stop::Hotkey => Event::EmergencyStop,
            Stop::Voice => Event::VoiceStop,
        });
    }

    /// «Обнови команды»: перечитать пакеты без перезапуска. `false` — не
    /// загрузилось ни одной команды (старый набор остаётся).
    fn reload_commands(&mut self, source: &str) -> bool {
        let registry = jarvis_core::commands::Registry::load(&self.commands_dir);
        for problem in &registry.errors {
            tracing::error!("пропущено: {problem}");
        }
        for warning in &registry.warnings {
            tracing::warn!("{warning}");
        }
        if registry.commands.is_empty() {
            tracing::error!(
                source,
                "после перезагрузки ни одной команды — оставляю прежние"
            );
            return false;
        }
        tracing::info!(
            source,
            commands = registry.commands.len(),
            errors = registry.errors.len(),
            "команды перезагружены"
        );
        self.resolver =
            CommandResolver::new(&registry, self.wake_matcher.clone(), &self.config.nlu);
        if self.config.listen.hotwords_score > 0.0 {
            self.pipeline
                .set_hotwords(hotword_phrases(&registry, &self.config.wake.words));
        }
        if let Some(brain) = &self.brain {
            brain.set_commands(tool_commands(&registry));
        }
        self.registry = registry;
        // Файлы заметок могли смениться — нейросеть видит записи новых.
        self.send_memory_block();
        true
    }

    fn send_window_commands(&self) {
        let list = crate::main_window::commands_json(&self.registry, &self.permissions);
        self.send_ui(UiMsg::Commands(list));
    }

    /// Решение пользователя из главного окна — как ответ на вопрос-разрешение.
    fn set_permission(&mut self, id: &str, value: &str) {
        let Some(command) = self.registry.get(id) else {
            tracing::warn!(%id, "окно: нет такой команды");
            return;
        };
        let result = match value {
            "ask" => self.permissions.forget(command).map(|_| ()),
            "always" => self.permissions.record(command, Answer::Always),
            "never" => self.permissions.record(command, Answer::Never),
            _ => {
                tracing::warn!(%id, %value, "окно: непонятное разрешение");
                return;
            }
        };
        match result {
            Ok(()) => tracing::info!(%id, %value, "разрешение изменено в окне"),
            Err(e) => {
                tracing::error!(error = %jarvis_core::error_chain(&e), %id, "разрешение не сохранилось")
            }
        }
    }

    fn forget_permissions(&mut self, source: &str) {
        match self.permissions.forget_all() {
            Ok(n) => {
                tracing::info!(forgotten = n, source, "разрешения забыты");
                self.play(Reply::Done);
            }
            Err(e) => {
                tracing::error!(error = %jarvis_core::error_chain(&e), "не удалось забыть разрешения");
                self.play(Reply::Failed);
            }
        }
    }

    fn write_journal(
        &self,
        approval: &Approval,
        command: &str,
        result: &'static str,
        error: Option<String>,
    ) {
        // Свою команду (не встроенную и не по просьбе нейросети) — запомнить
        // для нейросети: «а почему не сработало?».
        let by_llm = self.llm_tool.borrow().is_some();
        let stopped = error.as_deref() == Some("аварийная остановка");
        if result == "failed" && !stopped {
            self.mood_failure();
        }
        let outcome = match (result, approval.note) {
            (_, PermissionNote::DryRun) => None,
            (_, _) if stopped => Some("прервано аварийной остановкой"),
            ("not_executed", _) if error.as_deref() == Some(PAUSED) => {
                Some("не выполнено: Джарвиса поставили на паузу")
            }
            ("ok", _) => Some("выполнено"),
            ("not_executed", PermissionNote::Timeout) => {
                Some("не выполнено: пользователь не ответил на вопрос-разрешение")
            }
            ("not_executed", _) => Some("не выполнено: пользователь не разрешил"),
            ("failed", _) => Some("не удалось"),
            _ => None,
        };
        if command != LLM_JOURNAL_ID
            && !is_builtin(command)
            && !by_llm
            && let Some(outcome) = outcome
        {
            // Слова пользователя (с числом и т. п.), без кнопки — как называется.
            let said = self.resolver.strip_wake(&approval.heard.text);
            let phrase = if said.trim().is_empty() {
                spoken_phrase(&self.registry, command)
            } else {
                said
            };
            self.recent_commands.borrow_mut().push(
                Instant::now(),
                jarvis_app::brain::local_now(),
                &phrase,
                outcome,
            );
        }
        // Команду просила нейросеть — сообщить ей итог.
        if command != LLM_JOURNAL_ID
            && let Some(tool_use_id) = self.llm_tool.borrow_mut().take()
            && let Some(brain) = &self.brain
        {
            brain.outcome(ToolOutcome {
                tool_use_id,
                text: match result {
                    "ok" => "Выполнено.".to_owned(),
                    // «Сколько осталось» / «отмени таймер», когда таймеров нет.
                    "nothing" => {
                        "Выполнено: делать было нечего, Джарвис сказал об этом.".to_owned()
                    }
                    "not_executed" => format!(
                        "Не выполнено: {}.",
                        error.as_deref().unwrap_or("пользователь не разрешил")
                    ),
                    _ => format!(
                        "Не удалось{}.",
                        error
                            .as_deref()
                            .map(|e| format!(": {e}"))
                            .unwrap_or_default()
                    ),
                },
                is_error: !matches!(result, "ok" | "nothing"),
            });
        }
        let Some(journal) = &self.journal else {
            return;
        };
        journal.write(&Entry {
            time: journal::now(),
            heard: approval.heard.text.clone(),
            command: command.to_owned(),
            slots: approval.heard.slots.clone(),
            score: approval.heard.score,
            permission: approval.note,
            answered_by: approval.answered_by,
            result,
            error,
        });
    }

    fn play(&mut self, reply: Reply) {
        if self.quiet {
            return;
        }
        // Старый пакет может не знать нового ответа — сказать близкий по смыслу.
        let reply = match reply.fallback() {
            Some(fallback) if self.pack.variants(reply).is_empty() => fallback,
            _ => reply,
        };
        if self.pack.variants(reply).is_empty() {
            return;
        }
        if let Some(duration) = self.player.play(reply) {
            self.muted_for(duration);
        }
    }

    /// Джарвис говорит `duration`: микрофон заглушён, и это время не должно
    /// съедать ожидание команды или ответа (учитывается в конце `apply`).
    fn muted_for(&mut self, duration: Duration) {
        self.gate.mute_for(duration + ECHO_TAIL);
        self.spoke_pending += duration + ECHO_TAIL;
    }

    /// Продлить ожидание на время своих фраз, накопленное с прошлого раза.
    fn flush_spoke(&mut self) {
        let spoke = std::mem::take(&mut self.spoke_pending);
        if !spoke.is_zero() {
            self.state = transition(
                self.state,
                Event::Spoke(spoke),
                Instant::now(),
                self.timings,
            )
            .next;
        }
    }

    /// Приветствие при запуске по времени суток («Доброе утро, сэр»), если
    /// оно есть в звуковом пакете.
    fn greet(&mut self) {
        if self.quiet {
            return;
        }
        let part = DayPart::from_hour(jarvis_core::journal::local_hour());
        let variants = self.pack.greetings(part);
        if variants.is_empty() {
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos() as usize);
        let index = nanos % variants.len();
        let clip = variants[index].clone();
        match self.player.play_clip(&clip) {
            Ok(d) => {
                tracing::info!(part = part.key(), "приветствие");
                self.muted_for(d);
            }
            Err(e) => {
                tracing::warn!(error = %jarvis_core::error_chain(&e), "не удалось поздороваться")
            }
        }
    }

    fn play_sound(&mut self, sound: &Sound) {
        if self.quiet {
            return;
        }
        let duration = match sound {
            Sound::Reply(key) => match Reply::ALL.into_iter().find(|r| r.key() == key) {
                Some(r) if !self.pack.variants(r).is_empty() => self.player.play(r),
                _ => None,
            },
            Sound::File(path) => {
                match jarvis_audio::wav::read(path).and_then(|clip| self.player.play_clip(&clip)) {
                    Ok(d) => Some(d),
                    Err(e) => {
                        tracing::error!(error = %jarvis_core::error_chain(&e), "не удалось проиграть звук");
                        None
                    }
                }
            }
        };
        if let Some(d) = duration {
            self.muted_for(d);
        }
    }

    // ---------- синтез речи ----------

    /// Отправляет фразу на синтез. `false` — голоса нет (не настроен, ещё
    /// грузится или не загрузился).
    fn speak(&mut self, text: String, purpose: Purpose) -> bool {
        if self.quiet {
            return false;
        }
        // Подробности голосом выключены — вопрос и уточнение звучат фразами
        // звукового пакета (голосом пакета), подробности — в окне.
        let details = matches!(purpose, Purpose::Ask(_) | Purpose::Clarify);
        if details && !self.config.voice.spoken_details {
            return false;
        }
        let Some(speech) = self.speech.as_ref().filter(|_| self.speech_ready) else {
            return false;
        };
        self.speech_id += 1;
        self.speaking = Some(purpose);
        speech.say(self.speech_id, text);
        true
    }

    /// Ответ из звукового пакета, который заменяет синтезированная фраза.
    fn spoken_instead(&mut self, reply: Reply) -> bool {
        match reply {
            Reply::Ask => self.speech_ready && self.config.voice.spoken_details,
            Reply::NotUnderstood => std::mem::take(&mut self.clarifying),
            _ => false,
        }
    }

    fn on_speech(&mut self, event: SpeechEvent) {
        match event {
            SpeechEvent::Ready { voice, load_time } => {
                tracing::info!(%voice, ms = load_time.as_millis() as u64, "голос синтеза загружен");
                self.speech_ready = true;
                if let Some(check) = self.startup.as_mut() {
                    check.voice(None);
                }
                if std::mem::take(&mut self.warn_elevated) {
                    self.speak(speech::elevated_warning_text(), Purpose::Notice);
                }
            }
            SpeechEvent::Unavailable(why) => {
                tracing::error!(%why, "голос синтеза не загрузился — отвечаю звуковым пакетом");
                if let Some(check) = self.startup.as_mut() {
                    check.voice(Some(why.clone()));
                }
                self.speech = None;
                self.speech_ready = false;
            }
            SpeechEvent::Clip {
                id,
                clip,
                synth_time,
            } => {
                // Предложение ответа нейросети — в очередь, звучит по порядку.
                if let Some(answer) = self.answer.as_mut()
                    && answer.queue.ready(id, Arc::clone(&clip))
                {
                    return;
                }
                let Some(purpose) = self.take_speaking(id) else {
                    return;
                };
                match self.player.play_clip(&clip) {
                    Ok(duration) => {
                        tracing::debug!(
                            ?purpose,
                            synth_ms = synth_time.as_millis() as u64,
                            secs = duration.as_secs_f32(),
                            "говорю"
                        );
                        self.gate.mute_for(duration + ECHO_TAIL);
                        if matches!(purpose, Purpose::Ask(_)) {
                            self.asking_aloud_until = Some(Instant::now() + duration);
                        }
                        self.apply(Event::Spoke(duration + ECHO_TAIL));
                    }
                    Err(e) => {
                        tracing::error!(error = %jarvis_core::error_chain(&e), "не удалось проиграть фразу");
                        self.speech_fallback(purpose);
                    }
                }
            }
            SpeechEvent::Failed { id, why } => {
                if let Some(answer) = self.answer.as_mut()
                    && answer.queue.contains(id)
                {
                    tracing::warn!(%why, "предложение ответа не озвучено");
                    answer.queue.failed(id);
                    return;
                }
                if let Some(purpose) = self.take_speaking(id) {
                    tracing::error!(%why, ?purpose, "синтез не удался");
                    self.speech_fallback(purpose);
                }
            }
        }
    }

    /// Назначение готовой фразы, если она всё ещё к месту.
    fn take_speaking(&mut self, id: u64) -> Option<Purpose> {
        if id != self.speech_id {
            return None;
        }
        let purpose = self.speaking.take()?;
        let relevant = match purpose {
            Purpose::Ask(generation) => {
                generation == self.ask_generation
                    && matches!(self.state, State::AskingPermission { .. })
            }
            Purpose::Clarify => matches!(self.state, State::Listening { .. }),
            Purpose::Notice => self.state != State::Paused,
        };
        relevant.then_some(purpose)
    }

    fn speech_fallback(&mut self, purpose: Purpose) {
        match purpose {
            Purpose::Ask(_) => self.play(Reply::Ask),
            Purpose::Clarify => self.play(Reply::NotUnderstood),
            Purpose::Notice => {}
        }
    }

    fn apply(&mut self, event: Event) {
        // Звуки вне `apply` (шаг цепочки, «команды обновлены») — учесть до таймеров.
        self.flush_spoke();
        let before = self.state;
        let tr = transition(self.state, event.clone(), Instant::now(), self.timings);
        self.state = tr.next;

        // Вопрос закрылся без ответа (тишина, пауза из меню значка) — не
        // выполнять, записать в журнал; иначе он «висел» бы и после паузы.
        if let Some((note, why)) = unanswered(before, self.state)
            && let Some(pending) = self.pending.take()
        {
            tracing::info!(command = %pending.id, ?note, "ответа нет — не выполняю");
            let approval = Approval {
                heard: pending.heard,
                note,
                answered_by: None,
            };
            self.write_journal(&approval, &pending.id, "not_executed", why);
        }

        for effect in tr.effects {
            match effect {
                Effect::PlayReply(reply) if self.spoken_instead(reply) => {}
                Effect::PlayReply(reply) => self.play(reply),
                Effect::SetListening(on) => self.pipeline.set_listening(on),
                Effect::SetTranscribing(on) => {
                    self.early.clear();
                    self.pipeline.set_transcribing(on);
                }
                Effect::Execute(id) => self.execute(&id),
                Effect::AskUser(id) => self.ask_user(&id),
                Effect::CloseAsk => self.close_dialog(),
                Effect::StopAll => {
                    self.player.stop();
                    // Звук оборван — микрофон глушится только на хвост эха,
                    // а не до конца прерванной фразы: сразу слышно «Джарвис».
                    self.gate.cut_to(ECHO_TAIL);
                    self.pipeline.set_barge_in(false);
                    self.speaking = None;
                    self.asking_aloud_until = None;
                    // Скрипт — завершить (всё дерево процессов), ожидания — прервать.
                    if let Some(cancel) = self.cancel.take() {
                        cancel.cancel();
                    }
                    // Зажатые клавиши — отпустить сразу, не дожидаясь потока действия.
                    jarvis_platform::release_all_keys();
                    self.generation += 1; // результат прерванного действия — в никуда
                    self.executing = None;
                    self.approval = None;
                    self.early.clear();
                    // Ответ нейросети — прервать, недоговорённое и её команды — забыть.
                    if let Some(brain) = &self.brain {
                        brain.cancel();
                    }
                    if let Some(answer) = self.answer.take() {
                        self.journal_answer(&answer, Some("аварийная остановка".into()));
                    }
                    if let Some(window) = self.text_window.take() {
                        window.close();
                    }
                    self.drop_llm_requests("аварийная остановка");
                    self.dictation = None;
                    self.drop_unstarted_claude("аварийная остановка");
                }
            }
        }
        if matches!(self.state, State::Idle | State::Paused) {
            self.llm_answered = None;
            self.llm_asked = false;
        }
        // Режим диалога кончился (выход, тайм-аут, стоп, пауза) — забыть его.
        if matches!(self.state, State::Idle | State::Paused) && self.timings.dialog.is_some() {
            tracing::info!("режим диалога выключен");
            self.timings.dialog = None;
        }
        // Диктовка — только пока ждём текст; ушли из ожидания (тишина, стоп,
        // пауза) — недиктованное забыто.
        if self
            .dictation
            .as_ref()
            .is_some_and(|d| d.listening.is_some())
            && !matches!(self.state, State::Listening { .. })
        {
            tracing::info!("диктовка прервана");
            self.dictation = None;
        }
        // «Запускаю, сэр?» — только пока ждём ответ: тишина, пауза — не запускать.
        if self.claude_confirming() && !matches!(self.state, State::Listening { .. }) {
            self.drop_unstarted_claude("ответа на «Запускаю?» нет");
        }
        // Вопрос команды действует, пока ждём ответ; новое «Джарвис» — новый разговор.
        if !matches!(self.state, State::Listening { .. }) || event == Event::WakeWord {
            self.choice = None;
        }
        // Ответ, прозвучавший в этом переходе («Да, сэр»), не съедает ожидание.
        self.flush_spoke();
        if std::mem::discriminant(&before) != std::mem::discriminant(&self.state) {
            tracing::debug!(from = ?before, to = ?self.state, ?event, "переход");
            self.refresh_ui();
        }
    }

    fn refresh_ui(&self) {
        let problem = self.problem.as_ref().or(self.mic.problem());
        let indicator = match (&self.state, problem, self.ready) {
            (State::Paused, _, _) => Indicator::Paused,
            (_, Some(why), _) => Indicator::Problem(why.clone()),
            (_, None, false) => Indicator::Starting,
            (State::Idle, None, true) => Indicator::Idle,
            (State::AskingPermission { .. }, None, true) => Indicator::Asking,
            (
                State::Listening { .. }
                | State::Executing
                | State::FollowUp { .. }
                | State::Conversation { .. },
                None,
                true,
            ) => Indicator::Listening,
        };
        self.send_ui(UiMsg::Indicator(indicator));
    }

    // ---------- настроение ----------

    /// Пользователь сказал что-то Джарвису (команда или вопрос).
    fn mood_user(&self, text: &str) {
        if let Some(mood) = self.mood.borrow_mut().as_mut() {
            mood.on_user(text);
        }
        self.show_mood();
    }

    fn mood_failure(&self) {
        if let Some(mood) = self.mood.borrow_mut().as_mut() {
            mood.on_failure();
        }
        self.show_mood();
    }

    /// Настроение в окне — если изменилось.
    fn show_mood(&self) {
        self.mood_checked.set(Some(Instant::now()));
        let name = self.mood.borrow_mut().as_mut().map(|m| m.current());
        if name != self.mood_shown.get() {
            if let Some(name) = name {
                tracing::info!(mood = name, "настроение");
            }
            self.mood_shown.set(name);
            self.send_ui(UiMsg::Mood(name.map(str::to_owned)));
        }
    }

    fn send_ui(&self, msg: UiMsg) {
        if self.ui.send(msg).is_ok() {
            self.waker.wake();
        }
    }
}

/// Что сказать и показать, если нейросеть не ответила.
fn failure_text(failure: &Failure) -> String {
    match failure {
        Failure::NoKey => "Сэр, ключ доступа к нейросети не настроен.".into(),
        Failure::BadKey => "Сэр, сервер не принял ключ доступа к нейросети.".into(),
        Failure::Busy => "Сервер нейросети перегружен, сэр. Попробуйте чуть позже.".into(),
        Failure::Refused => "Боюсь, на это я не отвечу, сэр.".into(),
        Failure::Limit => {
            "Сэр, дневной лимит на нейросеть исчерпан. Продолжу после полуночи.".into()
        }
        Failure::Offline => "Нет связи с сервером, сэр.".into(),
        Failure::Other(why) => format!("Не удалось, сэр ({why})."),
    }
}

/// Фраза с точкой в конце (для озвучки пересказа).
fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?', '…']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// Имя «команды» вопроса нейросети в журнале действий.
const LLM_JOURNAL_ID: &str = "llm";

/// Поток нейросети: ключ — из хранилища ОС при первом вопросе.
fn spawn_brain(
    config: &Config,
    registry: &Registry,
    data_dir: &Path,
    memory: bool,
    events: Sender<CoreMsg>,
) -> Option<Brain> {
    let llm = &config.llm;
    let factory: ModelFactory = ModelTarget::brain_factory(config);
    tracing::info!(
        model = %llm.model,
        backup = %llm.backup_model,
        backup_after_secs = llm.backup_after_secs,
        format = ?config.catalog.format_of(&llm.model),
        effort = %llm.effort,
        server = %llm.server,
        openai_server = %llm.openai_server,
        "нейросеть включена"
    );
    let options = BrainOptions {
        conversation: Duration::from_secs(u64::from(llm.memory_mins) * 60),
        ledger: Some(Ledger::open(data_dir, local_now()).priced_by(config)),
        daily_limit_usd: daily_limit_usd(llm.daily_limit, llm.rub_per_usd),
        day_log: if memory {
            DayLog::open(data_dir, config.memory.encrypt)
        } else {
            DayLog::disabled()
        },
        memory_tool: memory,
        lookups: jarvis_app::lookup::from_config(
            config,
            Some(data_dir),
            &registry
                .note_files()
                .into_iter()
                .map(|(path, _)| path)
                .collect::<Vec<_>>(),
            true,
        ),
        planner_tool: config.llm.enabled && config.tiktak.enabled,
        character: jarvis_app::character::describe(&config.character),
    };
    Brain::spawn(
        factory,
        tool_commands(registry),
        options,
        Box::new(move |event| {
            let _ = events.send(CoreMsg::Brain(event));
        }),
    )
    .inspect_err(|e| tracing::error!(error = %e, "не удалось запустить поток нейросети"))
    .ok()
}

/// «Пары по средам» → «пары по средам» (для «Забыть, что …?»); слово
/// заглавными («CS2», «МГУ») не трогается.
fn lower_first(text: &str) -> String {
    let first_word = text.split_whitespace().next().unwrap_or("");
    if first_word.chars().filter(|c| c.is_alphabetic()).count() > 1
        && first_word
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(char::is_uppercase)
    {
        return text.to_owned();
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Текст окна-вопроса: что именно произойдёт (раздел 2.1 ТЗ) — с уже
/// подставленными значениями слотов.
fn permission_dialog(command: &Command, offer_always: bool, slots: &SlotValues) -> DialogSpec {
    let phrase = speech::filled_phrase(command, slots);
    let description = jarvis_core::slots::fill(&command.description, slots);
    let action = command.action.with_slots(slots);
    let details = match &action {
        ActionSpec::OpenUrl { url, .. } => format!("Адрес: {url}"),
        ActionSpec::LaunchApp { path, args, .. } => {
            format!(
                "Программа: {path}\nАргументы: {}",
                if args.is_empty() {
                    "нет".into()
                } else {
                    args.join(" ")
                }
            )
        }
        ActionSpec::RunScript {
            path,
            args,
            timeout_sec,
        } => format!(
            "Скрипт: {}\nАргументы: {}\nНе дольше {} с",
            command.dir.join(path).display(),
            if args.is_empty() {
                "нет".into()
            } else {
                args.join(" ")
            },
            timeout_sec.unwrap_or(jarvis_core::commands::DEFAULT_SCRIPT_TIMEOUT_SEC)
        ),
        other => format!("Действие: {}", other.summary()),
    };
    let mut buttons = vec![DialogButton {
        id: BUTTON_YES,
        label: "Да".into(),
    }];
    if offer_always {
        buttons.push(DialogButton {
            id: BUTTON_ALWAYS,
            label: "Всегда".into(),
        });
    }
    buttons.push(DialogButton {
        id: BUTTON_NO,
        label: "Нет".into(),
    });
    buttons.push(DialogButton {
        id: BUTTON_NEVER,
        label: "Никогда".into(),
    });
    let voice = if offer_always {
        "«да», «всегда», «нет» или «никогда»"
    } else {
        "«да», «нет» или «никогда» (эта команда всегда спрашивает)"
    };
    DialogSpec {
        title: "Джарвис — разрешение".into(),
        heading: format!(
            "Сэр, команда «{phrase}» {}.",
            description.trim().trim_end_matches('.')
        ),
        text: format!(
            "{details}\nПакет команд: {} ({})\n\nРазрешить? Ответьте голосом — {voice} — или кнопкой. \
             Без ответа через 10 секунд команда не выполнится.",
            command.pack, command.id
        ),
        buttons,
        default_button: BUTTON_NO,
    }
}

/// Что-то играет (видео, музыка) — заговаривать самому не время.
fn something_plays() -> bool {
    use jarvis_platform::media_pick::PlayState;
    jarvis_platform::media_sessions()
        .map(|list| list.iter().any(|s| s.state == PlayState::Playing))
        .unwrap_or(true) // не узнали — лучше промолчать
}

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_core::commands::MediaOp;
    use std::path::PathBuf;

    #[test]
    fn phrases_cut_on_a_preposition_wait_for_the_rest() {
        // Из логов 2026-12: «…завтра в», «…тойс на».
        for text in [
            "какая погода будет завтра в",
            "поставь таймер на",
            "расскажи про",
        ] {
            assert!(hangs(text), "{text}");
        }
        for text in [
            "в",
            "открой ютуб",
            "что у меня в заметках",
            "поставь на паузу",
            "",
        ] {
            assert!(!hangs(text), "{text}");
        }
        assert!(PHRASE_HOLD < jarvis_core::state::SPEAKING_GRACE);
    }

    #[test]
    fn question_closed_by_pause_does_not_hang() {
        let asking = State::AskingPermission {
            until: Instant::now(),
        };
        assert_eq!(
            unanswered(asking, State::Paused),
            Some((PermissionNote::No, Some(PAUSED.to_owned())))
        );
        assert_eq!(
            unanswered(asking, State::Idle),
            Some((PermissionNote::Timeout, None))
        );
        assert_eq!(unanswered(asking, asking), None);
        assert_eq!(unanswered(State::Executing, State::Paused), None);
    }

    #[test]
    fn short_follow_ups_are_recognised() {
        for word in ["подробнее", "Почему?", " ещё ", "спасибо"] {
            assert!(is_short_follow_up(word), "{word}");
        }
        for word in ["казань", "ну", "а", "подробнее пожалуйста"] {
            assert!(!is_short_follow_up(word), "{word}");
        }
    }

    #[test]
    fn forget_question_starts_lowercase_except_abbreviations() {
        assert_eq!(lower_first("Пары по средам"), "пары по средам");
        assert_eq!(lower_first("CS2 — любимая игра"), "CS2 — любимая игра");
        assert_eq!(lower_first("МГУ — место учёбы"), "МГУ — место учёбы");
        assert_eq!(lower_first("Я люблю чай"), "я люблю чай");
        assert_eq!(lower_first(""), "");
    }

    fn command(always_ask: bool, action: ActionSpec) -> Command {
        Command {
            id: "open_youtube".into(),
            pack: "browser".into(),
            phrases: vec!["открой ютуб".into()],
            description: "откроет YouTube в браузере".into(),
            reply: ReplyChoice::Reply(Reply::Done),
            always_ask,
            slots: Default::default(),
            action,
            dir: PathBuf::from("commands/browser"),
        }
    }

    #[test]
    fn dialog_shows_filled_slots_and_script_paths() {
        let mut c = command(
            false,
            ActionSpec::RunScript {
                path: "backup.ps1".into(),
                args: vec!["--level={level}".into()],
                timeout_sec: Some(60),
            },
        );
        c.dir = PathBuf::from("C:\\jarvis\\commands\\my");
        let slots: SlotValues = [("level".to_owned(), "40".to_owned())]
            .into_iter()
            .collect();
        let spec = permission_dialog(&c, true, &slots);
        assert!(spec.text.contains("backup.ps1"), "{}", spec.text);
        assert!(spec.text.contains("--level=40"), "{}", spec.text);
        assert!(spec.text.contains("60 с"), "{}", spec.text);
    }

    #[test]
    fn dialog_names_what_will_happen() {
        let spec = permission_dialog(
            &command(
                false,
                ActionSpec::OpenUrl {
                    url: "https://www.youtube.com".into(),
                    find_tab: Vec::new(),
                },
            ),
            true,
            &SlotValues::new(),
        );
        assert!(
            spec.heading.contains("открой ютуб") && spec.heading.contains("YouTube"),
            "{}",
            spec.heading
        );
        assert!(
            spec.text.contains("https://www.youtube.com"),
            "{}",
            spec.text
        );
        let labels: Vec<_> = spec.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Да", "Всегда", "Нет", "Никогда"]);
        assert_eq!(spec.default_button, BUTTON_NO, "Enter не должен разрешать");
    }

    #[test]
    fn always_ask_command_has_no_always_button() {
        let spec = permission_dialog(
            &command(
                true,
                ActionSpec::Media {
                    operation: MediaOp::Mute,
                    steps: None,
                    level: None,
                },
            ),
            false,
            &SlotValues::new(),
        );
        assert!(!spec.buttons.iter().any(|b| b.id == BUTTON_ALWAYS));
        assert!(spec.text.contains("всегда спрашивает"));
    }

    #[test]
    fn answer_to_question_picks_command() {
        let question = Question {
            sound: PathBuf::from("ask.wav"),
            choices: vec![
                ("кс".into(), "game_cs2".into()),
                ("контра".into(), "game_cs2".into()),
                ("контр страйк".into(), "game_cs2".into()),
                ("дота".into(), "game_dota".into()),
            ],
        };
        let choice = Choice::new(&question, Thresholds::default());
        assert_eq!(choice.ids, ["game_cs2", "game_dota"]);
        let id = |text: &str| choice.resolve(text).map(|(id, _)| id);
        assert_eq!(id("кс").as_deref(), Some("game_cs2"));
        assert_eq!(id("контр страйк").as_deref(), Some("game_cs2"));
        assert_eq!(id("ну дота").as_deref(), Some("game_dota"));
        assert_eq!(id("купи хлеба"), None);
    }
}
