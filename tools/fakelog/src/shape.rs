use fakeindex::Rng;

use crate::answer::Tokens;

pub const MIB: u64 = 1 << 20;
pub const CI_BYTES: u64 = 500 * MIB;
pub const REFERENCE_BYTES: u64 = 9 * 1024 * MIB;
pub const DAYS: i64 = 30;
pub const SUBAGENT_SHARE: f64 = 0.78;
pub const OTHER_AGENT_SHARE: f64 = 0.001;
pub const OTHER_AGENT_MIN_SESSIONS: u64 = 3;
pub const BYTES_PER_RESPONSE: u64 = 49_000;
pub const COST_STATE_SHARE: f64 = 0.9;
pub const BACKGROUND_SHARE: f64 = 0.3;

#[must_use]
pub fn parse_size(text: &str) -> Option<u64> {
    match text {
        "ci" => Some(CI_BYTES),
        "reference" => Some(REFERENCE_BYTES),
        mib => mib.parse::<u64>().ok().filter(|n| *n > 0).map(|n| n * MIB),
    }
}

fn sample(rng: &mut Rng, median: f64, p90: f64, low: f64, high: f64) -> f64 {
    let sigma = (p90 / median).ln() / 1.2816;
    rng.log_normal(median, sigma).clamp(low, high)
}

pub fn main_transcript_bytes(rng: &mut Rng, left: u64) -> u64 {
    let high = (left as f64 * (1.0 - SUBAGENT_SHARE)).max(64.0 * 1024.0);
    sample(rng, 1.7e6, 14e6, 64.0 * 1024.0, high.min(400e6)) as u64
}

pub fn subagent_file_sizes(rng: &mut Rng, total: u64) -> Vec<u64> {
    let mut sizes = Vec::new();
    let mut left = total;
    while left > 0 && sizes.len() < 256 {
        let size = (sample(rng, 2.4e6, 10.1e6, 64.0 * 1024.0, 400e6) as u64).min(left);
        sizes.push(size);
        left -= size;
    }
    if left > 0
        && let Some(last) = sizes.last_mut()
    {
        *last += left;
    }
    sizes
}

pub fn turns(rng: &mut Rng) -> usize {
    sample(rng, 2.0, 8.0, 1.0, 95.0).round() as usize
}

pub fn weights(rng: &mut Rng, count: usize, sigma: f64) -> Vec<f64> {
    (0..count).map(|_| rng.log_normal(1.0, sigma)).collect()
}

#[must_use]
pub fn split(total: u64, weights: &[f64], at_least: u64) -> Vec<u64> {
    let sum: f64 = weights.iter().sum::<f64>().max(f64::MIN_POSITIVE);
    weights
        .iter()
        .map(|w| ((total as f64 * w / sum).round() as u64).max(at_least))
        .collect()
}

#[must_use]
pub fn responses_for(bytes: u64) -> u64 {
    (bytes / BYTES_PER_RESPONSE).max(1)
}

pub fn response_gap_ms(rng: &mut Rng) -> i64 {
    rng.log_normal(9_000.0, 0.8).clamp(1_000.0, 300_000.0) as i64
}

pub fn turn_gap_ms(rng: &mut Rng) -> i64 {
    rng.log_normal(240_000.0, 1.2)
        .clamp(20_000.0, 6.0 * 3_600_000.0) as i64
}

pub fn codex_text_bytes(rng: &mut Rng) -> usize {
    rng.log_normal(1_500.0, 0.8).clamp(40.0, 40_000.0) as usize
}

pub fn antigravity_call_text_bytes(rng: &mut Rng) -> usize {
    rng.log_normal(800.0, 0.8).clamp(40.0, 20_000.0) as usize
}

pub fn antigravity_tool_text_bytes(rng: &mut Rng) -> usize {
    rng.log_normal(500.0, 0.8).clamp(40.0, 20_000.0) as usize
}

pub fn assistant_text_bytes(rng: &mut Rng) -> usize {
    rng.log_normal(2_000.0, 0.8).clamp(40.0, 60_000.0) as usize
}

pub fn claude_tokens(rng: &mut Rng, subagent: bool) -> Tokens {
    let input = if rng.chance(0.1) {
        rng.between(2_000, 20_000)
    } else {
        rng.between(1, 12)
    } as u64;
    let created = if rng.chance(0.15) {
        0
    } else {
        rng.between(100, 8_000) as u64
    };
    Tokens {
        input,
        output: rng.log_normal(300.0, 1.0).clamp(1.0, 32_000.0) as u64,
        cache_read: rng.between(15_000, 150_000) as u64,
        cache_creation_5m: if subagent { created } else { 0 },
        cache_creation_1h: if subagent { 0 } else { created },
    }
}

pub fn background_tokens(rng: &mut Rng) -> Tokens {
    Tokens {
        input: rng.between(2_000, 20_000) as u64,
        output: rng.between(100, 2_000) as u64,
        ..Tokens::default()
    }
}

pub fn codex_tokens(rng: &mut Rng) -> Tokens {
    Tokens {
        input: rng.between(200, 6_000) as u64,
        output: rng.log_normal(400.0, 0.9).clamp(1.0, 32_000.0) as u64,
        cache_read: rng.between(2_000, 60_000) as u64,
        ..Tokens::default()
    }
}

pub fn antigravity_tokens(rng: &mut Rng) -> Tokens {
    Tokens {
        input: rng.between(3_000, 40_000) as u64,
        output: rng.log_normal(300.0, 0.9).clamp(1.0, 32_000.0) as u64,
        cache_read: rng.between(0, 30_000) as u64,
        ..Tokens::default()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum FillerLine {
    ToolResult,
    Attachment,
    ApiRequest,
    ApiRequestBlob,
    ApiRequestShape,
    Snapshot,
}

impl FillerLine {
    const ALL: [(Self, f64, f64); 6] = [
        (Self::ToolResult, 224_532.0, 18_300.0),
        (Self::Attachment, 138_920.0, 7_500.0),
        (Self::ApiRequest, 184_401.0, 3_100.0),
        (Self::ApiRequestBlob, 91_987.0, 15_400.0),
        (Self::ApiRequestShape, 3_607.0, 61_000.0),
        (Self::Snapshot, 158_458.0, 320.0),
    ];

    pub fn pick(rng: &mut Rng) -> (Self, usize) {
        let counts = Self::ALL.map(|(_, count, _)| count);
        let (kind, _, mean) = Self::ALL[rng.weighted(&counts)];
        let bytes = rng.log_normal(mean / 1.65, 1.0).clamp(16.0, 500_000.0) as usize;
        (kind, bytes)
    }

    #[must_use]
    pub fn line_type(self) -> &'static str {
        match self {
            Self::ToolResult => "user",
            Self::Attachment => "attachment",
            Self::ApiRequest => "api-request",
            Self::ApiRequestBlob => "api-request-blob",
            Self::ApiRequestShape => "api-request-shape",
            Self::Snapshot => "file-history-snapshot",
        }
    }
}
