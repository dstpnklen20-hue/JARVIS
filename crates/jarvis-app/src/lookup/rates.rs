//! Официальные курсы валют ЦБ РФ (`XML_daily.asp`, кодировка windows-1251):
//! таблица запоминается на полчаса — ЦБ меняет её раз в день.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use jarvis_core::slots::SlotValues;
use jarvis_llm::ToolCall;
use serde_json::{Value, json};

use super::{Endpoints, LookupError, Problem, RATES_TOOL, get, url_with};

/// Сколько держать таблицу курсов.
const FRESH_FOR: Duration = Duration::from_secs(30 * 60);
/// Больше валют за раз не спрашивают.
const MAX_CURRENCIES: usize = 10;
/// Если валюты не названы.
const DEFAULT_CURRENCIES: [&str; 3] = ["USD", "EUR", "CNY"];

pub fn definition() -> Value {
    json!({
        "name": RATES_TOOL,
        "description": "Официальные курсы валют ЦБ РФ к рублю (на дату, которую установил ЦБ). \
            Вызывай, когда спрашивают курс доллара, евро, юаня и других валют или просят \
            пересчитать валюту в рубли (пересчёт делай сам по курсу). currencies — коды \
            ISO 4217: USD, EUR, CNY, GBP, JPY, KZT, TRY…; не указаны — доллар, евро и юань. \
            Курс ЦБ — официальный, в банках и обменниках он другой.",
        "input_schema": {
            "type": "object",
            "properties": {
                "currencies": {
                    "type": "array",
                    "items": {"type": "string", "description": "код из трёх латинских букв"},
                    "maxItems": MAX_CURRENCIES
                }
            }
        },
        "eager_input_streaming": true
    })
}

/// Курс одной валюты: `nominal` единиц стоят `value` рублей.
#[derive(Debug, Clone, PartialEq)]
pub struct Rate {
    pub code: String,
    pub nominal: u32,
    pub name: String,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RateTable {
    /// Дата курса, как её пишет ЦБ: `12.12.2026`.
    pub date: String,
    pub rates: Vec<Rate>,
}

#[derive(Default)]
pub struct Rates {
    cached: Mutex<Option<(Instant, RateTable)>>,
}

/// Коды валют из вызова (заглавными, без повторов); не названы — основные.
fn currencies(call: &ToolCall) -> Result<Vec<String>, String> {
    let list = match call.input.as_ref().map(|i| &i["currencies"]) {
        None | Some(Value::Null) => return Ok(DEFAULT_CURRENCIES.map(String::from).to_vec()),
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().ok_or("коды валют должны быть строками"))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("currencies должен быть списком кодов".into()),
    };
    if list.len() > MAX_CURRENCIES {
        return Err(format!("не больше {MAX_CURRENCIES} валют за раз"));
    }
    let mut codes = Vec::new();
    for raw in list {
        let code = raw.trim().to_ascii_uppercase();
        if code.len() != 3 || !code.chars().all(|c| c.is_ascii_uppercase()) {
            return Err(format!(
                "«{}» — не код валюты из трёх латинских букв",
                raw.trim()
            ));
        }
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    if codes.is_empty() {
        return Ok(DEFAULT_CURRENCIES.map(String::from).to_vec());
    }
    Ok(codes)
}

/// Параметры для журнала (неразборчивые — пусто).
pub fn args(call: &ToolCall) -> SlotValues {
    match currencies(call) {
        Ok(codes) => SlotValues::from([("currencies".to_owned(), codes.join(","))]),
        Err(_) => SlotValues::new(),
    }
}

pub fn describe(call: &ToolCall) -> String {
    match currencies(call) {
        Ok(codes) => format!("курс ЦБ: {}", codes.join(", ")),
        Err(_) => "курс ЦБ".into(),
    }
}

impl Rates {
    pub(crate) fn run(
        &self,
        http: &reqwest::blocking::Client,
        endpoints: &Endpoints,
        call: &ToolCall,
    ) -> (Result<String, Problem>, SlotValues) {
        let codes = match currencies(call) {
            Ok(codes) => codes,
            Err(why) => return (Err(Problem::Input(why)), SlotValues::new()),
        };
        let args = SlotValues::from([("currencies".to_owned(), codes.join(","))]);
        let result = self
            .fresh(http, endpoints)
            .map(|table| format(&table, &codes))
            .map_err(Problem::from);
        (result, args)
    }

    /// Таблица курсов: запомненная, если свежая, иначе — с сайта ЦБ.
    pub fn fresh(
        &self,
        http: &reqwest::blocking::Client,
        endpoints: &Endpoints,
    ) -> Result<RateTable, LookupError> {
        if let Ok(cached) = self.cached.lock()
            && let Some((at, table)) = cached.as_ref()
            && at.elapsed() < FRESH_FOR
        {
            return Ok(table.clone());
        }
        let table = parse(&get(http, url_with(&endpoints.rates, &[])?)?)?;
        if let Ok(mut cached) = self.cached.lock() {
            *cached = Some((Instant::now(), table.clone()));
        }
        Ok(table)
    }
}

/// windows-1251 → строка (буквы кириллицы, «Ё», «№»; прочее не из ASCII — «?»).
pub fn cp1251(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x00..=0x7F => char::from(b),
            0xC0..=0xFF => char::from_u32(0x0410 + u32::from(b - 0xC0)).unwrap_or('?'),
            0xA8 => 'Ё',
            0xB8 => 'ё',
            0xB9 => '№',
            0xA0 => ' ',
            _ => '?',
        })
        .collect()
}

/// Текст между `<tag>` и `</tag>` (первое вхождение).
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = xml.find(&open)? + open.len();
    let len = xml[start..].find(&close)?;
    Some(xml[start..start + len].trim())
}

/// Ответ ЦБ → таблица курсов.
pub fn parse(body: &[u8]) -> Result<RateTable, LookupError> {
    let xml = cp1251(body);
    let protocol = |what: &str| LookupError::Protocol { what: what.into() };
    let head_start = xml
        .find("<ValCurs")
        .ok_or_else(|| protocol("нет ValCurs"))?;
    let head = &xml[head_start..];
    let head = &head[..head.find('>').ok_or_else(|| protocol("оборван ValCurs"))?];
    let date = head
        .split("Date=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .filter(|d| d.len() <= 10 && d.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .ok_or_else(|| protocol("нет даты курса"))?
        .to_owned();
    let rates: Vec<Rate> = xml
        .split("<Valute")
        .skip(1)
        .filter_map(|item| {
            let item = &item[..item.find("</Valute>")?];
            let code = tag(item, "CharCode")?;
            let value: f64 = tag(item, "Value")?.replace(',', ".").parse().ok()?;
            let nominal: u32 = tag(item, "Nominal")?.parse().ok()?;
            let ok_code = code.len() == 3 && code.chars().all(|c| c.is_ascii_uppercase());
            (ok_code && nominal > 0 && value > 0.0).then(|| Rate {
                code: code.to_owned(),
                nominal,
                name: tag(item, "Name")
                    .unwrap_or(code)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(60)
                    .collect(),
                value,
            })
        })
        .collect();
    if rates.is_empty() {
        return Err(protocol("в ответе нет курсов"));
    }
    Ok(RateTable { date, rates })
}

/// «80,1234».
fn rubles(value: f64) -> String {
    format!("{value:.4}").replace('.', ",")
}

/// Текст справки для модели.
pub fn format(table: &RateTable, codes: &[String]) -> String {
    let mut text = format!(
        "Официальные курсы ЦБ РФ на {} (рублей за указанное число единиц):",
        table.date
    );
    for code in codes {
        match table.rates.iter().find(|r| &r.code == code) {
            Some(r) => {
                text.push_str(&format!(
                    "\n{} {} ({}) = {} руб.",
                    r.nominal,
                    r.name,
                    r.code,
                    rubles(r.value)
                ));
                if r.nominal > 1 {
                    text.push_str(&format!(
                        " (за одну единицу — {} руб.)",
                        rubles(r.value / f64::from(r.nominal))
                    ));
                }
            }
            None => text.push_str(&format!("\n{code}: ЦБ курс этой валюты не устанавливает.")),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup::test_server::serve;
    use crate::lookup::{Lookups, WebLookups};

    /// Как отдаёт ЦБ: windows-1251.
    fn sample() -> Vec<u8> {
        let xml = "<?xml version=\"1.0\" encoding=\"windows-1251\"?><ValCurs Date=\"12.12.2026\" name=\"Foreign Currency Market\">\
            <Valute ID=\"R01235\"><NumCode>840</NumCode><CharCode>USD</CharCode><Nominal>1</Nominal><Name>Доллар США</Name><Value>80,1234</Value><VunitRate>80,1234</VunitRate></Valute>\
            <Valute ID=\"R01239\"><NumCode>978</NumCode><CharCode>EUR</CharCode><Nominal>1</Nominal><Name>Евро</Name><Value>93,5</Value><VunitRate>93,5</VunitRate></Valute>\
            <Valute ID=\"R01335\"><NumCode>398</NumCode><CharCode>KZT</CharCode><Nominal>100</Nominal><Name>Казахстанских тенге</Name><Value>15,8000</Value><VunitRate>0,158</VunitRate></Valute>\
            <Valute ID=\"R0bad\"><CharCode>XX1</CharCode><Nominal>1</Nominal><Name>Битая</Name><Value>1,0</Value></Valute>\
            </ValCurs>";
        xml.chars()
            .map(|c| match c {
                'А'..='я' => (c as u32 - 0x0410 + 0xC0) as u8,
                'Ё' => 0xA8,
                'ё' => 0xB8,
                c => c as u8,
            })
            .collect()
    }

    fn call(input: Value) -> ToolCall {
        ToolCall {
            id: "r1".into(),
            name: RATES_TOOL.into(),
            input: Some(input),
        }
    }

    #[test]
    fn cbr_xml_is_parsed_from_windows_1251() {
        let table = parse(&sample()).unwrap();
        assert_eq!(table.date, "12.12.2026");
        assert_eq!(table.rates.len(), 3, "битая строка пропущена");
        assert_eq!(table.rates[0].name, "Доллар США");
        assert_eq!(table.rates[1].value, 93.5);
        assert_eq!(table.rates[2].nominal, 100);
        assert!(parse(b"<html>blocked</html>").is_err());
        assert!(parse(b"<ValCurs Date=\"12.12.2026\"></ValCurs>").is_err());
        assert_eq!(cp1251(&[0xC0, 0xFF, 0xA8, 0xB8, b'a']), "АяЁёa");
    }

    #[test]
    fn text_lists_asked_currencies_and_unknown_ones() {
        let table = parse(&sample()).unwrap();
        let text = format(&table, &["USD".into(), "KZT".into(), "BTC".into()]);
        assert!(text.contains("на 12.12.2026"), "{text}");
        assert!(text.contains("1 Доллар США (USD) = 80,1234 руб."), "{text}");
        assert!(
            text.contains(
                "100 Казахстанских тенге (KZT) = 15,8000 руб. (за одну единицу — 0,1580 руб.)"
            ),
            "{text}"
        );
        assert!(
            text.contains("BTC: ЦБ курс этой валюты не устанавливает."),
            "{text}"
        );
        assert!(!text.contains("EUR"), "не спрашивали: {text}");
    }

    #[test]
    fn currencies_are_checked() {
        assert_eq!(currencies(&call(json!({}))).unwrap(), ["USD", "EUR", "CNY"]);
        assert_eq!(
            currencies(&call(json!({"currencies": ["usd", " EUR ", "USD"]}))).unwrap(),
            ["USD", "EUR"]
        );
        assert_eq!(
            currencies(&call(json!({"currencies": "gbp"}))).unwrap(),
            ["GBP"]
        );
        assert!(currencies(&call(json!({"currencies": ["доллар"]}))).is_err());
        assert!(currencies(&call(json!({"currencies": [1]}))).is_err());
        let many: Vec<String> = (0..11)
            .map(|i| format!("A{}", (b'A' + i) as char))
            .collect();
        assert!(currencies(&call(json!({"currencies": many}))).is_err());
        assert_eq!(
            describe(&call(json!({"currencies": ["eur"]}))),
            "курс ЦБ: EUR"
        );
    }

    #[test]
    fn table_is_fetched_once_and_reused() {
        let cbr = serve(vec![(200, sample())]);
        let lookups = WebLookups::with_endpoints(
            "",
            Endpoints {
                geocoding: String::new(),
                forecast: String::new(),
                rates: format!("{}/scripts/XML_daily.asp", cbr.base),
                ..Endpoints::default()
            },
        )
        .unwrap();
        for _ in 0..2 {
            let outcome = lookups.run(&call(json!({"currencies": ["EUR"]})));
            assert!(!outcome.is_error, "{}", outcome.text);
            assert!(
                outcome.text.contains("Евро (EUR) = 93,5000 руб."),
                "{}",
                outcome.text
            );
            assert_eq!(outcome.record.args["currencies"], "EUR");
        }
        assert_eq!(cbr.requests.lock().unwrap().len(), 1);
    }
}
