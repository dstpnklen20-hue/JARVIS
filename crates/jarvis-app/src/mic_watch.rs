//! Что ядро делает с сообщениями сторожа «немого» микрофона
//! ([`jarvis_audio::silence`]): неполадка в трее, уведомление, фраза голосом
//! и когда её сказать, можно ли говорить «Все системы в норме».
//!
//! Само ядро только передаёт сюда события и спрашивает решения — логика
//! проверяется тестами без звука и окон.

/// Тексты предупреждения.
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    pub title: String,
    pub body: String,
}

/// Фраза голосом.
pub const SPEECH: &str = "Сэр, микрофон молчит. Похоже, он выключен на гарнитуре.";

#[derive(Debug)]
pub struct MicWatch {
    /// `[audio] warn_silent_mic`: выключено — только строка в логе.
    enabled: bool,
    /// Неполадка для трея, пока микрофон молчит (переоткрытие микрофона её
    /// не снимает — только звук).
    silent: Option<String>,
    /// Фраза ждёт, когда Джарвис освободится.
    notice: bool,
    /// С последнего открытия микрофона звук был.
    alive: bool,
}

/// Можно ли сейчас сказать фразу (решает ядро).
#[derive(Debug, Clone, Copy)]
pub struct SpeakState {
    /// Джарвис ничего не говорит, не слушает команду, не ждёт ответа.
    pub free: bool,
    /// Голос синтеза ещё загружается (фраза подождёт его).
    pub voice_loading: bool,
    /// Самопроверка при запуске ещё не сказана (фраза — после неё).
    pub startup_pending: bool,
}

impl MicWatch {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            silent: None,
            notice: false,
            alive: false,
        }
    }

    /// Микрофон открыт заново — жив ли он, пока неизвестно.
    pub fn on_listening(&mut self) {
        self.alive = false;
    }

    /// Первый звук после открытия.
    pub fn on_alive(&mut self) {
        self.alive = true;
    }

    /// Микрофон присылает цифровую тишину `secs` секунд. `Some` — показать
    /// уведомление (выключено настройкой — `None`, только лог). `quiet` —
    /// тихий режим: без фразы.
    pub fn on_silent(&mut self, device: &str, secs: u64, quiet: bool) -> Option<Warning> {
        if !self.enabled {
            return None;
        }
        self.silent = Some(format!(
            "микрофон «{device}» молчит — выключен на гарнитуре?"
        ));
        self.notice = !quiet;
        let time = if secs >= 120 {
            format!("{} мин", secs / 60)
        } else {
            format!("{secs} с")
        };
        Some(Warning {
            title: "Микрофон молчит".into(),
            body: format!(
                "«{device}» уже {time} присылает полную тишину, команд я не слышу. \
                 Проверьте кнопку выключения микрофона на гарнитуре и что гарнитура \
                 включена; если дело не в ней — Параметры Windows → Конфиденциальность \
                 → Микрофон."
            ),
        })
    }

    /// Звук вернулся после предупреждения.
    pub fn on_restored(&mut self) {
        self.silent = None;
        self.notice = false;
        self.alive = true;
    }

    /// Поток слуха начат заново (после сбоя): его сторож прежнего
    /// предупреждения не помнит и звука не сообщит — снять его здесь.
    pub fn on_restart(&mut self) {
        self.silent = None;
        self.notice = false;
        self.alive = false;
    }

    /// Тихий режим включён — фразу не говорить (уведомление уже было).
    pub fn drop_notice(&mut self) {
        self.notice = false;
    }

    /// Неполадка для трея.
    pub fn problem(&self) -> Option<&String> {
        self.silent.as_ref()
    }

    /// Микрофон сейчас молчит (предупреждение сделано).
    pub fn is_silent(&self) -> bool {
        self.silent.is_some()
    }

    /// «Все системы в норме» подождать: микрофон ещё не прислал ни звука, но
    /// и неполадкой это пока не стало (иначе Джарвис сказал бы «всё в
    /// норме», а через десять секунд — «микрофон молчит»).
    pub fn hold_all_ok(&self) -> bool {
        self.enabled && !self.alive && self.silent.is_none()
    }

    /// Фраза, если её пора сказать (один раз).
    pub fn take_notice(&mut self, state: SpeakState) -> Option<&'static str> {
        if !self.notice || !state.free || state.voice_loading || state.startup_pending {
            return None;
        }
        self.notice = false;
        Some(SPEECH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREE: SpeakState = SpeakState {
        free: true,
        voice_loading: false,
        startup_pending: false,
    };

    #[test]
    fn warning_names_the_device_time_and_where_to_look() {
        let mut w = MicWatch::new(true);
        let warning = w.on_silent("Микрофон (Гарнитура)", 15, false);
        let Some(warning) = warning else {
            panic!("предупреждение должно быть");
        };
        assert_eq!(warning.title, "Микрофон молчит");
        assert!(
            warning
                .body
                .contains("«Микрофон (Гарнитура)» уже 15 с присылает")
        );
        assert!(warning.body.contains("Конфиденциальность"));
        assert!(!warning.body.contains("  "), "{}", warning.body);
        assert!(
            w.problem()
                .is_some_and(|p| p.contains("«Микрофон (Гарнитура)»"))
        );
        let long = MicWatch::new(true).on_silent("М", 300, false);
        assert!(long.is_some_and(|w| w.body.contains("уже 5 мин")));
    }

    #[test]
    fn notice_is_spoken_once_when_free() {
        let mut w = MicWatch::new(true);
        w.on_silent("М", 15, false);
        assert_eq!(
            w.take_notice(SpeakState {
                free: false,
                ..FREE
            }),
            None
        );
        assert_eq!(w.take_notice(FREE), Some(SPEECH));
        assert_eq!(w.take_notice(FREE), None);
    }

    #[test]
    fn notice_waits_for_the_voice_and_the_startup_report() {
        let mut w = MicWatch::new(true);
        w.on_silent("М", 15, false);
        let loading = SpeakState {
            voice_loading: true,
            ..FREE
        };
        let startup = SpeakState {
            startup_pending: true,
            ..FREE
        };
        assert_eq!(w.take_notice(loading), None);
        assert_eq!(w.take_notice(startup), None);
        assert_eq!(w.take_notice(FREE), Some(SPEECH));
    }

    #[test]
    fn quiet_mode_gets_no_phrase_only_the_toast() {
        let mut w = MicWatch::new(true);
        assert!(w.on_silent("М", 15, true).is_some());
        assert_eq!(w.take_notice(FREE), None);
        assert!(w.problem().is_some());

        let mut w = MicWatch::new(true);
        w.on_silent("М", 15, false);
        w.drop_notice();
        assert_eq!(w.take_notice(FREE), None);
    }

    #[test]
    fn sound_clears_the_problem_and_an_unsaid_phrase() {
        let mut w = MicWatch::new(true);
        w.on_silent("М", 15, false);
        w.on_restored();
        assert!(w.problem().is_none());
        assert_eq!(w.take_notice(FREE), None);
        assert!(!w.hold_all_ok());
    }

    #[test]
    fn reopening_keeps_the_problem() {
        let mut w = MicWatch::new(true);
        w.on_silent("М", 15, false);
        w.on_listening();
        assert!(w.is_silent());
    }

    #[test]
    fn restart_of_hearing_clears_everything() {
        let mut w = MicWatch::new(true);
        w.on_alive();
        w.on_silent("М", 15, false);
        w.on_restart();
        assert!(w.problem().is_none());
        assert_eq!(w.take_notice(FREE), None);
        assert!(w.hold_all_ok());
    }

    #[test]
    fn all_ok_waits_until_the_microphone_is_heard_or_silent() {
        let mut w = MicWatch::new(true);
        assert!(w.hold_all_ok(), "до первого звука");
        w.on_alive();
        assert!(!w.hold_all_ok());
        w.on_listening();
        assert!(w.hold_all_ok(), "после переоткрытия — снова ждём");
        w.on_silent("М", 15, false);
        assert!(!w.hold_all_ok(), "молчит — ждать нечего");
    }

    #[test]
    fn switched_off_means_log_only() {
        let mut w = MicWatch::new(false);
        assert!(!w.hold_all_ok());
        assert_eq!(w.on_silent("М", 15, false), None);
        assert!(w.problem().is_none());
        assert_eq!(w.take_notice(FREE), None);
    }
}
