//! Панель «Клод» на главной странице окна: ход задачи Клоду — этап, время,
//! шаги («читает main.rs», реплики Клода) и итог (2026-10-22, ваше «как
//! увидеть процесс работы»). Ядро ведёт панель и шлёт её снимок окну; окно
//! показывает только последнюю задачу.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::claude_task::{TaskEnd, clip};

/// Шагов в окне — не больше (старые уходят, счёт ушедших показывается).
const MAX_STEPS: usize = 300;
const MAX_STEP_CHARS: usize = 2_000;
const MAX_RESULT_CHARS: usize = 6_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Haiku составляет промт.
    Refining,
    /// Спросили «Запускаю, сэр?».
    Confirming,
    /// Запущен Claude Code, ещё не приступил.
    Starting,
    Running,
    Done,
    Failed,
    TimedOut,
    Cancelled,
    /// Не дошло до запуска: отказ, промт не составлен, тишина.
    NotStarted,
}

impl Stage {
    pub fn key(self) -> &'static str {
        match self {
            Stage::Refining => "refining",
            Stage::Confirming => "confirming",
            Stage::Starting => "starting",
            Stage::Running => "running",
            Stage::Done => "done",
            Stage::Failed => "failed",
            Stage::TimedOut => "timeout",
            Stage::Cancelled => "cancelled",
            Stage::NotStarted => "not_started",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Stage::Refining => "составляю задачу",
            Stage::Confirming => "ждёт вашего «да»",
            Stage::Starting => "запускаю",
            Stage::Running => "работает",
            Stage::Done => "готово",
            Stage::Failed => "не удалось",
            Stage::TimedOut => "время вышло",
            Stage::Cancelled => "отменена",
            Stage::NotStarted => "не запущена",
        }
    }

    /// Задача ещё идёт (можно отменить, панель не скрыть).
    pub fn active(self) -> bool {
        matches!(
            self,
            Stage::Refining | Stage::Confirming | Stage::Starting | Stage::Running
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    /// От начала работы Клода (до неё — от диктовки).
    at: Duration,
    text: String,
    /// Реплика Клода, а не действие.
    said: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskPanel {
    stage: Stage,
    dictation: String,
    summary: String,
    prompt: String,
    created: Instant,
    run_started: Option<Instant>,
    /// Сколько шла задача — когда кончилась.
    took: Option<Duration>,
    steps: VecDeque<Step>,
    dropped: usize,
    result: Option<String>,
    error: Option<String>,
    has_session: bool,
}

impl TaskPanel {
    pub fn new(dictation: &str, now: Instant) -> Self {
        Self {
            stage: Stage::Starting,
            dictation: dictation.to_owned(),
            summary: clip(dictation, 80),
            prompt: dictation.to_owned(),
            created: now,
            run_started: None,
            took: None,
            steps: VecDeque::new(),
            dropped: 0,
            result: None,
            error: None,
            has_session: false,
        }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// Этап до запуска или «запускаю» (время работы считается с запуска).
    pub fn set_stage(&mut self, stage: Stage, now: Instant) {
        if stage == Stage::Starting && self.run_started.is_none() {
            self.run_started = Some(now);
        }
        self.stage = stage;
    }

    /// Промт и пересказ (после Haiku — свои).
    pub fn set_text(&mut self, summary: &str, prompt: &str) {
        summary.clone_into(&mut self.summary);
        prompt.clone_into(&mut self.prompt);
    }

    /// Клод приступил.
    pub fn started(&mut self, has_session: bool, now: Instant) {
        self.has_session |= has_session;
        self.run_started.get_or_insert(now);
        self.stage = Stage::Running;
    }

    pub fn activity(&mut self, text: &str, now: Instant) {
        self.push(text, false, now);
    }

    pub fn said(&mut self, text: &str, now: Instant) {
        self.push(text, true, now);
    }

    fn push(&mut self, text: &str, said: bool, now: Instant) {
        let text = clip(text, MAX_STEP_CHARS);
        if text.is_empty() {
            return;
        }
        let at = now.saturating_duration_since(self.run_started.unwrap_or(self.created));
        self.steps.push_back(Step { at, text, said });
        while self.steps.len() > MAX_STEPS {
            self.steps.pop_front();
            self.dropped += 1;
        }
    }

    /// Итог. Последняя реплика Клода и есть его итоговый ответ — она уходит
    /// из шагов в «итог», чтобы не повторяться.
    pub fn finish(&mut self, end: &TaskEnd, now: Instant) {
        self.took = Some(now.saturating_duration_since(self.run_started.unwrap_or(self.created)));
        self.stage = match end {
            TaskEnd::Done { session_id, .. } => {
                self.has_session |= session_id.is_some();
                Stage::Done
            }
            TaskEnd::Failed(_) | TaskEnd::NotSubscription(_) => Stage::Failed,
            TaskEnd::TimedOut => Stage::TimedOut,
            TaskEnd::Cancelled => Stage::Cancelled,
        };
        match end {
            TaskEnd::Done { headline, .. } => {
                let last = self.steps.back().filter(|s| s.said).map(|s| s.text.clone());
                if last.is_some() {
                    self.steps.pop_back();
                }
                self.result = Some(clip(
                    &last.unwrap_or_else(|| headline.clone()),
                    MAX_RESULT_CHARS,
                ));
            }
            TaskEnd::Failed(why) => self.error = Some(clip(why, 600)),
            TaskEnd::NotSubscription(why) => {
                self.error = Some(format!("{why}. Войдите: claude auth login"));
            }
            TaskEnd::TimedOut | TaskEnd::Cancelled => {}
        }
    }

    /// Не дошло до запуска (отказ, тишина, промт не составлен).
    pub fn not_started(&mut self, why: &str, now: Instant) {
        self.took = Some(now.saturating_duration_since(self.created));
        self.stage = Stage::NotStarted;
        self.error = Some(clip(why, 600));
    }

    /// Снимок для окна.
    pub fn json(&self, now: Instant) -> Value {
        let elapsed = self.took.unwrap_or_else(|| {
            now.saturating_duration_since(self.run_started.unwrap_or(self.created))
        });
        let steps: Vec<Value> = self
            .steps
            .iter()
            .map(|s| json!({ "t": clock(s.at), "text": s.text, "said": s.said }))
            .collect();
        let active = self.stage.active();
        json!({
            "stage": self.stage.key(),
            "title": self.stage.title(),
            "active": active,
            "ticking": active,
            "elapsed": elapsed.as_secs(),
            "summary": self.summary,
            "dictation": self.dictation,
            // Промт показывается, только если Haiku его переписал.
            "prompt": (self.prompt.trim() != self.dictation.trim()).then_some(&self.prompt),
            "steps": steps,
            "dropped": self.dropped,
            "result": self.result,
            "error": self.error,
            "can_confirm": self.stage == Stage::Confirming,
            "can_open": self.has_session && !active,
        })
    }
}

/// «04:07», «1:02:03».
pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_follows_task_from_dictation_to_result() {
        let t0 = Instant::now();
        let mut panel = TaskPanel::new("создай файл привет", t0);
        panel.set_stage(Stage::Refining, t0);
        let v = panel.json(t0 + Duration::from_secs(3));
        assert_eq!(v["stage"], "refining");
        assert_eq!(v["active"], true);
        assert_eq!(v["elapsed"], 3);
        assert!(v["prompt"].is_null());

        panel.set_text("Создать файл", "Создай файл привет.txt");
        panel.set_stage(Stage::Confirming, t0);
        assert_eq!(panel.json(t0)["can_confirm"], true);
        assert_eq!(panel.json(t0)["prompt"], "Создай файл привет.txt");

        let run = t0 + Duration::from_secs(10);
        panel.set_stage(Stage::Starting, run);
        panel.started(true, run + Duration::from_secs(4));
        panel.said("Сейчас создам файл", run + Duration::from_secs(5));
        panel.activity("создаёт привет.txt", run + Duration::from_secs(65));
        panel.said("Создал привет.txt", run + Duration::from_secs(70));
        let v = panel.json(run + Duration::from_secs(71));
        assert_eq!(v["stage"], "running");
        assert_eq!(v["elapsed"], 71);
        assert_eq!(v["can_open"], false);
        assert_eq!(v["steps"][1]["t"], "01:05");
        assert_eq!(v["steps"][1]["said"], false);

        panel.finish(
            &TaskEnd::Done {
                headline: "Создал привет.txt".into(),
                session_id: Some("s1".into()),
            },
            run + Duration::from_secs(72),
        );
        let v = panel.json(run + Duration::from_secs(500));
        assert_eq!(v["stage"], "done");
        assert_eq!(v["active"], false);
        // Время остановилось на итоге; последняя реплика стала итогом.
        assert_eq!(v["elapsed"], 72);
        assert_eq!(v["result"], "Создал привет.txt");
        assert_eq!(v["steps"].as_array().unwrap().len(), 2);
        assert_eq!(v["can_open"], true);
    }

    #[test]
    fn failures_and_refusals_are_shown() {
        let t0 = Instant::now();
        let mut panel = TaskPanel::new("задача", t0);
        panel.set_stage(Stage::Starting, t0);
        panel.finish(&TaskEnd::Failed("Claude Code: ошибка".into()), t0);
        let v = panel.json(t0);
        assert_eq!(v["stage"], "failed");
        assert_eq!(v["error"], "Claude Code: ошибка");
        assert_eq!(v["can_open"], false);

        let mut panel = TaskPanel::new("задача", t0);
        panel.set_stage(Stage::Confirming, t0);
        panel.not_started("отказ голосом", t0);
        assert_eq!(panel.json(t0)["stage"], "not_started");
        assert_eq!(panel.json(t0)["active"], false);

        let mut panel = TaskPanel::new("задача", t0);
        panel.finish(&TaskEnd::Cancelled, t0);
        assert_eq!(panel.json(t0)["title"], "отменена");
    }

    #[test]
    fn steps_are_capped() {
        let t0 = Instant::now();
        let mut panel = TaskPanel::new("задача", t0);
        for i in 0..MAX_STEPS + 5 {
            panel.activity(&format!("шаг {i}"), t0);
        }
        panel.activity("   ", t0);
        let v = panel.json(t0);
        assert_eq!(v["steps"].as_array().unwrap().len(), MAX_STEPS);
        assert_eq!(v["dropped"], 5);
        assert_eq!(v["steps"][0]["text"], "шаг 5");
    }

    #[test]
    fn clock_format() {
        assert_eq!(clock(Duration::from_secs(0)), "00:00");
        assert_eq!(clock(Duration::from_secs(247)), "04:07");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
    }
}
