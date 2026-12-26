use super::AggregateSlice;

const BLOCK_MS: i64 = 900_000;
const IDLE_GAP_MS: i64 = 300_000;

#[derive(Debug, Clone, Default)]
pub struct TurnSpan {
    pub agent: String,
    pub session_id: String,
    pub turn_id: String,
    pub prompt_id: Option<String>,
    pub prompt_line: Option<String>,
    pub timestamps: Vec<i64>,
    pub model: String,
    pub is_long_context: bool,
    pub cwd: Option<String>,
    pub project_root: Option<String>,
    pub is_protected: bool,
    pub data_folder: String,
    pub reader_version: u32,
}

impl TurnSpan {
    #[must_use]
    pub fn has_above_floor(&self, floor_ms: Option<i64>) -> bool {
        floor_ms.is_none_or(|floor| self.timestamps.iter().any(|&ts| ts >= floor))
    }

    #[must_use]
    pub fn has_below_floor(&self, floor_ms: Option<i64>) -> bool {
        floor_ms.is_some_and(|floor| self.timestamps.iter().any(|&ts| ts < floor))
    }

    #[must_use]
    pub fn above_floor(&self, floor_ms: Option<i64>) -> Option<Self> {
        let Some(floor) = floor_ms else {
            return Some(self.clone());
        };
        let timestamps: Vec<i64> = self
            .timestamps
            .iter()
            .copied()
            .filter(|&ts| ts >= floor)
            .collect();
        if timestamps.is_empty() {
            return None;
        }
        Some(Self {
            timestamps,
            ..self.clone()
        })
    }

    #[must_use]
    pub fn slices(&self) -> Vec<AggregateSlice> {
        self.slices_from(None)
    }

    #[must_use]
    pub fn slices_from(&self, from_ms: Option<i64>) -> Vec<AggregateSlice> {
        let mut times: Vec<i64> = match from_ms {
            Some(from) => std::iter::once(from)
                .chain(self.timestamps.iter().copied().filter(|t| *t >= from))
                .collect(),
            None => self.timestamps.clone(),
        };
        times.sort_unstable();
        times.dedup();
        let (Some(&t_start), Some(&t_end)) = (times.first(), times.last()) else {
            return Vec::new();
        };

        let gaps: Vec<(i64, i64)> = times
            .windows(2)
            .filter(|pair| pair[1] - pair[0] > IDLE_GAP_MS)
            .map(|pair| (pair[0], pair[1]))
            .collect();

        let mut slices = Vec::new();
        let mut block = (t_start / BLOCK_MS) * BLOCK_MS;
        let last_block = (t_end / BLOCK_MS) * BLOCK_MS;
        while block <= last_block {
            let slice_start = t_start.max(block);
            let slice_end = t_end.min(block + BLOCK_MS);
            if slice_end >= slice_start {
                let idle_ms: i64 = gaps
                    .iter()
                    .map(|&(gap_start, gap_end)| {
                        (gap_end.min(slice_end) - gap_start.max(slice_start)).max(0)
                    })
                    .sum();
                let duration_ms = slice_end - slice_start;
                slices.push(AggregateSlice {
                    agent: self.agent.clone(),
                    session_id: self.session_id.clone(),
                    turn_id: self.turn_id.clone(),
                    model: self.model.clone(),
                    is_subagent: false,
                    is_long_context: self.is_long_context,
                    block_start_utc: block,
                    duration_ms: duration_ms.cast_unsigned(),
                    active_duration_ms: (duration_ms - idle_ms).max(0).cast_unsigned(),
                    prompt_line: self.prompt_line.clone(),
                    cwd: self.cwd.clone(),
                    project_root: self.project_root.clone(),
                    is_protected: self.is_protected,
                    turn_start_ms: Some(t_start),
                    data_folder: self.data_folder.clone(),
                    reader_version: self.reader_version,
                });
            }
            block += BLOCK_MS;
        }
        slices
    }
}
