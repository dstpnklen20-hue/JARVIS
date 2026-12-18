//! Запасная модель: если основная не ответила — сбой сервера, перегрузка,
//! «нет токенов» у посредника — или сервер молчит дольше `patience`, вопрос
//! уходит запасной. Только пока пользователь ничего не услышал: начатый ответ
//! не подменяется другим.
//!
//! «Молчит» — ни одного события от сервера: раздумья и начало вызова команды
//! — уже признак работы, такую модель не обрываем. Основная модель работает в
//! своём потоке: зависший запрос (сервер держит соединение и ничего не шлёт)
//! нельзя прервать изнутри до тайм-аута HTTP, поэтому его просто бросаем —
//! он закончится сам (флаг остановки или тайм-аут), его вывод уже никто не ждёт.
//!
//! Не переходим, когда смысла нет: прервал сам пользователь, нет ключа или
//! ключ не принят (он один на обе модели), нет связи или тайм-аут соединения
//! (запасная — у того же посредника).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::turn::AssistantTurn;
use crate::{LanguageModel, LlmError, Request};

/// Как часто проверять отмену и молчание, пока ждём основную модель.
const WATCH_STEP: Duration = Duration::from_millis(25);

pub struct WithBackup {
    main: Arc<dyn LanguageModel>,
    backup: Box<dyn LanguageModel>,
    /// Сколько ждать первого события от сервера основной модели.
    patience: Duration,
    main_name: String,
    backup_name: String,
}

/// Что приходит из потока основной модели.
enum FromMain {
    Text(String),
    Done(Result<AssistantTurn, LlmError>),
}

impl WithBackup {
    pub fn new(
        main: (String, Box<dyn LanguageModel>),
        backup: (String, Box<dyn LanguageModel>),
        patience: Duration,
    ) -> Self {
        Self {
            main: Arc::from(main.1),
            backup: backup.1,
            patience,
            main_name: main.0,
            backup_name: backup.0,
        }
    }

    /// Основная модель в своём потоке (запрос копируется: поток может
    /// пережить этот вызов). `None` — поток не создался.
    fn start_main(
        &self,
        request: &Request<'_>,
        stop: &Arc<AtomicBool>,
        alive: &Arc<AtomicBool>,
    ) -> Option<Receiver<FromMain>> {
        let (tx, rx) = mpsc::channel();
        let main = Arc::clone(&self.main);
        let (stop, alive) = (Arc::clone(stop), Arc::clone(alive));
        let system = request.system.to_owned();
        let tools = request.tools.to_vec();
        let messages = request.messages.to_vec();
        let answer_only = request.answer_only;
        let spawned = std::thread::Builder::new()
            .name("jarvis-llm-main".into())
            .spawn(move || {
                let text = tx.clone();
                let result = main.respond_watched(
                    &Request {
                        system: &system,
                        tools: &tools,
                        messages: &messages,
                        answer_only,
                    },
                    &stop,
                    &mut |piece| {
                        // Нас уже не ждут — не страшно.
                        let _ = text.send(FromMain::Text(piece.to_owned()));
                    },
                    &mut || alive.store(true, Ordering::Release),
                );
                let _ = tx.send(FromMain::Done(result));
            });
        match spawned {
            Ok(_) => Some(rx),
            Err(e) => {
                tracing::warn!(error = %e, "поток основной модели не создался — без запасной");
                None
            }
        }
    }
}

/// Стоит ли спросить запасную модель после такой ошибки основной.
fn worth_retry(e: &LlmError) -> bool {
    !matches!(
        e,
        LlmError::NoKey
            | LlmError::BadKey { .. }
            | LlmError::Keyring(_)
            | LlmError::Offline(_)
            | LlmError::Timeout
            | LlmError::Cancelled
    )
}

/// Ошибка со всеми причинами — для журнала.
fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

impl LanguageModel for WithBackup {
    fn respond(
        &self,
        request: &Request<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<AssistantTurn, LlmError> {
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(false));
        let Some(rx) = self.start_main(request, &stop, &alive) else {
            return self.main.respond(request, cancel, on_text);
        };
        let started = Instant::now();
        let mut spoke = false;
        let reason = loop {
            if cancel.load(Ordering::Acquire) {
                stop.store(true, Ordering::Release);
                return Err(LlmError::Cancelled);
            }
            match rx.recv_timeout(WATCH_STEP) {
                Ok(FromMain::Text(piece)) => {
                    spoke = true;
                    on_text(&piece);
                }
                Ok(FromMain::Done(Ok(turn))) => return Ok(turn),
                Ok(FromMain::Done(Err(e))) => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(LlmError::Cancelled);
                    }
                    // Часть ответа уже прозвучала — другой моделью не продолжить.
                    if spoke || !worth_retry(&e) {
                        return Err(e);
                    }
                    break chain(&e);
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !spoke
                        && !alive.load(Ordering::Acquire)
                        && started.elapsed() >= self.patience
                    {
                        stop.store(true, Ordering::Release);
                        break format!("сервер молчит дольше {} с", self.patience.as_secs());
                    }
                }
                // Поток основной модели упал, не сказав, чем кончилось.
                Err(RecvTimeoutError::Disconnected) => {
                    if spoke {
                        return Err(LlmError::Protocol {
                            what: "основная модель оборвалась посреди ответа".into(),
                        });
                    }
                    break "поток основной модели упал".to_owned();
                }
            }
        };
        tracing::warn!(
            main = %self.main_name,
            backup = %self.backup_name,
            reason = %reason,
            "основная модель не ответила — спрашиваю запасную"
        );
        self.backup.respond(request, cancel, on_text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::Usage;

    /// Как ведёт себя модель-заглушка.
    #[derive(Clone, Copy)]
    enum Act {
        /// Ждёт столько (слушая отмену) и отвечает.
        Answer(u64),
        /// Отвечает ошибкой.
        Fail(fn() -> LlmError),
        /// Сразу «живая» (раздумья), слова — через столько мс.
        ThinkThenAnswer(u64),
        /// Висит столько, не замечая отмены (сервер держит соединение).
        Hang(u64),
        /// Говорит кусок и падает.
        SpeakThenFail,
        /// Паника посреди ответа.
        Panic,
    }

    struct Fake {
        act: Act,
        text: &'static str,
    }

    impl LanguageModel for Fake {
        fn respond(
            &self,
            request: &Request<'_>,
            cancel: &AtomicBool,
            on_text: &mut dyn FnMut(&str),
        ) -> Result<AssistantTurn, LlmError> {
            self.respond_watched(request, cancel, on_text, &mut || {})
        }

        fn respond_watched(
            &self,
            _request: &Request<'_>,
            cancel: &AtomicBool,
            on_text: &mut dyn FnMut(&str),
            on_alive: &mut dyn FnMut(),
        ) -> Result<AssistantTurn, LlmError> {
            let wait = |ms: u64| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(ms) {
                    if cancel.load(Ordering::Acquire) {
                        return Err(LlmError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            };
            match self.act {
                Act::Answer(ms) => wait(ms)?,
                Act::Fail(e) => return Err(e()),
                Act::ThinkThenAnswer(ms) => {
                    on_alive();
                    wait(ms)?;
                }
                Act::Hang(ms) => std::thread::sleep(Duration::from_millis(ms)),
                Act::SpeakThenFail => {
                    on_text("Начало ");
                    return Err(LlmError::Busy);
                }
                Act::Panic => panic!("сбой в клиенте"),
            }
            on_text(self.text);
            Ok(AssistantTurn {
                text: self.text.into(),
                model: self.text.into(),
                stop_reason: "end_turn".into(),
                usage: Usage::default(),
                ..Default::default()
            })
        }
    }

    fn pair(main: Act, patience_ms: u64) -> WithBackup {
        WithBackup::new(
            (
                "main".into(),
                Box::new(Fake {
                    act: main,
                    text: "main",
                }),
            ),
            (
                "backup".into(),
                Box::new(Fake {
                    act: Act::Answer(0),
                    text: "backup",
                }),
            ),
            Duration::from_millis(patience_ms),
        )
    }

    fn ask(m: &WithBackup, cancel: &AtomicBool) -> (Result<AssistantTurn, LlmError>, String) {
        let mut heard = String::new();
        let r = m.respond(
            &Request {
                system: "",
                tools: &[],
                messages: &[],
                answer_only: false,
            },
            cancel,
            &mut |p| heard.push_str(p),
        );
        (r, heard)
    }

    fn answered_by(main: Act, patience_ms: u64) -> (String, Duration) {
        let started = Instant::now();
        let (r, heard) = ask(&pair(main, patience_ms), &AtomicBool::new(false));
        let turn = r.unwrap();
        assert_eq!(heard, turn.model);
        (turn.model, started.elapsed())
    }

    #[test]
    fn healthy_main_answers_alone() {
        assert_eq!(answered_by(Act::Answer(0), 500).0, "main");
    }

    #[test]
    fn failed_main_goes_to_backup() {
        assert_eq!(answered_by(Act::Fail(|| LlmError::Busy), 500).0, "backup");
        let api = || LlmError::Api {
            status: 402,
            kind: String::new(),
            message: "нет токенов".into(),
        };
        assert_eq!(answered_by(Act::Fail(api), 500).0, "backup");
    }

    #[test]
    fn thinking_main_is_not_cut_off() {
        // Слов нет дольше терпения, но сервер шлёт раздумья — ждём основную.
        assert_eq!(answered_by(Act::ThinkThenAnswer(300), 100).0, "main");
    }

    #[test]
    fn hung_main_is_abandoned_without_waiting_for_it() {
        // Сервер держит соединение и не замечает остановки — всё равно
        // переходим через терпение, не дожидаясь его.
        let (by, took) = answered_by(Act::Hang(3_000), 100);
        assert_eq!(by, "backup");
        assert!(took < Duration::from_secs(1), "{took:?}");
        let (by, took) = answered_by(Act::Answer(3_000), 100);
        assert_eq!(by, "backup");
        assert!(took < Duration::from_secs(1), "{took:?}");
    }

    #[test]
    fn panicking_main_goes_to_backup_instead_of_hanging() {
        assert_eq!(answered_by(Act::Panic, 5_000).0, "backup");
    }

    #[test]
    fn no_backup_when_it_cannot_help() {
        for e in [
            (|| LlmError::NoKey) as fn() -> LlmError,
            || LlmError::BadKey {
                status: 401,
                message: String::new(),
            },
            || LlmError::Timeout,
        ] {
            let (r, _) = ask(&pair(Act::Fail(e), 500), &AtomicBool::new(false));
            assert!(r.is_err());
        }
    }

    #[test]
    fn started_answer_is_not_replaced() {
        let (r, heard) = ask(&pair(Act::SpeakThenFail, 500), &AtomicBool::new(false));
        assert!(matches!(r, Err(LlmError::Busy)));
        assert_eq!(heard, "Начало ");
    }

    #[test]
    fn user_cancel_stops_without_backup() {
        let m = pair(Act::Hang(5_000), 3_000);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                cancel.store(true, Ordering::Release);
            });
            let started = Instant::now();
            let (r, heard) = ask(&m, &cancel);
            assert!(matches!(r, Err(LlmError::Cancelled)));
            assert!(heard.is_empty());
            assert!(started.elapsed() < Duration::from_secs(1));
        });
    }
}
