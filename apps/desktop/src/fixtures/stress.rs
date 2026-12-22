//! Deterministic historical turn generator for streaming control and 1,000-turn stress fixtures.

use super::baseline;
use super::catalog::{
    SampleCatalog, SampleStepKind, SampleStepStatus, SampleTurn, SampleTurnStatus, SampleWorkStep,
};

/// Active thread populated with historical turns for streaming replay and stress fixtures.
const STRESS_THREAD_ID: &str = "th-window";

/// Builds a catalog based on the baseline fixture with `history_turns` deterministic turns
/// placed in the active thread.
#[must_use]
pub(super) fn build_history_catalog(history_turns: usize) -> SampleCatalog {
    let mut catalog = baseline::build_baseline();
    if let Some(thread) = catalog.thread_mut(STRESS_THREAD_ID) {
        thread.turns = (1..=history_turns).map(build_historical_turn).collect();
    }
    catalog
}

fn build_historical_turn(seq: usize) -> SampleTurn {
    let id = format!("hist-turn-{seq:04}");
    let variant = seq % 4;
    let prompt = match variant {
        0 => format!("第 {seq} 轮：检查流式 Markdown 分片与 `MessageScroller` 锚点行为。"),
        1 => format!("第 {seq} 轮：梳理 `WorkRail` 折叠态与工具输出滚动高度变化。"),
        2 => format!("第 {seq} 轮：核对中文段落、表格和代码块在主题切换后的可读性。"),
        _ => format!("第 {seq} 轮：验证历史回看期间新增量到达是否保持当前视口。"),
    };

    let response_markdown = match variant {
        0 => format!(
            "已完成第 **{seq}** 轮核查：`MessageScroller` 在脱离底部后保持 `ScrollAnchorMode::Absolute`，\
             不会因为末尾追加新分片而强行拉回阅读位置。\n\n\
             ```rust\n\
             // 历史样本 {seq}: 验证稳定锚点\n\
             pub fn check_anchor(seq: usize) -> bool {{\n\
                 seq == {seq}\n\
             }}\n\
             ```"
        ),
        1 => format!(
            "第 {seq} 轮工具检查摘要：\n\n\
             | 检查项 | 状态 | 备注 |\n\
             | --- | --- | --- |\n\
             | 跟随底部 | 通过 | `FollowMode::Tail` |\n\
             | 展开步骤 | 通过 | 单行 `remeasure_items` |\n\
             | 懒加载状态 | 通过 | 仅渲染视口及过绘区 |"
        ),
        2 => format!(
            "第 {seq} 轮 Shell 校验命令已整理，确认 `#` 注释高亮与中文说明保持一致：\n\n\
             ```sh\n\
             # 运行第 {seq} 轮桌面端检查\n\
             cargo test --offline -p harn-desktop\n\
             ```\n\n\
             跨段拖选覆盖正文与代码块时，复制文本与一次性渲染结果应保持一致。"
        ),
        _ => format!(
            "第 {seq} 轮结论：长会话中将 `turn_views` 改为按需创建，可避免启动阶段一次性建立大量后台解析通道。\n\n\
             - 仅活跃流式 Turn 挂载 `cx.observe` 监听。\n\
             - 历史静态 Turn 首次进入视口时创建 `TextViewState`。\n\
             - 输入框焦点在后台更新与快速滚动期间保持稳定。"
        ),
    };

    let has_work = seq.is_multiple_of(3);
    let work_summary = has_work.then(|| format!("Worked for {}s", 2 + (seq % 11)));
    let work_steps = if has_work {
        vec![
            SampleWorkStep {
                id: format!("read-{seq:04}"),
                kind: SampleStepKind::Read,
                status: SampleStepStatus::Completed,
                summary: "apps/desktop/src/workbench/stage.rs".to_owned(),
                detail: format!("{} lines", 180 + (seq % 40)),
                output: None,
            },
            SampleWorkStep {
                id: format!("sh-{seq:04}"),
                kind: SampleStepKind::Shell,
                status: SampleStepStatus::Completed,
                summary: format!("cargo test --offline -p harn-desktop -- turn_{seq}"),
                detail: format!("exit 0 · 0.{}s", 2 + (seq % 7)),
                output: Some(format!(
                    "running 1 test\ntest streaming::history_{seq:04} ... ok\ntest result: ok. 1 passed; 0 failed"
                )),
            },
        ]
    } else {
        Vec::new()
    };

    SampleTurn {
        id,
        status: SampleTurnStatus::Completed,
        prompt,
        work_summary,
        work_steps,
        response_markdown,
        edited_files: Vec::new(),
        usage_label: Some(format!(
            "{}.{}k in · {} out",
            4 + (seq % 9),
            seq % 10,
            220 + (seq % 400)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::build_history_catalog;

    #[test]
    fn generates_requested_history_turn_count_with_unique_ids() {
        use std::collections::HashSet;

        let catalog = build_history_catalog(1_000);
        let thread = catalog
            .thread("th-window")
            .expect("baseline fixture must include active thread th-window");
        assert_eq!(thread.turns.len(), 1_000);

        let unique_ids: HashSet<&str> = thread.turns.iter().map(|turn| turn.id.as_str()).collect();
        assert_eq!(unique_ids.len(), 1_000);
    }

    #[test]
    fn history_fixture_is_deterministic_across_calls() {
        let first = build_history_catalog(12);
        let second = build_history_catalog(12);
        assert_eq!(
            first.thread("th-window").map(|thread| &thread.turns),
            second.thread("th-window").map(|thread| &thread.turns)
        );
    }
}
