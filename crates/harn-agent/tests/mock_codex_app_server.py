#!/usr/bin/env python3
"""Controllable mock `codex app-server --stdio` for offline Harn integration tests."""

import json
import os
import signal
import subprocess
import sys
import time

argv = sys.argv[1:]
scenario = "basic"
record_path = None
pid_file = None
grandchild_pid_file = None
inherit_grandchild_stdout = False
eof_marker = None

i = 0
while i < len(argv):
    if argv[i] == "--scenario" and i + 1 < len(argv):
        scenario = argv[i + 1]
        i += 2
    elif argv[i] == "--record" and i + 1 < len(argv):
        record_path = argv[i + 1]
        i += 2
    elif argv[i] == "--pid-file" and i + 1 < len(argv):
        pid_file = argv[i + 1]
        i += 2
    elif argv[i] == "--grandchild-pid-file" and i + 1 < len(argv):
        grandchild_pid_file = argv[i + 1]
        i += 2
    elif argv[i] == "--inherit-grandchild-stdout":
        inherit_grandchild_stdout = True
        i += 1
    elif argv[i] == "--eof-marker" and i + 1 < len(argv):
        eof_marker = argv[i + 1]
        i += 2
    else:
        i += 1

if pid_file:
    tmp_pid = f"{pid_file}.tmp"
    with open(tmp_pid, "w", encoding="utf-8") as fh:
        fh.write(str(os.getpid()))
    os.replace(tmp_pid, pid_file)

if grandchild_pid_file:
    # Spawn a grandchild in the SAME process group that ignores SIGTERM and inherits stderr
    # (and optionally stdout), simulating an MCP server or dev server left behind by an agent.
    grandchild = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(15)",
        ],
        stdin=subprocess.DEVNULL,
        stdout=None if inherit_grandchild_stdout else subprocess.DEVNULL,
    )
    tmp_gc = f"{grandchild_pid_file}.tmp"
    with open(tmp_gc, "w", encoding="utf-8") as fh:
        fh.write(str(grandchild.pid))
    os.replace(tmp_gc, grandchild_pid_file)

if scenario == "ignore_eof_on_close":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)

recorded = {
    "argv": argv,
    "received_mcp_secret": os.environ.get("MCP_SECRET") == "env-val-123",
    "codex_home": os.environ.get("CODEX_HOME"),
    "inbound": [],
}


def flush_record():
    if record_path:
        with open(record_path, "w", encoding="utf-8") as fh:
            json.dump(recorded, fh)


def send(frame):
    sys.stdout.write(json.dumps(frame) + "\n")
    sys.stdout.flush()


def read_frame():
    line = sys.stdin.readline()
    if not line:
        return None
    msg = json.loads(line)
    recorded["inbound"].append(msg)
    flush_record()
    return msg


flush_record()

turn_counter = 0
deferred_stale_interrupt_id = None

while True:
    msg = read_frame()
    if msg is None:
        if eof_marker:
            with open(eof_marker, "w", encoding="utf-8") as fh:
                fh.write("eof\n")
        if scenario == "stale_interrupt_error_before_next_turn":
            if turn_counter == 1:
                next_msg = read_frame()
                if next_msg is None:
                    break
                if next_msg.get("method") == "turn/interrupt":
                    deferred_stale_interrupt_id = next_msg["id"]
                    # Turn 1 finishes naturally before the interrupt error arrives on stdout.
                    send({
                        "method": "turn/completed",
                        "params": {
                            "turn": {"id": prov_turn_id, "status": "completed", "durationMs": 12}
                        },
                    })
                continue
            # Turn 2: emit the delayed interrupt rejection from Turn 1 before completing Turn 2.
            if deferred_stale_interrupt_id is not None:
                send({
                    "id": deferred_stale_interrupt_id,
                    "error": {"code": -32600, "message": "turn 1 already completed"},
                })
                deferred_stale_interrupt_id = None
            send({
                "method": "turn/completed",
                "params": {"turn": {"id": prov_turn_id, "status": "completed", "durationMs": 9}},
            })
            continue

        if scenario == "ignore_eof_on_close":
            time.sleep(10)
        break

    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        if scenario == "hang_after_spawn_for_cancel":
            time.sleep(15)
            break
        send({
            "id": req_id,
            "result": {
                "userAgent": "harn/0.174.0 (Linux; x86_64) mock",
                "codexHome": os.environ.get("CODEX_HOME", "/default/codex"),
                "platformFamily": "unix",
                "platformOs": "linux",
            },
        })
        continue

    if method == "initialized":
        send({
            "method": "remoteControl/status/changed",
            "params": {"connected": False},
            "emittedAtMs": 1796316800000,
        })
        continue

    if method == "account/read":
        if scenario == "unauthenticated":
            send({
                "id": req_id,
                "result": {
                    "account": None,
                    "requiresOpenaiAuth": True,
                },
            })
        else:
            send({
                "id": req_id,
                "result": {
                    "account": {"type": "chatgpt", "planType": "pro"},
                    "requiresOpenaiAuth": True,
                },
            })
        continue

    if method == "model/list":
        cursor = params.get("cursor")
        if cursor is None:
            send({
                "id": req_id,
                "result": {
                    "data": [{
                        "id": "gpt-6.2-sol",
                        "model": "gpt-6.2-sol",
                        "displayName": "GPT-6.2 Sol",
                        "isDefault": True,
                        "defaultReasoningEffort": "medium",
                        "supportedReasoningEfforts": [
                            {"reasoningEffort": "low"},
                            {"reasoningEffort": "high"},
                        ],
                    }],
                    "nextCursor": "page-2",
                },
            })
        else:
            send({
                "id": req_id,
                "result": {
                    "data": [{
                        "id": "gpt-6.1-mini",
                        "model": "gpt-6.1-mini",
                        "displayName": "GPT-6.1 Mini",
                        "isDefault": False,
                        "defaultReasoningEffort": "low",
                        "supportedReasoningEfforts": ["low", "medium"],
                    }],
                    "nextCursor": None,
                },
            })
        continue

    if method == "permissionProfile/list":
        danger_allowed = scenario != "enterprise_restricted"
        send({
            "id": req_id,
            "result": {
                "data": [
                    {"id": ":read-only", "allowed": True},
                    {"id": ":workspace", "allowed": True},
                    {"id": ":danger-full-access", "allowed": danger_allowed},
                ],
                "nextCursor": None,
            },
        })
        continue

    if method == "configRequirements/read":
        reqs = None
        if scenario == "enterprise_restricted":
            reqs = {
                "allowedApprovalPolicies": ["on-request"],
                "allowedSandboxModes": ["read-only", "workspace-write"],
            }
        send({"id": req_id, "result": {"requirements": reqs}})
        continue

    if method == "account/rateLimits/read":
        if scenario in ("unauthenticated", "rate_limit_rpc_error"):
            send({
                "id": req_id,
                "error": {
                    "code": -32600,
                    "message": "codex account authentication required to read rate limits",
                },
            })
        else:
            send({
                "id": req_id,
                "result": {
                    "ordinaryUsageAllowed": True,
                    "rateLimitsByLimitId": {
                        "codex": {
                            "limitId": "codex",
                            "primary": {
                                "usedPercent": 12,
                                "windowDurationMins": 300,
                                "resetsAt": 1796888118,
                            },
                            "planType": "pro",
                            "spendControlReached": False,
                            "rateLimitReachedType": None,
                        }
                    },
                },
            })
        continue

    if method == "thread/start":
        if scenario == "echo_secret_startup_error":
            token = os.environ["HARN_WORKER_BOOTSTRAP"]
            sys.stderr.write(
                f"startup config failed with header Bearer hdr-val-secret-999 and env-secret-888 / {token}\n"
            )
            sys.stderr.flush()
            send({
                "id": req_id,
                "error": {
                    "code": -32600,
                    "message": f"bad MCP header Bearer hdr-val-secret-999 / env-secret-888 / {token}",
                },
            })
            continue

        policy = params.get("approvalPolicy", "on-request")
        sandbox = params.get("sandbox", "workspace-write")
        reviewer = params.get("approvalsReviewer", "user")

        sandbox_map = {
            "read-only": "readOnly",
            "workspace-write": "workspaceWrite",
            "danger-full-access": "dangerFullAccess",
        }
        sandbox_wire = sandbox_map.get(sandbox, sandbox)

        if scenario == "downgrade_sandbox":
            sandbox_wire = "workspaceWrite"
        elif scenario == "downgrade_reviewer":
            reviewer = "auto_review"

        send({
            "id": req_id,
            "result": {
                "thread": {"id": "thr_mock_started", "turns": []},
                "approvalPolicy": policy,
                "approvalsReviewer": reviewer,
                "sandbox": {"type": sandbox_wire},
            },
        })
        if scenario == "wedge_stdin_after_start":
            time.sleep(30)
        continue

    if method == "thread/resume":
        sandbox_map = {
            "read-only": "readOnly",
            "workspace-write": "workspaceWrite",
            "danger-full-access": "dangerFullAccess",
        }
        sandbox = params.get("sandbox", "read-only")
        sandbox_wire = sandbox_map.get(sandbox, sandbox)
        send({
            "id": req_id,
            "result": {
                "thread": {
                    "id": params.get("threadId", "thr_mock_resumed"),
                    "turns": [{"id": "old_turn_1"}, {"id": "old_turn_2"}],
                },
                "approvalPolicy": params.get("approvalPolicy", "on-request"),
                "approvalsReviewer": params.get("approvalsReviewer", "user"),
                "sandbox": {"type": sandbox_wire},
            },
        })
        continue

    if method == "turn/start":
        if scenario == "malformed_turn_start":
            sys.stdout.write("{not-valid-json\n")
            sys.stdout.flush()
            time.sleep(5)
            continue

        turn_counter += 1
        prov_turn_id = f"prov_turn_{turn_counter}"
        send({"id": req_id, "result": {"turn": {"id": prov_turn_id, "status": "inProgress"}}})
        send({
            "method": "turn/started",
            "params": {"threadId": params.get("threadId"), "turn": {"id": prov_turn_id}},
            "emittedAtMs": 1796317000000,
        })

        if scenario == "crash_during_turn_with_grandchild":
            send({
                "method": "item/started",
                "params": {
                    "turnId": prov_turn_id,
                    "item": {"id": "msg_crash", "type": "agentMessage", "phase": "commentary"},
                },
            })
            send({
                "method": "item/agentMessage/delta",
                "params": {
                    "turnId": prov_turn_id,
                    "itemId": "msg_crash",
                    "delta": "before crash",
                },
            })
            sys.exit(42)

        if scenario == "basic":
            send({
                "method": "item/started",
                "params": {
                    "turnId": prov_turn_id,
                    "item": {"id": "msg_1", "type": "agentMessage", "phase": "commentary"},
                },
            })
            send({
                "method": "item/agentMessage/delta",
                "params": {"turnId": prov_turn_id, "itemId": "msg_1", "delta": "Checking..."},
            })
            send({
                "method": "item/completed",
                "params": {
                    "turnId": prov_turn_id,
                    "item": {
                        "id": "msg_1",
                        "type": "agentMessage",
                        "phase": "final_answer",
                        "text": f"Echo: {params['input'][0]['text']}",
                    },
                },
            })
            send({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "turnId": prov_turn_id,
                    "tokenUsage": {
                        "total": {
                            "totalTokens": 120 * turn_counter,
                            "inputTokens": 100 * turn_counter,
                            "cachedInputTokens": 40 * turn_counter,
                            "outputTokens": 20 * turn_counter,
                        },
                        "last": {"totalTokens": 120, "inputTokens": 100, "outputTokens": 20},
                        "modelContextWindow": 200000,
                    },
                },
            })
            send({
                "method": "turn/completed",
                "params": {"turn": {"id": prov_turn_id, "status": "completed", "durationMs": 42}},
            })
            continue

        if scenario == "mcp_elicitation":
            token = os.environ["HARN_WORKER_BOOTSTRAP"]
            assert token == "mock-worker-bootstrap" and all(token not in arg for arg in argv)
            method = "mcpServer/elicitation/request"
            for i, (mode, meta) in enumerate([
                ("url", {"codex_approval_kind": "mcp_tool_call"}),
                ("form", {"codex_approval_kind": "other"}),
                ("form", {}),
            ]):
                send({"id": i, "method": method, "params": {
                    "turnId": prov_turn_id, "mode": mode, "_meta": meta,
                }})
                reply = read_frame()
                assert reply["id"] == i and reply["error"]["code"] == -32601
            for i, expected in enumerate([
                {"action": "accept", "content": {}},
                {"action": "accept", "content": {}, "_meta": {"persist": "session"}},
                {"action": "accept", "content": {}, "_meta": {"persist": "always"}},
                {"action": "decline", "content": None},
                {"action": "cancel", "content": None},
            ]):
                meta = {"codex_approval_kind": "mcp_tool_call", "tool_name": "worker_cancel",
                        "tool_params": {"run_id": "run_1_1"}}
                if i > 0:
                    meta["persist"] = ["session", "always"]
                send({"id": i, "method": method, "params": {
                    "turnId": prov_turn_id, "serverName": "harn_workers", "mode": "form",
                    "_meta": meta, "message": "Allow worker_cancel?",
                    "requestedSchema": {"type": "object", "properties": {}},
                }})
                assert read_frame() == {"id": i, "result": expected}
                send({"method": "serverRequest/resolved", "params": {"requestId": i}})
            send({"method": "error", "params": {
                "turnId": prov_turn_id, "willRetry": True,
                "error": {"message": token, "additionalDetails": token},
            }})
            send({"method": "turn/completed", "params": {"turn": {"id": prov_turn_id, "status": "completed"}}})
            continue

        if scenario == "approvals_and_unsupported":
            # 1. Unsupported server request with colliding ID 0 must receive -32601.
            send({
                "id": 0,
                "method": "mcpServer/elicitation/request",
                "params": {"server": "demo"},
            })
            err_reply = read_frame()
            if (
                err_reply is None
                or err_reply.get("id") != 0
                or err_reply.get("error", {}).get("code") != -32601
            ):
                sys.stderr.write(f"expected -32601 for id 0, got {err_reply}\n")
                sys.exit(2)

            # 2. File-change item followed by approval joining diff by itemId.
            send({
                "method": "item/started",
                "params": {
                    "turnId": prov_turn_id,
                    "item": {
                        "id": "fc_1",
                        "type": "fileChange",
                        "changes": [{
                            "path": "src/lib.rs",
                            "kind": {"type": "update"},
                            "diff": "@@ -1 +1 @@\n-old\n+new\n",
                        }],
                    },
                },
            })
            send({
                "id": 1,
                "method": "item/fileChange/requestApproval",
                "params": {
                    "turnId": prov_turn_id,
                    "itemId": "fc_1",
                    "grantRoot": "/workspace",
                    "reason": "apply patch",
                },
            })
            fc_reply = read_frame()
            if fc_reply is None or fc_reply.get("result", {}).get("decision") != "acceptForSession":
                sys.stderr.write(f"unexpected fileChange approval reply: {fc_reply}\n")
                sys.exit(3)
            send({"method": "serverRequest/resolved", "params": {"requestId": 1}})
            send({
                "method": "item/completed",
                "params": {
                    "turnId": prov_turn_id,
                    "item": {"id": "fc_1", "type": "fileChange", "status": "completed"},
                },
            })

            # 3. Command approval declined -> agent adapts and asks a structured question.
            send({
                "id": 2,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "turnId": prov_turn_id,
                    "itemId": "cmd_1",
                    "command": "rm -rf /tmp/demo",
                    "cwd": "/workspace",
                    "reason": "clean temp",
                },
            })
            cmd_reply = read_frame()
            if cmd_reply is None or cmd_reply.get("result", {}).get("decision") != "decline":
                sys.stderr.write(f"unexpected command approval reply: {cmd_reply}\n")
                sys.exit(4)
            send({"method": "serverRequest/resolved", "params": {"requestId": 2}})

            # 4. Structured user input question.
            send({
                "id": 3,
                "method": "item/tool/requestUserInput",
                "params": {
                    "turnId": prov_turn_id,
                    "itemId": "q_1",
                    "isBlocking": True,
                    "questions": [{
                        "id": "env",
                        "header": "Target",
                        "question": "Which target?",
                        "options": [{"label": "staging", "description": "Staging env"}],
                        "isOther": False,
                        "isSecret": False,
                    }],
                },
            })
            q_reply = read_frame()
            if (
                q_reply is None
                or q_reply.get("result", {}).get("answers", {}).get("env", {}).get("answers")
                != ["staging"]
            ):
                sys.stderr.write(f"unexpected user input reply: {q_reply}\n")
                sys.exit(5)
            send({"method": "serverRequest/resolved", "params": {"requestId": 3}})
            send({
                "method": "turn/completed",
                "params": {"turn": {"id": prov_turn_id, "status": "completed", "durationMs": 88}},
            })
            continue

        if scenario == "interruptible":
            next_msg = read_frame()
            if next_msg is None:
                break
            if next_msg.get("method") == "turn/interrupt":
                if next_msg.get("params", {}).get("turnId") != prov_turn_id:
                    sys.stderr.write(f"mismatched interrupt turnId: {next_msg}\n")
                    sys.exit(6)
                send({"id": next_msg["id"], "result": {}})
                send({
                    "method": "turn/completed",
                    "params": {
                        "turn": {"id": prov_turn_id, "status": "interrupted", "durationMs": 15}
                    },
                })
            continue

        if scenario == "crash_after_terminal_error":
            send({
                "method": "account/rateLimits/updated",
                "params": {
                    "rateLimits": {
                        "limitId": "codex",
                        "primary": {"usedPercent": 100, "resetsAt": 1796888118},
                        "rateLimitReachedType": "rate_limit_reached",
                    }
                },
            })
            send({
                "method": "error",
                "params": {
                    "turnId": prov_turn_id,
                    "willRetry": False,
                    "error": {
                        "message": "Usage limit reached",
                        "codexErrorInfo": "usageLimitExceeded",
                    },
                },
            })
            sys.exit(1)

        if scenario == "crash_suddenly":
            sys.stderr.write("fatal mock backend crash\n")
            sys.stderr.flush()
            sys.exit(42)

        if scenario == "burst_then_interrupt":
            for idx in range(1400):
                send({
                    "method": "item/agentMessage/delta",
                    "params": {"turnId": prov_turn_id, "itemId": "msg_burst", "delta": f"c{idx} "},
                })
            next_msg = read_frame()
            if next_msg is None:
                break
            if next_msg.get("method") == "turn/interrupt":
                send({"id": next_msg["id"], "result": {}})
                send({
                    "method": "turn/completed",
                    "params": {
                        "turn": {"id": prov_turn_id, "status": "interrupted", "durationMs": 20}
                    },
                })
            continue

        if scenario == "burst_crash_after_terminal_error":
            for idx in range(320):
                send({
                    "method": "item/agentMessage/delta",
                    "params": {"turnId": prov_turn_id, "itemId": "msg_burst", "delta": f"d{idx}"},
                })
            send({
                "method": "error",
                "params": {
                    "turnId": prov_turn_id,
                    "willRetry": False,
                    "error": {
                        "message": "Terminal error after burst",
                        "codexErrorInfo": "serverOverloaded",
                    },
                },
            })
            sys.exit(1)

        if scenario == "stale_interrupt_error_before_next_turn":
            if turn_counter == 1:
                next_msg = read_frame()
                if next_msg is None:
                    break
                if next_msg.get("method") == "turn/interrupt":
                    deferred_stale_interrupt_id = next_msg["id"]
                    # Turn 1 finishes naturally before the interrupt error arrives on stdout.
                    send({
                        "method": "turn/completed",
                        "params": {
                            "turn": {"id": prov_turn_id, "status": "completed", "durationMs": 12}
                        },
                    })
                continue
            # Turn 2: emit the delayed interrupt rejection from Turn 1 before completing Turn 2.
            if deferred_stale_interrupt_id is not None:
                send({
                    "id": deferred_stale_interrupt_id,
                    "error": {"code": -32600, "message": "turn 1 already completed"},
                })
                deferred_stale_interrupt_id = None
            send({
                "method": "turn/completed",
                "params": {"turn": {"id": prov_turn_id, "status": "completed", "durationMs": 9}},
            })
            continue

        if scenario == "ignore_eof_on_close":
            continue
