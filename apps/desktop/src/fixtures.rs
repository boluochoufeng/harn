//! Local sample workspace catalog, synthetic Diff/stress generators, and streaming replay.

mod baseline;
mod catalog;
mod diff_fixtures;
mod replay;
mod stress;

pub(crate) use catalog::{
    SampleCatalog, SampleStepKind, SampleStepStatus, SampleThread, SampleTurn, SampleTurnEdit,
    SampleTurnStatus, SampleWorkStep, SampleWorkspace, SampleWorkspaceKind,
};
pub(crate) use diff_fixtures::build_refreshed_diff;
#[cfg(test)]
pub(crate) use replay::DiffFixtureProfile;
pub(crate) use replay::{
    DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT, ReplayEvent, ReplayScenario, ReplayStepKind,
    ReplayTimingStats, StreamingReplayCursor, StreamingReplayScript, WorkbenchScenario,
    replay_interval_from_env,
};
