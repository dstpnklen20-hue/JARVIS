//! OpenAI Chat Completions: модели не от Anthropic (DeepSeek, GPT, Gemini…)
//! через посредника. Переводчик: Джарвис хранит разговор в виде Anthropic
//! (блоки `text`, `tool_use`, `tool_result`), сюда приходит тот же
//! [`Request`] — он переводится в сообщения OpenAI, а ответ собирается
//! обратно в [`AssistantTurn`] с блоками Anthropic. Остальной код не знает,
//! с какой моделью говорит.
//!
//! - Поток: `data: {chunk}` … `data: [DONE]`; текст — `delta.content`,
//!   вызовы инструментов — `delta.tool_calls` по частям; токены — в
//!   последнем куске (`stream_options.include_usage`).
//! - Раздумья моделей (`reasoning_content`) не озвучиваются и в историю не
//!   идут.

use std::io::BufReader;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::claude::api_error;
use crate::sse::SseReader;
use crate::turn::{AssistantTurn, ToolCall};
use crate::usage::Usage;
use crate::{LanguageModel, LlmError, Request};

/// Больше вызовов в одном ответе не бывает; номер больше — ошибка сервера.
const MAX_CALLS: u64 = 64;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(90);

/// Настройки запроса.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAiSettings {
    /// Id модели у посредника: `deepseek-v4.1-flash`.
    pub model: String,
    pub max_tokens: u32,
}

/// Адрес Chat Completions: база вида `https://сервер/v1`.
pub fn chat_url(server: &str) -> String {
    format!("{}/chat/completions", server.trim().trim_end_matches('/'))
}

pub struct OpenAiClient {
    http: reqwest::blocking::Client,
    api_key: String,
    settings: OpenAiSettings,
    url: String,
}

impl OpenAiClient {
    pub fn with_url(
        api_key: String,
        settings: OpenAiSettings,
        url: String,
    ) -> Result<Self, LlmError> {
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .build()
            .map_err(LlmError::Client)?;
        Ok(Self {
            http,
            api_key,
            settings,
            url,
        })
    }
}

/// Тело запроса (отдельно — для тестов).
pub fn request_body(settings: &OpenAiSettings, request: &Request<'_>) -> Value {
    let mut body = json!({
        "model": settings.model,
        "max_tokens": settings.max_tokens,
        "stream": true,
        "stream_options": {"include_usage": true},
        "messages": messages(request.system, request.messages),
    });
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.iter().map(tool).collect());
        if request.answer_only {
            body["tool_choice"] = json!("none");
        }
    }
    body
}

/// Инструмент Anthropic (`name`, `description`, `input_schema`) → функция OpenAI.
fn tool(t: &Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": t["name"],
            "description": t["description"],
            "parameters": t["input_schema"],
        }
    })
}

/// Разговор Anthropic → сообщения OpenAI. Порядок сохраняется: результаты
/// инструментов (в Anthropic — в начале следующего сообщения пользователя)
/// становятся сообщениями `tool` сразу после вызова.
pub fn messages(system: &str, history: &[Value]) -> Vec<Value> {
    let mut out = vec![json!({"role": "system", "content": system})];
    for message in history {
        let role = message["role"].as_str().unwrap_or("user");
        let blocks: Vec<Value> = match &message["content"] {
            Value::String(text) => vec![json!({"type": "text", "text": text})],
            Value::Array(blocks) => blocks.clone(),
            _ => Vec::new(),
        };
        if role == "assistant" {
            let text = texts(&blocks);
            let calls: Vec<Value> = blocks
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| {
                    json!({
                        "id": b["id"],
                        "type": "function",
                        "function": {"name": b["name"], "arguments": b["input"].to_string()},
                    })
                })
                .collect();
            let mut m = json!({"role": "assistant", "content": text});
            if !calls.is_empty() {
                // Только вызовы, без текста — content: null, как у OpenAI.
                if text.is_empty() {
                    m["content"] = Value::Null;
                }
                m["tool_calls"] = Value::Array(calls);
            }
            out.push(m);
        } else {
            for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                let mut content = match &b["content"] {
                    Value::String(s) => s.clone(),
                    Value::Array(parts) => texts(parts),
                    _ => String::new(),
                };
                if b["is_error"] == true {
                    content = format!("Ошибка: {content}");
                }
                out.push(
                    json!({"role": "tool", "tool_call_id": b["tool_use_id"], "content": content}),
                );
            }
            let text = texts(&blocks);
            if !text.is_empty() {
                out.push(json!({"role": "user", "content": text}));
            }
        }
    }
    out
}

/// Текст блоков `text`, через перевод строки.
fn texts(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Вызов инструмента, пока он приходит по частям.
#[derive(Debug, Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Собирает ход из кусков потока.
#[derive(Debug, Default)]
pub struct ChunkBuilder {
    text: String,
    calls: Vec<PartialCall>,
    finish: String,
    usage: Usage,
}

impl ChunkBuilder {
    /// Принимает `data` одного события. Возвращает новый кусок текста.
    pub fn accept(&mut self, data: &str) -> Result<Option<String>, LlmError> {
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(None);
        }
        let v: Value = serde_json::from_str(data).map_err(|e| LlmError::Protocol {
            what: format!("кусок ответа: {e}"),
        })?;
        if v.get("error").is_some_and(|e| !e.is_null()) {
            return Err(LlmError::Api {
                status: 0,
                kind: v["error"]["type"].as_str().unwrap_or_default().to_owned(),
                message: v["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
            let cached = u["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(0)
                .min(prompt);
            self.usage = Usage {
                input: prompt - cached,
                output: u["completion_tokens"].as_u64().unwrap_or(0),
                cache_write: 0,
                cache_read: cached,
            };
        }
        let Some(choice) = v["choices"].get(0) else {
            return Ok(None);
        };
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = reason.to_owned();
        }
        let delta = &choice["delta"];
        if let Some(parts) = delta["tool_calls"].as_array() {
            for part in parts {
                let index = part["index"].as_u64().unwrap_or(0);
                // Номер вызова — от сервера: огромный съел бы всю память.
                if index >= MAX_CALLS {
                    return Err(LlmError::Protocol {
                        what: format!("номер вызова {index} — слишком большой"),
                    });
                }
                let index = index as usize;
                while self.calls.len() <= index {
                    self.calls.push(PartialCall::default());
                }
                let call = &mut self.calls[index];
                if let Some(id) = part["id"].as_str() {
                    call.id = id.to_owned();
                }
                if let Some(name) = part["function"]["name"].as_str() {
                    call.name.push_str(name);
                }
                if let Some(args) = part["function"]["arguments"].as_str() {
                    call.arguments.push_str(args);
                }
            }
        }
        let piece = delta["content"].as_str().unwrap_or_default();
        if piece.is_empty() {
            return Ok(None);
        }
        self.text.push_str(piece);
        Ok(Some(piece.to_owned()))
    }

    /// Готовый ход: блоки Anthropic для истории. `model` — тот, что
    /// спрашивали (по нему считается цена из каталога).
    pub fn finish(self, model: &str) -> AssistantTurn {
        let mut blocks = Vec::new();
        if !self.text.is_empty() {
            blocks.push(json!({"type": "text", "text": self.text}));
        }
        let mut tool_calls = Vec::new();
        for (i, call) in self.calls.into_iter().enumerate() {
            if call.name.is_empty() {
                continue;
            }
            // Некоторые модели не дают id — свой, чтобы связать с результатом.
            let id = if call.id.is_empty() {
                format!("call_{i}")
            } else {
                call.id
            };
            let raw = call.arguments.trim();
            let input = if raw.is_empty() {
                Some(json!({}))
            } else {
                serde_json::from_str::<Value>(raw).ok()
            };
            blocks.push(json!({
                "type": "tool_use",
                "id": id,
                "name": call.name,
                "input": input.clone().unwrap_or_else(|| json!({})),
            }));
            tool_calls.push(ToolCall {
                id,
                name: call.name,
                input,
            });
        }
        let stop_reason = match self.finish.as_str() {
            "tool_calls" | "function_call" => "tool_use",
            "length" => "max_tokens",
            "content_filter" => "refusal",
            _ if !tool_calls.is_empty() => "tool_use",
            _ => "end_turn",
        }
        .to_owned();
        AssistantTurn {
            blocks,
            text: self.text,
            tool_calls,
            stop_reason,
            model: model.to_owned(),
            usage: self.usage,
        }
    }
}

impl LanguageModel for OpenAiClient {
    fn respond(
        &self,
        request: &Request<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<AssistantTurn, LlmError> {
        self.respond_watched(request, cancel, on_text, &mut || {})
    }

    fn respond_watched(
        &self,
        request: &Request<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
        on_alive: &mut dyn FnMut(),
    ) -> Result<AssistantTurn, LlmError> {
        let response = self
            .http
            .post(&self.url)
            .bearer_auth(&self.api_key)
            .header("content-type", "application/json")
            .body(request_body(&self.settings, request).to_string())
            .send()
            .map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout
                } else if e.is_connect() {
                    LlmError::Offline(e)
                } else {
                    LlmError::Client(e)
                }
            })?;
        let status = response.status().as_u16();
        if status != 200 {
            let text = response
                .text()
                .unwrap_or_default()
                .replace(&self.api_key, "***");
            return Err(api_error(status, &text));
        }
        let mut reader = SseReader::new(BufReader::new(response));
        let mut builder = ChunkBuilder::default();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(LlmError::Cancelled);
            }
            let Some(event) = reader.next_event().map_err(LlmError::Read)? else {
                break;
            };
            on_alive();
            if event.data.trim() == "[DONE]" {
                break;
            }
            if let Some(piece) = builder.accept(&event.data)? {
                on_text(&piece);
            }
        }
        Ok(builder.finish(&self.settings.model))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_translated_with_tool_calls_in_order() {
        let history = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "Открой ютуб"}]}),
            json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "…", "signature": "x"},
                {"type": "text", "text": "Открываю."},
                {"type": "tool_use", "id": "t1", "name": "run_command", "input": {"id": "open_youtube"}}
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "открыт"},
                {"type": "text", "text": "Спасибо"}
            ]}),
            json!({"role": "user", "content": "Строкой"}),
        ];
        let m = messages("Ты — Джарвис", &history);
        assert_eq!(m[0], json!({"role": "system", "content": "Ты — Джарвис"}));
        assert_eq!(m[1], json!({"role": "user", "content": "Открой ютуб"}));
        assert_eq!(m[2]["role"], "assistant");
        assert_eq!(m[2]["content"], "Открываю.");
        assert_eq!(m[2]["tool_calls"][0]["id"], "t1");
        assert_eq!(m[2]["tool_calls"][0]["function"]["name"], "run_command");
        let args: Value = serde_json::from_str(
            m[2]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args, json!({"id": "open_youtube"}));
        assert_eq!(
            m[3],
            json!({"role": "tool", "tool_call_id": "t1", "content": "открыт"})
        );
        assert_eq!(m[4], json!({"role": "user", "content": "Спасибо"}));
        assert_eq!(m[5], json!({"role": "user", "content": "Строкой"}));
        assert_eq!(m.len(), 6);
    }

    #[test]
    fn error_results_are_marked() {
        let history = vec![json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t", "is_error": true,
             "content": [{"type": "text", "text": "нет такой команды"}]}
        ]})];
        let m = messages("s", &history);
        assert_eq!(m[1]["content"], "Ошибка: нет такой команды");
    }

    #[test]
    fn body_has_tools_as_functions_and_asks_for_usage() {
        let tools = vec![json!({"name": "run_command", "description": "команда",
            "input_schema": {"type": "object", "properties": {}}})];
        let history = vec![json!({"role": "user", "content": "привет"})];
        let settings = OpenAiSettings {
            model: "deepseek-v4.1-flash".into(),
            max_tokens: 512,
        };
        let body = request_body(
            &settings,
            &Request {
                system: "s",
                tools: &tools,
                messages: &history,
                answer_only: false,
            },
        );
        assert_eq!(body["model"], "deepseek-v4.1-flash");
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["tools"][0]["type"], "function");
        assert!(body.get("tool_choice").is_none());
        // Ответ без инструментов: они остаются, вызывать их нельзя.
        let body_for = |tools: &[Value]| {
            request_body(
                &settings,
                &Request {
                    system: "s",
                    tools,
                    messages: &history,
                    answer_only: true,
                },
            )
        };
        let last = body_for(&tools);
        assert_eq!(last["tool_choice"], "none");
        assert_eq!(last["tools"], body["tools"]);
        assert!(body_for(&[]).get("tool_choice").is_none());
        assert_eq!(body["tools"][0]["function"]["parameters"]["type"], "object");
        assert_eq!(
            chat_url("https://x.store/v1/"),
            "https://x.store/v1/chat/completions"
        );
    }

    #[test]
    fn exchange_with_lookups_translates_to_tool_messages_in_order() {
        let history = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "погода и ютуб"}]}),
            json!({"role": "assistant", "content": [
                {"type": "tool_use", "id": "w1", "name": "weather", "input": {"city": "Москва"}},
                {"type": "tool_use", "id": "c1", "name": "run_command", "input": {"command": "x"}}
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "w1", "content": "-5", "is_error": false},
                {"type": "tool_result", "tool_use_id": "c1", "content": "позже", "is_error": true}
            ]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "Минус пять, сэр."}]}),
        ];
        let m = messages("s", &history);
        let roles: Vec<&str> = m.iter().map(|x| x["role"].as_str().unwrap()).collect();
        assert_eq!(
            roles,
            ["system", "user", "assistant", "tool", "tool", "assistant"]
        );
        assert!(m[2]["content"].is_null(), "только вызовы — content: null");
        assert_eq!(m[2]["tool_calls"].as_array().map(Vec::len), Some(2));
        assert_eq!(m[3]["tool_call_id"], "w1");
        assert_eq!(m[4]["tool_call_id"], "c1");
        assert_eq!(m[4]["content"], "Ошибка: позже");
        assert_eq!(m[5]["content"], "Минус пять, сэр.");
    }

    fn run(chunks: &[&str]) -> (Vec<String>, AssistantTurn) {
        let mut b = ChunkBuilder::default();
        let mut pieces = Vec::new();
        for c in chunks {
            if let Some(p) = b.accept(c).unwrap() {
                pieces.push(p);
            }
        }
        (pieces, b.finish("deepseek-v4.1-flash"))
    }

    #[test]
    fn text_streams_and_usage_is_counted() {
        let (pieces, turn) = run(&[
            r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"reasoning_content":"думаю"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"Добрый "}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"вечер, сэр."},"finish_reason":"stop"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":1200,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":1000}}}"#,
            "[DONE]",
        ]);
        assert_eq!(pieces, ["Добрый ", "вечер, сэр."]);
        assert_eq!(turn.text, "Добрый вечер, сэр.");
        assert_eq!(turn.stop_reason, "end_turn");
        assert_eq!(turn.model, "deepseek-v4.1-flash");
        assert_eq!(
            turn.blocks,
            vec![json!({"type": "text", "text": "Добрый вечер, сэр."})]
        );
        assert_eq!(
            turn.usage,
            Usage {
                input: 200,
                output: 9,
                cache_write: 0,
                cache_read: 1000
            }
        );
    }

    #[test]
    fn tool_call_arrives_in_parts() {
        let (pieces, turn) = run(&[
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_ab","type":"function","function":{"name":"run_command","arguments":""}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"id\":"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"open_youtube\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        ]);
        assert!(pieces.is_empty());
        assert_eq!(turn.stop_reason, "tool_use");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call_ab");
        assert_eq!(
            turn.tool_calls[0].input,
            Some(json!({"id": "open_youtube"}))
        );
        assert_eq!(turn.blocks[0]["type"], "tool_use");
        assert_eq!(turn.blocks[0]["input"], json!({"id": "open_youtube"}));
    }

    #[test]
    fn broken_arguments_and_errors() {
        let (_, turn) = run(&[
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"run_command","arguments":"{\"id\":"}}]},"finish_reason":"length"}]}"#,
        ]);
        assert_eq!(turn.stop_reason, "max_tokens");
        assert_eq!(turn.tool_calls[0].id, "call_0");
        assert_eq!(turn.tool_calls[0].input, None);
        let mut b = ChunkBuilder::default();
        let e = b
            .accept(r#"{"error":{"type":"server_error","message":"упало"}}"#)
            .unwrap_err();
        assert!(matches!(e, LlmError::Api { ref message, .. } if message == "упало"));
        // Огромный номер вызова — ошибка, а не попытка занять всю память.
        let mut b = ChunkBuilder::default();
        let e = b
            .accept(r#"{"choices":[{"delta":{"tool_calls":[{"index":4294967295,"function":{"name":"x"}}]}}]}"#)
            .unwrap_err();
        assert!(matches!(e, LlmError::Protocol { .. }));
        assert!(b.calls.is_empty());
    }
}
