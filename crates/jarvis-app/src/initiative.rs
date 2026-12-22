//! Инициатива: Джарвис сам начинает разговор — когда человек вернулся к
//! компьютеру после долгого отсутствия или давно не разговаривали. Здесь —
//! только решение «пора ли» (чистая логика, проверяется тестами); что сказать,
//! решает нейросеть по подсказке [`question`].
//!
//! Молчит: ночью, в полноэкранной игре или фильме, на презентации, в режиме
//! «не беспокоить», когда что-то играет, когда человек не за компьютером,
//! чаще раза в [`GAP`] и больше [`PER_DAY`] раз в день.

use std::time::{Duration, Instant};

/// Метка вопроса-инициативы: по ней журнал разговоров пишет «заговорил сам»,
/// а не текст подсказки.
pub const MARK: &str = "[Джарвис начинает разговор сам]";

/// Не чаще раза в столько.
pub const GAP: Duration = Duration::from_secs(2 * 3600);
/// Не больше стольких раз в день.
pub const PER_DAY: u32 = 3;
/// Отсутствие — столько без клавиатуры, мыши и голоса.
pub const AWAY: Duration = Duration::from_secs(45 * 60);
/// «Давно не разговаривали» — столько без разговора, пока человек за компьютером.
pub const SILENCE: Duration = Duration::from_secs(3 * 3600);
/// Человек за компьютером — трогал клавиатуру или мышь не позже.
pub const PRESENT: Duration = Duration::from_secs(2 * 60);
/// Часы, когда можно заговорить: с 9:00 до 22:59.
pub const HOURS: std::ops::Range<u8> = 9..23;

/// Повод заговорить.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Вернулся после отсутствия (минут).
    Return { away_mins: u64 },
    /// Давно не разговаривали (часов), человек за компьютером.
    Silence { hours: u64 },
}

/// Что видно сейчас.
#[derive(Debug, Clone, Copy)]
pub struct Sense {
    pub hour: u8,
    /// День (порядковый номер) — счётчик раз в день.
    pub day: i32,
    /// Без клавиатуры и мыши.
    pub input_idle: Duration,
    /// С последнего разговора или команды.
    pub since_talk: Duration,
}

/// Память инициативы между проверками.
#[derive(Debug, Default)]
pub struct Initiative {
    last: Option<Instant>,
    day: i32,
    count: u32,
    /// Простой клавиатуры и мыши на прошлой проверке.
    prev_idle: Duration,
}

impl Initiative {
    /// Пора ли заговорить. `quiet_ok` — Windows разрешает беспокоить и ничего
    /// не играет; спрашивается последним (это вызовы системы).
    pub fn decide(
        &mut self,
        now: Instant,
        sense: Sense,
        quiet_ok: impl FnOnce() -> bool,
    ) -> Option<Reason> {
        let prev_idle = std::mem::replace(&mut self.prev_idle, sense.input_idle);
        if sense.day != self.day {
            self.day = sense.day;
            self.count = 0;
        }
        let reason = if sense.input_idle > PRESENT {
            None // не за компьютером
        } else if prev_idle >= AWAY && sense.since_talk >= AWAY {
            Some(Reason::Return {
                away_mins: prev_idle.min(sense.since_talk).as_secs() / 60,
            })
        } else if sense.since_talk >= SILENCE {
            Some(Reason::Silence {
                hours: sense.since_talk.as_secs() / 3600,
            })
        } else {
            None
        };
        let allowed = HOURS.contains(&sense.hour)
            && self.count < PER_DAY
            && self.last.is_none_or(|at| now.duration_since(at) >= GAP);
        reason.filter(|_| allowed && quiet_ok())
    }

    /// Заговорил.
    pub fn spoke(&mut self, now: Instant) {
        self.last = Some(now);
        self.count += 1;
    }
}

/// Подсказка модели вместо вопроса: повод и как говорить.
pub fn question(reason: Reason) -> String {
    let why = match reason {
        Reason::Return { away_mins } => format!(
            "он только что вернулся к компьютеру после отсутствия (около {})",
            duration_text(away_mins)
        ),
        Reason::Silence { hours } => format!(
            "вы давно не разговаривали (около {} ч), он сейчас за компьютером",
            hours.max(1)
        ),
    };
    format!(
        "{MARK} Это не слова пользователя: ты сам заговариваешь с ним, повод — {why}. \
         Скажи одну-две короткие живые фразы в своём характере и настроении: \
         поделись мыслью или мнением, спроси, как дела или чем он занят, или \
         напомни о действительно важном, что знаешь из памяти. Без шаблонного \
         «чем могу помочь», без приветствия по времени суток. Инструменты на \
         этом ходе недоступны. Можно закончить вопросом."
    )
}

fn duration_text(mins: u64) -> String {
    if mins < 90 {
        format!("{mins} мин")
    } else {
        format!("{} ч", (mins + 30) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn sense(hour: u8, input_idle: Duration, since_talk: Duration) -> Sense {
        Sense {
            hour,
            day: 1,
            input_idle,
            since_talk,
        }
    }

    #[test]
    fn return_after_absence_is_noticed_once() {
        let t0 = Instant::now();
        let mut i = Initiative::default();
        // Отошёл: простой растёт — молчит.
        assert_eq!(i.decide(t0, sense(14, 50 * MIN, 50 * MIN), || true), None);
        // Вернулся — повод.
        let r = i.decide(t0 + MIN, sense(14, Duration::ZERO, 51 * MIN), || true);
        assert_eq!(r, Some(Reason::Return { away_mins: 50 }));
        i.spoke(t0 + MIN);
        // Сразу снова — нет: прошлый простой уже маленький и пауза между разами.
        assert_eq!(
            i.decide(t0 + 2 * MIN, sense(14, Duration::ZERO, 52 * MIN), || true),
            None
        );
    }

    #[test]
    fn voice_use_while_away_from_keyboard_is_not_absence() {
        let t0 = Instant::now();
        let mut i = Initiative::default();
        i.decide(t0, sense(14, 60 * MIN, 5 * MIN), || true);
        // Клавиатуру не трогал, но говорил с Джарвисом — не «вернулся».
        assert_eq!(
            i.decide(t0 + MIN, sense(14, Duration::ZERO, 6 * MIN), || true),
            None
        );
    }

    #[test]
    fn long_silence_while_present() {
        let t0 = Instant::now();
        let mut i = Initiative::default();
        assert_eq!(
            i.decide(
                t0,
                sense(15, 10 * Duration::from_secs(1), 200 * MIN),
                || true
            ),
            Some(Reason::Silence { hours: 3 })
        );
        // Не за компьютером — молчит.
        let mut i = Initiative::default();
        assert_eq!(i.decide(t0, sense(15, 10 * MIN, 200 * MIN), || true), None);
    }

    #[test]
    fn night_busy_screen_and_limits_keep_it_silent() {
        let t0 = Instant::now();
        let present = Duration::from_secs(5);
        // Ночь.
        let mut i = Initiative::default();
        assert_eq!(i.decide(t0, sense(23, present, 300 * MIN), || true), None);
        assert_eq!(i.decide(t0, sense(8, present, 300 * MIN), || true), None);
        // Игра, фильм, «не беспокоить», играет музыка.
        assert_eq!(i.decide(t0, sense(12, present, 300 * MIN), || false), None);
        // Не больше PER_DAY раз в день и не чаще GAP.
        let mut i = Initiative::default();
        let mut t = t0;
        for _ in 0..PER_DAY {
            assert!(
                i.decide(t, sense(12, present, 300 * MIN), || true)
                    .is_some()
            );
            i.spoke(t);
            assert_eq!(
                i.decide(t + MIN, sense(12, present, 300 * MIN), || true),
                None
            );
            t += GAP;
        }
        assert_eq!(i.decide(t, sense(12, present, 300 * MIN), || true), None);
        // Новый день — снова можно.
        let next = Sense {
            day: 2,
            ..sense(12, present, 300 * MIN)
        };
        assert!(i.decide(t, next, || true).is_some());
    }

    #[test]
    fn system_checks_are_skipped_when_not_needed() {
        let mut i = Initiative::default();
        let r = i.decide(Instant::now(), sense(3, Duration::ZERO, 300 * MIN), || {
            panic!("ночью систему не спрашивать")
        });
        assert_eq!(r, None);
    }

    #[test]
    fn question_names_the_reason_and_starts_with_the_mark() {
        let q = question(Reason::Return { away_mins: 130 });
        assert!(q.starts_with(MARK));
        assert!(q.contains("около 2 ч"));
        let q = question(Reason::Silence { hours: 4 });
        assert!(q.contains("около 4 ч"));
        assert_eq!(duration_text(50), "50 мин");
    }
}
