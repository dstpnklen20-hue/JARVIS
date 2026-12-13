//! Погода — Open-Meteo (open-meteo.com): сначала город → координаты
//! (геокодер, запоминается), затем «сейчас» и прогноз по дням в поясе города.
//! Данные — CC BY 4.0, источник называется в тексте справки.

use std::collections::HashMap;
use std::sync::Mutex;

use jarvis_core::config::SEARCH_CITY_MAX_CHARS;
use jarvis_core::slots::SlotValues;
use jarvis_llm::ToolCall;
use serde_json::{Value, json};

use super::{Endpoints, LookupError, Problem, WEATHER_TOOL, get, text_param, url_with};
use crate::brain::{russian_day_month, russian_weekday};

const DEFAULT_DAYS: u8 = 3;
const MAX_DAYS: u8 = 7;
/// Больше городов не запоминать (координаты — на время работы).
const PLACES_CACHED: usize = 50;

pub fn definition() -> Value {
    json!({
        "name": WEATHER_TOOL,
        "description": "Погода по данным Open-Meteo: сейчас и прогноз до 7 дней. Вызывай, когда \
            спрашивают о погоде, температуре, осадках, ветре, «что надеть», «нужен ли зонт». \
            city — город в именительном падеже, как его назвал пользователь; если не назвал — \
            не указывай (возьмётся город из настроек, а если его нет — справка скажет спросить). \
            days — сколько дней прогноза нужно: 1 — только сегодня, 2 — с завтрашним днём.",
        "input_schema": {
            "type": "object",
            "properties": {
                "city": {"type": "string", "description": "город, например «Казань»"},
                "days": {"type": "integer", "minimum": 1, "maximum": MAX_DAYS,
                         "description": "дней прогноза (по умолчанию 3)"}
            }
        },
        "eager_input_streaming": true
    })
}

/// Найденный город.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub name: String,
    /// Область, край, штат.
    pub region: Option<String>,
    pub country: Option<String>,
    pub latitude: f64,
    pub longitude: f64,
}

/// Погода сейчас (время — местное для города, `2026-12-13T10:00`).
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub time: String,
    pub temperature: f64,
    pub feels_like: Option<f64>,
    pub code: Option<i64>,
    /// м/с.
    pub wind: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    /// `2026-12-13`.
    pub date: String,
    pub code: Option<i64>,
    pub max: Option<f64>,
    pub min: Option<f64>,
    /// Вероятность осадков, %.
    pub precipitation: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Forecast {
    pub now: Option<Now>,
    pub days: Vec<Day>,
}

pub struct Weather {
    /// Город из настроек; пусто — нет.
    city: String,
    places: Mutex<HashMap<String, Place>>,
}

impl Weather {
    pub fn new(city: &str) -> Self {
        Self {
            city: city.trim().to_owned(),
            places: Mutex::new(HashMap::new()),
        }
    }

    /// Параметры для журнала (неразборчивые — пусто).
    pub fn args(&self, call: &ToolCall) -> SlotValues {
        match self.params(call) {
            Ok((city, days)) => SlotValues::from([
                ("city".to_owned(), city),
                ("days".to_owned(), days.to_string()),
            ]),
            Err(_) => SlotValues::new(),
        }
    }

    pub fn describe(&self, call: &ToolCall) -> String {
        match self.params(call) {
            Ok((city, _)) => format!("погода: {city}"),
            Err(_) => "погода".into(),
        }
    }

    /// Город и дни из вызова; город не назван — из настроек.
    fn params(&self, call: &ToolCall) -> Result<(String, u8), String> {
        let empty = json!({});
        let input = call.input.as_ref().unwrap_or(&empty);
        let city = match text_param(input, "city", SEARCH_CITY_MAX_CHARS)? {
            Some(city) => city,
            None if !self.city.is_empty() => self.city.clone(),
            None => {
                return Err(
                    "город не назван, а в настройках его нет — спроси пользователя, \
                            для какого города смотреть погоду"
                        .into(),
                );
            }
        };
        let days = match &input["days"] {
            Value::Null => DEFAULT_DAYS,
            value => {
                let n = value
                    .as_f64()
                    .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
                    .filter(|n: &f64| n.is_finite())
                    .ok_or("days должен быть числом")?;
                n.round().clamp(1.0, f64::from(MAX_DAYS)) as u8
            }
        };
        Ok((city, days))
    }

    pub(crate) fn run(
        &self,
        http: &reqwest::blocking::Client,
        endpoints: &Endpoints,
        call: &ToolCall,
    ) -> (Result<String, Problem>, SlotValues) {
        let (city, days) = match self.params(call) {
            Ok(p) => p,
            Err(why) => return (Err(Problem::Input(why)), SlotValues::new()),
        };
        let args = SlotValues::from([
            ("city".to_owned(), city.clone()),
            ("days".to_owned(), days.to_string()),
        ]);
        let result = (|| {
            let place = self.place(http, endpoints, &city)?.ok_or_else(|| {
                Problem::Input(format!(
                    "город «{city}» не найден — переспроси пользователя, что за город"
                ))
            })?;
            let forecast =
                self.forecast_at(http, endpoints, place.latitude, place.longitude, days)?;
            Ok(format(&place, &forecast))
        })();
        (result, args)
    }

    /// Координаты города (запоминаются). `None` — не найден.
    fn place(
        &self,
        http: &reqwest::blocking::Client,
        endpoints: &Endpoints,
        city: &str,
    ) -> Result<Option<Place>, LookupError> {
        let key = city.to_lowercase();
        if let Ok(places) = self.places.lock()
            && let Some(place) = places.get(&key)
        {
            return Ok(Some(place.clone()));
        }
        let url = url_with(
            &endpoints.geocoding,
            &[
                ("name", city.to_owned()),
                ("count", "1".into()),
                ("language", "ru".into()),
                ("format", "json".into()),
            ],
        )?;
        let place = parse_place(&get(http, url)?)?;
        if let (Some(place), Ok(mut places)) = (&place, self.places.lock()) {
            if places.len() >= PLACES_CACHED {
                places.clear();
            }
            places.insert(key, place.clone());
        }
        Ok(place)
    }

    pub fn forecast_at(
        &self,
        http: &reqwest::blocking::Client,
        endpoints: &Endpoints,
        latitude: f64,
        longitude: f64,
        days: u8,
    ) -> Result<Forecast, LookupError> {
        let url = url_with(
            &endpoints.forecast,
            &[
                ("latitude", format!("{latitude:.4}")),
                ("longitude", format!("{longitude:.4}")),
                (
                    "current",
                    "temperature_2m,apparent_temperature,weather_code,wind_speed_10m".into(),
                ),
                (
                    "daily",
                    "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max"
                        .into(),
                ),
                ("timezone", "auto".into()),
                ("forecast_days", days.to_string()),
                ("wind_speed_unit", "ms".into()),
            ],
        )?;
        parse_forecast(&get(http, url)?)
    }
}

fn json_of(body: &[u8]) -> Result<Value, LookupError> {
    serde_json::from_slice(body).map_err(LookupError::Json)
}

fn text_of(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Ответ геокодера → первый найденный город.
pub fn parse_place(body: &[u8]) -> Result<Option<Place>, LookupError> {
    let value = json_of(body)?;
    let Some(first) = value["results"].as_array().and_then(|r| r.first()) else {
        return Ok(None); // ничего не нашлось — `results` нет вовсе
    };
    let (Some(name), Some(latitude), Some(longitude)) = (
        text_of(&first["name"]),
        first["latitude"].as_f64(),
        first["longitude"].as_f64(),
    ) else {
        return Err(LookupError::Protocol {
            what: "у города нет названия или координат".into(),
        });
    };
    let region = text_of(&first["admin1"]).filter(|r| *r != name);
    Ok(Some(Place {
        name,
        region,
        country: text_of(&first["country"]),
        latitude,
        longitude,
    }))
}

/// Ответ прогноза → «сейчас» и дни.
pub fn parse_forecast(body: &[u8]) -> Result<Forecast, LookupError> {
    let value = json_of(body)?;
    if value["error"].as_bool() == Some(true) {
        return Err(LookupError::Protocol {
            what: text_of(&value["reason"]).unwrap_or_else(|| "ошибка без причины".into()),
        });
    }
    let current = &value["current"];
    let now = match (
        text_of(&current["time"]),
        current["temperature_2m"].as_f64(),
    ) {
        (Some(time), Some(temperature)) => Some(Now {
            time,
            temperature,
            feels_like: current["apparent_temperature"].as_f64(),
            code: current["weather_code"].as_i64(),
            wind: current["wind_speed_10m"].as_f64(),
        }),
        _ => None,
    };
    let daily = &value["daily"];
    let at = |key: &str, i: usize| daily[key].get(i).and_then(Value::as_f64);
    let days = daily["time"]
        .as_array()
        .map(|dates| {
            dates
                .iter()
                .enumerate()
                .filter_map(|(i, date)| {
                    Some(Day {
                        date: text_of(date)?,
                        code: daily["weather_code"].get(i).and_then(Value::as_i64),
                        max: at("temperature_2m_max", i),
                        min: at("temperature_2m_min", i),
                        precipitation: at("precipitation_probability_max", i),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if now.is_none() && days.is_empty() {
        return Err(LookupError::Protocol {
            what: "в ответе нет погоды".into(),
        });
    }
    Ok(Forecast { now, days })
}

/// Код погоды WMO → словами.
pub fn condition(code: i64) -> &'static str {
    match code {
        0 => "ясно",
        1 => "преимущественно ясно",
        2 => "переменная облачность",
        3 => "пасмурно",
        45 => "туман",
        48 => "туман с изморозью",
        51 => "слабая морось",
        53 => "морось",
        55 => "сильная морось",
        56 => "слабая ледяная морось",
        57 => "ледяная морось",
        61 => "небольшой дождь",
        63 => "дождь",
        65 => "сильный дождь",
        66 => "слабый ледяной дождь",
        67 => "ледяной дождь",
        71 => "небольшой снег",
        73 => "снег",
        75 => "сильный снег",
        77 => "снежная крупа",
        80 => "небольшой ливень",
        81 => "ливень",
        82 => "сильный ливень",
        85 => "небольшой снегопад",
        86 => "сильный снегопад",
        95 => "гроза",
        96 => "гроза с небольшим градом",
        99 => "гроза с сильным градом",
        _ => "без описания",
    }
}

/// Градусы целым числом («−0» → «0»).
fn degrees(value: f64) -> String {
    let rounded = value.round() as i64;
    format!("{rounded}")
}

fn parse_date(text: &str) -> Option<time::Date> {
    let mut parts = text.get(..10)?.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    time::Date::from_calendar_date(year, time::Month::try_from(month).ok()?, day).ok()
}

/// «воскресенье, 13 декабря (сегодня)».
fn day_label(date: &str, today: Option<time::Date>) -> String {
    let Some(d) = parse_date(date) else {
        return date.to_owned();
    };
    let mut label = format!("{}, {}", russian_weekday(d), russian_day_month(d));
    if let Some(today) = today {
        if d == today {
            label.push_str(" (сегодня)");
        } else if today.next_day() == Some(d) {
            label.push_str(" (завтра)");
        }
    }
    label
}

/// Текст справки для модели.
pub fn format(place: &Place, forecast: &Forecast) -> String {
    let mut where_ = place.name.clone();
    let extra: Vec<&str> = [place.region.as_deref(), place.country.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    if !extra.is_empty() {
        where_.push_str(&format!(" ({})", extra.join(", ")));
    }
    let mut text = format!("Погода по данным Open-Meteo: {where_}.");
    let today = forecast
        .now
        .as_ref()
        .and_then(|n| parse_date(&n.time))
        .or_else(|| forecast.days.first().and_then(|d| parse_date(&d.date)));
    if let Some(now) = &forecast.now {
        let clock = now.time.get(11..16).unwrap_or("");
        text.push_str(&format!(
            "\nСейчас (там {clock}): {} °C",
            degrees(now.temperature)
        ));
        if let Some(feels) = now.feels_like
            && degrees(feels) != degrees(now.temperature)
        {
            text.push_str(&format!(", ощущается как {}", degrees(feels)));
        }
        if let Some(code) = now.code {
            text.push_str(&format!(", {}", condition(code)));
        }
        if let Some(wind) = now.wind {
            text.push_str(&format!(", ветер {} м/с", wind.round() as i64));
        }
        text.push('.');
    }
    if !forecast.days.is_empty() {
        text.push_str("\nПрогноз:");
    }
    for day in &forecast.days {
        text.push_str(&format!("\n{}:", day_label(&day.date, today)));
        match (day.min, day.max) {
            (Some(min), Some(max)) => {
                text.push_str(&format!(" от {} до {} °C", degrees(min), degrees(max)))
            }
            (None, Some(max)) => text.push_str(&format!(" до {} °C", degrees(max))),
            (Some(min), None) => text.push_str(&format!(" от {} °C", degrees(min))),
            (None, None) => {}
        }
        if let Some(code) = day.code {
            text.push_str(&format!(", {}", condition(code)));
        }
        if let Some(p) = day.precipitation {
            text.push_str(&format!(", вероятность осадков {} %", p.round() as i64));
        }
        text.push('.');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup::test_server::serve;
    use crate::lookup::{Lookups, WebLookups};

    const MOSCOW: &str = r#"{"results":[{"id":524901,"name":"Москва","latitude":55.75222,"longitude":37.61556,"country":"Россия","admin1":"Москва","timezone":"Europe/Moscow"}],"generationtime_ms":0.5}"#;
    const FORECAST: &str = r#"{"latitude":55.75,"longitude":37.625,"timezone":"Europe/Moscow","current":{"time":"2026-12-13T10:00","interval":900,"temperature_2m":-5.0,"apparent_temperature":-8.5,"weather_code":71,"wind_speed_10m":1.1},"daily":{"time":["2026-12-13","2026-12-14"],"weather_code":[71,3],"temperature_2m_max":[-4.0,-4.9],"temperature_2m_min":[-6.7,-6.9],"precipitation_probability_max":[100,50]}}"#;

    fn call(input: Value) -> ToolCall {
        ToolCall {
            id: "w1".into(),
            name: WEATHER_TOOL.into(),
            input: Some(input),
        }
    }

    #[test]
    fn place_and_forecast_are_parsed() {
        let place = parse_place(MOSCOW.as_bytes()).unwrap().unwrap();
        assert_eq!(place.name, "Москва");
        assert_eq!(place.region, None, "область = город — не повторять");
        assert_eq!(place.country.as_deref(), Some("Россия"));
        assert_eq!(parse_place(br#"{"generationtime_ms":0.2}"#).unwrap(), None);
        assert!(parse_place(b"<html>").is_err());

        let f = parse_forecast(FORECAST.as_bytes()).unwrap();
        let now = f.now.as_ref().unwrap();
        assert_eq!(now.temperature, -5.0);
        assert_eq!(now.code, Some(71));
        assert_eq!(f.days.len(), 2);
        assert_eq!(f.days[1].precipitation, Some(50.0));
        assert!(parse_forecast(br#"{"error":true,"reason":"Latitude must be in range"}"#).is_err());
        assert!(parse_forecast(b"{}").is_err());
    }

    #[test]
    fn text_names_source_place_now_and_days() {
        let place = parse_place(MOSCOW.as_bytes()).unwrap().unwrap();
        let text = format(&place, &parse_forecast(FORECAST.as_bytes()).unwrap());
        assert!(
            text.starts_with("Погода по данным Open-Meteo: Москва (Россия)."),
            "{text}"
        );
        assert!(
            text.contains(
                "Сейчас (там 10:00): -5 °C, ощущается как -9, небольшой снег, ветер 1 м/с."
            ),
            "{text}"
        );
        assert!(
            text.contains("воскресенье, 13 декабря (сегодня): от -7 до -4 °C, небольшой снег, вероятность осадков 100 %."),
            "{text}"
        );
        assert!(
            text.contains("понедельник, 14 декабря (завтра): от -7 до -5 °C, пасмурно"),
            "{text}"
        );
    }

    #[test]
    fn every_wmo_code_has_words() {
        for code in [
            0, 1, 2, 3, 45, 48, 51, 53, 55, 56, 57, 61, 63, 65, 66, 67, 71, 73, 75, 77, 80, 81, 82,
            85, 86, 95, 96, 99,
        ] {
            assert_ne!(condition(code), "без описания", "{code}");
        }
        assert_eq!(condition(42), "без описания");
    }

    #[test]
    fn city_comes_from_the_call_or_settings_and_days_are_clamped() {
        let w = Weather::new("Казань");
        assert_eq!(w.params(&call(json!({}))).unwrap(), ("Казань".into(), 3));
        assert_eq!(
            w.params(&call(json!({"city": " Сочи ", "days": 30})))
                .unwrap(),
            ("Сочи".into(), 7)
        );
        assert_eq!(w.params(&call(json!({"days": "2"}))).unwrap().1, 2);
        assert!(w.params(&call(json!({"days": "много"}))).is_err());
        assert!(
            w.params(&call(json!({"days": "NaN"}))).is_err(),
            "не 0 дней"
        );
        assert_eq!(
            w.params(&call(json!({"days": "inf"}))).ok().map(|p| p.1),
            None
        );
        // Переводы строк — в пробелы, служебные символы — отказ.
        assert_eq!(
            w.params(&call(json!({"city": "Нижний\nНовгород"})))
                .unwrap()
                .0,
            "Нижний Новгород"
        );
        assert!(w.params(&call(json!({"city": "Москва\u{1b}[2J"}))).is_err());
        let none = Weather::new("");
        let why = none.params(&call(json!({}))).unwrap_err();
        assert!(why.contains("спроси пользователя"), "{why}");
        assert_eq!(w.describe(&call(json!({}))), "погода: Казань");
    }

    #[test]
    fn lookup_over_http_geocodes_once_and_forecasts() {
        let geo = serve(vec![(200, MOSCOW.as_bytes().to_vec())]);
        let forecast = serve(vec![
            (200, FORECAST.as_bytes().to_vec()),
            (200, FORECAST.as_bytes().to_vec()),
        ]);
        let lookups = WebLookups::with_endpoints(
            "",
            Endpoints {
                geocoding: format!("{}/v1/search", geo.base),
                forecast: format!("{}/v1/forecast", forecast.base),
                rates: String::new(),
                ..Endpoints::default()
            },
        )
        .unwrap();
        for _ in 0..2 {
            let outcome = lookups.run(&call(json!({"city": "Москва", "days": 2})));
            assert!(!outcome.is_error, "{}", outcome.text);
            assert!(outcome.text.contains("небольшой снег"));
            assert_eq!(outcome.record.args["city"], "Москва");
            assert_eq!(outcome.record.args["days"], "2");
        }
        let geo_requests = geo.requests.lock().unwrap().clone();
        assert_eq!(
            geo_requests.len(),
            1,
            "координаты запомнены: {geo_requests:?}"
        );
        assert!(
            geo_requests[0].contains("name=%D0%9C"),
            "город закодирован: {geo_requests:?}"
        );
        let f = forecast.requests.lock().unwrap()[0].clone();
        assert!(
            f.contains("latitude=55.7522") && f.contains("forecast_days=2"),
            "{f}"
        );
    }

    #[test]
    fn unknown_city_asks_the_model_to_clarify() {
        let geo = serve(vec![(200, br#"{"generationtime_ms":0.2}"#.to_vec())]);
        let lookups = WebLookups::with_endpoints(
            "",
            Endpoints {
                geocoding: geo.base.clone(),
                forecast: String::new(),
                rates: String::new(),
                ..Endpoints::default()
            },
        )
        .unwrap();
        let outcome = lookups.run(&call(json!({"city": "Нетакогоград"})));
        assert!(outcome.is_error);
        assert!(outcome.text.contains("не найден"), "{}", outcome.text);
    }
}
