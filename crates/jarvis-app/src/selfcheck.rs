//! Самопроверка при запуске: что не готово — коротко голосом и подробно
//! уведомлением Windows. Всё в порядке — «Все системы в норме, сэр»
//! (настройка `general.startup_report`).
//!
//! Проверяется то, что ломается без ведома пользователя: пакеты команд
//! (программу удалили или перенесли — команда молча пропадает), микрофон,
//! голос синтеза, ключ нейросети. Отчёт складывается, когда слух, микрофон и
//! голос сообщили о себе, но не позже [`REPORT_DEADLINE`] после запуска.

use std::time::{Duration, Instant};

use jarvis_core::commands::LoadProblem;

use crate::claude_task::number_words_fem;

/// Не дождались кого-то из участников — отчёт по тому, что известно.
pub const REPORT_DEADLINE: Duration = Duration::from_secs(20);
/// Позже этого «Все системы в норме» уже не к месту (пользователь начал
/// работать) — звучат только неполадки.
pub const ALL_OK_LATEST: Duration = Duration::from_secs(60);
/// Подробностей в уведомлении — не больше стольких строк.
const TOAST_LINES: usize = 6;

/// Что не готово.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// Пропущенные команды (`commands`) и пакеты целиком (`packs`): причины.
    Commands {
        commands: Vec<String>,
        packs: Vec<String>,
    },
    /// Микрофон не открылся: причина.
    Mic(String),
    /// Голос синтеза не загрузился: причина.
    Voice(String),
    /// Нейросеть включена, а ключ API не сохранён (или не читается).
    NoLlmKey,
    /// Файл долгой памяти не читается (работаем без памяти): причина.
    Memory(String),
}

/// Как говорить об итоге (`general.startup_report`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportMode {
    /// И «Все системы в норме», и неполадки.
    Always,
    /// Только неполадки.
    Problems,
    /// Молча (неполадки — только уведомлением).
    Off,
}

impl ReportMode {
    pub fn from_config(value: &str) -> Self {
        match value {
            "problems" => Self::Problems,
            "off" => Self::Off,
            _ => Self::Always,
        }
    }
}

/// Сбор сведений до отчёта.
#[derive(Debug)]
pub struct StartupCheck {
    started: Instant,
    issues: Vec<Issue>,
    models_ready: bool,
    mic_known: bool,
    voice_known: bool,
}

impl StartupCheck {
    /// `voice_expected` — голос синтеза настроен и запускается (о нём ещё
    /// придёт «готов» или «не загрузился»).
    pub fn new(started: Instant, voice_expected: bool) -> Self {
        Self {
            started,
            issues: Vec::new(),
            models_ready: false,
            mic_known: false,
            voice_known: !voice_expected,
        }
    }

    pub fn add(&mut self, issue: Issue) {
        if !self.issues.contains(&issue) {
            self.issues.push(issue);
        }
    }

    /// Пропущенные при загрузке команды и пакеты.
    pub fn add_commands(&mut self, errors: &[LoadProblem]) {
        let (mut commands, mut packs) = (Vec::new(), Vec::new());
        for e in errors {
            let text = e.message.replace('`', "");
            if e.message.starts_with("команда ") {
                commands.push(text);
            } else {
                packs.push(format!("{}: {text}", pack_name(&e.file)));
            }
        }
        if !commands.is_empty() || !packs.is_empty() {
            self.add(Issue::Commands { commands, packs });
        }
    }

    pub fn models_ready(&mut self) {
        self.models_ready = true;
    }

    /// Микрофон открылся (`None`) или нет (причина).
    pub fn mic(&mut self, problem: Option<String>) {
        if self.mic_known {
            return; // повторные попытки после первой — уже не про запуск
        }
        self.mic_known = true;
        if let Some(why) = problem {
            self.add(Issue::Mic(why));
        }
    }

    /// Голос синтеза загрузился (`None`) или нет (причина).
    pub fn voice(&mut self, problem: Option<String>) {
        self.voice_known = true;
        if let Some(why) = problem {
            self.add(Issue::Voice(why));
        }
    }

    /// Отчёт готов: все участники сообщили о себе или вышел срок.
    pub fn finish(&self, now: Instant) -> Option<Report> {
        let complete = self.models_ready && self.mic_known && self.voice_known;
        let late = now.saturating_duration_since(self.started) >= REPORT_DEADLINE;
        (complete || late).then(|| Report {
            issues: self.issues.clone(),
        })
    }

    pub fn started(&self) -> Instant {
        self.started
    }
}

/// «my» из `…\commands\my\command.toml`.
fn pack_name(file: &std::path::Path) -> String {
    file.parent().and_then(|d| d.file_name()).map_or_else(
        || file.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Итог самопроверки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub issues: Vec<Issue>,
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }

    /// Коротко, для голоса: «Сэр, самопроверка: не загрузились четыре
    /// команды. Подробности — в уведомлении.» Пусто — неполадок нет.
    pub fn speech(&self) -> String {
        if self.is_ok() {
            return String::new();
        }
        let parts: Vec<String> = self.issues.iter().map(spoken).collect();
        format!(
            "Сэр, самопроверка: {}. Подробности — в уведомлении.",
            join_and(&parts)
        )
    }

    /// Заголовок и текст уведомления; `None` — неполадок нет.
    pub fn toast(&self) -> Option<(String, String)> {
        if self.is_ok() {
            return None;
        }
        // Сначала короткие и важные (микрофон, голос, ключ), список команд —
        // в конце: длинный, его хвост может не поместиться.
        let mut lines: Vec<String> = Vec::new();
        let mut command_lines: Vec<String> = Vec::new();
        for issue in &self.issues {
            match issue {
                Issue::Commands { commands, packs } => {
                    command_lines.extend(packs.iter().map(|p| format!("Пакет не загружен — {p}")));
                    command_lines.extend(commands.iter().map(|c| capitalize(c)));
                }
                Issue::Mic(why) => lines.push(format!("Микрофон: {why}")),
                Issue::Voice(why) => lines.push(format!("Голос синтеза: {why}")),
                Issue::NoLlmKey => lines.push(
                    "Нейросеть включена, но ключ API не сохранён: jarvis --set-api-key".into(),
                ),
                Issue::Memory(why) => lines.push(format!("Долгая память выключена: {why}")),
            }
        }
        lines.append(&mut command_lines);
        if lines.len() > TOAST_LINES {
            let more = lines.len() - (TOAST_LINES - 1);
            lines.truncate(TOAST_LINES - 1);
            lines.push(format!("… и ещё {more} — в логе"));
        }
        Some(("Самопроверка: есть неполадки".into(), lines.join("\n")))
    }
}

fn spoken(issue: &Issue) -> String {
    match issue {
        Issue::Commands { commands, packs } => {
            let mut parts = Vec::new();
            if !commands.is_empty() {
                parts.push(count_phrase(commands.len(), "команда", "команды", "команд"));
            }
            if !packs.is_empty() {
                parts.push(count_phrase(
                    packs.len(),
                    "пакет команд",
                    "пакета команд",
                    "пакетов команд",
                ));
            }
            let one = commands.len() + packs.len() == 1;
            let verb = if !one {
                "не загрузились"
            } else if commands.is_empty() {
                "не загрузился"
            } else {
                "не загрузилась"
            };
            format!("{verb} {}", join_and(&parts))
        }
        Issue::Mic(_) => "микрофон не открылся".into(),
        Issue::Voice(_) => "голос синтеза не загрузился".into(),
        Issue::NoLlmKey => "у нейросети нет ключа".into(),
        Issue::Memory(_) => "долгая память не открылась".into(),
    }
}

/// «одна команда», «четыре команды», «два пакета команд».
fn count_phrase(n: usize, one: &str, few: &str, many: &str) -> String {
    let n = n as u64;
    let noun = match (n % 10, n % 100) {
        (_, 11..=14) => many,
        (1, _) => one,
        (2..=4, _) => few,
        _ => many,
    };
    // number_words_fem — винительный падеж («одну»); здесь именительный.
    let mut number = number_words_fem(n);
    if number.ends_with("одну") {
        number.truncate(number.len() - "одну".len());
        number.push_str("одна");
    }
    // «Пакет» мужского рода: «один», «два».
    if one.starts_with("пакет") {
        if number.ends_with("одна") {
            number.truncate(number.len() - "одна".len());
            number.push_str("один");
        } else if number.ends_with("две") {
            number.truncate(number.len() - "две".len());
            number.push_str("два");
        }
    }
    format!("{number} {noun}")
}

/// «а», «а и б», «а, б и в».
fn join_and(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} и {last}", init.join(", ")),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn problem(file: &str, message: &str) -> LoadProblem {
        LoadProblem {
            file: PathBuf::from(file),
            message: message.into(),
        }
    }

    fn happ_errors() -> Vec<LoadProblem> {
        let f = r"F:\JARVIS\commands\my\command.toml";
        vec![
            problem(
                f,
                r"команда `app_happ`: launch_app: программы E:\SCS\Happ\Happ.exe нет",
            ),
            problem(
                f,
                r"команда `game_cs2_faceit`: шаг 3: launch_app: программы C:\x.exe нет",
            ),
            problem(
                f,
                r"команда `base_scenario`: шаг 3: launch_app: программы E:\SCS\Happ\Happ.exe нет",
            ),
            problem(
                f,
                "команда `game_mode` пропущена: ответ ведёт к несуществующей команде `game_cs2_faceit`",
            ),
        ]
    }

    #[test]
    fn report_waits_for_hearing_mic_and_voice() {
        let t0 = Instant::now();
        let mut c = StartupCheck::new(t0, true);
        assert!(c.finish(t0).is_none());
        c.models_ready();
        c.mic(None);
        assert!(c.finish(t0).is_none(), "голос ещё не сообщил о себе");
        c.voice(None);
        assert!(c.finish(t0).unwrap().is_ok());
    }

    #[test]
    fn without_voice_it_does_not_wait_for_it() {
        let t0 = Instant::now();
        let mut c = StartupCheck::new(t0, false);
        c.models_ready();
        c.mic(None);
        assert!(c.finish(t0).is_some());
    }

    #[test]
    fn deadline_reports_what_is_known() {
        let t0 = Instant::now();
        let mut c = StartupCheck::new(t0, true);
        c.add(Issue::NoLlmKey);
        assert!(c.finish(t0 + Duration::from_secs(5)).is_none());
        let report = c.finish(t0 + REPORT_DEADLINE).unwrap();
        assert_eq!(report.issues, [Issue::NoLlmKey]);
    }

    #[test]
    fn only_the_first_mic_state_counts() {
        let t0 = Instant::now();
        let mut c = StartupCheck::new(t0, false);
        c.mic(None);
        c.mic(Some("потерян".into()));
        c.models_ready();
        assert!(c.finish(t0).unwrap().is_ok());

        let mut c = StartupCheck::new(t0, false);
        c.mic(Some("нет устройства".into()));
        c.mic(Some("нет устройства".into()));
        c.models_ready();
        assert_eq!(
            c.finish(t0).unwrap().issues,
            [Issue::Mic("нет устройства".into())]
        );
    }

    #[test]
    fn skipped_commands_are_counted_and_detailed() {
        let t0 = Instant::now();
        let mut c = StartupCheck::new(t0, false);
        c.add_commands(&happ_errors());
        c.models_ready();
        c.mic(None);
        let report = c.finish(t0).unwrap();
        assert_eq!(
            report.speech(),
            "Сэр, самопроверка: не загрузились четыре команды. Подробности — в уведомлении."
        );
        let (title, body) = report.toast().unwrap();
        assert_eq!(title, "Самопроверка: есть неполадки");
        assert!(
            body.starts_with(r"Команда app_happ: launch_app: программы E:\SCS\Happ\Happ.exe нет"),
            "{body}"
        );
        assert!(!body.contains('`'));
        assert_eq!(body.lines().count(), 4);
    }

    #[test]
    fn pack_errors_are_named_by_folder() {
        let mut c = StartupCheck::new(Instant::now(), false);
        c.add_commands(&[problem(
            r"F:\JARVIS\commands\games\command.toml",
            "строка 3: неизвестное поле `foo`",
        )]);
        let report = Report {
            issues: c.issues.clone(),
        };
        assert_eq!(
            report.speech(),
            "Сэр, самопроверка: не загрузился один пакет команд. Подробности — в уведомлении."
        );
        assert_eq!(
            report.toast().unwrap().1,
            "Пакет не загружен — games: строка 3: неизвестное поле foo"
        );
    }

    #[test]
    fn several_issues_are_joined_and_toast_is_capped() {
        let mut commands: Vec<String> = (1..=8).map(|i| format!("команда c{i}: нет")).collect();
        commands.truncate(8);
        let report = Report {
            issues: vec![
                Issue::Commands {
                    commands,
                    packs: vec![],
                },
                Issue::Mic("нет устройства".into()),
                Issue::NoLlmKey,
            ],
        };
        assert_eq!(
            report.speech(),
            "Сэр, самопроверка: не загрузились восемь команд, микрофон не открылся и у нейросети \
             нет ключа. Подробности — в уведомлении."
        );
        let body = report.toast().unwrap().1;
        assert_eq!(body.lines().count(), TOAST_LINES);
        // Микрофон и ключ — первыми, хвост списка команд — в логе.
        assert!(
            body.starts_with("Микрофон: нет устройства\nНейросеть включена"),
            "{body}"
        );
        assert!(body.ends_with("… и ещё 5 — в логе"), "{body}");
    }

    #[test]
    fn counts_agree_in_gender_and_number() {
        assert_eq!(
            count_phrase(1, "команда", "команды", "команд"),
            "одна команда"
        );
        assert_eq!(
            count_phrase(2, "команда", "команды", "команд"),
            "две команды"
        );
        assert_eq!(
            count_phrase(5, "команда", "команды", "команд"),
            "пять команд"
        );
        assert_eq!(
            count_phrase(11, "команда", "команды", "команд"),
            "одиннадцать команд"
        );
        assert_eq!(
            count_phrase(21, "команда", "команды", "команд"),
            "двадцать одна команда"
        );
        assert_eq!(
            count_phrase(2, "пакет команд", "пакета команд", "пакетов команд"),
            "два пакета команд"
        );
        assert_eq!(
            count_phrase(1, "пакет команд", "пакета команд", "пакетов команд"),
            "один пакет команд"
        );
    }

    #[test]
    fn all_ok_has_no_speech_or_toast() {
        let report = Report { issues: vec![] };
        assert!(report.is_ok());
        assert!(report.speech().is_empty());
        assert!(report.toast().is_none());
    }

    #[test]
    fn report_mode_from_config() {
        assert_eq!(ReportMode::from_config("always"), ReportMode::Always);
        assert_eq!(ReportMode::from_config("problems"), ReportMode::Problems);
        assert_eq!(ReportMode::from_config("off"), ReportMode::Off);
    }
}
