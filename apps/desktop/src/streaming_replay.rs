//! Deterministic streaming replay scripts, cursor state, and environment scenario parsing.

use std::time::Duration;

/// Default historical turn count for the stress fixture.
pub const DEFAULT_STRESS_HISTORY_TURNS: usize = 1_000;

/// Minimum allowed historical turn count parsed from `HARN_DESKTOP_STRESS_TURNS`.
const MIN_STRESS_HISTORY_TURNS: usize = 1;

/// Maximum allowed historical turn count parsed from `HARN_DESKTOP_STRESS_TURNS`.
const MAX_STRESS_HISTORY_TURNS: usize = 5_000;

/// Default interval in milliseconds between replayed streaming events.
pub const DEFAULT_REPLAY_INTERVAL_MS: u64 = 28;

/// Minimum allowed interval in milliseconds parsed from `HARN_DESKTOP_REPLAY_MS`.
const MIN_REPLAY_INTERVAL_MS: u64 = 5;

/// Maximum allowed interval in milliseconds parsed from `HARN_DESKTOP_REPLAY_MS`.
const MAX_REPLAY_INTERVAL_MS: u64 = 1_000;

/// Environment variable selecting the startup fixture scenario without adding demo UI controls.
pub const SCENARIO_ENV_VAR: &str = "HARN_DESKTOP_SCENARIO";

/// Environment variable overriding the historical turn count for `stress` runs.
pub const STRESS_TURNS_ENV_VAR: &str = "HARN_DESKTOP_STRESS_TURNS";

/// Environment variable overriding the per-event replay timer interval in milliseconds.
pub const REPLAY_INTERVAL_ENV_VAR: &str = "HARN_DESKTOP_REPLAY_MS";

/// Startup scenario controlling which fixture dataset and replay run the desktop opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplayScenario {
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
    /// Reads the startup scenario from process environment variables.
    #[must_use]
    pub fn from_env() -> Self {
        let scenario = std::env::var(SCENARIO_ENV_VAR).ok();
        let turns = std::env::var(STRESS_TURNS_ENV_VAR).ok();
        Self::parse(scenario.as_deref(), turns.as_deref())
    }

    /// Parses a startup scenario from raw optional environment variable strings.
    #[must_use]
    pub fn parse(raw: Option<&str>, turns_raw: Option<&str>) -> Self {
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
pub fn replay_interval_from_env() -> Duration {
    let raw = std::env::var(REPLAY_INTERVAL_ENV_VAR).ok();
    parse_replay_interval(raw.as_deref())
}

/// Parses a replay interval in milliseconds, clamping invalid or out-of-range values safely.
#[must_use]
pub fn parse_replay_interval(raw: Option<&str>) -> Duration {
    let millis = raw
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_REPLAY_INTERVAL_MS)
        .clamp(MIN_REPLAY_INTERVAL_MS, MAX_REPLAY_INTERVAL_MS);
    Duration::from_millis(millis)
}

/// Tool category for a replayed `WorkRail` step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplayStepKind {
    /// File read / inspect step.
    Read,
    /// File edit step.
    Edit,
    /// Shell command step.
    Shell,
}

/// Single ordered event emitted by a [`StreamingReplayScript`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplayEvent {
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
pub struct StreamingReplayScript {
    events: Vec<ReplayEvent>,
}

impl StreamingReplayScript {
    /// Builds the standard script covering fragmented Chinese prose, split GFM tables,
    /// unclosed-to-closed fenced code blocks (Rust + Shell), and interleaved tool output.
    #[must_use]
    pub fn standard() -> Self {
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
    pub fn events(&self) -> &[ReplayEvent] {
        &self.events
    }

    /// Returns the exact concatenated Markdown produced by all [`ReplayEvent::AppendMarkdown`]
    /// chunks in order.
    #[must_use]
    pub fn expected_full_markdown(&self) -> String {
        let mut full = String::new();
        for event in &self.events {
            if let ReplayEvent::AppendMarkdown(chunk) = event {
                full.push_str(chunk);
            }
        }
        full
    }

    /// Returns the exact concatenated tool output produced for `step_id`.
    #[must_use]
    pub fn expected_tool_output(&self, step_id: &str) -> String {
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
pub struct StreamingReplayCursor {
    script: StreamingReplayScript,
    next_index: usize,
}

impl StreamingReplayCursor {
    /// Creates a cursor positioned at the first event of `script`.
    #[must_use]
    pub fn new(script: StreamingReplayScript) -> Self {
        Self {
            script,
            next_index: 0,
        }
    }

    /// Returns the next event and advances the cursor, or `None` once finished.
    pub fn next_event(&mut self) -> Option<&ReplayEvent> {
        let event = self.script.events().get(self.next_index)?;
        self.next_index += 1;
        Some(event)
    }

    /// Returns the number of events already yielded by this cursor.
    #[must_use]
    pub const fn applied_count(&self) -> usize {
        self.next_index
    }

    /// Returns the total number of events in the underlying script.
    #[must_use]
    pub fn total_events(&self) -> usize {
        self.script.events().len()
    }

    /// Returns whether every event in the script has been yielded.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.next_index >= self.script.events().len()
    }

    /// Returns a reference to the underlying replay script.
    #[must_use]
    pub const fn script(&self) -> &StreamingReplayScript {
        &self.script
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        DEFAULT_REPLAY_INTERVAL_MS, DEFAULT_STRESS_HISTORY_TURNS, ReplayEvent, ReplayScenario,
        StreamingReplayCursor, StreamingReplayScript, parse_replay_interval,
    };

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
