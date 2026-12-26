use std::collections::BTreeMap;
use std::ops::AddAssign;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation_5m: u64,
    pub cache_creation_1h: u64,
}

impl AddAssign for Tokens {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_creation_5m += other.cache_creation_5m;
        self.cache_creation_1h += other.cache_creation_1h;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTotals {
    pub sessions: u64,
    pub turns: u64,
    pub requests: u64,
    pub models: BTreeMap<String, Tokens>,
    pub background: BTreeMap<String, Tokens>,
}

impl AgentTotals {
    pub fn request(&mut self, model: &str, tokens: Tokens) {
        self.requests += 1;
        *self.models.entry(model.to_string()).or_default() += tokens;
    }

    pub fn background(&mut self, model: &str, tokens: Tokens) {
        *self.background.entry(model.to_string()).or_default() += tokens;
    }

    pub fn add(&mut self, other: &Self) {
        self.sessions += other.sessions;
        self.turns += other.turns;
        self.requests += other.requests;
        for (model, tokens) in &other.models {
            *self.models.entry(model.clone()).or_default() += *tokens;
        }
        for (model, tokens) in &other.background {
            self.background(model, *tokens);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bytes {
    pub claude_main: u64,
    pub claude_subagent: u64,
    pub codex: u64,
    pub antigravity: u64,
}

impl Bytes {
    #[must_use]
    pub fn total(&self) -> u64 {
        self.claude_main + self.claude_subagent + self.codex + self.antigravity
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub seed: u64,
    pub target_bytes: u64,
    pub end: String,
    pub bytes: Bytes,
    pub agents: BTreeMap<String, AgentTotals>,
}

impl Answer {
    pub fn agent(&mut self, name: &str) -> &mut AgentTotals {
        self.agents.entry(name.to_string()).or_default()
    }
}

impl From<Tokens> for lumeter::model::Usage {
    fn from(t: Tokens) -> Self {
        Self {
            input_tokens: t.input,
            output_tokens: t.output,
            cache_read_tokens: t.cache_read,
            cache_creation_5m: t.cache_creation_5m,
            cache_creation_1h: t.cache_creation_1h,
        }
    }
}
