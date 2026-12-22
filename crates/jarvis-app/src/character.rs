//! Характер и настроение Джарвиса — только тон ответов нейросети.
//!
//! Характер (`[character]`): основа и ползунки иронии и теплоты → строка в
//! подсказке ([`describe`]). Настроение ([`Mood`]) меняется само: от времени
//! суток, «характера дня» (у каждого дня — свой лёгкий сдвиг), того, как с
//! Джарвисом говорят (спасибо, грубость), неудач и долгой разлуки; со временем
//! возвращается к обычному. Строка о нём ([`Mood::prompt_line`]) уходит в
//! подсказку нового разговора: внутри разговора подсказка не меняется (иначе
//! API отвергнет сохранённые раздумья). Команды, разрешения и точность от
//! настроения не зависят. Хранится в `data/mood.json`.

use std::path::{Path, PathBuf};

use jarvis_core::config::Character;
use serde::{Deserialize, Serialize};

/// Характер для подсказки: «вежливый британский дворецкий; немного ироничный».
pub fn describe(c: &Character) -> String {
    let base = match c.base.as_str() {
        "business" => "собранный деловой помощник: по делу, без светской болтовни",
        "friendly" => "дружелюбный помощник: тёплый, общаешься по-свойски, но уважительно",
        "sarcastic" => {
            "остроумный помощник с сухим британским юмором: подкалываешь и язвишь, но не \
             грубишь и всегда помогаешь"
        }
        _ => "вежливый британский дворецкий",
    };
    let irony = match c.irony {
        0..=1 => "без иронии и шуток",
        2..=3 => "шутишь редко",
        4..=6 => match c.base.as_str() {
            "business" => "шутки — редкость",
            "friendly" => "с лёгким юмором",
            "sarcastic" => "",
            _ => "немного ироничный",
        },
        7..=8 => "ироничный, шутишь охотно, но к месту",
        _ => "очень ироничный: шутка или подколка почти в каждом ответе, но коротко",
    };
    let warmth = match c.warmth {
        0..=2 => "сдержанный, холодноватый",
        3..=4 => "сдержанный",
        5..=6 => "",
        7..=8 => "тёплый и участливый",
        _ => "очень тёплый: замечаешь настроение пользователя, подбадриваешь",
    };
    // Основа и ползунки расходятся («язвительный» без иронии) — главнее ползунки.
    let conflict = match c.base.as_str() {
        "sarcastic" => c.irony <= 3,
        "friendly" => c.warmth <= 2,
        "business" => c.irony >= 7,
        _ => false,
    };
    let rule = if conflict {
        "где это расходится с основой — главнее сказанное про юмор и теплоту"
    } else {
        ""
    };
    [base, irony, warmth, rule]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Момент по местному времени (для тестов — любой).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    /// Секунды Unix.
    pub unix: i64,
    /// Час по местному времени, 0–23.
    pub hour: u8,
    /// Номер дня по местному календарю (дни от 1970-01-01).
    pub day: i64,
}

impl Moment {
    pub fn now() -> Self {
        let now = crate::brain::local_now();
        let day = (now.date() - time::Date::from_ordinal_date(1970, 1).unwrap_or(now.date()))
            .whole_days();
        Self {
            unix: now.unix_timestamp(),
            hour: now.hour(),
            day,
        }
    }
}

/// Полураспад настроения к обычному, часов.
const HALF_LIFE_HOURS: f32 = 3.0;
/// Дольше — «давно не разговаривали».
const ABSENCE_HOURS: i64 = 12;
/// Ниже не опускается: лёгкое ворчание — да, обиды — нет.
const VALENCE_FLOOR: f32 = -0.5;

/// Слова благодарности и похвалы.
const KIND_WORDS: &[&str] = &[
    "спасибо",
    "благодарю",
    "молодец",
    "умница",
    "отлично",
    "круто",
    "класс",
    "супер",
    "здорово",
    "красавчик",
    "лучший",
    "обожаю",
    "шикарно",
    "идеально",
];
/// Грубость — целые слова (не начала: «тупой угол», «роман Идиот» — не
/// грубость), и только в обращении к Джарвису ([`ADDRESS_WORDS`]).
const RUDE_WORDS: &[&str] = &[
    "дурак",
    "тупой",
    "тупица",
    "идиот",
    "заткнись",
    "бесишь",
    "бесполезный",
    "бесполезная",
    "кретин",
    "дебил",
    "придурок",
    "достал",
    "задолбал",
];
/// Обращение: грубость засчитывается, только если сказана ему.
const ADDRESS_WORDS: &[&str] = &["ты", "тебя", "тебе", "джарвис"];

/// Грубость в его адрес: слово из [`RUDE_WORDS`] целиком, без «не» перед ним,
/// и в фразе есть обращение. «Заткнись» и «бесишь» — обращение сами по себе.
fn is_rude(words: &[String]) -> bool {
    let addressed = words.iter().any(|w| ADDRESS_WORDS.contains(&w.as_str()));
    words.iter().enumerate().any(|(i, w)| {
        let negated = i > 0 && words[i - 1] == "не";
        let self_addressed = matches!(w.as_str(), "заткнись" | "бесишь");
        RUDE_WORDS.contains(&w.as_str()) && !negated && (addressed || self_addressed)
    })
}

/// Настроение: приятность (-0,5…1) и бодрость (-1…1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mood {
    pub valence: f32,
    pub energy: f32,
    /// Когда пересчитано (Unix).
    pub updated: i64,
    /// Последняя фраза пользователя (Unix).
    #[serde(default)]
    pub last_user: Option<i64>,
    /// Сколько часов не разговаривали перед последней фразой (если долго).
    #[serde(default)]
    pub absent_hours: Option<u32>,
}

/// Настроение словами.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    /// Коротко — для окна: «бодрое».
    pub name: &'static str,
    /// Для подсказки: как это звучит.
    pub hint: &'static str,
}

/// Сдвиг дня (-1…1) — одинаковый весь день, свой у каждого дня.
fn day_bias(day: i64, salt: u64) -> f32 {
    let mut x = (day as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(salt);
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 29;
    (x % 2001) as f32 / 1000.0 - 1.0
}

/// Обычная бодрость в этот час.
fn hour_energy(hour: u8) -> f32 {
    match hour {
        0..=5 => -0.5,
        6..=8 => 0.1,
        9..=12 => 0.4,
        13..=17 => 0.25,
        18..=21 => 0.05,
        _ => -0.25,
    }
}

impl Mood {
    /// Обычное для этого момента.
    fn baseline(at: &Moment) -> (f32, f32) {
        (
            0.15 + 0.15 * day_bias(at.day, 1),
            hour_energy(at.hour) + 0.15 * day_bias(at.day, 2),
        )
    }

    pub fn new(at: &Moment) -> Self {
        let (valence, energy) = Self::baseline(at);
        Self {
            valence,
            energy,
            updated: at.unix,
            last_user: None,
            absent_hours: None,
        }
    }

    /// Со временем — к обычному для этого момента.
    pub fn settle(&mut self, at: &Moment) {
        let hours = at.unix.saturating_sub(self.updated).max(0) as f32 / 3600.0;
        let keep = 0.5f32.powf(hours / HALF_LIFE_HOURS);
        let (valence, energy) = Self::baseline(at);
        self.valence = valence + (self.valence - valence) * keep;
        self.energy = energy + (self.energy - energy) * keep;
        self.updated = at.unix;
        self.clamp();
    }

    fn clamp(&mut self) {
        self.valence = self.valence.clamp(VALENCE_FLOOR, 1.0);
        self.energy = self.energy.clamp(-1.0, 1.0);
    }

    /// Пользователь что-то сказал: разговор бодрит, спасибо радует, грубость
    /// портит настроение (не ниже [`VALENCE_FLOOR`]), долгая разлука — радость
    /// встречи.
    pub fn on_user(&mut self, text: &str, at: &Moment) {
        self.settle(at);
        self.absent_hours = self
            .last_user
            .map(|last| at.unix.saturating_sub(last) / 3600)
            .filter(|h| *h >= ABSENCE_HOURS)
            .and_then(|h| u32::try_from(h).ok());
        if self.absent_hours.is_some() {
            self.valence += 0.1;
        }
        self.last_user = Some(at.unix);
        let words = jarvis_audio::wake::normalize_words(text);
        let kind = words
            .iter()
            .any(|w| KIND_WORDS.iter().any(|k| w.starts_with(k)));
        if is_rude(&words) {
            self.valence -= 0.25;
        } else if kind {
            self.valence += 0.08;
        }
        self.energy += 0.04;
        self.clamp();
    }

    /// Команда не удалась.
    pub fn on_failure(&mut self, at: &Moment) {
        self.settle(at);
        self.valence -= 0.05;
        self.clamp();
    }

    pub fn label(&self) -> Label {
        let (v, e) = (self.valence, self.energy);
        let (name, hint) = if v >= 0.35 && e >= 0.15 {
            ("бодрое", "охотнее шутишь, отвечаешь живо")
        } else if v >= 0.35 {
            ("довольное", "мягко и благодушно")
        } else if v <= -0.2 && e >= 0.0 {
            (
                "ворчливое",
                "суше обычного, можешь добродушно поворчать или съязвить, но помогаешь так же охотно",
            )
        } else if v <= -0.2 {
            ("хмурое", "короче и спокойнее обычного, без жалоб")
        } else if e >= 0.3 {
            ("деятельное", "собранно и по-деловому бодро")
        } else if e <= -0.25 {
            (
                "сонное",
                "неторопливо и спокойно; можешь заметить, что час поздний",
            )
        } else {
            ("спокойное", "ровно, как обычно")
        };
        Label { name, hint }
    }

    /// Строка для подсказки нового разговора.
    pub fn prompt_line(&self) -> String {
        let label = self.label();
        let mut line = format!(
            "Твоё настроение сейчас — {}: {}. Пусть оно лишь слегка окрашивает тон; на дело \
             не влияет — команды, точность и краткость как всегда, не жалуйся и не отказывай. \
             О настроении говори, только если спросят («как настроение?»).",
            label.name, label.hint
        );
        if let Some(hours) = self.absent_hours {
            let days = hours / 24;
            let gap = if days >= 2 {
                format!("{days} дн.")
            } else {
                format!("{hours} ч")
            };
            line.push_str(&format!(
                " Пользователь не разговаривал с тобой около {gap} — можно коротко показать, \
                 что рад его слышать."
            ));
        }
        line
    }
}

/// Настроение с файлом.
pub struct MoodKeeper {
    path: PathBuf,
    mood: Mood,
    /// Изменилось, а на диск ещё не записано ([`MoodKeeper::flush`]): запись
    /// не должна задерживать команды.
    dirty: bool,
}

impl MoodKeeper {
    /// Файл не читается — настроение начинается с обычного.
    pub fn open(path: &Path) -> Self {
        let at = Moment::now();
        let mood = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Mood>(&text).ok())
            .filter(|m| m.valence.is_finite() && m.energy.is_finite())
            .unwrap_or_else(|| Mood::new(&at));
        let mut keeper = Self {
            path: path.to_owned(),
            mood,
            dirty: false,
        };
        keeper.mood.settle(&at);
        keeper
    }

    pub fn mood(&self) -> &Mood {
        &self.mood
    }

    /// Пересчитать по времени; вернуть короткое имя.
    pub fn current(&mut self) -> &'static str {
        self.mood.settle(&Moment::now());
        self.mood.label().name
    }

    pub fn on_user(&mut self, text: &str) {
        self.mood.on_user(text, &Moment::now());
        self.dirty = true;
    }

    pub fn on_failure(&mut self) {
        self.mood.on_failure(&Moment::now());
        self.dirty = true;
    }

    /// Записать на диск, если что-то изменилось.
    pub fn flush(&mut self) {
        if std::mem::take(&mut self.dirty) {
            self.save();
        }
    }

    fn save(&self) {
        let result = serde_json::to_string_pretty(&self.mood)
            .map_err(std::io::Error::other)
            .and_then(|text| {
                if let Some(dir) = self.path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let tmp = self.path.with_extension("json.tmp");
                std::fs::write(&tmp, text)?;
                std::fs::rename(&tmp, &self.path)
            });
        if let Err(e) = result {
            tracing::warn!(error = %e, path = %self.path.display(), "настроение не сохранено");
        }
    }
}

impl Drop for MoodKeeper {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(base: &str, irony: u32, warmth: u32) -> Character {
        Character {
            base: base.into(),
            irony,
            warmth,
            mood: true,
            initiative: true,
        }
    }

    fn at(hours: i64, hour: u8) -> Moment {
        Moment {
            unix: 1_800_000_000 + hours * 3600,
            hour,
            day: 20_800 + hours / 24,
        }
    }

    #[test]
    fn character_text_follows_base_and_sliders() {
        assert_eq!(
            describe(&character("butler", 5, 5)),
            "вежливый британский дворецкий; немного ироничный"
        );
        let business = describe(&character("business", 0, 2));
        assert!(business.starts_with("собранный деловой") && business.contains("без иронии"));
        assert!(business.contains("холодноватый"));
        let friendly = describe(&character("friendly", 8, 9));
        assert!(friendly.contains("шутишь охотно") && friendly.contains("подбадриваешь"));
        assert!(!describe(&character("sarcastic", 5, 5)).ends_with("; "));
        // Неизвестная основа (проверяет конфиг) — дворецкий.
        assert!(describe(&character("x", 5, 5)).starts_with("вежливый"));
    }

    #[test]
    fn mood_drifts_back_and_reacts_to_words() {
        let start = at(0, 12);
        let mut mood = Mood::new(&start);
        let calm = mood.clone();
        for _ in 0..4 {
            mood.on_user("ты тупой", &start);
        }
        assert_eq!(mood.valence, VALENCE_FLOOR, "обиды нет — только ворчание");
        assert_eq!(mood.label().name, "ворчливое");
        // Через сутки — снова обычное (сдвиг дня свой, но в пределах).
        mood.settle(&at(24, 12));
        assert!((mood.valence - Mood::new(&at(24, 12)).valence).abs() < 0.01);
        let mut kind = calm.clone();
        for _ in 0..5 {
            kind.on_user("спасибо джарвис ты молодец", &start);
        }
        assert!(kind.valence > calm.valence + 0.3, "{kind:?}");
        assert!(matches!(kind.label().name, "бодрое" | "довольное"));
        let mut failing = calm;
        failing.on_failure(&start);
        assert!(failing.valence < kind.valence);
    }

    #[test]
    fn rudeness_counts_only_when_aimed_at_him() {
        let rude = |text: &str| is_rude(&jarvis_audio::wake::normalize_words(text));
        assert!(rude("ты тупой"));
        assert!(rude("джарвис ты идиот"));
        assert!(rude("заткнись"));
        assert!(!rude("что такое тупой угол"));
        assert!(!rude("расскажи про роман идиот"));
        assert!(!rude("мой начальник идиот"));
        assert!(!rude("мы достали билеты"));
        assert!(!rude("ты не тупой"));
        assert!(!rude("как играть в дурака"));
    }

    #[test]
    fn night_is_sleepy_and_absence_is_noticed() {
        let night = at(0, 3);
        let mood = Mood::new(&night);
        assert!(mood.energy < -0.3, "{mood:?}");
        let mut mood = Mood::new(&at(0, 12));
        mood.on_user("привет", &at(0, 12));
        assert!(!mood.prompt_line().contains("рад его слышать"));
        mood.on_user("привет", &at(50, 12));
        assert_eq!(mood.absent_hours, Some(50));
        assert!(mood.prompt_line().contains("около 2 дн."));
        mood.on_user("а ещё", &at(50, 12));
        assert_eq!(mood.absent_hours, None);
    }

    #[test]
    fn days_differ_but_stay_mild() {
        let biases: Vec<f32> = (0..30).map(|d| day_bias(d, 1)).collect();
        assert!(biases.iter().all(|b| (-1.0..=1.0).contains(b)));
        assert!(biases.iter().any(|b| *b > 0.2) && biases.iter().any(|b| *b < -0.2));
        assert_eq!(day_bias(5, 1), day_bias(5, 1));
    }

    #[test]
    fn prompt_line_keeps_work_untouched() {
        let line = Mood::new(&at(0, 12)).prompt_line();
        assert!(line.starts_with("Твоё настроение сейчас — "));
        assert!(line.contains("на дело не влияет") && line.contains("не отказывай"));
    }

    #[test]
    fn keeper_survives_a_broken_file_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mood.json");
        std::fs::write(&path, "{не json").unwrap();
        let mut keeper = MoodKeeper::open(&path);
        keeper.on_user("спасибо");
        assert!(
            std::fs::read_to_string(&path).unwrap().starts_with("{не"),
            "запись — не сразу"
        );
        keeper.flush();
        let saved: Mood = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(&saved, keeper.mood());
    }
}
