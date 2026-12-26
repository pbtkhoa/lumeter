use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Agent {
    ClaudeCode,
    CodexCli,
    Antigravity,
}

impl Agent {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::CodexCli => "Codex CLI",
            Agent::Antigravity => "Antigravity",
        }
    }

    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude",
            Agent::CodexCli => "codex",
            Agent::Antigravity => "antigravity",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_5m: u64,
    pub cache_creation_1h: u64,
}

impl Usage {
    #[must_use]
    pub fn total_tokens(self) -> u64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_tokens
            + self.cache_creation_5m
            + self.cache_creation_1h
    }

    #[must_use]
    pub fn cache_write_tokens(self) -> u64 {
        self.cache_creation_5m + self.cache_creation_1h
    }

    pub fn add(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_creation_5m += other.cache_creation_5m;
        self.cache_creation_1h += other.cache_creation_1h;
    }

    #[must_use]
    pub fn saturating_sub(self, other: Usage) -> Usage {
        Usage {
            input_tokens: self.input_tokens.saturating_sub(other.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(other.output_tokens),
            cache_read_tokens: self
                .cache_read_tokens
                .saturating_sub(other.cache_read_tokens),
            cache_creation_5m: self
                .cache_creation_5m
                .saturating_sub(other.cache_creation_5m),
            cache_creation_1h: self
                .cache_creation_1h
                .saturating_sub(other.cache_creation_1h),
        }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_creation_5m == 0
            && self.cache_creation_1h == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCursor {
    pub path: String,
    pub inode: u64,
    pub size: u64,
    pub mtime: i64,
    pub offset: u64,
    pub counted_to: u64,
    pub last_timestamp: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatHealth {
    pub agent: String,
    pub version: String,
    pub sessions_with_turns: u64,
    pub sessions_without_usage: u64,
    pub malformed_lines: u64,
}

impl FormatHealth {
    pub const FEWEST_SESSIONS_WITHOUT_USAGE: u64 = 3;

    #[must_use]
    pub fn may_have_changed(&self) -> bool {
        self.malformed_lines > 0
            || (self.sessions_without_usage >= Self::FEWEST_SESSIONS_WITHOUT_USAGE
                && self.sessions_without_usage * 2 >= self.sessions_with_turns)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadError {
    pub data_folder: String,
    pub file: String,
    pub line: u64,
    pub kind: String,
    pub created_at: i64,
}
