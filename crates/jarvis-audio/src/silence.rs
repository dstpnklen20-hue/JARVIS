//! Сторож «немого» микрофона.
//!
//! Выключенный кнопкой на гарнитуре (или выключенная беспроводная гарнитура)
//! микрофон Windows всё равно открывает, и он присылает ровные нули: Джарвис
//! «слушает», но ничего не слышит, а в Windows микрофон включён и громкость
//! 100 %. Настоящий микрофон даже в тихой комнате шумит заметно выше
//! [`SILENT_PEAK`], поэтому долгая цифровая тишина — повод предупредить.
//!
//! - Ни звука с открытия микрофона — предупредить через [`SILENT_FIRST`].
//! - Звук уже был (микрофон выключили посреди работы) — через
//!   [`SILENT_AFTER_SOUND`]: виртуальные микрофоны с шумоподавлением в тихой
//!   комнате тоже присылают нули между фразами, им нужен запас.
//! - Повтор — не раньше чем через [`REPEAT_AFTER`] после прошлого
//!   предупреждения: даже если такой микрофон и обманет сторожа, надоедать
//!   он не будет. Тот же микрофон после паузы помнит, что звук уже был.
//! - Первый звук после открытия — [`Change::Alive`]: микрофон точно жив
//!   (самопроверка при запуске ждёт этого, прежде чем сказать «всё в норме»).
//!
//! Время считается по отсчётам звука, а не по часам: на паузе (микрофон
//! закрыт) оно не идёт, а тесты не зависят от скорости машины.

use std::time::Duration;

/// Пик ниже этого — цифровая тишина: −100 dBFS, меньше одного шага 16-битного
/// звука (−90 dBFS). Шум живого микрофона — около −70…−90 dBFS и громче.
pub const SILENT_PEAK: f32 = 1e-5;
/// Сколько цифровой тишины подряд с открытия микрофона — уже неполадка.
pub const SILENT_FIRST: Duration = Duration::from_secs(15);
/// Сколько цифровой тишины подряд, если звук с открытия уже был.
pub const SILENT_AFTER_SOUND: Duration = Duration::from_secs(5 * 60);
/// Не предупреждать снова раньше, чем через столько звука после прошлого раза.
pub const REPEAT_AFTER: Duration = Duration::from_secs(30 * 60);

/// Что изменилось.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    /// Первый звук после открытия микрофона (предупреждения не было).
    Alive,
    /// Микрофон присылает цифровую тишину уже `secs` секунд.
    Silent { secs: u64 },
    /// После предупреждения звук появился (это и первый звук — `Alive` не будет).
    Restored,
}

#[derive(Debug)]
pub struct SilenceWatch {
    rate: u64,
    /// Отсчётов цифровой тишины подряд.
    silent: u64,
    /// Звук уже был — с открытия или до паузы у того же микрофона.
    heard: bool,
    /// С открытия микрофона звук был ([`Change::Alive`] сообщён).
    alive: bool,
    /// Какой микрофон открыт.
    device: String,
    /// Предупреждение сделано, звука после него не было.
    reported: bool,
    /// Отсчётов всего (часы сторожа) и когда было прошлое предупреждение.
    clock: u64,
    last_report: Option<u64>,
}

impl SilenceWatch {
    /// `rate` — частота отсчётов, которые придут в [`SilenceWatch::feed`].
    pub fn new(rate: u32) -> Self {
        Self {
            rate: u64::from(rate.max(1)),
            silent: 0,
            heard: false,
            alive: false,
            device: String::new(),
            reported: false,
            clock: 0,
            last_report: None,
        }
    }

    /// Микрофон открыт (впервые, после паузы или потери): тишина считается с
    /// нуля. Тот же микрофон помнит, что звук уже был (иначе микрофон с
    /// шумоподавлением после каждой паузы получал бы короткий срок), другой —
    /// начинает заново. Сделанное предупреждение остаётся в силе — снимет его
    /// только звук, иначе каждая пауза давала бы новое.
    pub fn reopened(&mut self, rate: u32, device: &str) {
        self.rate = u64::from(rate.max(1));
        self.silent = 0;
        self.alive = false;
        if self.device != device {
            self.device = device.to_owned();
            self.heard = false;
        }
    }

    /// Очередная порция отсчётов с микрофона (до заглушки на время своей речи).
    pub fn feed(&mut self, samples: &[f32]) -> Option<Change> {
        if samples.is_empty() {
            return None;
        }
        let len = samples.len() as u64;
        self.clock += len;
        let loud = samples.iter().any(|s| s.abs() >= SILENT_PEAK || s.is_nan());
        if loud {
            self.silent = 0;
            self.heard = true;
            let first = !std::mem::replace(&mut self.alive, true);
            if std::mem::take(&mut self.reported) {
                return Some(Change::Restored);
            }
            return first.then_some(Change::Alive);
        }
        self.silent += len;
        if self.reported {
            return None;
        }
        let limit = if self.heard {
            SILENT_AFTER_SOUND
        } else {
            SILENT_FIRST
        };
        if self.silent < self.samples(limit) {
            return None;
        }
        if self
            .last_report
            .is_some_and(|at| self.clock - at < self.samples(REPEAT_AFTER))
        {
            return None;
        }
        self.reported = true;
        self.last_report = Some(self.clock);
        Some(Change::Silent {
            secs: self.silent / self.rate,
        })
    }

    fn samples(&self, duration: Duration) -> u64 {
        duration.as_secs() * self.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 100;

    /// `secs` секунд звука порциями по 0,2 с; все изменения по порядку,
    /// кроме [`Change::Alive`] (его проверяют отдельные тесты).
    fn run(watch: &mut SilenceWatch, secs: u64, value: f32) -> Vec<Change> {
        let chunk = vec![value; RATE as usize / 5];
        (0..secs * 5)
            .filter_map(|_| watch.feed(&chunk))
            .filter(|c| *c != Change::Alive)
            .collect()
    }

    fn opened(device: &str) -> SilenceWatch {
        let mut w = SilenceWatch::new(RATE);
        w.reopened(RATE, device);
        w
    }

    #[test]
    fn first_sound_after_opening_says_alive_once() {
        let mut w = opened("М");
        assert_eq!(w.feed(&[0.0; 10]), None);
        assert_eq!(w.feed(&[1e-4; 10]), Some(Change::Alive));
        assert_eq!(w.feed(&[1e-4; 10]), None);
        w.reopened(RATE, "М");
        assert_eq!(
            w.feed(&[1e-4; 10]),
            Some(Change::Alive),
            "после паузы — снова"
        );
    }

    #[test]
    fn dead_microphone_is_reported_once_after_fifteen_seconds() {
        let mut w = opened("М");
        assert!(run(&mut w, 14, 0.0).is_empty());
        assert_eq!(run(&mut w, 1, 0.0), vec![Change::Silent { secs: 15 }]);
        assert!(run(&mut w, 600, 0.0).is_empty(), "предупреждение одно");
    }

    #[test]
    fn quiet_room_noise_is_not_silence() {
        let mut w = opened("М");
        // Шум живого микрофона в тихой комнате: около −80 dBFS.
        assert!(run(&mut w, 120, 1e-4).is_empty());
        assert!(run(&mut w, 120, -1e-4).is_empty());
    }

    #[test]
    fn a_single_click_resets_the_count() {
        let mut w = opened("М");
        assert!(run(&mut w, 10, 0.0).is_empty());
        assert_eq!(w.feed(&[0.0, 0.3, 0.0]), Some(Change::Alive));
        // После звука — запас на шумоподавление: 15 с тишины ещё не неполадка.
        assert!(run(&mut w, 60, 0.0).is_empty());
        assert_eq!(run(&mut w, 240, 0.0), vec![Change::Silent { secs: 300 }]);
    }

    #[test]
    fn sound_after_the_warning_restores_once() {
        let mut w = opened("М");
        assert_eq!(run(&mut w, 15, 0.0).len(), 1);
        assert_eq!(run(&mut w, 2, 0.01), vec![Change::Restored]);
        assert!(run(&mut w, 2, 0.01).is_empty());
    }

    #[test]
    fn warning_is_not_repeated_within_half_an_hour() {
        let mut w = opened("М");
        assert_eq!(run(&mut w, 15, 0.0).len(), 1);
        // Микрофон заработал и снова замолчал (виртуальный микрофон с
        // шумоподавлением в тихой комнате): второй раз — не раньше 30 мин.
        assert_eq!(run(&mut w, 1, 0.01), vec![Change::Restored]);
        assert!(run(&mut w, 1200, 0.0).is_empty());
        assert_eq!(run(&mut w, 600, 0.0).len(), 1);
    }

    #[test]
    fn reopening_keeps_the_warning_but_restarts_the_count() {
        let mut w = opened("М");
        assert_eq!(run(&mut w, 15, 0.0).len(), 1);
        // Пауза и снова слушаем — микрофон всё так же молчит: нового
        // предупреждения нет, звук снимет старое.
        w.reopened(RATE, "М");
        assert!(run(&mut w, 60, 0.0).is_empty());
        assert_eq!(run(&mut w, 1, 0.01), vec![Change::Restored]);
    }

    #[test]
    fn same_microphone_after_a_pause_remembers_the_sound() {
        let mut w = opened("М");
        assert!(run(&mut w, 1, 0.01).is_empty());
        // Микрофон с шумоподавлением в тихой комнате после паузы: звук у него
        // уже был — срок 5 мин, а не 15 с.
        w.reopened(RATE, "М");
        assert!(run(&mut w, 60, 0.0).is_empty());
        assert_eq!(run(&mut w, 240, 0.0), vec![Change::Silent { secs: 300 }]);
    }

    #[test]
    fn another_microphone_starts_from_scratch() {
        let mut w = opened("М");
        assert!(run(&mut w, 1, 0.01).is_empty());
        // Открылся другой микрофон (сменили устройство) — с нуля, 15 с.
        w.reopened(RATE * 2, "Другой");
        let chunk = vec![0.0; (RATE * 2) as usize];
        let changes: Vec<_> = (0..15).filter_map(|_| w.feed(&chunk)).collect();
        assert_eq!(changes, vec![Change::Silent { secs: 15 }]);
    }

    #[test]
    fn nan_counts_as_sound_not_as_silence() {
        let mut w = opened("М");
        assert!(run(&mut w, 60, f32::NAN).is_empty());
    }
}
