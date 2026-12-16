//! Варианты фраз, которые Джарвис говорит синтезом (таймеры, заметки, Клод):
//! чтобы ответ звучал по-разному. «Сэр» — не в каждой; редкие варианты (с
//! лёгкой шуткой) — примерно раз из шести; последние два не повторяются
//! ([`jarvis_core::variety`]).
//!
//! `{}` в шаблоне — подстановки по порядку («пять минут»); первая буква
//! фразы всегда заглавная. Формы слов в подстановках — винительный падеж
//! («на одну минуту», «через пять минут»): шаблоны пишутся так, чтобы с ним
//! сочетаться («Засёк одну минуту», но не «Прошла одну минуту»).

use jarvis_core::variety::Picker;

/// Варианты одной фразы. Первый обычный — прежняя фраза (её же дают тесты).
pub struct Variants {
    pub key: &'static str,
    pub common: &'static [&'static str],
    pub rare: &'static [&'static str],
}

pub struct Phrasing {
    picker: Picker<&'static str>,
    /// Всегда первый обычный вариант (тесты).
    fixed: bool,
}

impl Phrasing {
    pub fn new() -> Self {
        Self {
            picker: Picker::random(),
            fixed: false,
        }
    }

    /// Всегда первый обычный вариант — для тестов.
    pub fn fixed() -> Self {
        Self {
            picker: Picker::new(1),
            fixed: true,
        }
    }

    /// Один из вариантов с подстановками `args`.
    pub fn say(&mut self, v: &Variants, args: &[&str]) -> String {
        let index = if self.fixed {
            0
        } else {
            self.picker.pick(v.key, v.common.len(), v.rare.len())
        };
        let template = v
            .common
            .iter()
            .chain(v.rare)
            .nth(index)
            .or(v.common.first())
            .copied()
            .unwrap_or_default();
        fill(template, args)
    }
}

impl Default for Phrasing {
    fn default() -> Self {
        Self::new()
    }
}

fn fill(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut args = args.iter();
    let mut rest = template;
    while let Some(at) = rest.find("{}") {
        out.push_str(&rest[..at]);
        out.push_str(args.next().copied().unwrap_or_default());
        rest = &rest[at + 2..];
    }
    out.push_str(rest);
    let mut chars = out.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => out,
    }
}

pub const TIMER_SET: Variants = Variants {
    key: "timer_set",
    common: &[
        "Таймер на {}, сэр.",
        "Таймер на {}.",
        "Засёк {}.",
        "Поставил таймер на {}.",
        "Есть, таймер на {}.",
    ],
    rare: &["Засёк {}. Я напомню, сэр.", "Таймер на {}. Время пошло."],
};

pub const TIMER_FIRED: Variants = Variants {
    key: "timer_fired",
    common: &[
        "Сэр, время вышло. Таймер на {}.",
        "Время вышло. Таймер на {}.",
        "Таймер на {} сработал.",
        "Сэр, таймер на {} сработал.",
    ],
    rare: &["Время вышло, сэр. Как вы и просили — таймер на {}."],
};

pub const TIMERS_NONE: Variants = Variants {
    key: "timers_none",
    common: &[
        "Таймеров нет, сэр.",
        "Таймеров нет.",
        "Сейчас ни одного таймера.",
    ],
    rare: &["Таймеров нет. Время в вашем полном распоряжении, сэр."],
};

pub const TIMER_LEFT: Variants = Variants {
    key: "timer_left",
    common: &[
        "Сработает через {}, сэр.",
        "Сработает через {}.",
        "Через {}.",
    ],
    rare: &[],
};

pub const TIMERS_LEFT: Variants = Variants {
    key: "timers_left",
    common: &[
        "Таймеров {}. Ближайший сработает через {}, сэр.",
        "Таймеров {}. Ближайший — через {}.",
    ],
    rare: &[],
};

pub const TIMER_CANCELLED: Variants = Variants {
    key: "timer_cancelled",
    common: &["Таймер отменён, сэр.", "Таймер отменён.", "Отменил таймер."],
    rare: &[],
};

pub const TIMERS_CANCELLED: Variants = Variants {
    key: "timers_cancelled",
    common: &[
        "Таймеры отменены, сэр.",
        "Все таймеры отменены.",
        "Отменил все таймеры.",
    ],
    rare: &[],
};

/// Перед диктовкой (идея, задача Клоду).
pub const LISTENING: Variants = Variants {
    key: "listening",
    common: &["Слушаю, сэр.", "Слушаю.", "Говорите, сэр.", "Говорите."],
    rare: &["Весь внимание, сэр."],
};

pub const NOTE_SAVED: Variants = Variants {
    key: "note_saved",
    common: &["Записал, сэр.", "Записал.", "Готово, записал.", "Записано."],
    rare: &["Записал. Будет что обсудить, сэр.", "Записал. Не пропадёт."],
};

pub const CLAUDE_HANDOFF: Variants = Variants {
    key: "claude_handoff",
    common: &["Передаю Клоду, сэр.", "Передаю Клоду.", "Отдаю Клоду."],
    rare: &["Передаю Клоду. Пусть поработает."],
};

pub const CLAUDE_STARTED: Variants = Variants {
    key: "claude_started",
    common: &[
        "Клод приступил к задаче, сэр.",
        "Клод приступил к задаче.",
        "Клод взялся за работу.",
    ],
    rare: &[],
};

pub const CLAUDE_COMPOSING: Variants = Variants {
    key: "claude_composing",
    common: &[
        "Формирую задачу, сэр.",
        "Формирую задачу.",
        "Составляю задачу.",
    ],
    rare: &[],
};

/// Выход из тихого режима.
pub const NEW_TOPIC: Variants = Variants {
    key: "new_topic",
    common: &[
        "Хорошо, начнём с чистого листа.",
        "Сменим тему, сэр.",
        "Как скажете. Новая тема.",
    ],
    rare: &["Считайте, что этого разговора не было, сэр."],
};

pub const BACK_ONLINE: Variants = Variants {
    key: "back_online",
    common: &[
        "Снова на связи, сэр.",
        "Снова на связи.",
        "Я снова с вами, сэр.",
    ],
    rare: &["Снова на связи. Надеюсь, тишина пошла на пользу."],
};

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&Variants; 14] = [
        &TIMER_SET,
        &TIMER_FIRED,
        &TIMERS_NONE,
        &TIMER_LEFT,
        &TIMERS_LEFT,
        &TIMER_CANCELLED,
        &TIMERS_CANCELLED,
        &LISTENING,
        &NOTE_SAVED,
        &CLAUDE_HANDOFF,
        &CLAUDE_STARTED,
        &CLAUDE_COMPOSING,
        &BACK_ONLINE,
        &NEW_TOPIC,
    ];

    #[test]
    fn fills_in_order_and_capitalizes() {
        assert_eq!(fill("{} и {}.", &["одна", "две"]), "Одна и две.");
        assert_eq!(fill("Без подстановок.", &[]), "Без подстановок.");
        assert_eq!(fill("{}!", &[]), "!");
    }

    #[test]
    fn variants_are_consistent() {
        for v in ALL {
            assert!(!v.common.is_empty(), "{}", v.key);
            let holes = v.common[0].matches("{}").count();
            for t in v.common.iter().chain(v.rare) {
                assert_eq!(t.matches("{}").count(), holes, "{}: «{t}»", v.key);
                assert!(t.ends_with(['.', '?', '!']), "{}: «{t}»", v.key);
            }
        }
    }

    #[test]
    fn fixed_gives_first_and_random_varies() {
        let mut fixed = Phrasing::fixed();
        assert_eq!(
            fixed.say(&TIMER_SET, &["пять минут"]),
            "Таймер на пять минут, сэр."
        );
        let mut random = Phrasing::new();
        let said: std::collections::BTreeSet<String> =
            (0..40).map(|_| random.say(&NOTE_SAVED, &[])).collect();
        assert!(said.len() >= 3, "{said:?}");
        assert!(said.iter().any(|s| !s.contains("сэр")), "{said:?}");
    }
}
