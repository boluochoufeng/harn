//! Checks timeline equivalence across paging, reconnect and streaming orders.

use super::projection::{Activity, BlockKey, Outcome, TurnKey};
use super::stream::{LiveContent, StreamItemKey};
use super::*;
use ThreadEventCursor::*;
use harn_protocol::*;

fn id() -> ThreadId {
    ThreadId::try_new("thread").unwrap()
}
fn turn(name: &str) -> TurnId {
    TurnId::try_new(name).unwrap()
}
fn running(name: &str) -> ThreadStatus {
    ThreadStatus::Running {
        turn_id: turn(name),
    }
}
fn event(seq: i64, name: &str, payload: EventPayload) -> ThreadEvent {
    ThreadEvent {
        thread_id: id(),
        turn_id: (!name.is_empty()).then(|| turn(name)),
        seq: EventSeq::new(seq),
        created_at_ms: 100 - seq,
        payload,
    }
}
fn notification(event: ThreadEvent) -> EventAppendedNotification {
    EventAppendedNotification {
        thread_id: event.thread_id,
        turn_id: event.turn_id,
        workspace_id: WorkspaceId::try_new("ws").unwrap(),
        seq: event.seq,
        payload: event.payload,
        created_at_ms: event.created_at_ms,
    }
}
fn page(events: &[ThreadEvent], has_more: bool) -> ThreadEventsResult {
    ThreadEventsResult {
        events: events.to_vec(),
        has_more,
    }
}
fn latest(events: &[ThreadEvent], more: bool) -> ThreadTimelineStore {
    let mut store = ThreadTimelineStore::default();
    store
        .page(&id(), Latest, EventSeq::ZERO, page(events, more))
        .unwrap();
    store
}
fn prompt() -> EventPayload {
    EventPayload::UserMessage(UserMessageEvent {
        client_request_id: None,
        text: "prompt".into(),
        context: None,
    })
}
fn call(key: &str) -> EventPayload {
    EventPayload::ToolCall(ToolCallEvent {
        tool_call_id: key.into(),
        kind: ToolCallKind::CommandExecution,
        input: ToolCallInput::Command {
            command: "pwd".into(),
            cwd: None,
            description: None,
            actions: vec![],
        },
    })
}
fn result(key: &str, status: ToolCallStatus) -> EventPayload {
    EventPayload::ToolResult(ToolResultEvent {
        tool_call_id: key.into(),
        kind: ToolCallKind::CommandExecution,
        status,
        output: Some("\x1b[31mok\x1b[0m".into()),
        exit_code: None,
        duration_ms: None,
        input: None,
        auto_review: None,
        file_changes: vec![FileChangeEntry {
            path: "src/lib.rs".into(),
            change: FileChangeKind::Create,
            diff: Some(format!("+{key}")),
        }],
    })
}
fn completed(name: &str) -> EventPayload {
    EventPayload::TurnCompleted(TurnCompletedEvent {
        turn_id: turn(name),
        duration_ms: Some(3),
    })
}
fn cancelled(name: &str) -> EventPayload {
    EventPayload::TurnCancelled(TurnCancelledEvent {
        turn_id: turn(name),
        duration_ms: None,
    })
}
fn failure(transient: bool) -> EventPayload {
    EventPayload::Error(ErrorEvent {
        auth_guidance: None,
        transient,
        code: "provider".into(),
        message: "failed".into(),
        additional_details: None,
        reset_at_ms: None,
        limit_mb: None,
        install_hint: None,
    })
}
fn compact() -> EventPayload {
    EventPayload::AgentActivity(AgentActivityEvent {
        activity_id: "compaction".into(),
        activity: AgentActivity::ContextCompaction {
            phase: ContextCompactionPhase::Active,
        },
    })
}
fn assistant() -> EventPayload {
    EventPayload::AssistantMessage(AssistantMessageEvent {
        item_id: "a".into(),
        text: "answer".into(),
        phase: Some(AssistantMessagePhase::FinalAnswer),
        incomplete: false,
    })
}
fn reasoning() -> EventPayload {
    EventPayload::Reasoning(ReasoningEvent {
        item_id: "r".into(),
        summary_parts: vec!["thinking".into()],
        duration_ms: Some(20),
    })
}
fn milestones() -> Vec<ThreadEvent> {
    let approval_id = ApprovalId::try_new("approval").unwrap();
    let batch = WorkerBatchId::try_new("batch").unwrap();
    vec![
        event(
            1,
            "",
            EventPayload::HandoffIn(HandoffInEvent {
                source_thread_title: None,
                snapshot_path: None,
                downgraded_permission_mode: None,
                summary: Some("context".into()),
            }),
        ),
        event(2, "", prompt()),
        event(3, "", failure(true)),
        event(
            5,
            "",
            EventPayload::WorkerDispatched(WorkerDispatchedEvent {
                batch_id: batch.clone(),
                wake_mode: WorkerWakeMode::Auto,
                runs: vec![],
            }),
        ),
        event(
            6,
            "one",
            EventPayload::WorkerBrief(WorkerBriefEvent {
                batch_id: batch,
                run_id: WorkerRunId::try_new("run").unwrap(),
                parent_thread_id: id(),
                brief: "task".into(),
                paths: vec![],
                workspace: WorkerRunWorkspace::Inherit,
                write_access: WorkerWriteAccess::ReadOnly,
            }),
        ),
        event(
            7,
            "one",
            EventPayload::TurnStarted(TurnStartedEvent {
                turn_id: turn("one"),
            }),
        ),
        event(9, "one", reasoning()),
        event(
            10,
            "one",
            EventPayload::PlanUpdated(PlanUpdatedEvent {
                explanation: Some(" summary ".into()),
                steps: vec![
                    PlanStep {
                        step: "read".into(),
                        status: PlanStepStatus::Completed,
                    },
                    PlanStep {
                        step: "write".into(),
                        status: PlanStepStatus::InProgress,
                    },
                ],
            }),
        ),
        event(11, "one", call("x")),
        event(
            12,
            "one",
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                approval_id: approval_id.clone(),
                tool_call_id: None,
                action: ApprovalAction::FileChange {
                    changes: vec![],
                    grant_root: None,
                    reason: None,
                },
                options: vec![],
                auto_review: None,
            }),
        ),
        event(
            13,
            "one",
            EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                approval_id: approval_id.clone(),
                resolution: ApprovalResolution::Provider,
            }),
        ),
        event(
            14,
            "one",
            EventPayload::QuestionAsked(QuestionAskedEvent {
                approval_id: approval_id.clone(),
                tool_call_id: None,
                message: None,
                is_blocking: true,
                questions: vec![],
            }),
        ),
        event(
            15,
            "one",
            EventPayload::QuestionAnswered(QuestionAnsweredEvent {
                approval_id,
                answers: BTreeMap::new(),
            }),
        ),
        event(16, "one", result("x", ToolCallStatus::Completed)),
        event(17, "one", result("y", ToolCallStatus::Completed)),
        event(18, "one", call("y")),
        event(20, "one", result("z", ToolCallStatus::Failed)),
        event(21, "one", assistant()),
        event(
            22,
            "one",
            EventPayload::UsageReported(UsageReportedEvent {
                provider_session_id: None,
                usage: UsageReport::default(),
                delta_input_tokens: 9,
                delta_output_tokens: 6,
            }),
        ),
        event(23, "one", completed("one")),
        event(
            25,
            "two",
            EventPayload::WorkerWake(WorkerWakeEvent { runs: vec![] }),
        ),
        event(26, "two", compact()),
        event(27, "two", call("open")),
        event(28, "two", cancelled("two")),
        event(30, "three", prompt()),
        event(31, "three", failure(false)),
    ]
}

#[test]
fn replay_forward_backward_and_interleaved_recovery_converge() {
    let events = milestones();
    let full = latest(&events, false);
    let target = events.last().unwrap().seq;
    let mut forward = ThreadTimelineStore::default();
    let mut next = Some(After {
        seq: EventSeq::ZERO,
    });
    for chunk in events.chunks(4) {
        next = forward
            .page(
                &id(),
                next.unwrap(),
                target,
                page(chunk, chunk.last() != events.last()),
            )
            .unwrap();
    }
    assert_eq!(next, None);
    let mut backward = ThreadTimelineStore::default();
    let mut cursor = Some(Latest);
    for chunk in events.rchunks(3) {
        backward
            .page(
                &id(),
                cursor.unwrap(),
                target,
                page(chunk, chunk.first() != events.first()),
            )
            .unwrap();
        cursor = backward.get(&id()).unwrap().earlier();
    }
    assert_eq!(cursor, None);
    let mut mixed = latest(&events[..5], false);
    let status = running("one");
    mixed.deltas(|_| Some(&status), [delta("one", text("partial"))]);
    for e in events[5..].iter().step_by(2).rev() {
        mixed.appended(notification(e.clone())).unwrap();
    }
    let cursor = mixed.recover(&id(), target).unwrap();
    mixed
        .page(&id(), cursor, target, page(&events[5..], false))
        .unwrap();
    let expected = full.get(&id()).unwrap();
    for path in [&forward, &backward, &mixed] {
        let actual = path.get(&id()).unwrap();
        assert_eq!(actual.coverage(), expected.coverage());
        assert_eq!(actual.preamble(), expected.preamble());
        assert_eq!(
            actual.turns().collect::<Vec<_>>(),
            expected.turns().collect::<Vec<_>>()
        );
        assert!(actual.stream.is_none());
    }
    assert_eq!(expected.preamble().len(), 1);
    let turns = expected.turns().collect::<Vec<_>>();
    assert_eq!(turns.len(), 5);
    assert_eq!(turns[0].key, TurnKey::Synthetic(EventSeq::new(2)));
    assert_eq!(turns[0].events.len(), 2);
    assert_eq!(turns[1].key, TurnKey::Synthetic(EventSeq::new(5)));
    let one = turns[2];
    assert_eq!(one.usage, (9, 6));
    assert_eq!(one.outcome, Some(Outcome::Completed(EventSeq::new(23))));
    assert!(one.pending.is_empty());
    let plan = one.plan.as_ref().unwrap();
    assert_eq!(plan.completed, 1);
    assert_eq!(plan.current.as_deref(), Some("write"));
    assert_eq!(plan.explanation.as_deref(), Some("summary"));
    assert_eq!(
        one.edits.files["src/lib.rs"]
            .iter()
            .map(|c| c.diff.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["+x", "+y"]
    );
    assert_eq!(one.tools["y"].output.as_deref(), Some("ok"));
    assert!(one.tools["y"].call.is_some() && !one.tools["y"].running());
    assert_eq!(
        one.block(&BlockKey::Item(StreamItemKey::Assistant("a".into())))
            .unwrap()
            .seq,
        EventSeq::new(21)
    );
    assert_eq!(turns[3].outcome, Some(Outcome::Cancelled));
    assert!(turns[3].compacting.is_empty());
    assert!(turns[3].tools["open"].interrupted);
    assert_eq!(turns[4].outcome, Some(Outcome::Error));
}

#[test]
fn recovery_never_uses_live_high_water_and_resets_after_regression() {
    let mut store = latest(&[event(3, "one", prompt())], false);
    store
        .appended(notification(event(80, "two", prompt())))
        .unwrap();
    let target = EventSeq::new(40);
    let cursor = store.recover(&id(), target).unwrap();
    assert_eq!(
        cursor,
        After {
            seq: EventSeq::new(3)
        }
    );
    let next = store
        .page(
            &id(),
            cursor,
            target,
            page(&[event(9, "one", assistant())], true),
        )
        .unwrap();
    assert_eq!(
        next,
        Some(After {
            seq: EventSeq::new(9)
        })
    );
    assert_eq!(
        store
            .page(&id(), next.unwrap(), target, page(&[], false))
            .unwrap(),
        None
    );
    assert_eq!(store.recover(&id(), target), None);
    let cursor = store.recover(&id(), EventSeq::new(50)).unwrap();
    assert_eq!(
        store
            .page(
                &id(),
                cursor,
                EventSeq::new(50),
                page(&[event(80, "two", prompt())], true)
            )
            .unwrap(),
        None
    );
    assert_eq!(store.recover(&id(), EventSeq::new(79)), Some(Latest));
    let thread = store.get(&id()).unwrap();
    assert_eq!(thread.coverage(), HistoryCoverage::Unloaded);
    assert_eq!(thread.turns().len(), 0);
}

#[test]
fn duplicate_sequences_are_idempotent_and_conflicting_pages_are_atomic() {
    let e = event(4, "one", prompt());
    let mut store = latest(&[e.clone(), e.clone()], false);
    store.appended(notification(e)).unwrap();
    assert_eq!(
        store
            .get(&id())
            .unwrap()
            .turns()
            .next()
            .unwrap()
            .events
            .len(),
        1
    );
    assert_eq!(
        store.appended(notification(event(4, "one", assistant()))),
        Err(HistoryError::Conflict(EventSeq::new(4)))
    );
    let cursor = After {
        seq: EventSeq::new(4),
    };
    assert_eq!(
        store.page(
            &id(),
            cursor,
            EventSeq::new(9),
            page(
                &[
                    event(6, "one", assistant()),
                    event(8, "one", prompt()),
                    event(8, "one", completed("one"))
                ],
                false
            )
        ),
        Err(HistoryError::Conflict(EventSeq::new(8)))
    );
    assert_eq!(store.get(&id()).unwrap().events.len(), 1);
    assert_eq!(store.recover(&id(), EventSeq::new(9)), Some(cursor));
}

#[test]
fn prepend_reassigns_unscoped_boundary_and_preserves_unaffected_arcs() {
    let events = milestones();
    let mut store = latest(&events[2..], true);
    let thread = store.get(&id()).unwrap();
    assert_eq!(
        thread.turns().next().unwrap().start,
        TurnStart::PartialStart
    );
    let last = thread.turns().next_back().unwrap().clone();
    let cursor = thread.earlier().unwrap();
    store
        .page(&id(), cursor, EventSeq::ZERO, page(&events[..2], false))
        .unwrap();
    let thread = store.get(&id()).unwrap();
    let first = thread.turns().next().unwrap();
    assert_eq!(first.start, TurnStart::Complete);
    assert_eq!(first.key, TurnKey::Synthetic(EventSeq::new(2)));
    assert_eq!(first.events.len(), 2);
    assert!(Arc::ptr_eq(&last, thread.turns().next_back().unwrap()));
}

#[test]
fn automatic_expansion_is_bounded_and_manual_prepend_finds_the_trigger() {
    let mut store = latest(&[event(9, "one", completed("one"))], true);
    for n in (4..9).rev() {
        let cursor = store.get(&id()).unwrap().expand_tail().unwrap();
        store
            .page(
                &id(),
                cursor,
                EventSeq::ZERO,
                page(&[event(n, "one", failure(true))], true),
            )
            .unwrap();
    }
    let thread = store.get(&id()).unwrap();
    assert_eq!(thread.expand_tail(), None);
    let cursor = thread.earlier().unwrap();
    store
        .page(
            &id(),
            cursor,
            EventSeq::ZERO,
            page(&[event(2, "one", prompt())], true),
        )
        .unwrap();
    assert_eq!(
        store.get(&id()).unwrap().turns().next().unwrap().start,
        TurnStart::Complete
    );
}

fn delta(name: &str, delta: StreamDelta) -> ThreadStreamDeltaNotification {
    ThreadStreamDeltaNotification {
        thread_id: id(),
        turn_id: turn(name),
        workspace_id: WorkspaceId::try_new("ws").unwrap(),
        created_at_ms: 121,
        delta,
    }
}
fn text(s: &str) -> StreamDelta {
    StreamDelta::AssistantMessage {
        item_id: "a".into(),
        delta: s.into(),
        phase: None,
    }
}
fn thought(summary_index: u32, s: &str) -> StreamDelta {
    StreamDelta::Reasoning {
        item_id: "r".into(),
        delta: s.into(),
        summary_index,
    }
}
fn output(s: &str) -> StreamDelta {
    StreamDelta::ToolOutput {
        tool_call_id: "x".into(),
        delta: s.into(),
    }
}
fn snapshot(name: &str) -> ThreadStreamSnapshotNotification {
    ThreadStreamSnapshotNotification {
        thread_id: id(),
        turn_id: turn(name),
        workspace_id: WorkspaceId::try_new("ws").unwrap(),
        updated_at_ms: 112,
        items: vec![
            StreamSnapshotItem::AssistantMessage {
                item_id: "a".into(),
                text: "initial".into(),
                phase: Some(AssistantMessagePhase::Commentary),
                started_at_ms: 105,
            },
            StreamSnapshotItem::Reasoning {
                item_id: "r".into(),
                summary_parts: vec!["reason".into()],
                started_at_ms: 104,
            },
            StreamSnapshotItem::ToolOutput {
                tool_call_id: "x".into(),
                output: "work".into(),
                updated_at_ms: 111,
            },
        ],
    }
}

#[test]
fn historical_and_realtime_tombstones_reject_late_deltas_and_snapshots() {
    let mut store = ThreadTimelineStore::default();
    let status = running("one");
    store.snapshot(&status, snapshot("one"));
    store
        .page(
            &id(),
            Latest,
            EventSeq::ZERO,
            page(
                &[event(3, "one", assistant()), event(5, "one", reasoning())],
                false,
            ),
        )
        .unwrap();
    store.deltas(
        |_| Some(&status),
        [delta("one", text("late")), delta("one", thought(0, "late"))],
    );
    for _ in 0..2 {
        let items = store.get(&id()).unwrap().stream.as_ref().unwrap().items();
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0].key, StreamItemKey::ToolOutput(_)));
        store.snapshot(&status, snapshot("one"));
    }
    store
        .appended(notification(event(
            9,
            "one",
            result("x", ToolCallStatus::Failed),
        )))
        .unwrap();
    store.deltas(|_| Some(&status), [delta("one", output("late"))]);
    store.snapshot(&status, snapshot("one"));
    assert!(store.get(&id()).unwrap().stream.is_none());
    for terminal in [completed("one"), cancelled("one"), failure(false)] {
        let mut store = latest(
            &[
                event(1, "one", failure(true)),
                event(2, "one", compact()),
                event(3, "one", call("x")),
            ],
            false,
        );
        store.snapshot(&status, snapshot("one"));
        assert!(store.get(&id()).unwrap().stream.is_some());
        store
            .appended(notification(event(4, "one", terminal)))
            .unwrap();
        store.deltas(|_| Some(&status), [delta("one", text("late"))]);
        store.snapshot(&status, snapshot("one"));
        let t = store.get(&id()).unwrap();
        assert!(t.stream.is_none() && t.active(&status).is_none());
        let last = t.turns().next_back().unwrap();
        assert!(last.tools["x"].interrupted && last.compacting.is_empty());
    }
}

#[test]
fn snapshot_replacement_is_scoped_to_current_catalog_and_turn() {
    let mut store = latest(&[event(1, "old", completed("old"))], false);
    let status = running("new");
    store.snapshot(&status, snapshot("new"));
    let mut old = snapshot("old");
    old.items.clear();
    store.snapshot(&status, old);
    store.deltas(|_| Some(&status), [delta("new", text(" plus"))]);
    let thread = store.get(&id()).unwrap();
    let live = thread.stream.as_ref().unwrap();
    let a = &live.items()[0];
    assert_eq!((a.started_at_ms, a.updated_at_ms), (105, 121));
    assert!(
        matches!(&a.content,LiveContent::Assistant{text,phase:Some(AssistantMessagePhase::Commentary)} if text=="initial plus")
    );
    let revision = a.revision;
    let catalog = HashMap::from([(id(), status.clone())]);
    store.replace_streams(&catalog, vec![snapshot("new")]);
    let a = &store.get(&id()).unwrap().stream.as_ref().unwrap().items()[0];
    assert!(a.revision > revision);
    assert!(matches!(&a.content,LiveContent::Assistant{text,..} if text=="initial"));
    store.replace_streams(&catalog, vec![]);
    assert!(store.get(&id()).unwrap().stream.is_none());
    store.snapshot(&status, snapshot("new"));
    store.status_changed(&id(), &ThreadStatus::Ready);
    assert!(store.get(&id()).unwrap().stream.is_none());
    store.replace_streams(&HashMap::new(), vec![snapshot("new")]);
    assert!(store.get(&id()).is_none());
}

#[test]
fn prefixes_charge_reasoning_by_arrival_and_reject_extreme_indices() {
    let mut store = ThreadTimelineStore::default();
    let prefix = "x".repeat(2 * 1024 * 1024 - 2);
    let status = running("one");
    store.deltas(
        |_| Some(&status),
        [
            text(&prefix),
            thought(u32::MAX, "ignore"),
            thought(50000, &prefix),
            thought(1, "A"),
            thought(50000, "B"),
            thought(1, "C"),
            text("文"),
            text("x"),
        ]
        .into_iter()
        .map(|d| delta("one", d)),
    );
    let live = store.get(&id()).unwrap().stream.as_ref().unwrap();
    assert_eq!(live.items().len(), 2);
    assert!(live.items().iter().all(|i| i.truncated));
    assert!(matches!(&live.items()[0].content,LiveContent::Assistant{text,..} if text==&prefix));
    let LiveContent::Reasoning(parts) = &live.items()[1].content else {
        panic!("second item is reasoning")
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[&1], "A");
    assert_eq!(parts[&50000], format!("{prefix}B"));
}

#[test]
fn tool_cleaner_preserves_split_control_state_cr_and_utf8_tail() {
    let mut out = output::ToolOutput::default();
    for part in [
        "first\r",
        "\nprogress\r",
        "\x1b[3",
        "1m",
        "done\x1b",
        "]0;hide",
        "\x1b",
        "\\!\x1b]title",
        "\x07",
        "\x1b[0m",
    ] {
        out.append(part)
    }
    assert_eq!(out.text(), "first\ndone!");
    let tail = "x".repeat(64 * 1024 - 2);
    out.append("文");
    out.append(&tail);
    assert_eq!(out.text(), tail);
    assert!(out.truncated());
}

#[test]
fn concurrent_activity_borrows_cached_turns_and_tracks_decisions() {
    let mut store = latest(
        &[
            event(1, "old", completed("old")),
            event(2, "one", prompt()),
            event(3, "one", call("x")),
            event(4, "one", call("y")),
            event(5, "one", compact()),
        ],
        false,
    );
    let status = running("one");
    let arcs = store
        .get(&id())
        .unwrap()
        .turns()
        .cloned()
        .collect::<Vec<_>>();
    store.deltas(
        |_| Some(&status),
        [
            delta("one", output("first")),
            delta("one", output(" second")),
        ],
    );
    let thread = store.get(&id()).unwrap();
    assert!(thread.turns().zip(&arcs).all(|(a, b)| Arc::ptr_eq(a, b)));
    let active = thread.active(&status).unwrap();
    assert_eq!(active.activity, Activity::RunningTools(2));
    assert_eq!(active.last_activity_at_ms, Some(121));
    let item = active
        .stream
        .unwrap()
        .item(&StreamItemKey::ToolOutput("x".into()))
        .unwrap();
    assert!(matches!(&item.content,LiveContent::Tool(output) if output.text()=="first second"));
    let approval_id = ApprovalId::try_new("decision").unwrap();
    let decision = ThreadStatus::NeedsDecision {
        turn_id: turn("one"),
        approval_id: approval_id.clone(),
    };
    assert_eq!(
        thread.active(&decision).unwrap().activity,
        Activity::NeedsDecision(&approval_id)
    );
    for (seq, key) in [(6, "x"), (7, "y")] {
        store
            .appended(notification(event(
                seq,
                "one",
                result(key, ToolCallStatus::Cancelled),
            )))
            .unwrap();
    }
    assert_eq!(
        store.get(&id()).unwrap().active(&status).unwrap().activity,
        Activity::Compacting
    );
    assert!(arcs[1].tools["x"].running());
}

#[test]
fn active_blocks_join_existing_calls_and_keep_live_item_order() {
    use super::projection::ActiveBlock;
    let mut store = latest(
        &[event(1, "one", prompt()), event(2, "one", call("x"))],
        false,
    );
    let status = running("one");
    store.deltas(
        |_| Some(&status),
        [
            delta("one", thought(0, "step")),
            delta("one", output("work")),
            delta("one", text("answer")),
        ],
    );
    let active = store.get(&id()).unwrap().active(&status).unwrap();
    let blocks = active.blocks().collect::<Vec<_>>();
    assert!(matches!(&blocks[..],[
        ActiveBlock::Committed(BlockKey::Event(_),None),
        ActiveBlock::Committed(BlockKey::Item(StreamItemKey::ToolOutput(_)),Some(item)),
        ActiveBlock::Streaming(reason),
        ActiveBlock::Streaming(answer),
    ] if matches!(item.content,LiveContent::Tool(_)) && matches!(reason.content,LiveContent::Reasoning(_)) && matches!(answer.content,LiveContent::Assistant{..})));
    store
        .appended(notification(event(
            3,
            "one",
            result("x", ToolCallStatus::Completed),
        )))
        .unwrap();
    let active = store.get(&id()).unwrap().active(&status).unwrap();
    assert_eq!(active.activity, Activity::Writing);
    assert_eq!(active.blocks().count(), 4);
}

#[test]
fn empty_history_and_invalid_pages_do_not_invent_coverage() {
    let mut store = latest(&[], false);
    let target = EventSeq::new(15);
    let cursor = store.recover(&id(), target).unwrap();
    assert_eq!(
        store.page(&id(), cursor, target, page(&[], true)),
        Err(HistoryError::InvalidPage)
    );
    let mut other = event(8, "one", prompt());
    other.thread_id = ThreadId::try_new("other").unwrap();
    assert_eq!(
        store.page(&id(), cursor, target, page(&[other], false)),
        Err(HistoryError::WrongThread)
    );
    assert_eq!(store.recover(&id(), target), Some(cursor));
    store.page(&id(), cursor, target, page(&[], false)).unwrap();
    assert_eq!(
        store.get(&id()).unwrap().coverage(),
        HistoryCoverage::Loaded {
            oldest: None,
            confirmed_through: target,
            has_earlier: false
        }
    );
}

#[test]
fn reported_edits_group_renames_with_later_destination_edits() {
    let capture = |key: &str, path: &str, dest: Option<&str>| {
        let EventPayload::ToolResult(mut tool) = result(key, ToolCallStatus::Completed) else {
            unreachable!("the result fixture constructs a tool result")
        };
        tool.file_changes[0].path = path.into();
        tool.file_changes[0].change = FileChangeKind::Update {
            move_path: dest.map(str::to_owned),
        };
        EventPayload::ToolResult(tool)
    };
    let store = latest(
        &[
            event(1, "one", capture("rename", "a.rs", Some("b.rs"))),
            event(2, "one", capture("edit", "b.rs", None)),
        ],
        false,
    );
    let files = &store
        .get(&id())
        .unwrap()
        .turns()
        .next()
        .unwrap()
        .edits
        .files;
    assert_eq!(files.len(), 1);
    let entries = &files["b.rs"];
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, "a.rs");
    assert_eq!(
        entries[0].change,
        FileChangeKind::Update {
            move_path: Some("b.rs".into())
        }
    );
    assert_eq!(entries[1].path, "b.rs");
    assert_eq!(entries[1].diff.as_deref(), Some("+edit"));
}

#[test]
fn activity_waits_for_post_prompt_evidence_and_readable_reasoning() {
    let mut store = latest(&[event(1, "one", prompt())], false);
    let status = running("one");
    let assert_activity = |store: &ThreadTimelineStore, expected: Activity<'_>| {
        assert_eq!(
            store.get(&id()).unwrap().active(&status).unwrap().activity,
            expected
        );
    };
    assert_activity(&store, Activity::Starting);
    store
        .appended(notification(event(
            2,
            "one",
            EventPayload::TurnStarted(TurnStartedEvent {
                turn_id: turn("one"),
            }),
        )))
        .unwrap();
    assert_activity(&store, Activity::Waiting);
    store.deltas(|_| Some(&status), [delta("one", thought(0, " \n\t"))]);
    assert_activity(&store, Activity::Waiting);
    store.deltas(|_| Some(&status), [delta("one", thought(2, " next "))]);
    assert_activity(&store, Activity::Thinking);
}

#[test]
fn mixed_batches_validate_each_thread_and_only_report_accepted_updates() {
    let first = id();
    let second = ThreadId::try_new("other").unwrap();
    let unknown = ThreadId::try_new("unknown").unwrap();
    let catalog = HashMap::from([
        (first.clone(), running("one")),
        (second.clone(), running("two")),
    ]);
    let for_thread = |thread: &ThreadId, name: &str, content| {
        let mut n = delta(name, content);
        n.thread_id = thread.clone();
        n
    };
    let mut store = ThreadTimelineStore::default();
    let changed = store.deltas(
        |id| catalog.get(id),
        [
            delta("one", text("first")),
            for_thread(&second, "one", text("wrong")),
            for_thread(&second, "two", text("second")),
            for_thread(&unknown, "one", text("unknown")),
            delta("one", thought(0, "thinking")),
        ],
    );
    assert_eq!(changed, HashSet::from([first.clone(), second.clone()]));
    assert!(store.get(&unknown).is_none());
    assert_eq!(store.get(&first).unwrap().revision, 2);
    assert_eq!(store.get(&second).unwrap().revision, 1);
    store
        .appended(notification(event(1, "one", assistant())))
        .unwrap();
    let mut terminal = notification(event(2, "two", completed("two")));
    terminal.thread_id = second.clone();
    store.appended(terminal).unwrap();
    let ignored = store.deltas(
        |id| catalog.get(id),
        [
            delta("one", text("retired")),
            delta("two", text("wrong")),
            delta("one", thought(u32::MAX, "unsupported")),
            for_thread(&second, "two", thought(0, "terminal")),
        ],
    );
    assert!(ignored.is_empty());
    assert_eq!(store.get(&first).unwrap().revision, 2);
    assert_eq!(store.get(&second).unwrap().revision, 1);
    assert!(store.get(&second).unwrap().stream.is_none());
    let changed = store.deltas(|id| catalog.get(id), [delta("one", output("new"))]);
    assert_eq!(changed, HashSet::from([first]));
}

#[test]
fn overlapping_stream_and_committed_keys_emit_each_kind_once() {
    use super::projection::ActiveBlock;
    let store = latest(
        &[
            event(1, "one", assistant()),
            event(2, "one", reasoning()),
            event(3, "one", call("x")),
        ],
        false,
    );
    let status = running("one");
    // Construct overlapping inputs directly so completion filtering cannot mask a duplicate.
    let live = LiveThreadStream::snapshot(snapshot("one"), &Completions::default(), 1).unwrap();
    let active = store
        .get(&id())
        .unwrap()
        .projection
        .active(&status, Some(&live))
        .unwrap();
    let blocks = active.blocks().collect::<Vec<_>>();
    assert_eq!(blocks.len(), 3);
    assert!(blocks.iter().all(|block| matches!(block,ActiveBlock::Committed(BlockKey::Item(key),Some(item)) if key == &item.key)));
}

#[test]
fn snapshot_reasoning_preserves_sparse_section_numbers() {
    let mut snap = snapshot("one");
    snap.items = vec![StreamSnapshotItem::Reasoning {
        item_id: "r".into(),
        started_at_ms: 100,
        summary_parts: vec!["first".into(), String::new(), "third".into()],
    }];
    let live = LiveThreadStream::snapshot(snap, &Completions::default(), 1).unwrap();
    let LiveContent::Reasoning(parts) = &live.items()[0].content else {
        panic!("expected reasoning")
    };
    assert_eq!(
        parts,
        &BTreeMap::from([(0, "first".into()), (2, "third".into())])
    );
}

#[test]
fn clipped_tool_tail_discards_the_previous_tick_and_escape_state() {
    let mut store = ThreadTimelineStore::default();
    let status = running("one");
    store.deltas(
        |_| Some(&status),
        [delta("one", output("stale\n\x1b]title"))],
    );
    let mut tail = StreamChunk::from(delta("one", output("\x1b[32mfresh\x1b[0m")));
    tail.clipped = true;
    store.deltas(|_| Some(&status), [tail]);
    store.deltas(|_| Some(&status), [delta("one", output(" tail"))]);
    let item = &store.get(&id()).unwrap().stream.as_ref().unwrap().items()[0];
    assert!(item.truncated);
    assert!(matches!(&item.content, LiveContent::Tool(out) if out.text()=="fresh tail"));
}

#[test]
fn completion_lookup_stops_at_new_turn_evidence() {
    let done = event(1, "one", completed("one"));
    let report = event(2, "one", compact());
    let mut store = latest(&[done.clone(), report.clone()], false);
    assert_eq!(
        store.get(&id()).unwrap().latest_completed_seq(),
        Some(done.seq)
    );
    for newer in [
        event(3, "two", compact()),
        event(3, "", prompt()),
        event(
            3,
            "one",
            EventPayload::TurnStarted(TurnStartedEvent {
                turn_id: turn("one"),
            }),
        ),
    ] {
        store = latest(&[done.clone(), report.clone(), newer], false);
        assert_eq!(store.get(&id()).unwrap().latest_completed_seq(), None);
    }
}

#[test]
fn receipts_follow_thread_removal_session_retirement_and_database_reset() {
    let mut store = latest(&[event(10, "one", completed("one"))], false);
    let seq = EventSeq::new(10);
    let other = ThreadId::try_new("removed").unwrap();
    assert!(store.receipts.begin(&id(), seq));
    assert!(store.receipts.begin(&other, seq));
    store.prune_threads(|key| key != &other);
    store
        .receipts
        .finish(other.clone(), seq, Some(MarkReadOutcome::MarkedRead));
    assert!(store.receipts.begin(&other, seq));
    assert!(!store.receipts.begin(&id(), seq));
    store.replace_streams(&HashMap::from([(id(), ThreadStatus::Ready)]), vec![]);
    assert!(store.receipts.begin(&other, seq));
    assert!(!store.receipts.begin(&id(), seq));
    store.end_session();
    assert!(store.receipts.begin(&id(), seq));
    assert_eq!(store.recover(&id(), EventSeq::ZERO), Some(Latest));
    assert!(store.receipts.begin(&id(), seq));
}

#[test]
fn stress_single_turn_projects_a_thousand_settled_tools_in_first_appearance_order() {
    let mut events = vec![event(1, "one", prompt())];
    for i in 0..1000 {
        let key = i.to_string();
        events.push(event(2 * i + 2, "one", call(&key)));
        events.push(event(
            2 * i + 3,
            "one",
            result(&key, ToolCallStatus::Completed),
        ));
    }
    let start = std::time::Instant::now();
    let store = latest(&events, false);
    let t = store.get(&id()).unwrap();
    let status = running("one");
    let active = t.active(&status).unwrap();
    let blocks = active.blocks().collect::<Vec<_>>();
    let elapsed = start.elapsed();
    assert_eq!(active.turn.unwrap().tools.len(), 1000);
    assert_eq!(blocks.len(), 1001);
    for (i, block) in blocks.iter().skip(1).enumerate() {
        assert!(
            matches!(block,ActiveBlock::Committed(BlockKey::Item(StreamItemKey::ToolOutput(id)),None) if id==&i.to_string())
        );
    }
    assert!(elapsed < std::time::Duration::from_secs(1));
    eprintln!(
        "1000 tools, 2001 events projected into {} blocks in {elapsed:?}",
        blocks.len()
    );
}
