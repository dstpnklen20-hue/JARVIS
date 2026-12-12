//! Сколько токенов ушло на ответ и сколько это стоит по ценам Anthropic.
//!
//! Цены — за миллион токенов в долларах (Anthropic, первая сторона, декабрь
//! 2026). Посредник может брать иначе: это оценка, а не счёт.

/// Токены одного запроса — из `usage` в событиях `message_start` и
/// `message_delta` (в последнем — нарастающим итогом).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    /// Вход без кэша.
    pub input: u64,
    pub output: u64,
    /// Запись в кэш (5 минут).
    pub cache_write: u64,
    /// Чтение из кэша.
    pub cache_read: u64,
}

impl Usage {
    /// Обновляет поля, которые есть в `usage` события.
    pub fn update(&mut self, usage: &serde_json::Value) {
        let set = |field: &mut u64, key: &str| {
            if let Some(n) = usage[key].as_u64() {
                *field = n;
            }
        };
        set(&mut self.input, "input_tokens");
        set(&mut self.output, "output_tokens");
        set(&mut self.cache_write, "cache_creation_input_tokens");
        set(&mut self.cache_read, "cache_read_input_tokens");
    }

    pub fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
    }

    /// Весь вход: без кэша, запись и чтение кэша.
    pub fn total_input(&self) -> u64 {
        self.input + self.cache_write + self.cache_read
    }

    pub fn is_empty(&self) -> bool {
        *self == Usage::default()
    }

    /// Цена в долларах; `None` — модель неизвестна.
    pub fn cost_usd(&self, model: &str) -> Option<f64> {
        price(model).map(|p| self.cost_at(&p))
    }

    /// Цена в долларах по заданным ценам (каталог посредника).
    pub fn cost_at(&self, p: &Price) -> f64 {
        let m = |tokens: u64, per_million: f64| tokens as f64 * per_million / 1_000_000.0;
        m(self.input, p.input)
            + m(self.output, p.output)
            + m(self.cache_write, p.cache_write)
            + m(self.cache_read, p.cache_read)
    }
}

/// Цены за миллион токенов, $.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
}

/// Имя модели в виде Anthropic: `claude-haiku-5-5`. Посредники пишут его
/// по-своему — OpenRouter: `anthropic/claude-haiku-5.5`, `…:batch`,
/// `~anthropic/…`; бывает дата в конце (`claude-haiku-5-5-20261001`).
pub fn canonical_model(model: &str) -> String {
    let mut name = model.trim().trim_start_matches('~').to_ascii_lowercase();
    // Поставщик перед «/» и вариант после «:».
    if let Some((_, rest)) = name.rsplit_once('/') {
        name = rest.to_owned();
    }
    if let Some((base, _)) = name.split_once(':') {
        name = base.to_owned();
    }
    let mut name = name.replace('.', "-");
    // Дата выпуска: «-ГГГГММДД».
    if let Some((base, tail)) = name.rsplit_once('-')
        && tail.len() == 8
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        name = base.to_owned();
    }
    name
}

/// Цены моделей, которые может вызвать Джарвис (основная и запасные).
/// Запись в кэш на 5 минут — 1,25 цены входа. Имя — любое, которое понимает
/// [`canonical_model`].
pub fn price(model: &str) -> Option<Price> {
    let (input, output, cache_read) = match canonical_model(model).as_str() {
        "claude-sonnet-5-5" => (2.0, 10.0, 0.10),
        "claude-sonnet-5" => (2.0, 10.0, 0.20),
        "claude-opus-5-5" => (4.0, 20.0, 0.20),
        "claude-opus-5" | "claude-opus-4-8" => (5.0, 25.0, 0.50),
        "claude-haiku-5-5" => (0.10, 0.50, 0.01),
        _ => return None,
    };
    Some(Price {
        input,
        output,
        cache_write: input * 1.25,
        cache_read,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn update_takes_only_present_fields() {
        let mut u = Usage::default();
        u.update(&json!({
            "input_tokens": 12, "output_tokens": 1,
            "cache_creation_input_tokens": 3000, "cache_read_input_tokens": 0
        }));
        // message_delta: только выход, нарастающим итогом.
        u.update(&json!({ "output_tokens": 40 }));
        assert_eq!(
            u,
            Usage {
                input: 12,
                output: 40,
                cache_write: 3000,
                cache_read: 0
            }
        );
        assert_eq!(u.total_input(), 3012);
    }

    #[test]
    fn cost_counts_every_kind_of_token() {
        let u = Usage {
            input: 1_000_000,
            output: 1_000_000,
            cache_write: 1_000_000,
            cache_read: 1_000_000,
        };
        let cost = u.cost_usd("claude-sonnet-5").unwrap();
        assert!((cost - (2.0 + 10.0 + 2.5 + 0.2)).abs() < 1e-9, "{cost}");
        let cost = u.cost_usd("claude-sonnet-5-5").unwrap();
        assert!((cost - (2.0 + 10.0 + 2.5 + 0.1)).abs() < 1e-9, "{cost}");
        assert_eq!(u.cost_usd("gpt-9"), None);
    }

    #[test]
    fn intermediary_model_names_are_priced() {
        for name in [
            "claude-haiku-5-5",
            "anthropic/claude-haiku-5.5",
            "anthropic/claude-haiku-5.5:batch",
            "~anthropic/claude-haiku-5.5",
            "Anthropic/Claude-Haiku-5.5",
            "claude-haiku-5-5-20261001",
            " claude-haiku-5-5 ",
        ] {
            assert_eq!(canonical_model(name), "claude-haiku-5-5", "{name}");
            assert_eq!(price(name), price("claude-haiku-5-5"), "{name}");
        }
        assert_eq!(
            canonical_model("anthropic/claude-opus-4.8"),
            "claude-opus-4-8"
        );
        assert!(price("anthropic/claude-sonnet-5.5").is_some());
        // Псевдоним «последняя» — неизвестно, какая модель: цены нет.
        assert_eq!(price("~anthropic/claude-haiku-latest"), None);
        assert_eq!(price("openai/gpt-9"), None);
    }

    #[test]
    fn typical_voice_answer_costs_a_fraction_of_a_cent() {
        // Подсказка из кэша, короткий вопрос, ответ в пару предложений.
        let u = Usage {
            input: 60,
            output: 80,
            cache_write: 0,
            cache_read: 3500,
        };
        let cost = u.cost_usd("claude-sonnet-5").unwrap();
        assert!(cost < 0.002, "{cost}");
    }
}
