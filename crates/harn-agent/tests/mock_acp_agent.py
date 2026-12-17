#!/usr/bin/env python3
"""Deterministic ACP v1 stdio mock and captured transcript playback."""

import argparse
import json
import os
import subprocess
import sys
import time

parser = argparse.ArgumentParser()
parser.add_argument("--scenario", default="basic")
parser.add_argument("--fixture")
parser.add_argument("--record")
args = parser.parse_args()
record = {
    "pid": os.getpid(),
    "cwd": os.getcwd(),
    "env": {key: os.environ.get(key) for key in
            ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"]},
    "inbound": [],
}


if args.scenario == "descendant":
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"],
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
    record["child"] = child.pid


def save():
    if args.record:
        temporary = args.record + ".tmp"
        with open(temporary, "w") as file:
            json.dump(record, file)
        os.replace(temporary, args.record)


def read():
    line = sys.stdin.readline()
    if not line:
        return None
    frame = json.loads(line)
    record["inbound"].append(frame)
    save()
    return frame


def send(frame):
    print(json.dumps({"jsonrpc": "2.0", **frame}), flush=True)


def reply(request, result):
    send({"id": request["id"], "result": result})


def close_if_requested(frame):
    if frame is not None and frame.get("method") == "session/close":
        reply(frame, {})
        return True
    return frame is None


def replay():
    with open(args.fixture) as file:
        entries = [json.loads(line) for line in file]
    client_ids = {}
    mode_request = None
    mode_options = None
    for entry in entries:
        frame = entry["frame"]
        if entry["direction"] == "client_to_server":
            actual = read()
            if close_if_requested(actual):
                return
            if "method" in frame:
                # Replay the captured Qwen mode update as the synchronous v1 response.
                if frame["method"] == "session/set_mode":
                    mode_request = frame["id"]
                    params = frame["params"]
                    frame["method"] = "session/set_config_option"
                    frame["params"] = {"sessionId": params["sessionId"], "configId": "mode",
                                       "value": params["modeId"]}
                assert actual["method"] == frame["method"], (actual, frame)
                if "id" in frame:
                    client_ids[frame["id"]] = actual["id"]
                if frame["method"] in ("session/new", "session/resume", "session/load"):
                    assert "antigravity" not in actual["params"].get("_meta", {})
                if frame["method"] in ("session/prompt", "session/set_config_option", "session/cancel"):
                    assert actual["params"] == frame["params"], (actual, frame)
            else:
                assert actual == frame, (actual, frame)
        else:
            if mode_request and frame.get("method") == "session/update":
                mode_options = frame["params"]["update"].get("configOptions", mode_options)
            if "result" in frame:
                if frame["id"] == mode_request:
                    frame["result"] = {"configOptions": mode_options}
                    mode_request = None
                frame["id"] = client_ids[frame["id"]]
            send(frame)
    close_if_requested(read())


session_id = "mock-session"
mode = "auto"
model = "model-a"
effort = "high"
turn_number = 0


def modes():
    if args.scenario == "no-modes":
        return None
    result = {"currentModeId": mode, "availableModes": [
        {"id": "auto", "name": "Automatic"},
        {"id": "interactive", "name": "Interactive", "description": "Ask first."},
    ]}
    if args.scenario == "config-only-mode":
        result["availableModes"].pop()
    return result


def configs():
    result = [
        {"id": "model-selector", "name": "Model", "category": "model", "type": "select",
         "currentValue": model, "options": [
             {"value": "model-a", "name": "Model A"},
             {"value": "model-b", "name": "Model B"}]},
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select",
         "currentValue": mode, "options": [
             {"value": "auto", "name": "Automatic"},
             {"value": "interactive", "name": "Interactive", "description": "Ask first."}]},
    ]
    if args.scenario == "effort":
        options = [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]
        if model == "model-a":
            options.append({"value": "xhigh", "name": "Extra"})
        result.append({"id": "thinking", "category": "thought_level", "name": "Thinking",
                       "type": "select", "currentValue": effort, "options": options})
    if args.scenario in ("legacy-mode", "closed-stdin", "no-modes"):
        result.pop(1)
    if args.scenario == "no-model-selector":
        result.pop(0)
    return result


def update(update_kind, **fields):
    send({"method": "session/update", "params": {"sessionId": session_id,
          "update": {"sessionUpdate": update_kind, **fields}}})


def text(kind, value):
    update(kind, content={"type": "text", "text": value})


def elicit(params):
    send({"method": "elicitation/create", "id": "form", "params": params})


def confirmation(**scope):
    return {"mode": "form", "message": "Continue?", "requestedSchema": {
        "type": "object", "title": "Check", "properties": {}}, **scope}


def prompt(request):
    global turn_number
    turn_number += 1
    value = request["params"]["prompt"][0]["text"]
    assert mode == "interactive", mode
    if value == "closed-stdin":
        os.close(0)
        text("agent_thought_chunk", "thinking")
        time.sleep(30)
        return
    text("agent_thought_chunk", "thinking")
    if args.scenario == "forms":
        if value == "unsupported":
            for params in [
                confirmation(sessionId="wrong"), confirmation(requestId=-1),
                {"mode": "url", "sessionId": session_id, "message": "Open",
                 "url": "https://example.test", "elicitationId": "e"},
                {"mode": "custom", "message": "Other", "sessionId": session_id},
                *[{**confirmation(sessionId=session_id), "requestedSchema": {
                    "type": "object", "properties": {"x": prop}}}
                  for prop in [{"type": "object"}, {"type": "array", "items": {"type": "other"}}]],
            ]:
                elicit(params)
                read()
        else:
            if value.startswith("{"):
                elicit({"sessionId": session_id, "toolCallId": "tool", "mode": "form",
                        "message": "Configure", "requestedSchema": json.loads(value)})
            else:
                elicit(confirmation(requestId=request["id"]))
            if value == "finish":
                reply(request, {"stopReason": "end_turn"})
                read()
                return
            response = read()
            if response.get("method") == "session/cancel":
                read()
                reply(request, {"stopReason": "cancelled"})
                return
            if value.startswith("{"):
                send({"id": request["id"], "error": {"code": -32004,
                      "message": "echo " + response["result"]["content"]["password"]}})
                return
        reply(request, {"stopReason": "end_turn"})
        return
    if value == "eof":
        print("ACP prompt exited unexpectedly", file=sys.stderr, flush=True)
        sys.exit(0)
    if value in ("auth-required", "rpc-error"):
        code = -32000 if value == "auth-required" else -32004
        message = "prompt rejected"
        if args.scenario == "append":
            message += ': "prompt"'
        send({"id": request["id"], "error": {"code": code, "message": message}})
        return
    if value == "unknown-update":
        update("prompt_suggestions_update", suggestions=[])
        text("agent_message_chunk", "done")
        reply(request, {"stopReason": "end_turn"})
        return
    if value == "malformed-update":
        update("agent_message_chunk")
        return
    if value == "malformed-nested-update":
        update("agent_message_chunk", content={"type": "unknown_content_type"})
        return
    if value == "malformed-usage-update":
        update("usage_update", used="not-a-number")
        return
    if value == "partial-usage-update":
        update("usage_update", used=12)
        return
    tool_id = f"call-{turn_number}\nopaque-id"
    tool_call = {"toolCallId": tool_id, "title": "example command",
                 "kind": "execute", "status": "pending", "rawInput": {"command": "echo ok"}}
    update("tool_call", **tool_call)
    metadata = {}
    if args.scenario == "auto-review":
        update("tool_call", toolCallId="edit", title="edit example", kind="edit", status="in_progress")
        update("tool_call_update", toolCallId="edit", status="pending",
               _meta={"antigravity": {"autoReview": {"decision": "approved", "mode": "accept-edits"}}})
        update("tool_call_update", toolCallId="edit", status="completed")
        metadata = {"_meta": {"antigravity": {"autoReview": {
            "decision": "escalated", "mode": "accept-edits", "trigger": {"type": "default_fallback"},
        }}}}
        update("tool_call_update", toolCallId=tool_id, status="pending", **metadata)
    request_id = "permission-id" if turn_number % 2 else 1
    send({"id": request_id, "method": "session/request_permission", "params": {
        "sessionId": session_id, "toolCall": tool_call, **metadata,
        "options": [
            {"optionId": "persist", "name": 'Always allow "echo"', "kind": "allow_always"},
            {"optionId": "once", "name": "Allow", "kind": "allow_once"},
            {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
        ]}})
    if value == "wedged":
        elicit(confirmation(sessionId=session_id))
    decision = read()
    if decision is None:
        return
    if decision.get("method") == "session/cancel":
        assert decision["params"]["sessionId"] == session_id
        if value == "wedged":
            assert read()["result"] == {"action": "cancel"}
            assert read()["result"]["outcome"] == {"outcome": "cancelled"}
            # Saturate the event channel before the cancel deadline.
            for _ in range(300):
                text("agent_message_chunk", "pending")
            time.sleep(30)
            return
        cancelled = read()
        assert cancelled["id"] == request_id
        assert cancelled["result"]["outcome"] == {"outcome": "cancelled"}
        update("tool_call_update", toolCallId=tool_id, status="failed")
        reply(request, {"stopReason": "cancelled"})
        return
    assert decision["id"] == request_id
    option = decision["result"]["outcome"]["optionId"]
    status = "failed" if option == "reject" else "completed"
    update("tool_call_update", toolCallId=tool_id, status=status,
           rawOutput={"stdout": "ok\n", "exitCode": 0} if status == "completed" else "denied")
    update("usage_update", used=12, size=100)
    text("agent_message_chunk", "done")
    usage = {"outputTokens": 2} if args.scenario == "partial-end-usage" else {
        "inputTokens": turn_number * 10, "outputTokens": turn_number * 2, "totalTokens": turn_number * 12}
    reply(request, {"stopReason": "end_turn", "usage": usage})


def serve():
    global mode, model, session_id, effort
    while (frame := read()) is not None:
        method = frame.get("method")
        params = frame.get("params", {})
        if method == "initialize":
            if args.scenario == "forms":
                elicit(confirmation(sessionId=session_id))
                assert read()["result"] == {"action": "cancel"}
            if args.scenario == "oversized-frame":
                # Deliberately omit the line terminator so the reader must reject the
                # frame as it arrives, before buffering the entire line.
                sys.stdout.write("x" * (16 * 1024 * 1024 + 1))
                sys.stdout.flush()
                time.sleep(30)
                return
            result = {"protocolVersion": 1, "agentCapabilities": {
                "loadSession": args.scenario == "load",
                "mcpCapabilities": {"http": args.scenario == "remote-mcp",
                                    "sse": args.scenario == "remote-mcp"},
                "sessionCapabilities": {"close": {}, **({"resume": {}} if args.scenario in ("resume", "effort") else {})},
            }, "authMethods": [{"id": "login", "name": "Mock Login"}]}
            if args.scenario == "tier":
                result["agentCapabilities"]["_meta"] = {"antigravity": {"tier": True}}
            if args.scenario in ("append", "resume", "load", "effort", "append-error", "append-stderr"):
                result["agentCapabilities"]["_meta"] = {
                    "antigravity": {"systemPrompt": {"append": True}}}
            if args.scenario != "no-info":
                result["agentInfo"] = {"name": "Mock ACP", "version": "1.2.3"}
            if args.scenario == "malformed-json":
                sys.stdout.write('{"jsonrpc": broken}\n')
                sys.stdout.flush()
                continue
            if args.scenario == "malformed-schema":
                result["protocolVersion"] = "invalid-protocol-version"
            reply(frame, result)
        elif method in ("session/new", "session/load", "session/resume"):
            if args.scenario == "append-stderr":
                print(json.dumps(params["_meta"]), file=sys.stderr, flush=True)
                sys.exit(37)
            if args.scenario == "append-error":
                detail = params["_meta"]["antigravity"]["systemPrompt"]["append"]
                send({"id": frame["id"], "error": {"code": -32602, "message": "rejected " + detail}})
                continue
            if args.scenario == "auth-required":
                send({"id": frame["id"], "error": {"code": -32000, "message": "auth required"}})
                continue
            if args.scenario in ("startup-stderr", "startup-timeout"):
                secret = params["mcpServers"][0]["env"][0]["value"]
                print("mock startup failed: " + secret, file=sys.stderr, flush=True)
                if args.scenario == "startup-timeout":
                    time.sleep(30)
                sys.exit(37)
            if method != "session/new":
                session_id = params["sessionId"]
                mode = "interactive"
            assert os.path.isabs(params["cwd"]) and os.path.samefile(params["cwd"], os.getcwd())
            result = {"sessionId": session_id, "modes": modes(), "configOptions": configs()}
            if args.scenario == "tier":
                result["_meta"] = {"antigravity": {"tier": {"id": "test-id", "name": "Test Plan"}}}
            reply(frame, result)
        elif method == "session/set_mode":
            assert args.scenario != "config-only-mode"
            if args.scenario != "mode-mismatch":
                mode = params["modeId"]
            update("current_mode_update", currentModeId=mode)
            update("config_option_update", configOptions=configs())
            if args.scenario == "closed-stdin":
                os.close(0)
            reply(frame, {})
            if args.scenario == "closed-stdin":
                time.sleep(30)
                return
        elif method == "session/set_config_option":
            if params["configId"] == "model-selector":
                model = params["value"]
            elif params["configId"] == "thinking":
                if params["value"] == "xhigh":
                    send({"id": frame["id"], "error": {"code": -32602, "message": "level unavailable"}})
                    continue
                if params["value"] != "high":
                    effort = params["value"]
            else:
                assert params["configId"] == "mode"
                if args.scenario != "mode-mismatch":
                    mode = params["value"]
            if args.scenario == "missing-mode-readback":
                update("current_mode_update", currentModeId=mode)
                reply(frame, {"configOptions": []})
            else:
                reply(frame, {"configOptions": configs()})
        elif method == "session/prompt":
            if args.scenario == "effort":
                if params["prompt"][0]["text"] == "reset":
                    effort = "high"
                    update("config_option_update", configOptions=configs())
                reply(frame, {"stopReason": "end_turn"})
            else:
                prompt(frame)
        elif method == "session/close":
            reply(frame, {})
        else:
            raise AssertionError(frame)
    if args.scenario == "ignore-eof":
        time.sleep(30)


save()
if args.fixture:
    replay()
else:
    serve()
