//! Расход на нейросеть: каждый ответ — строка в `data/llm-usage.jsonl`
//! (время, модель, токены, цена; текст вопроса не пишется), итог за сегодня —
//! в главном окне и в логе.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use jarvis_llm::Usage;
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};

pub const FILE_NAME: &str = "llm-usage.jsonl";

/// Строка журнала.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Line {
    /// Местное время, `2026-12-09T21:05:03+03:00`.
    time: String,
    model: String,
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
    /// `None` — цена модели неизвестна.
    usd: Option<f64>,
    /// Продолжение того же ответа (после справки) — не новый ответ.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    more: bool,
}

/// Итог за день.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Spend {
    pub answers: u32,
    pub usage: Usage,
    pub usd: f64,
    /// Ответов моделей без известной цены (в `usd` не вошли).
    pub unpriced: u32,
}

impl Spend {
    /// `more` — продолжение уже посчитанного ответа: деньги — да, ответ — нет.
    fn add(&mut self, usage: &Usage, usd: Option<f64>, more: bool) {
        if !more {
            self.answers += 1;
        }
        self.usage.add(usage);
        match usd {
            Some(usd) => self.usd += usd,
            None => self.unpriced += 1,
        }
    }
}

/// Один ответ: что ушло и сколько стоило.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerCost {
    pub model: String,
    pub usage: Usage,
    pub usd: Option<f64>,
}

/// Журнал и итог за сегодня.
#[derive(Debug)]
pub struct Ledger {
    /// `None` — только в памяти (тесты).
    path: Option<PathBuf>,
    day: Date,
    today: Spend,
    /// Доля от цены Anthropic (`[llm] price_factor`).
    price_factor: f64,
    /// Цены посредника из каталога моделей — без поправки.
    prices: std::collections::HashMap<String, jarvis_llm::usage::Price>,
}

impl Ledger {
    /// Цены посредника: доля от цены Anthropic (`[llm] price_factor`).
    pub fn with_price_factor(mut self, factor: f64) -> Self {
        self.price_factor = factor;
        self
    }

    /// Цены моделей из каталога посредника (`config/models.toml`): для них
    /// поправка `price_factor` не нужна — это уже его цены.
    pub fn with_catalog(mut self, catalog: &jarvis_core::catalog::Catalog) -> Self {
        for m in &catalog.models {
            self.prices.insert(
                m.id.clone(),
                jarvis_llm::usage::Price {
                    input: m.input,
                    output: m.output,
                    cache_write: m.input * 1.25,
                    cache_read: m.cache_read,
                },
            );
        }
        self
    }

    /// Настройки цен из конфига: поправка и каталог.
    pub fn priced_by(self, config: &jarvis_core::Config) -> Self {
        self.with_price_factor(config.llm.price_factor)
            .with_catalog(&config.catalog)
    }

    /// Открывает журнал в папке данных и считает итог за сегодня.
    /// Нечитаемый файл — не ошибка: итог с нуля, запись продолжится.
    pub fn open(dir: &Path, now: OffsetDateTime) -> Self {
        let path = dir.join(FILE_NAME);
        let mut ledger = Self {
            path: None,
            day: now.date(),
            today: Spend::default(),
            price_factor: 1.0,
            prices: Default::default(),
        };
        match File::open(&path) {
            Ok(file) => ledger.today = today_from(BufReader::new(file), now.date()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "журнал расхода не прочитан")
            }
        }
        ledger.path = Some(path);
        ledger
    }

    pub fn in_memory(now: OffsetDateTime) -> Self {
        Self {
            path: None,
            day: now.date(),
            today: Spend::default(),
            price_factor: 1.0,
            prices: Default::default(),
        }
    }

    /// Записывает ответ; возвращает его цену и итог за сегодня.
    pub fn record(&mut self, now: OffsetDateTime, model: &str, usage: &Usage) -> AnswerCost {
        self.record_round(now, model, usage, false)
    }

    /// Записывает запрос к модели; `more` — продолжение того же ответа
    /// (после справки): расход считается, число ответов — нет.
    pub fn record_round(
        &mut self,
        now: OffsetDateTime,
        model: &str,
        usage: &Usage,
        more: bool,
    ) -> AnswerCost {
        let usd = match self.prices.get(model.trim()) {
            Some(price) => Some(usage.cost_at(price)),
            None => usage.cost_usd(model).map(|usd| usd * self.price_factor),
        };
        self.roll(now);
        self.today.add(usage, usd, more);
        if let Some(path) = &self.path {
            let line = Line {
                time: stamp(now),
                model: model.to_owned(),
                input: usage.input,
                output: usage.output,
                cache_write: usage.cache_write,
                cache_read: usage.cache_read,
                usd,
                more,
            };
            if let Err(e) = append(path, &line) {
                tracing::warn!(path = %path.display(), error = %e, "журнал расхода не записан");
            }
        }
        AnswerCost {
            model: model.to_owned(),
            usage: *usage,
            usd,
        }
    }

    pub fn today(&mut self, now: OffsetDateTime) -> Spend {
        self.roll(now);
        self.today
    }

    /// Наступил новый день — итог с нуля.
    fn roll(&mut self, now: OffsetDateTime) {
        if now.date() != self.day {
            self.day = now.date();
            self.today = Spend::default();
        }
    }
}

fn append(path: &Path, line: &Line) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
    text.push('\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())
}

fn today_from(reader: impl BufRead, day: Date) -> Spend {
    let prefix = day_prefix(day);
    let mut spend = Spend::default();
    for line in reader.lines().map_while(Result::ok) {
        // Разбирать только сегодняшние строки: файл растёт месяцами.
        if !line.contains(&prefix) {
            continue;
        }
        if let Ok(l) = serde_json::from_str::<Line>(&line)
            && l.time.starts_with(&prefix)
        {
            let usage = Usage {
                input: l.input,
                output: l.output,
                cache_write: l.cache_write,
                cache_read: l.cache_read,
            };
            spend.add(&usage, l.usd, l.more);
        }
    }
    spend
}

pub(crate) fn day_prefix(day: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        day.year(),
        u8::from(day.month()),
        day.day()
    )
}

pub(crate) fn stamp(t: OffsetDateTime) -> String {
    let (h, m, _) = t.offset().as_hms();
    let sign = if h < 0 || m < 0 { '-' } else { '+' };
    format!(
        "{}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        day_prefix(t.date()),
        t.hour(),
        t.minute(),
        t.second(),
        h.unsigned_abs(),
        m.unsigned_abs()
    )
}

/// Сумма для показа: `$0.034` или `≈ 3,40 ₽` (при заданном курсе).
pub fn money(usd: f64, rub_per_usd: f64) -> String {
    if rub_per_usd > 0.0 {
        let rub = usd * rub_per_usd;
        let text = if rub < 10.0 {
            format!("{rub:.2}")
        } else {
            format!("{rub:.0}")
        };
        format!("≈\u{a0}{}\u{a0}₽", text.replace('.', ","))
    } else if usd < 1.0 {
        format!("${usd:.3}")
    } else {
        format!("${usd:.2}")
    }
}

/// Дневной лимит в долларах из настроек (`llm.daily_limit` — в тех же
/// деньгах, что показ: рубли при заданном курсе); `None` — без лимита.
pub fn daily_limit_usd(daily_limit: f64, rub_per_usd: f64) -> Option<f64> {
    if !daily_limit.is_finite() || daily_limit <= 0.0 {
        None
    } else if rub_per_usd > 0.0 {
        Some(daily_limit / rub_per_usd)
    } else {
        Some(daily_limit)
    }
}

/// Доля лимита, после которой приходит предупреждение.
pub const NEAR_LIMIT: f64 = 0.8;

/// Насколько расход за сегодня близок к лимиту.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LimitLevel {
    Below,
    /// Потрачено [`NEAR_LIMIT`] лимита и больше.
    Near,
    /// Лимит исчерпан — новых запросов до полуночи нет.
    Reached,
}

pub fn limit_level(spend: &Spend, limit_usd: Option<f64>) -> LimitLevel {
    match limit_usd {
        Some(limit) if spend.usd >= limit => LimitLevel::Reached,
        Some(limit) if spend.usd >= limit * NEAR_LIMIT => LimitLevel::Near,
        _ => LimitLevel::Below,
    }
}

/// «сегодня $0.034» (с лимитом — «сегодня $0.034 из $1.00») — для главного
/// окна; пусто, пока ответов не было.
pub fn today_text(spend: &Spend, rub_per_usd: f64, limit_usd: Option<f64>) -> Option<String> {
    if spend.answers == 0 {
        return None;
    }
    let mut text = format!("сегодня\u{a0}{}", money(spend.usd, rub_per_usd));
    if spend.unpriced > 0 {
        text.push('+');
    }
    if let Some(limit) = limit_usd {
        text.push_str(&format!(" из\u{a0}{}", money(limit, rub_per_usd)));
    }
    Some(text)
}

/// Строка для `jarvis --ask`: токены ответа, его цена и итог за день.
pub fn answer_text(cost: &AnswerCost, today: &Spend, rub_per_usd: f64) -> String {
    let u = &cost.usage;
    let price = cost.usd.map_or_else(
        || "цена неизвестна".to_owned(),
        |usd| money(usd, rub_per_usd),
    );
    format!(
        "Токены: вход {} (из кэша {}, в кэш {}), выход {} · {price} · за сегодня {} ({} отв.)",
        u.total_input(),
        u.cache_read,
        u.cache_write,
        u.output,
        money(today.usd, rub_per_usd),
        today.answers
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn usage(input: u64, output: u64, cache_read: u64) -> Usage {
        Usage {
            input,
            output,
            cache_write: 0,
            cache_read,
        }
    }

    #[test]
    fn price_factor_scales_the_cost_and_the_day_total() {
        let now = datetime!(2026-12-12 12:00 +4);
        let mut l = Ledger::in_memory(now).with_price_factor(0.25);
        let cost = l.record(now, "claude-sonnet-5", &usage(1000, 1000, 0));
        assert!((cost.usd.unwrap() - 0.003).abs() < 1e-9);
        assert!((l.today(now).usd - 0.003).abs() < 1e-9);
        // Неизвестная модель так и остаётся без цены.
        assert_eq!(l.record(now, "gpt-9", &usage(1, 1, 0)).usd, None);
    }

    #[test]
    fn catalog_prices_go_without_the_factor() {
        let catalog = jarvis_core::catalog::Catalog::parse(
            "[[model]]\nid = \"deepseek-v4.1-flash\"\nname = \"D\"\nformat = \"openai\"\ninput = 0.015\noutput = 0.06\ncache_read = 0.003\n",
        )
        .unwrap();
        let now = datetime!(2026-12-13 12:00 +4);
        let mut l = Ledger::in_memory(now)
            .with_price_factor(0.25)
            .with_catalog(&catalog);
        // 1 млн входа, 1 млн выхода, 1 млн из кэша — цены каталога как есть.
        let big = Usage {
            input: 1_000_000,
            output: 1_000_000,
            cache_write: 0,
            cache_read: 1_000_000,
        };
        let cost = l.record(now, "deepseek-v4.1-flash", &big);
        assert!((cost.usd.unwrap() - 0.078).abs() < 1e-9, "{:?}", cost.usd);
        // Claude — по-прежнему цена Anthropic × поправка.
        let cost = l.record(now, "claude-sonnet-5", &usage(1000, 1000, 0));
        assert!((cost.usd.unwrap() - 0.003).abs() < 1e-9);
    }

    #[test]
    fn record_counts_today_and_rolls_over_at_midnight() {
        let mut l = Ledger::in_memory(datetime!(2026-12-09 23:59 +3));
        let cost = l.record(
            datetime!(2026-12-09 23:59 +3),
            "claude-sonnet-5",
            &usage(1000, 1000, 0),
        );
        assert!((cost.usd.unwrap() - 0.012).abs() < 1e-9);
        l.record(
            datetime!(2026-12-09 23:59:30 +3),
            "unknown-model",
            &usage(1, 1, 0),
        );
        let today = l.today(datetime!(2026-12-09 23:59:59 +3));
        assert_eq!(today.answers, 2);
        assert_eq!(today.unpriced, 1);
        assert!((today.usd - 0.012).abs() < 1e-9);
        assert_eq!(l.today(datetime!(2026-12-10 0:00 +3)), Spend::default());
    }

    #[test]
    fn file_keeps_lines_and_only_today_is_summed() {
        let dir = std::env::temp_dir().join(format!("jarvis-spend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut l = Ledger::open(&dir, datetime!(2026-12-08 12:00 +3));
        l.record(
            datetime!(2026-12-08 12:00 +3),
            "claude-sonnet-5",
            &usage(10, 10, 0),
        );
        l.record(
            datetime!(2026-12-09 09:05:07 +3),
            "claude-sonnet-5",
            &usage(1_000_000, 0, 0),
        );
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(
            text.contains("\"time\":\"2026-12-09T09:05:07+03:00\""),
            "{text}"
        );
        assert!(!text.contains("вопрос"));
        // Битая строка не мешает.
        std::fs::write(dir.join(FILE_NAME), format!("{text}{{не json 2026-12-09\n")).unwrap();
        let mut again = Ledger::open(&dir, datetime!(2026-12-09 18:00 +3));
        let today = again.today(datetime!(2026-12-09 18:00 +3));
        assert_eq!(today.answers, 1);
        assert!((today.usd - 2.0).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn continuation_after_a_lookup_costs_money_but_is_not_a_new_answer() {
        let dir = std::env::temp_dir().join(format!("jarvis-spend-more-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = datetime!(2026-12-13 12:00 +3);
        let mut l = Ledger::open(&dir, now);
        l.record_round(now, "claude-sonnet-5", &usage(1_000_000, 0, 0), false);
        l.record_round(now, "claude-sonnet-5", &usage(1_000_000, 0, 0), true);
        let today = l.today(now);
        assert_eq!(today.answers, 1);
        assert!((today.usd - 4.0).abs() < 1e-9);
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert_eq!(text.matches("\"more\":true").count(), 1, "{text}");
        // После перезапуска — так же.
        let mut again = Ledger::open(&dir, now);
        assert_eq!(again.today(now).answers, 1);
        assert!((again.today(now).usd - 4.0).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn money_in_dollars_or_rubles() {
        assert_eq!(money(0.0342, 0.0), "$0.034");
        assert_eq!(money(1.5, 0.0), "$1.50");
        assert_eq!(money(0.0342, 95.0), "≈\u{a0}3,25\u{a0}₽");
        assert_eq!(money(1.6, 95.0), "≈\u{a0}152\u{a0}₽");
    }

    #[test]
    fn texts_for_window_and_console() {
        assert_eq!(today_text(&Spend::default(), 0.0, None), None);
        let spend = Spend {
            answers: 3,
            usage: usage(100, 50, 3000),
            usd: 0.0042,
            unpriced: 0,
        };
        assert_eq!(
            today_text(&spend, 0.0, None).as_deref(),
            Some("сегодня\u{a0}$0.004")
        );
        assert_eq!(
            today_text(&spend, 95.0, Some(1.0)).as_deref(),
            Some("сегодня\u{a0}≈\u{a0}0,40\u{a0}₽ из\u{a0}≈\u{a0}95\u{a0}₽")
        );
        let cost = AnswerCost {
            model: "claude-sonnet-5".into(),
            usage: usage(40, 80, 3400),
            usd: Some(0.0016),
        };
        let line = answer_text(&cost, &spend, 0.0);
        assert!(
            line.starts_with("Токены: вход 3440 (из кэша 3400, в кэш 0), выход 80 · $0.002"),
            "{line}"
        );
        assert!(line.ends_with("за сегодня $0.004 (3 отв.)"), "{line}");
    }

    #[test]
    fn limit_is_in_display_money_and_has_levels() {
        assert_eq!(daily_limit_usd(0.0, 95.0), None);
        assert_eq!(daily_limit_usd(-5.0, 0.0), None);
        assert_eq!(daily_limit_usd(2.0, 0.0), Some(2.0));
        assert!((daily_limit_usd(95.0, 95.0).unwrap() - 1.0).abs() < 1e-9);
        let spent = |usd| Spend {
            answers: 1,
            usd,
            ..Spend::default()
        };
        assert_eq!(limit_level(&spent(100.0), None), LimitLevel::Below);
        assert_eq!(limit_level(&spent(0.79), Some(1.0)), LimitLevel::Below);
        assert_eq!(limit_level(&spent(0.8), Some(1.0)), LimitLevel::Near);
        assert_eq!(limit_level(&spent(1.0), Some(1.0)), LimitLevel::Reached);
        assert_eq!(limit_level(&spent(3.0), Some(1.0)), LimitLevel::Reached);
    }
}
