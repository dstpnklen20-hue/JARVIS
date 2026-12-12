//! Каталог моделей посредника (`config/models.toml`): в каком формате с
//! моделью говорить и сколько она стоит.
//!
//! - Модели Claude каталогу не нужны: формат Anthropic, цены Anthropic
//!   (с поправкой `[llm] price_factor`). Модель, которой нет в каталоге,
//!   считается моделью формата Anthropic — так работают старые настройки
//!   (`anthropic/claude-sonnet-5.5` у OpenRouter).
//! - Остальные (DeepSeek, GPT, Gemini…) — формат OpenAI Chat Completions;
//!   цена — из каталога, в долларах за миллион токенов, как у посредника.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Где лежит каталог (от корня проекта).
pub const CATALOG_FILE: &str = "config/models.toml";

/// Как говорить с моделью.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// Anthropic Messages (`/v1/messages`) — модели Claude.
    Anthropic,
    /// OpenAI Chat Completions (`/chat/completions`) — все остальные.
    Openai,
}

/// Модель в каталоге.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    /// Id модели у посредника: `deepseek-v4.1-flash`.
    pub id: String,
    /// Имя для людей: «DeepSeek V4.1 Flash».
    pub name: String,
    pub format: Format,
    /// Цена входа, $ за миллион токенов.
    pub input: f64,
    /// Цена выхода, $ за миллион токенов.
    pub output: f64,
    /// Цена чтения из кэша, $ за миллион токенов (0 — посредник не указал).
    #[serde(default)]
    pub cache_read: f64,
    /// Короткая подпись: для чего хороша модель.
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    #[serde(default, rename = "model")]
    pub models: Vec<ModelEntry>,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("не удалось прочитать {}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("ошибка в {}", path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{}: {problem}", path.display())]
    Invalid { path: PathBuf, problem: String },
}

impl Catalog {
    /// Читает каталог из корня проекта. Нет файла — пустой каталог.
    pub fn load(root: &Path) -> Result<Self, CatalogError> {
        let path = root.join(CATALOG_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| match e {
                ParseError::Toml(source) => CatalogError::Parse { path, source },
                ParseError::Invalid(problem) => CatalogError::Invalid { path, problem },
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(CatalogError::Read { path, source }),
        }
    }

    /// Разбирает и проверяет текст каталога.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let catalog: Catalog = toml::from_str(text).map_err(ParseError::Toml)?;
        let mut seen = HashSet::new();
        for m in &catalog.models {
            if m.id.trim().is_empty() || m.id.contains(char::is_whitespace) {
                return Err(ParseError::Invalid(format!(
                    "«{}» — id модели без пробелов",
                    m.id
                )));
            }
            if !seen.insert(m.id.as_str()) {
                return Err(ParseError::Invalid(format!("модель {} — дважды", m.id)));
            }
            let prices = [m.input, m.output, m.cache_read];
            if prices.iter().any(|p| !p.is_finite() || *p < 0.0) {
                return Err(ParseError::Invalid(format!(
                    "модель {}: цена — число не меньше нуля",
                    m.id
                )));
            }
        }
        Ok(catalog)
    }

    pub fn get(&self, id: &str) -> Option<&ModelEntry> {
        let id = id.trim();
        self.models.iter().find(|m| m.id == id)
    }

    /// Формат модели: из каталога, иначе — Anthropic.
    pub fn format_of(&self, id: &str) -> Format {
        self.get(id).map_or(Format::Anthropic, |m| m.format)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("ошибка разбора")]
    Toml(#[source] toml::de::Error),
    #[error("{0}")]
    Invalid(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"
[[model]]
id = "deepseek-v4.1-flash"
name = "DeepSeek V4.1 Flash"
format = "openai"
input = 0.015
output = 0.06
cache_read = 0.003
note = "дёшево"

[[model]]
id = "claude-sonnet-5-5"
name = "Claude Sonnet 5.5"
format = "anthropic"
input = 0.526
output = 2.63
"#;

    #[test]
    fn valid_catalog_is_read() {
        let c = Catalog::parse(TEXT).unwrap();
        assert_eq!(c.models.len(), 2);
        assert_eq!(c.format_of("deepseek-v4.1-flash"), Format::Openai);
        assert_eq!(c.format_of(" claude-sonnet-5-5 "), Format::Anthropic);
        // Нет в каталоге — Anthropic, как раньше.
        assert_eq!(c.format_of("anthropic/claude-haiku-5.5"), Format::Anthropic);
        assert_eq!(c.get("deepseek-v4.1-flash").unwrap().cache_read, 0.003);
        assert_eq!(c.get("claude-sonnet-5-5").unwrap().cache_read, 0.0);
    }

    #[test]
    fn broken_catalogs_are_rejected() {
        let dup = format!(
            "{TEXT}\n[[model]]\nid = \"deepseek-v4.1-flash\"\nname = \"x\"\nformat = \"openai\"\ninput = 1\noutput = 1\n"
        );
        assert!(matches!(Catalog::parse(&dup), Err(ParseError::Invalid(_))));
        let unknown_field = "[[model]]\nid = \"a\"\nname = \"a\"\nformat = \"openai\"\ninput = 1\noutput = 1\nprice = 3\n";
        assert!(matches!(
            Catalog::parse(unknown_field),
            Err(ParseError::Toml(_))
        ));
        let bad_format =
            "[[model]]\nid = \"a\"\nname = \"a\"\nformat = \"grpc\"\ninput = 1\noutput = 1\n";
        assert!(Catalog::parse(bad_format).is_err());
        let negative =
            "[[model]]\nid = \"a\"\nname = \"a\"\nformat = \"openai\"\ninput = -1\noutput = 1\n";
        assert!(matches!(
            Catalog::parse(negative),
            Err(ParseError::Invalid(_))
        ));
        let spaces =
            "[[model]]\nid = \"a b\"\nname = \"a\"\nformat = \"openai\"\ninput = 1\noutput = 1\n";
        assert!(matches!(
            Catalog::parse(spaces),
            Err(ParseError::Invalid(_))
        ));
        assert_eq!(Catalog::parse("").unwrap(), Catalog::default());
    }

    #[test]
    fn project_catalog_is_valid() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let c = Catalog::load(&root).unwrap();
        assert!(c.models.len() >= 10, "{}", c.models.len());
        assert_eq!(c.format_of("deepseek-v4.1-flash"), Format::Openai);
    }
}
