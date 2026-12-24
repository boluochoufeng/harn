//! Exercises replay, subscription and signal ordering against a scripted Unix socket peer.

use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::process::{Output, Stdio};
use std::time::Duration;

use harn_protocol::{
    METHOD_SYSTEM_HELLO, METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_SEND_MESSAGE,
    NOTIF_EVENT_APPENDED, NOTIF_PROJECTION_SNAPSHOT_END, NOTIF_THREAD_STREAM_DELTA,
    NOTIF_THREAD_STREAM_SNAPSHOT, RequestId, RpcErrorObject, RpcFrame, RpcNotification, RpcRequest,
    RpcResponse, decode_frame, encode_ndjson_line,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::time;

use super::support::ShortTempDir;

/// Bounds the entire exchange, including waiting for output before replying.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(15);
/// Exceeds the shared client's 4,096-frame queue even after the terminal event.
const REPLAY_FRAMES: usize = 10_000;

struct Peer {
    socket: BufReader<UnixStream>,
    subscription: RequestId,
    child: Child,
}

async fn request(socket: &mut BufReader<UnixStream>, method: &str) -> RpcRequest {
    let mut line = String::new();
    socket
        .read_line(&mut line)
        .await
        .expect("the open socket must carry a request");
    let RpcFrame::Request(request) = decode_frame(&line).expect("harn must emit valid JSON-RPC")
    else {
        panic!("expected {method}, got {line}");
    };
    assert_eq!(request.method, method);
    request
}

async fn send(socket: &mut BufReader<UnixStream>, frame: RpcFrame) {
    let line = encode_ndjson_line(&frame).expect("the scripted frame fits the protocol limit");
    socket
        .write_all(line.as_bytes())
        .await
        .expect("harn must keep the socket open for the scripted reply");
}

async fn follow(args: &[&str], script: impl AsyncFnOnce(&mut Peer)) -> Output {
    follow_with_stdout(args, Stdio::piped(), script).await
}

async fn follow_with_stdout(
    args: &[&str],
    stdout: Stdio,
    script: impl AsyncFnOnce(&mut Peer),
) -> Output {
    time::timeout(SCRIPT_TIMEOUT, async {
        let temp = ShortTempDir::new("follow");
        let path = temp.root.join("h.sock");
        let listener =
            UnixListener::bind(&path).expect("the short temporary socket path is available");
        let child = Command::new(env!("CARGO_BIN_EXE_harn"))
            .arg("--socket")
            .arg(path)
            .args(["thread", "send", "thr_1", "hello", "--follow"])
            .args(args)
            .stdout(stdout)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("Cargo built the harn executable");

        let mut socket = BufReader::new(
            listener
                .accept()
                .await
                .expect("harn connects to the scripted socket")
                .0,
        );
        let hello = request(&mut socket, METHOD_SYSTEM_HELLO).await;
        assert_eq!(
            hello.params.expect("hello identifies its client")["client_kind"],
            "cli"
        );
        let metadata = json!({
            "daemon": {"version":"test","host_arch":"test","host_os":"test","instance_id":"dmon_test",
            "pid":123,"data_dir":"/tmp/h","socket_path":"/tmp/test.sock","executable_path":"/bin/harnd",
            "ws_listen":null,"launch_origin":"manual","logging":{"kind":"stderr"}}, "latest_event_seq": 6
        });
        send(
            &mut socket,
            RpcFrame::Response(RpcResponse::ok(hello.id, metadata)),
        )
        .await;
        let message = request(&mut socket, METHOD_THREAD_SEND_MESSAGE).await;
        assert_eq!(
            message.params.expect("send identifies its thread")["thread_id"],
            "thr_1"
        );
        let turn = json!({"turn_id":"trn_1", "event_seq":7});
        send(
            &mut socket,
            RpcFrame::Response(RpcResponse::ok(message.id, turn)),
        )
        .await;
        let subscribe = request(&mut socket, METHOD_SYSTEM_SUBSCRIBE_EVENTS).await;
        assert_eq!(subscribe.params, Some(json!({"after_seq":6})));

        let mut peer = Peer {
            socket,
            subscription: subscribe.id,
            child,
        };
        script(&mut peer).await;
        let output = peer
            .child
            .wait_with_output()
            .await
            .expect("the test owns the harn child and its pipes");
        let mut extra = String::new();
        peer.socket
            .read_to_string(&mut extra)
            .await
            .expect("the CLI closes its socket on exit");
        assert!(extra.is_empty(), "unexpected RPC after subscribe: {extra}");
        output
    })
    .await
    .expect("follow must finish without waiting for an RPC timeout")
}

impl Peer {
    async fn notify(&mut self, method: &str, params: Value) {
        send(
            &mut self.socket,
            RpcFrame::Notification(RpcNotification::new(method, Some(params))),
        )
        .await;
    }

    async fn reply(&mut self, result: Value) {
        send(
            &mut self.socket,
            RpcFrame::Response(RpcResponse::ok(self.subscription.clone(), result)),
        )
        .await;
    }

    async fn acknowledge(&mut self) {
        self.reply(json!({"latest_event_seq":9})).await;
    }

    async fn reject(&mut self) {
        let error = RpcErrorObject::internal_error("projection failed");
        send(
            &mut self.socket,
            RpcFrame::Response(RpcResponse::err(Some(self.subscription.clone()), error)),
        )
        .await;
    }

    async fn expect_event(&mut self, event: Value) {
        self.notify(NOTIF_EVENT_APPENDED, event.clone()).await;
        // The next frame is withheld until the CLI has flushed this line.
        let mut stdout = BufReader::new(
            self.child
                .stdout
                .as_mut()
                .expect("follow starts with piped stdout"),
        );
        let mut line = String::new();
        stdout
            .read_line(&mut line)
            .await
            .expect("follow writes UTF-8 event lines");
        assert_eq!(
            serde_json::from_str::<Value>(&line).expect("each stdout line is one JSON event"),
            event
        );
    }

    async fn interrupt(&self) {
        let status = Command::new("kill")
            .arg("-INT")
            .arg(
                self.child
                    .id()
                    .expect("the CLI has not exited before SIGINT")
                    .to_string(),
            )
            .status()
            .await
            .expect("the Unix test host provides kill");
        assert!(status.success());
    }
}

fn event(seq: i64, kind: &str, payload: Value) -> Value {
    json!({
        "seq":seq, "thread_id":"thr_1", "workspace_id":"ws_1", "turn_id":"trn_1",
        "kind":kind, "payload":payload, "created_at_ms":1000
    })
}

fn completed() -> Value {
    event(9, "turn_completed", json!({"turn_id":"trn_1"}))
}

fn failed() -> Value {
    event(
        8,
        "error",
        json!({"transient":false, "code":"denied", "message":"access denied"}),
    )
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
}

fn assert_failure(output: &Output, message: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(message),
        "{output:?}"
    );
}

#[tokio::test]
async fn terminal_replay_drains_large_snapshot_silently_until_ack() {
    let output = follow(&["--json"], async |peer| {
        let mut other_thread = failed();
        other_thread["thread_id"] = json!("thr_2");
        peer.notify(NOTIF_EVENT_APPENDED, other_thread).await;
        let mut other_turn = failed();
        other_turn["turn_id"] = json!("trn_2");
        peer.notify(NOTIF_EVENT_APPENDED, other_turn).await;
        peer.expect_event(completed()).await;
        peer.notify(NOTIF_EVENT_APPENDED, failed()).await;
        let frame = RpcFrame::Notification(RpcNotification::new(
            NOTIF_PROJECTION_SNAPSHOT_END,
            Some(json!({})),
        ));
        let replay = encode_ndjson_line(&frame).unwrap().repeat(REPLAY_FRAMES);
        peer.socket.write_all(replay.as_bytes()).await.unwrap();
        peer.acknowledge().await;
    })
    .await;
    assert_success(&output);
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn terminal_failure_is_printed_before_ack_and_fails_the_turn() {
    let output = follow(&["--json"], async |peer| {
        peer.expect_event(failed()).await;
        peer.notify(NOTIF_EVENT_APPENDED, completed()).await;
        peer.acknowledge().await;
    })
    .await;
    assert_failure(&output, "turn trn_1 failed (denied): access denied");
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn subscription_rejection_wins_over_rendered_terminal_event() {
    let output = follow(&["--json"], async |peer| {
        peer.expect_event(failed()).await;
        peer.reject().await;
    })
    .await;
    assert_failure(&output, "(-32603): projection failed");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("turn trn_1 failed"));
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn immediate_subscription_rejection_has_no_stdout() {
    let output = follow(&["--json"], async |peer| peer.reject().await).await;
    assert_failure(&output, "(-32603): projection failed");
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn eof_before_turn_end_identifies_the_unfinished_turn() {
    let output = follow(&["--json"], async |peer| {
        peer.acknowledge().await;
        peer.socket.shutdown().await.unwrap();
    })
    .await;
    assert_failure(
        &output,
        "harnd closed event stream before turn trn_1 finished",
    );
}

#[tokio::test]
async fn queued_terminal_event_precedes_eof() {
    let output = follow(&["--json"], async |peer| {
        peer.acknowledge().await;
        peer.notify(NOTIF_EVENT_APPENDED, completed()).await;
        peer.socket.shutdown().await.unwrap();
    })
    .await;
    assert_success(&output);
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        completed()
    );
}

#[tokio::test]
async fn invalid_subscription_results_fail_even_after_a_terminal_event() {
    for result in [json!({"latest_event_seq":null}), json!({})] {
        let output = follow(&["--json"], async |peer| {
            peer.expect_event(completed()).await;
            peer.reply(result).await;
        })
        .await;
        assert_failure(&output, "invalid system.subscribe_events payload");
    }
}

#[tokio::test]
async fn json_follow_rejects_malformed_stream_notifications() {
    let output = follow(&["--json"], async |peer| {
        peer.acknowledge().await;
        peer.notify(NOTIF_THREAD_STREAM_DELTA, json!({})).await;
    })
    .await;
    assert_failure(&output, "invalid notification thread.stream_delta");
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn human_follow_prints_streamed_message_once_and_ignores_late_delta() {
    let output = follow(&[], async |peer| {
        peer.acknowledge().await;
        let snapshot = json!({
            "thread_id":"thr_1", "turn_id":"trn_1", "workspace_id":"ws_1", "updated_at_ms":1,
            "items":[{"kind":"assistant_message","item_id":"item","text":"hel","started_at_ms":1}]
        });
        let delta = json!({
            "thread_id":"thr_1","turn_id":"trn_1","workspace_id":"ws_1","created_at_ms":2,
            "delta":{"kind":"assistant_message","item_id":"item","delta":"lo"}
        });
        peer.notify(NOTIF_THREAD_STREAM_SNAPSHOT, snapshot).await;
        peer.notify(NOTIF_THREAD_STREAM_DELTA, delta.clone()).await;
        peer.notify(
            NOTIF_EVENT_APPENDED,
            event(
                8,
                "assistant_message",
                json!({"item_id":"item","text":"hello"}),
            ),
        )
        .await;
        peer.notify(NOTIF_THREAD_STREAM_DELTA, delta).await;
        peer.notify(NOTIF_EVENT_APPENDED, completed()).await;
    })
    .await;
    assert_success(&output);
    assert_eq!(output.stdout, b"hello\n");
}

#[tokio::test]
async fn interrupt_during_subscription_closes_without_cancelling_turn() {
    let output = follow(&["--json"], async |peer| peer.interrupt().await).await;
    assert_success(&output);
}

#[tokio::test]
async fn interrupt_during_live_follow_closes_without_cancelling_turn() {
    let output = follow(&["--json"], async |peer| {
        peer.acknowledge().await;
        peer.expect_event(event(7, "user_message", json!({"text":"hello"})))
            .await;
        peer.interrupt().await;
    })
    .await;
    assert_success(&output);
}

#[tokio::test]
async fn closed_stdout_returns_a_write_error_during_replay() {
    // Concurrent macOS spawns can inherit a pipe reader before CLOEXEC is set.
    // Socket shutdown disables writes across every duplicate of the child's stdout.
    let (writer, _reader) = StdUnixStream::pair().unwrap();
    let stdout = Stdio::from(OwnedFd::from(writer.try_clone().unwrap()));
    let output = follow_with_stdout(&["--json"], stdout, async |peer| {
        writer.shutdown(Shutdown::Write).unwrap();
        peer.notify(NOTIF_EVENT_APPENDED, completed()).await;
    })
    .await;
    assert_failure(&output, "failed to write stdout");
}
