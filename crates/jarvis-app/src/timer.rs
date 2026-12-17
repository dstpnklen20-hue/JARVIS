//! Таймер голосом (2026-10-22): «поставь таймер на пять минут», «таймер на
//! полчаса», «засеки полторы минуты», «таймер на час тридцать». Сработал —
//! сигнал, голос и уведомление Windows. «Сколько осталось на таймере»,
//! «отмени таймер».
//!
//! Длительность — слот с проверкой (1 с – 24 ч), а не текст для исполнения:
//! фраза должна целиком состоять из зачина «(поставь) таймер (на)» /
//! «засеки» и длительности, иначе это не команда таймера.
//!
//! Ослышки (2026-12-17): «штаймер», «таймера», «таймор» — тоже «таймер»;
//! глагол — только из списка (с частыми ослышками), «по ставь» склеивается.
//! Нечёткого сравнения глаголов нет: «установи» и «останови» отличаются
//! одной буквой, и «останови таймер на пять минут» поставил бы таймер.

use crate::phrasing::{self, Phrasing};
use std::time::{Duration, Instant};

use jarvis_audio::wav::Clip;
use serde_json::{Value, json};

use crate::claude_task::number_words_fem;

/// Самый короткий и самый длинный таймер.
pub const MIN_SECS: u64 = 1;
pub const MAX_SECS: u64 = 24 * 3600;
/// Таймеров одновременно — не больше.
pub const MAX_TIMERS: usize = 10;

/// Глаголы перед «таймер»: «поставь таймер», «заведи таймер».
const LEAD_VERBS: &[&str] = &[
    "поставь",
    "поставить",
    "поставим",
    "поставьте",
    "заведи",
    "завести",
    "запусти",
    "запустить",
    "включи",
    "установи",
    "сделай",
    "выстави",
    "засеки",
    "засечь",
    // Другие формы и частые ослышки распознавателя.
    // Вторые половинки глаголов: в первой фразе после «Джарвис» начало из
    // одной-двух букв срезается как обрывок слова активации («за веди» →
    // «веди», «по ставь» → «ставь»). «Секи», «стави» и «станови» без начала
    // не берутся: «секи», «стави» — не глаголы таймера, а «станови» близко
    // к «останови».
    "ставь",
    "веди",
    "пусти",
    "постав",
    "поставь-ка",
    "ставим",
    "поставлю",
    "поставишь",
    "поставите",
    "заведите",
    "заведем",
    "запустите",
    "включите",
    "установить",
    "установите",
    "засеките",
];

/// Глаголы, после которых таймер — это секундомер «засеки (время) …».
const STOPWATCH_VERBS: &[&str] = &["засеки", "засечь", "засеките"];

/// Насколько слово похоже на «таймер».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerWord {
    /// «Таймер» или с лишним звуком в начале: «штаймер», «стаймер».
    Sure,
    /// Одна буква разницы: «таймера», «таймере», «таймор». Это бывают и
    /// падежи («на таймере пять минут?» — вопрос, а не просьба), поэтому
    /// засчитывается только после глагола или перед «на».
    Maybe,
}

fn timer_word(word: &str) -> Option<TimerWord> {
    const TIMER: &str = "таймер";
    let prefixed = word
        .strip_suffix(TIMER)
        .is_some_and(|head| head.chars().count() <= 2);
    if prefixed {
        return Some(TimerWord::Sure);
    }
    (word.chars().count() >= 5 && strsim::levenshtein(word, TIMER) <= 1).then_some(TimerWord::Maybe)
}

/// Глагол-зачин в начале `words`: одно слово из списка или два, склеенные
/// распознавателем раздельно («по ставь»). Возвращает, сколько слов занял.
fn lead_verb(words: &[&str]) -> Option<(usize, bool)> {
    let first = *words.first()?;
    let stopwatch = |w: &str| STOPWATCH_VERBS.contains(&w);
    if LEAD_VERBS.contains(&first) {
        return Some((1, stopwatch(first)));
    }
    let second = *words.get(1)?;
    let joined = format!("{first}{second}");
    (first.chars().count() <= 3 && LEAD_VERBS.contains(&joined.as_str()))
        .then(|| (2, stopwatch(&joined)))
}

/// Подсказки распознавателю: начало фраз таймера.
pub const HOTWORDS: &[&str] = &[
    "поставь таймер на",
    "таймер на",
    "засеки",
    "полчаса",
    "полторы минуты",
];

/// Секунды в единице и можно ли сказать её без числа («на минуту»).
fn unit(word: &str) -> Option<(u64, bool)> {
    Some(match word {
        "час" | "часик" | "часок" => (3600, true),
        "часа" | "часов" | "часика" | "часиков" => (3600, false),
        "минута" | "минуту" | "минутка" | "минутку" => (60, true),
        "минуты" | "минут" | "минутки" | "минуток" | "мин" => {
            (60, false)
        }
        "секунда" | "секунду" | "секундочку" | "секундочка" => {
            (1, true)
        }
        "секунды" | "секунд" | "секундочки" | "секундочек" | "сек" => {
            (1, false)
        }
        _ => return None,
    })
}

/// Команда «поставь таймер на …»: слова уже нормализованы (нижний
/// регистр, числа цифрами, без «пожалуйста» и слова активации). `None` —
/// это не команда таймера; число секунд не проверяется (это делает
/// вызывающий: вне 1 с – 24 ч — «недопустимое значение»).
pub fn parse_set(words: &[&str]) -> Option<u64> {
    let mut i = 0;
    let mut stopwatch = false;
    // Один короткий обрывок в начале («с поставь таймер…», «и таймер на…»):
    // распознаватель цепляет конец прошлого звука. «Не» и числа — не обрывок.
    // Сначала — склейка («за веди» = «заведи»), потом обрывок. После обрывка —
    // только глагол или ровно «таймер»: «на таймере пять минут», «до таймера
    // пять минут» — о таймере, а не просьба поставить новый.
    if words.len() > 2
        && lead_verb(words).is_none()
        && words[0].chars().count() <= 2
        && words[0] != "не"
        && words[0].parse::<u64>().is_err()
        && (lead_verb(&words[1..]).is_some() || words[1] == "таймер")
    {
        i = 1;
    }
    let mut verb = false;
    while let Some((used, is_stopwatch)) = lead_verb(&words[i..]) {
        stopwatch |= is_stopwatch;
        verb = true;
        i += used;
    }
    if words.get(i) == Some(&"мне") {
        i += 1;
    }
    match words.get(i) {
        Some(w)
            if match timer_word(w) {
                Some(TimerWord::Sure) => true,
                Some(TimerWord::Maybe) => verb || words.get(i + 1) == Some(&"на"),
                None => false,
            } =>
        {
            i += 1
        }
        // «засеки пять минут», «засеки время на пять минут»
        _ if stopwatch => {
            if words.get(i) == Some(&"время") {
                i += 1;
            }
        }
        _ => return None,
    }
    if words.get(i) == Some(&"на") {
        i += 1;
    }
    parse_duration(&words[i..])
}

/// «5 минут», «1 час 30 минут», «час 30», «полчаса», «полторы минуты»,
/// «2 с половиной минуты», «минуту». Все слова должны уйти на длительность.
pub fn parse_duration(words: &[&str]) -> Option<u64> {
    let mut total: u64 = 0;
    let mut any = false;
    // Последняя единица: «час 30» — 30 минут, «5 минут 30» — 30 секунд.
    let mut last: Option<u64> = None;
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let next_unit = words.get(i + 1).and_then(|n| unit(n)).map(|(u, _)| u);
        let (add, used, unit_secs) = match w {
            "и" if any => (0, 1, last),
            "полчаса" => (1800, 1, Some(60)),
            "полминуты" => (30, 1, Some(1)),
            "пол" => {
                let u = next_unit.filter(|u| *u > 1)?;
                (u / 2, 2, Some(u / 60))
            }
            "полтора" | "полторы" => {
                let u = next_unit?;
                (u + u / 2, 2, Some(u))
            }
            "четверть" if words.get(i + 1) == Some(&"часа") => (900, 2, Some(60)),
            _ => match (w.parse::<u64>(), next_unit, unit(w)) {
                (Ok(n), Some(u), _) => (n.checked_mul(u)?, 2, Some(u)),
                // «2 с половиной минуты»
                (Ok(n), None, _)
                    if words.get(i + 1) == Some(&"с") && words.get(i + 2) == Some(&"половиной") =>
                {
                    let (u, _) = words.get(i + 3).and_then(|w| unit(w))?;
                    (n.checked_mul(u)?.checked_add(u / 2)?, 4, Some(u))
                }
                // Число без единицы — только последним, после крупной единицы.
                (Ok(n), None, _) if i + 1 == words.len() => {
                    let u = last.filter(|u| *u > 1)? / 60;
                    (n.checked_mul(u)?, 1, Some(u))
                }
                (_, _, Some((u, true))) => (u, 1, Some(u)),
                _ => return None,
            },
        };
        total = total.checked_add(add)?;
        let part = w != "и";
        any |= part;
        last = unit_secs;
        i += used;
        // «… с половиной»
        if words.get(i) == Some(&"с")
            && words.get(i + 1) == Some(&"половиной")
            && let Some(u) = last.filter(|_| part)
        {
            total = total.checked_add(u / 2)?;
            i += 2;
        }
    }
    any.then_some(total)
}

// ---------- что сказать и показать ----------

/// «один», «два» — мужской род («час»), остальное как у женского.
fn number_words_masc(n: u64) -> String {
    let fem = number_words_fem(n);
    match fem.rsplit_once(' ') {
        Some((head, "одну")) => format!("{head} один"),
        Some((head, "две")) => format!("{head} два"),
        None if fem == "одну" => "один".into(),
        None if fem == "две" => "два".into(),
        _ => fem,
    }
}

pub fn plural(n: u64, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    match (n % 10, n % 100) {
        (_, 11..=14) => many,
        (1, _) => one,
        (2..=4, _) => few,
        _ => many,
    }
}

/// Длительность словами, винительный падеж: «на пять минут», «через одну
/// минуту двадцать секунд», «на час».
pub fn duration_words(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if secs == 0 {
        return "ноль секунд".into();
    }
    if h == 1 && m == 0 && s == 0 {
        return "час".into();
    }
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!(
            "{} {}",
            number_words_masc(h),
            plural(h, "час", "часа", "часов")
        ));
    }
    if m > 0 {
        parts.push(format!(
            "{} {}",
            number_words_fem(m),
            plural(m, "минуту", "минуты", "минут")
        ));
    }
    if s > 0 {
        parts.push(format!(
            "{} {}",
            number_words_fem(s),
            plural(s, "секунду", "секунды", "секунд")
        ));
    }
    parts.join(" ")
}

/// Сколько осталось — для речи: от 10 минут — с точностью до минуты.
pub fn remaining_words(left: Duration) -> String {
    let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    let secs = if secs >= 600 {
        (secs + 30) / 60 * 60
    } else {
        secs
    };
    duration_words(secs.max(1))
}

/// «5 мин», «1 ч 30 мин», «45 с» — подпись в окне.
pub fn short_label(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{h}\u{a0}ч"));
    }
    if m > 0 {
        parts.push(format!("{m}\u{a0}мин"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s}\u{a0}с"));
    }
    parts.join(" ")
}

pub fn set_speech(p: &mut Phrasing, secs: u64) -> String {
    p.say(&phrasing::TIMER_SET, &[&duration_words(secs)])
}

pub fn fired_speech(p: &mut Phrasing, secs: u64) -> String {
    p.say(&phrasing::TIMER_FIRED, &[&duration_words(secs)])
}

/// «Сколько осталось»: ближайший — первый.
pub fn status_speech(p: &mut Phrasing, left: &[Duration]) -> String {
    match left {
        [] => p.say(&phrasing::TIMERS_NONE, &[]),
        [one] => p.say(&phrasing::TIMER_LEFT, &[&remaining_words(*one)]),
        [first, ..] => p.say(
            &phrasing::TIMERS_LEFT,
            &[
                &number_words_masc(left.len() as u64),
                &remaining_words(*first),
            ],
        ),
    }
}

pub fn cancel_speech(p: &mut Phrasing, cancelled: usize) -> String {
    match cancelled {
        0 => p.say(&phrasing::TIMERS_NONE, &[]),
        1 => p.say(&phrasing::TIMER_CANCELLED, &[]),
        _ => p.say(&phrasing::TIMERS_CANCELLED, &[]),
    }
}

// ---------- сами таймеры ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub id: u64,
    pub secs: u64,
    pub due: Instant,
}

#[derive(Debug, Default)]
pub struct Timers {
    list: Vec<Timer>,
    next_id: u64,
}

impl Timers {
    /// Новый таймер; `None` — их уже [`MAX_TIMERS`].
    pub fn add(&mut self, secs: u64, now: Instant) -> Option<u64> {
        if self.list.len() >= MAX_TIMERS {
            return None;
        }
        self.next_id += 1;
        self.list.push(Timer {
            id: self.next_id,
            secs,
            due: now + Duration::from_secs(secs),
        });
        self.list.sort_by_key(|t| t.due);
        Some(self.next_id)
    }

    /// Сработавшие — убираются из списка.
    pub fn take_due(&mut self, now: Instant) -> Vec<Timer> {
        let (due, rest): (Vec<_>, Vec<_>) = self.list.drain(..).partition(|t| t.due <= now);
        self.list = rest;
        due
    }

    pub fn cancel_all(&mut self) -> usize {
        std::mem::take(&mut self.list).len()
    }

    pub fn cancel(&mut self, id: u64) -> bool {
        let before = self.list.len();
        self.list.retain(|t| t.id != id);
        self.list.len() != before
    }

    /// Сколько осталось у каждого, ближайший — первый.
    pub fn left(&self, now: Instant) -> Vec<Duration> {
        self.list
            .iter()
            .map(|t| t.due.saturating_duration_since(now))
            .collect()
    }

    pub fn list(&self) -> &[Timer] {
        &self.list
    }
}

/// Таймеры для окна (отсчёт идёт в самой странице).
pub fn timers_json(list: &[Timer], now: Instant) -> Value {
    let items: Vec<Value> = list
        .iter()
        .map(|t| {
            let left = t.due.saturating_duration_since(now);
            json!({
                "id": t.id,
                "label": short_label(t.secs),
                "left_ms": left.as_millis() as u64,
            })
        })
        .collect();
    json!({ "timers": items })
}

/// Сигнал таймера: три пары восходящих тонов (≈2 с), мягкие края.
pub fn alarm_clip() -> Clip {
    const RATE: u32 = 22_050;
    let mut samples = Vec::with_capacity(RATE as usize * 2);
    let tone = |freq: f32, secs: f32, samples: &mut Vec<f32>| {
        let n = (secs * RATE as f32) as usize;
        let edge = (0.012 * RATE as f32) as usize;
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            let envelope =
                (i.min(n - i) as f32 / edge as f32).min(1.0) * (1.0 - 0.5 * i as f32 / n as f32);
            let wave = (std::f32::consts::TAU * freq * t).sin()
                + 0.25 * (std::f32::consts::TAU * 2.0 * freq * t).sin();
            samples.push(0.32 * envelope * wave);
        }
    };
    let silence = |secs: f32, samples: &mut Vec<f32>| {
        samples.extend(std::iter::repeat_n(0.0, (secs * RATE as f32) as usize));
    };
    for _ in 0..3 {
        tone(988.0, 0.11, &mut samples);
        silence(0.04, &mut samples);
        tone(1319.0, 0.2, &mut samples);
        silence(0.3, &mut samples);
    }
    Clip {
        samples,
        sample_rate: RATE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(text: &str) -> Option<u64> {
        let normalized = jarvis_nlu::normalize(text);
        let words: Vec<&str> = normalized.split_whitespace().collect();
        parse_set(&words)
    }

    #[test]
    fn timer_phrases_parse() {
        assert_eq!(set("поставь таймер на пять минут"), Some(300));
        assert_eq!(set("таймер на одну минуту"), Some(60));
        assert_eq!(set("таймер на минуту"), Some(60));
        assert_eq!(set("поставь таймер на час"), Some(3600));
        assert_eq!(set("заведи таймер на полчаса"), Some(1800));
        assert_eq!(set("таймер на полторы минуты"), Some(90));
        assert_eq!(set("таймер на полтора часа"), Some(5400));
        assert_eq!(set("таймер на пол часа"), Some(1800));
        assert_eq!(set("таймер на тридцать секунд"), Some(30));
        assert_eq!(set("таймер на один час тридцать минут"), Some(5400));
        assert_eq!(set("таймер на час тридцать"), Some(5400));
        assert_eq!(set("таймер на две минуты тридцать"), Some(150));
        assert_eq!(set("таймер на 2 минуты и 30 секунд"), Some(150));
        assert_eq!(set("таймер на две с половиной минуты"), Some(150));
        assert_eq!(set("таймер на четверть часа"), Some(900));
        assert_eq!(set("засеки десять минут"), Some(600));
        assert_eq!(set("засеки время на десять минут"), Some(600));
        assert_eq!(set("поставь мне таймер на сорок пять минут"), Some(2700));
        assert_eq!(set("пожалуйста поставь таймер на пять минут"), Some(300));
        assert_eq!(set("таймер пять минут"), Some(300));
        assert_eq!(set("таймер на полминуты"), Some(30));
    }

    #[test]
    fn misheard_timer_phrases_parse() {
        assert_eq!(set("штаймер на три минуты"), Some(180));
        assert_eq!(set("стаймер на пять минут"), Some(300));
        assert_eq!(set("таймера на 3 минуты"), Some(180));
        assert_eq!(set("поставь таймор на три минуты"), Some(180));
        assert_eq!(set("поставь таймеры на минуту"), Some(60));
        assert_eq!(set("по ставь таймер на три минуты"), Some(180));
        assert_eq!(set("постав таймер на три минуты"), Some(180));
        assert_eq!(set("ставь таймер на десять минут"), Some(600));
        assert_eq!(set("за веди таймер на минуту"), Some(60));
        assert_eq!(set("с поставь таймер на две минуты"), Some(120));
        assert_eq!(set("и таймер на пять минут"), Some(300));
        assert_eq!(set("засеките пять минут"), Some(300));
        // Первая фраза после «Джарвис»: начало глагола срезано как обрывок.
        assert_eq!(set("веди таймер на минуту"), Some(60));
        assert_eq!(set("ставь таймер на минуту"), Some(60));
        assert_eq!(set("пусти таймер на минуту"), Some(60));
        assert_eq!(set("за секи время на минуту"), Some(60));
    }

    #[test]
    fn misheard_lookalikes_are_not_timers() {
        // Глаголы не сравниваются нечётко: «останови» ≠ «установи».
        assert_eq!(set("останови таймер на пять минут"), None);
        assert_eq!(set("выключи таймер на пять минут"), None);
        assert_eq!(set("оставь таймер на пять минут"), None);
        assert_eq!(set("как поставить таймер на пять минут"), None);
        assert_eq!(set("не ставь таймер на пять минут"), None);
        // На «таймер» не похоже (больше одной буквы разницы или длинная приставка).
        assert_eq!(set("тайм на пять минут"), None);
        assert_eq!(set("таймс на пять минут"), None);
        assert_eq!(set("секундомер на пять минут"), None);
        // Предлог перед падежом «таймера / таймере» — о таймере, не просьба.
        assert_eq!(set("на таймере пять минут"), None);
        assert_eq!(set("до таймера пять минут"), None);
        assert_eq!(set("с таймером на пять минут"), None);
        // Так их видит разбор в первой фразе после «Джарвис» (предлог срезан).
        assert_eq!(set("таймере пять минут"), None);
        assert_eq!(set("таймера пять минут"), None);
        assert_eq!(set("кухонныйтаймер на пять минут"), None);
        // Обрывок без остального — не таймер.
        assert_eq!(set("с таймер"), None);
        assert_eq!(set("по ставь будильник на пять минут"), None);
    }

    #[test]
    fn other_phrases_are_not_timers() {
        assert_eq!(set("таймер"), None);
        assert_eq!(set("поставь таймер"), None);
        assert_eq!(set("таймер на пять"), None);
        // Цифры потерялись — «минут» без числа не значит «одна минута».
        assert_eq!(set("таймер на минут"), None);
        assert_eq!(set("как поставить таймер на пять минут"), None);
        assert_eq!(set("таймер на пять минут и ещё напомни"), None);
        assert_eq!(set("поставь будильник на пять минут"), None);
        assert_eq!(set("отмени таймер"), None);
        assert_eq!(set("пять минут"), None);
    }

    #[test]
    fn out_of_range_values_still_parse() {
        // Проверку диапазона делает вызывающий.
        assert_eq!(set("таймер на ноль минут"), Some(0));
        assert_eq!(set("таймер на сто часов"), Some(360_000));
    }

    #[test]
    fn durations_read_aloud() {
        assert_eq!(duration_words(300), "пять минут");
        assert_eq!(duration_words(60), "одну минуту");
        assert_eq!(duration_words(3600), "час");
        assert_eq!(duration_words(5400), "один час тридцать минут");
        assert_eq!(duration_words(7200), "два часа");
        assert_eq!(duration_words(21 * 3600), "двадцать один час");
        assert_eq!(duration_words(22 * 3600), "двадцать два часа");
        assert_eq!(duration_words(82), "одну минуту двадцать две секунды");
        assert_eq!(duration_words(45), "сорок пять секунд");
        assert_eq!(duration_words(0), "ноль секунд");
        let p = &mut Phrasing::fixed();
        assert_eq!(set_speech(p, 300), "Таймер на пять минут, сэр.");
        assert_eq!(
            fired_speech(p, 90),
            "Сэр, время вышло. Таймер на одну минуту тридцать секунд."
        );
    }

    #[test]
    fn remaining_time_rounds_long_waits() {
        assert_eq!(
            remaining_words(Duration::from_millis(80_200)),
            "одну минуту двадцать одну секунду"
        );
        assert_eq!(
            remaining_words(Duration::from_secs(1_799)),
            "тридцать минут"
        );
        assert_eq!(remaining_words(Duration::ZERO), "одну секунду");
        let p = &mut Phrasing::fixed();
        assert_eq!(
            status_speech(p, &[Duration::from_secs(60), Duration::from_secs(600)]),
            "Таймеров два. Ближайший сработает через одну минуту, сэр."
        );
        assert_eq!(status_speech(p, &[]), "Таймеров нет, сэр.");
        assert_eq!(cancel_speech(p, 2), "Таймеры отменены, сэр.");
    }

    #[test]
    fn labels_for_window() {
        assert_eq!(short_label(300), "5\u{a0}мин");
        assert_eq!(short_label(5400), "1\u{a0}ч 30\u{a0}мин");
        assert_eq!(short_label(45), "45\u{a0}с");
    }

    #[test]
    fn timers_fire_in_order_and_cancel() {
        let t0 = Instant::now();
        let mut timers = Timers::default();
        let long = timers.add(600, t0).unwrap();
        let short = timers.add(60, t0).unwrap();
        assert_eq!(timers.list()[0].id, short);
        assert_eq!(
            timers.left(t0 + Duration::from_secs(10)),
            [Duration::from_secs(50), Duration::from_secs(590)]
        );
        assert!(timers.take_due(t0 + Duration::from_secs(59)).is_empty());
        let fired = timers.take_due(t0 + Duration::from_secs(60));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].secs, 60);
        assert!(timers.cancel(long));
        assert!(!timers.cancel(long));
        for _ in 0..MAX_TIMERS {
            assert!(timers.add(5, t0).is_some());
        }
        assert!(timers.add(5, t0).is_none());
        assert_eq!(timers.cancel_all(), MAX_TIMERS);
        let json = timers_json(timers.list(), t0);
        assert_eq!(json["timers"], json!([]));
    }

    #[test]
    fn timers_json_counts_down() {
        let t0 = Instant::now();
        let mut timers = Timers::default();
        timers.add(300, t0);
        let json = timers_json(timers.list(), t0 + Duration::from_secs(100));
        assert_eq!(json["timers"][0]["left_ms"], 200_000);
        assert_eq!(json["timers"][0]["label"], "5\u{a0}мин");
    }

    #[test]
    fn alarm_is_short_and_not_clipped() {
        let clip = alarm_clip();
        assert!((1.5..3.0).contains(&clip.duration_secs()));
        assert!(clip.samples.iter().all(|s| s.abs() <= 0.5));
    }
}
