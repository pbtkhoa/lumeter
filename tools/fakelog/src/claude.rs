use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::answer::Tokens;
use crate::time::iso_ms;

pub const VERSIONS: &[&str] = &["2.1.312", "2.1.321", "2.1.330"];
pub const MAIN_MODELS: &[&str] = &["claude-opus-5-5", "claude-sonnet-5-5"];
pub const SUBAGENT_MODELS: &[&str] = &["claude-sonnet-5-5", "claude-opus-5-5"];
pub const BACKGROUND_MODEL: &str = "claude-haiku-5-5";

pub struct Prompt<'a> {
    pub id: &'a str,
    pub index: u64,
}

pub struct Context<'a> {
    pub session_id: &'a str,
    pub cwd: &'a str,
    pub version: &'a str,
    pub agent_id: Option<&'a str>,
}

impl Context<'_> {
    fn base(&self, kind: &str, at_ms: i64) -> serde_json::Map<String, Value> {
        let mut line = serde_json::Map::new();
        line.insert("type".into(), json!(kind));
        line.insert("timestamp".into(), json!(iso_ms(at_ms)));
        line.insert("sessionId".into(), json!(self.session_id));
        line.insert("cwd".into(), json!(self.cwd));
        line.insert("version".into(), json!(self.version));
        if let Some(agent_id) = self.agent_id {
            line.insert("isSidechain".into(), json!(true));
            line.insert("agentId".into(), json!(agent_id));
        } else {
            line.insert("isSidechain".into(), json!(false));
        }
        line
    }

    fn user(&self, at_ms: i64, prompt: &Prompt<'_>) -> serde_json::Map<String, Value> {
        let mut line = self.base("user", at_ms);
        line.insert("promptId".into(), json!(prompt.id));
        if self.agent_id.is_none() {
            line.insert(
                "turnPosition".into(),
                json!({"promptIndex": prompt.index, "turnIndex": 0}),
            );
        }
        line
    }

    #[must_use]
    pub fn prompt(&self, at_ms: i64, prompt: &Prompt<'_>, text: &str) -> String {
        let mut line = self.user(at_ms, prompt);
        line.insert("message".into(), json!({"role": "user", "content": text}));
        Value::Object(line).to_string()
    }

    #[must_use]
    pub fn tool_result(&self, at_ms: i64, prompt: &Prompt<'_>, text: &str) -> String {
        let mut line = self.user(at_ms, prompt);
        line.insert("toolUseResult".into(), json!({"type": "text"}));
        line.insert(
            "message".into(),
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_fake", "content": text}]}),
        );
        Value::Object(line).to_string()
    }

    #[must_use]
    pub fn assistant(&self, at_ms: i64, response: &Response<'_>, text: &str) -> String {
        let mut line = self.base("assistant", at_ms);
        line.insert("requestId".into(), json!(response.request_id));
        let t = response.tokens;
        line.insert(
            "message".into(),
            json!({
                "id": response.message_id,
                "type": "message",
                "role": "assistant",
                "model": response.model,
                "content": [{"type": "text", "text": text}],
                "usage": {
                    "input_tokens": t.input,
                    "output_tokens": t.output,
                    "cache_read_input_tokens": t.cache_read,
                    "cache_creation_input_tokens": t.cache_creation_5m + t.cache_creation_1h,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": t.cache_creation_5m,
                        "ephemeral_1h_input_tokens": t.cache_creation_1h,
                    },
                    "service_tier": "standard",
                    "speed": "standard",
                    "inference_geo": "global",
                },
            }),
        );
        Value::Object(line).to_string()
    }

    #[must_use]
    pub fn other(&self, at_ms: i64, kind: &str, text: &str) -> String {
        let mut line = self.base(kind, at_ms);
        line.insert("body".into(), json!(text));
        Value::Object(line).to_string()
    }
}

pub struct Response<'a> {
    pub message_id: &'a str,
    pub request_id: &'a str,
    pub model: &'a str,
    pub tokens: Tokens,
}

#[must_use]
pub fn cost_state(at_ms: i64, models: &BTreeMap<String, (Tokens, f64)>) -> String {
    let mut usage = serde_json::Map::new();
    let mut total = 0.0;
    for (model, (t, cost)) in models {
        total += cost;
        usage.insert(
            model.clone(),
            json!({
                "inputTokens": t.input,
                "outputTokens": t.output,
                "cacheReadInputTokens": t.cache_read,
                "cacheCreationInputTokens": t.cache_creation_5m + t.cache_creation_1h,
                "cacheCreationEphemeral5mInputTokens": t.cache_creation_5m,
                "cacheCreationEphemeral1hInputTokens": t.cache_creation_1h,
                "costUSD": cost,
            }),
        );
    }
    json!({
        "type": "cost-state",
        "timestamp": iso_ms(at_ms),
        "totalCostUSD": total,
        "modelUsage": usage,
    })
    .to_string()
}

#[must_use]
pub fn project_folder_name(cwd: &str) -> String {
    cwd.replace(['/', '.'], "-")
}
