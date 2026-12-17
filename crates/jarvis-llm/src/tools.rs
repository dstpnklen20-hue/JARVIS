//! Команды Джарвиса как инструмент модели: один инструмент `run_command`
//! с перечнем допустимых id. Модель только выбирает команду — выполняет её
//! ядро, через ту же проверку разрешений, что и голосовую.
//!
//! Второй инструмент — `memory` (долгая память): запомнить факт, забыть
//! факты по номерам или всё. Здесь проверяется только форма вызова; текст
//! факта проверяет хранилище, «забыть» подтверждает пользователь.

use serde_json::{Value, json};

use crate::turn::ToolCall;

pub const TOOL_NAME: &str = "run_command";

/// Команда, доступная модели.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCommand {
    pub id: String,
    /// Что сделает («откроет YouTube в браузере»).
    pub description: String,
    /// Как её обычно говорят («открой ютуб»).
    pub example: String,
    /// Описание параметра, если команда его принимает («уровень громкости 0–100»).
    pub param: Option<String>,
}

/// Что модель попросила выполнить.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRequest {
    pub tool_use_id: String,
    pub command: String,
    /// Значение параметра как строка; проверяет его ядро по манифесту.
    pub value: Option<String>,
}

/// Описание инструмента для запроса. Порядок команд — как в списке
/// (он стабилен, иначе кэш подсказки сбрасывался бы).
pub fn tool_definition(commands: &[ToolCommand]) -> Value {
    let list: Vec<String> = commands
        .iter()
        .map(|c| {
            let param = c
                .param
                .as_ref()
                .map(|p| format!("; параметр value: {p}"))
                .unwrap_or_default();
            format!(
                "- {}: {} (говорят «{}»){param}",
                c.id, c.description, c.example
            )
        })
        .collect();
    let ids: Vec<&str> = commands.iter().map(|c| c.id.as_str()).collect();
    json!({
        "name": TOOL_NAME,
        "description": format!(
            "Выполнить команду на компьютере пользователя. Только когда он прямо просит что-то \
             сделать (открыть, запустить, громкость, таймер и т. п.; слова — распознанная речь, \
             с ослышками), и только из этого списка; \
             перед выполнением Джарвис может спросить у пользователя разрешение.\n{}",
            list.join("\n")
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "command": {"type": "string", "enum": ids, "description": "id команды из списка"},
                "value": {"type": "string", "description": "значение параметра, если у команды он есть"}
            },
            "required": ["command"]
        },
        "eager_input_streaming": true
    })
}

/// Проверка вызова: инструмент наш, команда из списка, параметры разборчивы.
/// `Err` — текст для `tool_result` с `is_error`.
pub fn parse_call(call: &ToolCall, commands: &[ToolCommand]) -> Result<CommandRequest, String> {
    if call.name != TOOL_NAME {
        return Err(format!("неизвестный инструмент {}", call.name));
    }
    let input = call
        .input
        .as_ref()
        .ok_or_else(|| "параметры вызова неразборчивы".to_owned())?;
    let command = input["command"]
        .as_str()
        .ok_or_else(|| "нет поля command".to_owned())?;
    if !commands.iter().any(|c| c.id == command) {
        return Err(format!("команды {command} нет в списке"));
    }
    let value = match &input["value"] {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        other => return Err(format!("value должно быть строкой, пришло {other}")),
    };
    Ok(CommandRequest {
        tool_use_id: call.id.clone(),
        command: command.to_owned(),
        value,
    })
}

pub const MEMORY_TOOL: &str = "memory";
/// Больше номеров в одном «забудь» — подозрительно (лучше «забудь всё»).
pub const FORGET_MAX_IDS: usize = 20;

/// Что сделать с долгой памятью.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryOp {
    /// Запомнить факт; `replaces` — номер факта, который он заменяет.
    Remember {
        text: String,
        /// 1 — мелочь, 2 — обычное, 3 — важное.
        importance: u8,
        replaces: Option<u32>,
        /// `ГГГГ-ММ-ДД` — до какого дня факт актуален.
        until: Option<String>,
    },
    Forget {
        ids: Vec<u32>,
    },
    ForgetAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRequest {
    pub tool_use_id: String,
    pub op: MemoryOp,
}

/// Описание инструмента памяти (не меняется — кэш подсказки не сбрасывается).
pub fn memory_tool_definition() -> Value {
    json!({
        "name": MEMORY_TOOL,
        "description": "Долгая память Джарвиса о пользователе: то, что в ней есть, — в подсказке, \
            в блоке «Что ты помнишь о пользователе», с номерами [f12].\n\
            - remember — только когда пользователь прямо просит запомнить («запомни, что…», \
              «имей в виду, что…»). text — одно короткое утверждение в третьем лице, понятное \
              без контекста разговора («Пары по сопромату — по средам в десять утра»). Пароли, \
              коды, номера карт и документов не запоминай — скажи, что такое не хранишь.\n\
            - Факт о событии или со сроком («экзамен 25 декабря») — с until: на следующий день \
              он сам уйдёт в архив.\n\
            - Если новое противоречит известному факту — сначала переспроси пользователя; \
              согласился — remember с replaces = номер старого факта.\n\
            - forget — убрать факты по номерам (ids), когда пользователь просит забыть что-то; \
              forget_all — когда просит забыть всё. Перед этим Джарвис сам спросит \
              подтверждение — не говори, что уже забыл.",
        "input_schema": {
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": ["remember", "forget", "forget_all"]},
                "text": {"type": "string", "description": "факт для remember"},
                "importance": {
                    "type": "integer", "minimum": 1, "maximum": 3,
                    "description": "для remember: 1 — мелочь, 2 — обычное, 3 — важное"
                },
                "replaces": {"type": "integer", "description": "для remember: номер заменяемого факта"},
                "until": {
                    "type": "string",
                    "description": "для remember: ГГГГ-ММ-ДД — до какого дня факт актуален (дата события, конец срока); у постоянного факта не указывай"
                },
                "ids": {
                    "type": "array", "items": {"type": "integer"},
                    "description": "для forget: номера фактов"
                }
            },
            "required": ["op"]
        },
        "eager_input_streaming": true
    })
}

/// `ГГГГ-ММ-ДД` по форме (существует ли такой день — проверит память).
fn looks_like_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Проверка формы вызова памяти. `Err` — текст для `tool_result` с `is_error`.
pub fn parse_memory_call(call: &ToolCall) -> Result<MemoryRequest, String> {
    if call.name != MEMORY_TOOL {
        return Err(format!("неизвестный инструмент {}", call.name));
    }
    let input = call
        .input
        .as_ref()
        .ok_or_else(|| "параметры вызова неразборчивы".to_owned())?;
    let id = |v: &Value| {
        v.as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
    };
    let op = match input["op"].as_str() {
        Some("remember") => {
            let text = input["text"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| "для remember нужен text".to_owned())?;
            let importance = match &input["importance"] {
                Value::Null => 2,
                v => v
                    .as_u64()
                    .filter(|n| (1..=3).contains(n))
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| "importance — число от 1 до 3".to_owned())?,
            };
            let replaces = match &input["replaces"] {
                Value::Null => None,
                v => Some(id(v).ok_or_else(|| "replaces — номер факта".to_owned())?),
            };
            let until = match &input["until"] {
                Value::Null => None,
                v => Some(
                    v.as_str()
                        .filter(|u| looks_like_date(u))
                        .ok_or_else(|| "until — дата ГГГГ-ММ-ДД".to_owned())?
                        .to_owned(),
                ),
            };
            MemoryOp::Remember {
                text: text.to_owned(),
                importance,
                replaces,
                until,
            }
        }
        Some("forget") => {
            let ids: Vec<u32> = input["ids"]
                .as_array()
                .ok_or_else(|| "для forget нужен список ids".to_owned())?
                .iter()
                .map(|v| id(v).ok_or_else(|| format!("{v} — не номер факта")))
                .collect::<Result<_, _>>()?;
            if ids.is_empty() || ids.len() > FORGET_MAX_IDS {
                return Err(format!("в ids нужно от 1 до {FORGET_MAX_IDS} номеров"));
            }
            MemoryOp::Forget { ids }
        }
        Some("forget_all") => MemoryOp::ForgetAll,
        _ => return Err("op — remember, forget или forget_all".to_owned()),
    };
    Ok(MemoryRequest {
        tool_use_id: call.id.clone(),
        op,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands() -> Vec<ToolCommand> {
        vec![
            ToolCommand {
                id: "open_youtube".into(),
                description: "откроет YouTube".into(),
                example: "открой ютуб".into(),
                param: None,
            },
            ToolCommand {
                id: "media_volume_set".into(),
                description: "установит громкость".into(),
                example: "громкость на".into(),
                param: Some("уровень громкости 0–100".into()),
            },
        ]
    }

    fn call(input: Value) -> ToolCall {
        ToolCall {
            id: "t1".into(),
            name: TOOL_NAME.into(),
            input: Some(input),
        }
    }

    #[test]
    fn definition_lists_commands_and_ids() {
        let def = tool_definition(&commands());
        assert_eq!(def["name"], TOOL_NAME);
        assert_eq!(
            def["input_schema"]["properties"]["command"]["enum"],
            json!(["open_youtube", "media_volume_set"])
        );
        let text = def["description"].as_str().unwrap();
        assert!(text.contains("open_youtube: откроет YouTube"), "{text}");
        assert!(text.contains("параметр value: уровень громкости"), "{text}");
    }

    #[test]
    fn valid_calls_are_accepted() {
        let c = commands();
        assert_eq!(
            parse_call(
                &call(json!({"command": "media_volume_set", "value": 40})),
                &c
            ),
            Ok(CommandRequest {
                tool_use_id: "t1".into(),
                command: "media_volume_set".into(),
                value: Some("40".into()),
            })
        );
        assert_eq!(
            parse_call(&call(json!({"command": "open_youtube"})), &c)
                .unwrap()
                .value,
            None
        );
    }

    #[test]
    fn foreign_or_broken_calls_are_rejected() {
        let c = commands();
        assert!(parse_call(&call(json!({"command": "rm_rf"})), &c).is_err());
        assert!(parse_call(&call(json!({"value": "1"})), &c).is_err());
        let broken = ToolCall {
            id: "t2".into(),
            name: TOOL_NAME.into(),
            input: None,
        };
        assert!(parse_call(&broken, &c).is_err());
        let other = ToolCall {
            id: "t3".into(),
            name: "bash".into(),
            input: Some(json!({})),
        };
        assert!(parse_call(&other, &c).is_err());
    }

    fn memory_call(input: Value) -> Result<MemoryRequest, String> {
        parse_memory_call(&ToolCall {
            id: "m1".into(),
            name: MEMORY_TOOL.into(),
            input: Some(input),
        })
        .inspect(|r| assert_eq!(r.tool_use_id, "m1"))
    }

    #[test]
    fn memory_definition_is_valid() {
        let def = memory_tool_definition();
        assert_eq!(def["name"], MEMORY_TOOL);
        assert_eq!(
            def["input_schema"]["properties"]["op"]["enum"],
            json!(["remember", "forget", "forget_all"])
        );
    }

    #[test]
    fn memory_calls_are_parsed() {
        assert_eq!(
            memory_call(json!({"op": "remember", "text": "  Пары по средам  "}))
                .unwrap()
                .op,
            MemoryOp::Remember {
                text: "Пары по средам".into(),
                importance: 2,
                replaces: None,
                until: None
            }
        );
        assert_eq!(
            memory_call(json!({"op": "remember", "text": "x", "importance": 3, "replaces": 7}))
                .unwrap()
                .op,
            MemoryOp::Remember {
                text: "x".into(),
                importance: 3,
                replaces: Some(7),
                until: None
            }
        );
        assert_eq!(
            memory_call(json!({"op": "remember", "text": "Экзамен", "until": "2026-12-25"}))
                .unwrap()
                .op,
            MemoryOp::Remember {
                text: "Экзамен".into(),
                importance: 2,
                replaces: None,
                until: Some("2026-12-25".into())
            }
        );
        assert!(
            memory_call(json!({"op": "remember", "text": "x", "until": "25 декабря"})).is_err()
        );
        assert_eq!(
            memory_call(json!({"op": "forget", "ids": [3, 5]}))
                .unwrap()
                .op,
            MemoryOp::Forget { ids: vec![3, 5] }
        );
        assert_eq!(
            memory_call(json!({"op": "forget_all"})).unwrap().op,
            MemoryOp::ForgetAll
        );
    }

    #[test]
    fn broken_memory_calls_are_rejected() {
        for input in [
            json!({"op": "remember"}),
            json!({"op": "remember", "text": "   "}),
            json!({"op": "remember", "text": "x", "importance": 5}),
            json!({"op": "remember", "text": "x", "replaces": -1}),
            json!({"op": "forget", "ids": []}),
            json!({"op": "forget", "ids": ["три"]}),
            json!({"op": "forget", "ids": [0]}),
            json!({"op": "forget", "ids": (1..=21).collect::<Vec<u32>>()}),
            json!({"op": "drop_table"}),
            json!({}),
        ] {
            assert!(memory_call(input.clone()).is_err(), "{input}");
        }
        let other = ToolCall {
            id: "m2".into(),
            name: TOOL_NAME.into(),
            input: Some(json!({"op": "forget_all"})),
        };
        assert!(parse_memory_call(&other).is_err());
    }
}
