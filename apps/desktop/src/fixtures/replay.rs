//! Deterministic streaming replay scripts, cursor state, and environment scenario parsing.

use crate::StartupError;
use std::time::{Duration, Instant};

/// Default historical turn count for the stress fixture.
const DEFAULT_STRESS_HISTORY_TURNS: usize = 1_000;

/// Minimum allowed historical turn count parsed from `HARN_DESKTOP_STRESS_TURNS`.
const MIN_STRESS_HISTORY_TURNS: usize = 1;

/// Maximum allowed historical turn count parsed from `HARN_DESKTOP_STRESS_TURNS`.
const MAX_STRESS_HISTORY_TURNS: usize = 5_000;

/// Default hunk line count for the stress Diff fixture.
const DEFAULT_STRESS_DIFF_LINES: usize = 50_000;

/// Minimum allowed hunk line count parsed from `HARN_DESKTOP_DIFF_LINES`.
const MIN_STRESS_DIFF_LINES: usize = 1;

/// Maximum allowed hunk line count parsed from `HARN_DESKTOP_DIFF_LINES`.
const MAX_STRESS_DIFF_LINES: usize = 200_000;

/// Default interval in milliseconds between replayed streaming events.
const DEFAULT_REPLAY_INTERVAL_MS: u64 = 28;

/// Minimum allowed interval in milliseconds parsed from `HARN_DESKTOP_REPLAY_MS`.
const MIN_REPLAY_INTERVAL_MS: u64 = 5;

/// Maximum allowed interval in milliseconds parsed from `HARN_DESKTOP_REPLAY_MS`.
const MAX_REPLAY_INTERVAL_MS: u64 = 1_000;

/// Minimum allowed interval in milliseconds parsed from `HARN_DESKTOP_DIFF_REFRESH_MS`.
const MIN_DIFF_REFRESH_INTERVAL_MS: u64 = 100;

/// Maximum allowed interval in milliseconds parsed from `HARN_DESKTOP_DIFF_REFRESH_MS`.
const MAX_DIFF_REFRESH_INTERVAL_MS: u64 = 10_000;

/// Number of timed background Diff refreshes emitted when `HARN_DESKTOP_DIFF_REFRESH_MS` is set.
pub(crate) const DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT: usize = 5;

/// Environment variable selecting the startup fixture scenario without adding demo UI controls.
const SCENARIO_ENV_VAR: &str = "HARN_DESKTOP_SCENARIO";

/// Environment variable overriding the historical turn count for `stress` runs.
const STRESS_TURNS_ENV_VAR: &str = "HARN_DESKTOP_STRESS_TURNS";

/// Environment variable overriding the target hunk line count for structured Diff fixtures.
const DIFF_LINES_ENV_VAR: &str = "HARN_DESKTOP_DIFF_LINES";

/// Environment variable enabling periodic background Diff refreshes in milliseconds.
const DIFF_REFRESH_INTERVAL_ENV_VAR: &str = "HARN_DESKTOP_DIFF_REFRESH_MS";

/// Environment variable overriding the per-event replay timer interval in milliseconds.
const REPLAY_INTERVAL_ENV_VAR: &str = "HARN_DESKTOP_REPLAY_MS";

/// Structured Diff fixture profile loaded alongside the reading stage scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffFixtureProfile {
    /// Lightweight baseline Diff covering added, modified, and deleted files.
    Baseline,
    /// Small control Diff (~120 lines) covering all four statuses, CJK/tabs, and long lines.
    SmallControl,
    /// Deterministic multi-file, multi-hunk stress Diff with an exact target line count.
    Stress {
        /// Exact total number of hunk content lines generated across all files.
        target_lines: usize,
    },
}

/// Complete startup scenario combining conversation replay, Diff load profile, and optional
/// background Diff refreshes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkbenchScenario {
    /// Conversation history and streaming replay configuration.
    pub(crate) replay: ReplayScenario,
    /// Structured Diff dataset loaded into the inspector panel.
    pub(crate) diff: DiffFixtureProfile,
    /// Optional interval for bounded background Diff refresh cycles.
    pub(crate) diff_refresh_interval: Option<Duration>,
}

impl WorkbenchScenario {
    /// Returns the clean baseline workbench scenario with no background timers.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn baseline() -> Self {
        Self {
            replay: ReplayScenario::Baseline,
            diff: DiffFixtureProfile::Baseline,
            diff_refresh_interval: None,
        }
    }

    /// Selects fixtures only for explicit, recognized scenarios.
    pub(crate) fn from_env() -> Result<Option<Self>, StartupError> {
        let scenario = std::env::var_os(SCENARIO_ENV_VAR);
        let raw = scenario
            .as_deref()
            .map(|s| {
                s.to_str()
                    .ok_or_else(|| StartupError(format!("{SCENARIO_ENV_VAR} must be valid UTF-8")))
            })
            .transpose()?;
        let Some(scenario) = Self::selected(raw)? else {
            return Ok(None);
        };
        let turns = std::env::var(STRESS_TURNS_ENV_VAR).ok();
        let diff_lines = std::env::var(DIFF_LINES_ENV_VAR).ok();
        let diff_refresh_ms = std::env::var(DIFF_REFRESH_INTERVAL_ENV_VAR).ok();
        Ok(Some(Self::parse(
            Some(scenario),
            turns.as_deref(),
            diff_lines.as_deref(),
            diff_refresh_ms.as_deref(),
        )))
    }

    fn selected(raw: Option<&str>) -> Result<Option<&str>, StartupError> {
        let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let names = [
            "baseline",
            "replay",
            "small",
            "stress",
            "diff-small",
            "diff-stress",
        ];
        if names.iter().any(|name| value.eq_ignore_ascii_case(name)) {
            Ok(Some(value))
        } else {
            Err(StartupError(format!(
                "Invalid {SCENARIO_ENV_VAR}={value:?}. Expected one of {}",
                names.join(", ")
            )))
        }
    }

    /// Parses a [`WorkbenchScenario`] from raw optional environment variable strings.
    #[must_use]
    pub(crate) fn parse(
        scenario_raw: Option<&str>,
        turns_raw: Option<&str>,
        diff_lines_raw: Option<&str>,
        diff_refresh_ms_raw: Option<&str>,
    ) -> Self {
        let trimmed = scenario_raw.map(str::trim);
        let parsed_diff_lines = diff_lines_raw
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .map(|count| count.clamp(MIN_STRESS_DIFF_LINES, MAX_STRESS_DIFF_LINES));
        let diff_refresh_interval = diff_refresh_ms_raw
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .map(|ms| {
                Duration::from_millis(
                    ms.clamp(MIN_DIFF_REFRESH_INTERVAL_MS, MAX_DIFF_REFRESH_INTERVAL_MS),
                )
            });

        let (replay, default_diff) = match trimmed {
            Some(value)
                if value.eq_ignore_ascii_case("replay") || value.eq_ignore_ascii_case("small") =>
            {
                (
                    ReplayScenario::ReplaySmall,
                    DiffFixtureProfile::SmallControl,
                )
            }
            Some(value) if value.eq_ignore_ascii_case("diff-small") => {
                (ReplayScenario::Baseline, DiffFixtureProfile::SmallControl)
            }
            Some(value) if value.eq_ignore_ascii_case("diff-stress") => (
                ReplayScenario::Baseline,
                DiffFixtureProfile::Stress {
                    target_lines: DEFAULT_STRESS_DIFF_LINES,
                },
            ),
            Some(value) if value.eq_ignore_ascii_case("stress") => (
                ReplayScenario::parse(Some("stress"), turns_raw),
                DiffFixtureProfile::Stress {
                    target_lines: DEFAULT_STRESS_DIFF_LINES,
                },
            ),
            _ => (ReplayScenario::Baseline, DiffFixtureProfile::Baseline),
        };

        let diff = match parsed_diff_lines {
            Some(target_lines) => DiffFixtureProfile::Stress { target_lines },
            None => default_diff,
        };

        Self {
            replay,
            diff,
            diff_refresh_interval,
        }
    }
}

/// Startup scenario controlling which fixture dataset and replay run the desktop opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplayScenario {
    /// Clean baseline workbench with no automatic streaming replay.
    Baseline,
    /// Small control history fixture paired with the deterministic streaming replay.
    ReplaySmall,
    /// Large historical turn fixture paired with the deterministic streaming replay.
    Stress {
        /// Number of completed historical turns populated before the streamed turn starts.
        history_turns: usize,
    },
}

impl ReplayScenario {
    /// Parses a startup scenario from raw optional environment variable strings.
    #[must_use]
    pub(crate) fn parse(raw: Option<&str>, turns_raw: Option<&str>) -> Self {
        let Some(value) = raw.map(str::trim) else {
            return Self::Baseline;
        };
        if value.eq_ignore_ascii_case("replay") || value.eq_ignore_ascii_case("small") {
            return Self::ReplaySmall;
        }
        if value.eq_ignore_ascii_case("stress") {
            let parsed = turns_raw
                .and_then(|raw_turns| raw_turns.trim().parse::<usize>().ok())
                .unwrap_or(DEFAULT_STRESS_HISTORY_TURNS)
                .clamp(MIN_STRESS_HISTORY_TURNS, MAX_STRESS_HISTORY_TURNS);
            return Self::Stress {
                history_turns: parsed,
            };
        }
        Self::Baseline
    }
}

/// Reads the replay event interval from `HARN_DESKTOP_REPLAY_MS`, clamped to a safe range.
#[must_use]
pub(crate) fn replay_interval_from_env() -> Duration {
    let raw = std::env::var(REPLAY_INTERVAL_ENV_VAR).ok();
    parse_replay_interval(raw.as_deref())
}

/// Parses a replay interval in milliseconds, clamping invalid or out-of-range values safely.
#[must_use]
fn parse_replay_interval(raw: Option<&str>) -> Duration {
    let millis = raw
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_REPLAY_INTERVAL_MS)
        .clamp(MIN_REPLAY_INTERVAL_MS, MAX_REPLAY_INTERVAL_MS);
    Duration::from_millis(millis)
}

/// Tool category for a replayed `WorkRail` step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplayStepKind {
    /// File read / inspect step.
    Read,
    /// Shell command step.
    Shell,
}

/// Single ordered event emitted by a [`StreamingReplayScript`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReplayEvent {
    /// Appends a new streaming turn to the active thread.
    StartTurn {
        /// Stable turn identifier.
        turn_id: String,
        /// User prompt displayed above the streamed response.
        prompt: String,
        /// Initial collapsed `WorkRail` summary label.
        work_summary: String,
    },
    /// Adds a tool step to the active streaming turn's `WorkRail`.
    AddWorkStep {
        /// Stable step identifier unique inside the turn.
        step_id: String,
        /// Tool category for icon rendering.
        kind: ReplayStepKind,
        /// Short summary line shown in the rail.
        summary: String,
        /// Initial live status detail.
        detail: String,
    },
    /// Appends a streamed output chunk to an existing `WorkRail` step.
    AppendToolOutput {
        /// Target step identifier inside the active turn.
        step_id: String,
        /// Text chunk appended to the step's monospace output buffer.
        chunk: String,
    },
    /// Marks a `WorkRail` step as completed with its final detail label.
    CompleteWorkStep {
        /// Target step identifier inside the active turn.
        step_id: String,
        /// Final completion detail (for example, `"exit 0 · 1.4s"`).
        detail: String,
    },
    /// Updates the active turn's collapsed `WorkRail` summary text.
    UpdateWorkSummary(String),
    /// Appends a raw Markdown chunk to the active turn's response body.
    AppendMarkdown(String),
    /// Completes the active streaming turn and reveals its footer metadata.
    FinishTurn {
        /// Final collapsed `WorkRail` summary label.
        work_summary: String,
        /// Usage metadata displayed in the completed turn footer.
        usage_label: String,
    },
}

/// Fixed ordered replay sequence exercising streaming reading invariants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StreamingReplayScript {
    events: Vec<ReplayEvent>,
}

impl StreamingReplayScript {
    /// Builds the standard script covering fragmented Chinese prose, split GFM tables,
    /// unclosed-to-closed fenced code blocks (Rust + Shell), and interleaved tool output.
    #[must_use]
    pub(crate) fn standard() -> Self {
        let events = vec![
            ReplayEvent::StartTurn {
                turn_id: "replay-turn-stream".to_owned(),
                prompt: "按固定顺序回放分片的中文段落、GFM 表格、未闭合代码块与实时工具输出。"
                    .to_owned(),
                work_summary: "Working…".to_owned(),
            },
            ReplayEvent::AddWorkStep {
                step_id: "replay-step-read".to_owned(),
                kind: ReplayStepKind::Read,
                summary: "apps/desktop/src/workbench/stage.rs".to_owned(),
                detail: "reading".to_owned(),
            },
            ReplayEvent::CompleteWorkStep {
                step_id: "replay-step-read".to_owned(),
                detail: "286 lines".to_owned(),
            },
            ReplayEvent::AddWorkStep {
                step_id: "replay-step-shell".to_owned(),
                kind: ReplayStepKind::Shell,
                summary: "cargo test --offline -p harn-desktop".to_owned(),
                detail: "running".to_owned(),
            },
            // Fragmented Chinese paragraph split across punctuation, bold delimiters, and inline code.
            ReplayEvent::AppendMarkdown("流式阅读舞台已切换为 ".to_owned()),
            ReplayEvent::AppendMarkdown("`MessageScroller`".to_owned()),
            ReplayEvent::AppendMarkdown("，重点保障 **阅读位置".to_owned()),
            ReplayEvent::AppendMarkdown("优先于实时更新**，".to_owned()),
            ReplayEvent::AppendMarkdown("在高频分片到达时仍可稳定选区、".to_owned()),
            ReplayEvent::AppendMarkdown("复制跨段文本并保留已展开的工具步骤。\n\n".to_owned()),
            ReplayEvent::AppendToolOutput {
                step_id: "replay-step-shell".to_owned(),
                chunk: "   Compiling harn-desktop v0.1.0\n".to_owned(),
            },
            // Second Chinese paragraph verifying mid-phrase splits and inline punctuation.
            ReplayEvent::AppendMarkdown("当用户主动向上滚动后，".to_owned()),
            ReplayEvent::AppendMarkdown("列表会立即脱离跟随态；".to_owned()),
            ReplayEvent::AppendMarkdown("后续增量仅触发末尾活跃行重测，".to_owned()),
            ReplayEvent::AppendMarkdown("不会把视口强行拉回底部。\n\n".to_owned()),
            ReplayEvent::AppendToolOutput {
                step_id: "replay-step-shell".to_owned(),
                chunk: "    Finished `test` profile [unoptimized + debuginfo]\n".to_owned(),
            },
            // Fragmented GFM table: header row -> delimiter row -> partial data rows.
            ReplayEvent::AppendMarkdown("| 场景 | 预期行为 | 验收状态 |\n".to_owned()),
            ReplayEvent::AppendMarkdown("| --- | --- | --- |\n".to_owned()),
            ReplayEvent::AppendMarkdown("| 跟随底部 | 新分片到达后".to_owned()),
            ReplayEvent::AppendMarkdown("自动贴底 | 已覆盖 |\n".to_owned()),
            ReplayEvent::AppendMarkdown("| 主动上滚 | 立即脱离并保持".to_owned()),
            ReplayEvent::AppendMarkdown("当前锚点 | 已覆盖 |\n".to_owned()),
            ReplayEvent::AppendMarkdown("| 跨段复制 | 与一次性渲染".to_owned()),
            ReplayEvent::AppendMarkdown("逐字节一致 | 校验中 |\n\n".to_owned()),
            ReplayEvent::UpdateWorkSummary("Running verification…".to_owned()),
            ReplayEvent::AppendToolOutput {
                step_id: "replay-step-shell".to_owned(),
                chunk: "running 36 tests\n".to_owned(),
            },
            // Unclosed fenced Rust code block streamed across multiple chunks before closing.
            ReplayEvent::AppendMarkdown("```rust\n".to_owned()),
            ReplayEvent::AppendMarkdown("// 未闭合代码块期间保持可读，不丢失前缀\n".to_owned()),
            ReplayEvent::AppendMarkdown("pub fn should_follow_tail(".to_owned()),
            ReplayEvent::AppendMarkdown("scrolled_up: bool) -> bool {\n".to_owned()),
            ReplayEvent::AppendToolOutput {
                step_id: "replay-step-shell".to_owned(),
                chunk: "test streaming::follow_tail ... ok\n".to_owned(),
            },
            ReplayEvent::AppendMarkdown("    !scrolled_up\n".to_owned()),
            ReplayEvent::AppendMarkdown("}\n".to_owned()),
            ReplayEvent::AppendMarkdown("```\n\n".to_owned()),
            // Shell fenced code block exercising `#` comment highlighting.
            ReplayEvent::AppendMarkdown("```sh\n".to_owned()),
            ReplayEvent::AppendMarkdown("# 复现本地流式回放\n".to_owned()),
            ReplayEvent::AppendMarkdown("HARN_DESKTOP_SCENARIO=replay ".to_owned()),
            ReplayEvent::AppendMarkdown("cargo run --offline -p harn-desktop\n".to_owned()),
            ReplayEvent::AppendMarkdown("```\n\n".to_owned()),
            ReplayEvent::AppendToolOutput {
                step_id: "replay-step-shell".to_owned(),
                chunk: "test result: ok. 36 passed; 0 failed\n".to_owned(),
            },
            ReplayEvent::CompleteWorkStep {
                step_id: "replay-step-shell".to_owned(),
                detail: "exit 0 · 1.4s".to_owned(),
            },
            ReplayEvent::AppendMarkdown("回放结束：请对照一次性渲染的完整文本，".to_owned()),
            ReplayEvent::AppendMarkdown("确认中文段落、表格与代码块的复制内容一致。".to_owned()),
            ReplayEvent::FinishTurn {
                work_summary: "Worked for 3s".to_owned(),
                usage_label: "9.2k in · 780 out".to_owned(),
            },
        ];
        Self { events }
    }

    /// Returns the ordered slice of replay events.
    #[must_use]
    pub(crate) fn events(&self) -> &[ReplayEvent] {
        &self.events
    }

    /// Returns the exact concatenated Markdown produced by all [`ReplayEvent::AppendMarkdown`]
    /// chunks in order.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn expected_full_markdown(&self) -> String {
        let mut full = String::new();
        for event in &self.events {
            if let ReplayEvent::AppendMarkdown(chunk) = event {
                full.push_str(chunk);
            }
        }
        full
    }

    /// Returns the exact concatenated tool output produced for `step_id`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn expected_tool_output(&self, step_id: &str) -> String {
        let mut full = String::new();
        for event in &self.events {
            if let ReplayEvent::AppendToolOutput {
                step_id: target,
                chunk,
            } = event
                && target == step_id
            {
                full.push_str(chunk);
            }
        }
        full
    }
}

/// Timer-free deterministic cursor stepping through a [`StreamingReplayScript`].
#[derive(Debug, Clone)]
pub(crate) struct StreamingReplayCursor {
    script: StreamingReplayScript,
    next_index: usize,
}

impl StreamingReplayCursor {
    /// Creates a cursor positioned at the first event of `script`.
    #[must_use]
    pub(crate) fn new(script: StreamingReplayScript) -> Self {
        Self {
            script,
            next_index: 0,
        }
    }

    /// Returns the next event and advances the cursor, or `None` once finished.
    pub(crate) fn next_event(&mut self) -> Option<&ReplayEvent> {
        let event = self.script.events().get(self.next_index)?;
        self.next_index += 1;
        Some(event)
    }

    /// Returns the number of events already yielded by this cursor.
    #[must_use]
    pub(crate) const fn applied_count(&self) -> usize {
        self.next_index
    }

    /// Returns the total number of events in the underlying script.
    #[must_use]
    pub(crate) fn total_events(&self) -> usize {
        self.script.events().len()
    }

    /// Returns whether every event in the script has been yielded.
    #[must_use]
    pub(crate) fn is_finished(&self) -> bool {
        self.next_index >= self.script.events().len()
    }
}

/// Elapsed timing accumulator for deterministic streaming replay scenarios.
#[derive(Default)]
pub(crate) struct ReplayTimingStats {
    started_at: Option<Instant>,
    event_durations_us: Vec<u64>,
}

impl ReplayTimingStats {
    /// Marks the start timestamp for a replay scenario run.
    pub(crate) fn start(&mut self) {
        self.started_at = Some(Instant::now());
    }

    /// Records the microsecond duration of a single applied replay event.
    pub(crate) fn record(&mut self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.event_durations_us.push(micros);
    }

    /// Returns `(total_ms, p50_us, p95_us, max_us)` timing percentiles across recorded events.
    #[must_use]
    pub(crate) fn summary(&self) -> (u64, u64, u64, u64) {
        let total_ms = self.started_at.map_or(0, |start| {
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        if self.event_durations_us.is_empty() {
            return (total_ms, 0, 0, 0);
        }
        let mut sorted = self.event_durations_us.clone();
        sorted.sort_unstable();
        let p50 = sorted[sorted.len() / 2];
        let p95 = sorted[(sorted.len().saturating_sub(1)) * 95 / 100];
        let max = *sorted.last().unwrap_or(&0);
        (total_ms, p50, p95, max)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        DEFAULT_REPLAY_INTERVAL_MS, DEFAULT_STRESS_DIFF_LINES, DEFAULT_STRESS_HISTORY_TURNS,
        DiffFixtureProfile, ReplayEvent, ReplayScenario, StreamingReplayCursor,
        StreamingReplayScript, WorkbenchScenario, parse_replay_interval,
    };

    #[test]
    fn only_explicit_known_scenarios_enable_fixtures() {
        assert_eq!(WorkbenchScenario::selected(None).unwrap(), None);
        assert_eq!(WorkbenchScenario::selected(Some("  ")).unwrap(), None);
        for name in [
            "baseline",
            "replay",
            "small",
            "stress",
            "diff-small",
            "diff-stress",
        ] {
            assert_eq!(WorkbenchScenario::selected(Some(name)).unwrap(), Some(name));
        }
        assert!(
            WorkbenchScenario::selected(Some("unknown"))
                .unwrap_err()
                .to_string()
                .contains(super::SCENARIO_ENV_VAR)
        );
    }

    #[test]
    fn scenario_parsing_defaults_and_clamps_safely() {
        assert_eq!(ReplayScenario::parse(None, None), ReplayScenario::Baseline);
        assert_eq!(
            ReplayScenario::parse(Some("unknown"), None),
            ReplayScenario::Baseline
        );
        assert_eq!(
            ReplayScenario::parse(Some("replay"), None),
            ReplayScenario::ReplaySmall
        );
        assert_eq!(
            ReplayScenario::parse(Some("SMALL"), None),
            ReplayScenario::ReplaySmall
        );
        assert_eq!(
            ReplayScenario::parse(Some("stress"), None),
            ReplayScenario::Stress {
                history_turns: DEFAULT_STRESS_HISTORY_TURNS
            }
        );
        assert_eq!(
            ReplayScenario::parse(Some("stress"), Some("0")),
            ReplayScenario::Stress { history_turns: 1 }
        );
        assert_eq!(
            ReplayScenario::parse(Some("stress"), Some("99999")),
            ReplayScenario::Stress {
                history_turns: 5_000
            }
        );
        assert_eq!(
            ReplayScenario::parse(Some("stress"), Some("24")),
            ReplayScenario::Stress { history_turns: 24 }
        );
    }

    #[test]
    fn workbench_scenario_parsing_covers_diff_profiles_and_clamps_values() {
        assert_eq!(
            WorkbenchScenario::parse(None, None, None, None),
            WorkbenchScenario::baseline()
        );
        assert_eq!(
            WorkbenchScenario::parse(Some("replay"), None, None, None),
            WorkbenchScenario {
                replay: ReplayScenario::ReplaySmall,
                diff: DiffFixtureProfile::SmallControl,
                diff_refresh_interval: None,
            }
        );
        assert_eq!(
            WorkbenchScenario::parse(Some("diff-small"), None, None, None),
            WorkbenchScenario {
                replay: ReplayScenario::Baseline,
                diff: DiffFixtureProfile::SmallControl,
                diff_refresh_interval: None,
            }
        );
        assert_eq!(
            WorkbenchScenario::parse(Some("diff-stress"), None, None, Some("50")),
            WorkbenchScenario {
                replay: ReplayScenario::Baseline,
                diff: DiffFixtureProfile::Stress {
                    target_lines: DEFAULT_STRESS_DIFF_LINES,
                },
                diff_refresh_interval: Some(Duration::from_millis(100)),
            }
        );
        assert_eq!(
            WorkbenchScenario::parse(Some("stress"), Some("500"), Some("999999"), Some("25000")),
            WorkbenchScenario {
                replay: ReplayScenario::Stress { history_turns: 500 },
                diff: DiffFixtureProfile::Stress {
                    target_lines: 200_000,
                },
                diff_refresh_interval: Some(Duration::from_millis(10_000)),
            }
        );
        assert_eq!(
            WorkbenchScenario::parse(Some("baseline"), None, Some("0"), Some("not-a-number")),
            WorkbenchScenario {
                replay: ReplayScenario::Baseline,
                diff: DiffFixtureProfile::Stress { target_lines: 1 },
                diff_refresh_interval: None,
            }
        );
    }

    #[test]
    fn interval_parsing_defaults_and_clamps_safely() {
        assert_eq!(
            parse_replay_interval(None),
            Duration::from_millis(DEFAULT_REPLAY_INTERVAL_MS)
        );
        assert_eq!(parse_replay_interval(Some("1")), Duration::from_millis(5));
        assert_eq!(
            parse_replay_interval(Some("5000")),
            Duration::from_millis(1_000)
        );
        assert_eq!(parse_replay_interval(Some("45")), Duration::from_millis(45));
    }

    #[test]
    fn standard_script_covers_chinese_table_unclosed_fence_and_tool_output() {
        let script = StreamingReplayScript::standard();
        assert_eq!(script, StreamingReplayScript::standard());

        let mut prefix = String::new();
        let mut saw_unclosed_fence = false;
        let mut saw_table_header_without_delimiter = false;
        let mut saw_tool_output = false;

        for event in script.events() {
            match event {
                ReplayEvent::AppendMarkdown(chunk) => {
                    prefix.push_str(chunk);
                    if prefix.matches("```").count() % 2 == 1 {
                        saw_unclosed_fence = true;
                    }
                    if prefix.contains("| 场景 | 预期行为 | 验收状态 |")
                        && !prefix.contains("| --- | --- | --- |")
                    {
                        saw_table_header_without_delimiter = true;
                    }
                }
                ReplayEvent::AppendToolOutput { chunk, .. } if !chunk.is_empty() => {
                    saw_tool_output = true;
                }
                _ => {}
            }
        }

        assert!(saw_unclosed_fence);
        assert!(saw_table_header_without_delimiter);
        assert!(saw_tool_output);
        assert_eq!(prefix, script.expected_full_markdown());
        assert!(prefix.contains("流式阅读舞台已切换为"));
        assert!(prefix.contains("pub fn should_follow_tail"));
        assert!(prefix.contains("# 复现本地流式回放"));
        assert_eq!(prefix.matches("```").count() % 2, 0);
        assert!(
            script
                .expected_tool_output("replay-step-shell")
                .contains("test result: ok. 36 passed; 0 failed")
        );
    }

    #[test]
    fn cursor_yields_all_events_once_and_marks_finished() {
        let script = StreamingReplayScript::standard();
        let total = script.events().len();
        let mut cursor = StreamingReplayCursor::new(script);

        let mut count = 0;
        while cursor.next_event().is_some() {
            count += 1;
            assert_eq!(cursor.applied_count(), count);
        }
        assert_eq!(count, total);
        assert_eq!(cursor.total_events(), total);
        assert!(cursor.is_finished());
        assert!(cursor.next_event().is_none());
    }
}
