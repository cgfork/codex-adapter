#!/usr/bin/python3
"""Deterministic app-server fixture. All paths are inside a disposable project."""
import json
import os
import sys
from pathlib import Path

assert sys.argv[1:] == ["app-server"]
turn = 0
thread_id = None
tick = chr(96) * 3
json_relative = Path("tmp/case-rerun-20261230/123456789_run_110687603.json")
json_old_relative = Path("tmp/case-rerun-20261230/old-result.json")
json_late_relative = Path("tmp/case-rerun-20261230/later-result.json")
json_link = f"[下载 JSON 文件](./{json_relative.as_posix()})"
history = [
    {"type": "userMessage", "content": [{"type": "text", "text": "Can you summarize the build results?"}]},
    {"type": "commandExecution", "aggregatedOutput": "private command"},
    {"type": "agentMessage", "phase": "commentary", "text": "private progress"},
    {"type": "agentMessage", "phase": "final_answer", "text": "The build is **28% faster** this week. All three checks passed."},
]
fixture_root = Path(os.environ["FIXTURE_LOG_ROOT"])
timed_history = (fixture_root / "history-json-timed").exists()
if timed_history:
    history[-1]["text"] = (
        f"Saved result. {json_link} "
        f"[older](./{json_old_relative.as_posix()}) "
        f"[modified later](./{json_late_relative.as_posix()})"
    )
elif (fixture_root / "history-json-link").exists():
    history[-1]["text"] = f"Saved result. {json_link}"


def reply(result):
    print(json.dumps({"id": request["id"], "result": result}), flush=True)


def event(method, **fields):
    params = {"threadId": thread_id, "turnId": str(turn), **fields}
    print(json.dumps({"method": method, "params": params}), flush=True)


def complete(status="completed"):
    event("turn/completed", turn={"id": str(turn), "status": status})


def start_checks():
    first = {"type": "commandExecution", "id": "private-item-a",
             "command": "python3 check.py --token hidden-argument --verbose",
             "cwd": str(Path.cwd() / "tools"), "status": "inProgress"}
    second = {"type": "commandExecution", "id": "private-item-b",
              "command": "cargo test", "cwd": str(Path.cwd()), "status": "inProgress"}
    event("item/started", threadId="unrelated", item={**first, "command": "foreign-command"})
    event("item/started", turnId="stale", item={**first, "command": "stale-command"})
    event("item/started", item=first)
    event("item/started", item=second)
    event("item/commandExecution/outputDelta", itemId=first["id"], delta="开始检查\nAPI_TO")
    event("item/commandExecution/outputDelta", itemId=second["id"], delta="starting tests\n")
    event("item/commandExecution/outputDelta", itemId=first["id"], delta="KEN=super-private-key\nunfinished")
    event("item/commandExecution/outputDelta", threadId="unrelated", itemId=first["id"], delta="private foreign\n")
    event("item/commandExecution/terminalInteraction", itemId=first["id"], stdin="private stdin")
    return first, second


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params", {})
    log_root = os.environ.get("FIXTURE_LOG_ROOT")
    if log_root and method != "initialized":
        with (Path(log_root) / "calls.jsonl").open("a") as log:
            log.write(json.dumps({"method": method, "processCwd": str(Path.cwd()),
                                  "cwd": params.get("cwd"),
                                  "sandboxType": params.get("sandboxPolicy", {}).get("type"),
                                  "networkAccess": params.get("sandboxPolicy", {}).get("networkAccess"),
                                  "startNetworkConfig": params.get("config", {}).get("sandbox_workspace_write", {}).get("network_access")}) + "\n")
    if method == "initialize":
        reply({})
    elif method == "initialized":
        continue
    elif method == "thread/read":
        assert params["threadId"] == "source-id"
        source_cwd = os.environ.get("FIXTURE_SOURCE_CWD")
        if source_cwd == "missing":
            source = {}
        elif source_cwd == "relative":
            source = {"cwd": "relative-project"}
        elif source_cwd == "nonexistent":
            source = {"cwd": str(Path(log_root) / "missing-source")}
        else:
            source = {"cwd": source_cwd or str(Path.cwd())}
        historical_turn = {"items": history}
        if timed_history:
            reference = (fixture_root / json_relative).stat().st_mtime
            for relative, offset in [(json_old_relative, -3600), (json_late_relative, 3600)]:
                os.utime(fixture_root / relative, (reference + offset, reference + offset))
            historical_turn.update({"id": "saved-turn", "status": "completed",
                                    "startedAt": int(reference) - 5,
                                    "completedAt": int(reference) + 5})
        reply({"thread": {"id": "source-id", "turns": [historical_turn], **source}})
    elif method in ("thread/start", "thread/fork"):
        assert thread_id is None
        if method == "thread/fork":
            assert params["threadId"] == "source-id"
        thread_id = "live-thread-id"
        Path("opened").write_text(method)
        reply({"thread": {"id": thread_id}, "model": "codex"})
    elif method == "turn/start":
        assert params["threadId"] == thread_id
        prompt = params["input"][0]["text"]
        if prompt == "reject":
            print(json.dumps({"id": request["id"], "error": {"code": -32000, "message": "private diagnostics"}}), flush=True)
            continue
        if prompt == "disconnect":
            break
        turn += 1
        reply({"turn": {"id": str(turn)}})
        event("item/completed", threadId="wrong", item={"type": "agentMessage", "text": "private foreign thread"})
        event("item/completed", turnId="outdated", item={"type": "agentMessage", "text": "private stale turn"})
        if prompt == "sandbox failure":
            event("turn/completed", turn={"id": str(turn), "status": "failed", "error": {
                "codexErrorInfo": "sandboxError", "message": "private sandbox diagnostics"}})
            continue
        if prompt == "configuration check":
            task = {"type": "commandExecution", "id": "settings", "cwd": str(Path.cwd()),
                    "command": "/usr/bin/zsh -lc 'cat /home/demo/.agents/skills/workflow-cli/references/commands.md; workflow --version; workflow auth status --json; workflow namespace current --json'"}
            event("item/started", item={**task, "status": "inProgress"})
            event("item/commandExecution/outputDelta", itemId="settings",
                  delta="workflow is /home/demo/go/bin/workflow\nAPI_TOKEN=private-token\nError: Read-only file system (os error 30)\nprivate fragment")
            event("item/completed", item={**task, "status": "failed", "exitCode": 1, "durationMs": 92,
                                          "aggregatedOutput": "Command denied by sandbox"})
            event("item/completed", item={**task, "id": "blocked", "command": "run check",
                                          "status": "failed", "exitCode": 1, "aggregatedOutput": "Command denied by sandbox"})
            event("item/completed", item={**task, "id": "namespace", "command": "workflow namespace current --json",
                                          "status": "failed", "exitCode": 1, "aggregatedOutput": "Error: no namespace selected"})
            complete()
            continue
        if prompt in ("checks", "hold checks", "disconnect checks"):
            first, second = start_checks()
            if prompt == "hold checks":
                continue
            if prompt == "disconnect checks":
                break
            # Reverse completion order. The first command supplies an
            # authoritative output while the second only streams deltas.
            event("item/commandExecution/outputDelta", itemId=second["id"], delta="1 failed\n")
            event("item/completed", item={**second, "status": "failed", "exitCode": 1, "durationMs": 3056})
            event("item/completed", item={**first, "status": "completed", "exitCode": 0, "durationMs": 172,
                  "aggregatedOutput": "开始检查\n4 checks passed\nAuthorization: Bearer final-private-key\n"})
            event("item/completed", item={"type": "commandExecution", "id": "private-item-c",
                  "command": "git status", "cwd": "/outside-project", "status": "declined"})
        if prompt == "large command":
            event("item/completed", item={"type": "commandExecution", "id": "private-large",
                  "command": "printf large", "status": "completed", "exitCode": 0,
                  "aggregatedOutput": "雪" * 16000})
        event("item/started", item={"type": "agentMessage", "phase": "final_answer", "id": "a"})
        event("item/agentMessage/delta", itemId="a", delta="Preparing the report")
        if prompt == "hold":
            continue
        if prompt == "approval":
            print(json.dumps({"method": "item/fileChange/requestApproval", "params": {"threadId": thread_id, "turnId": str(turn)}, "id": "approval"}), flush=True)
            continue
        if prompt == "write":
            assert params["sandboxPolicy"]["type"] == "workspaceWrite"
            Path("report.md").write_text("# Build results\n\n**Passed**")
            event("item/completed", item={"type": "fileChange", "id": "edit", "changes": [
                {"path": str(Path("report.md").resolve())},
                {"path": "../private.md"}, {"path": ".env"}, {"path": "private.pem"}
            ]})
            text = "Saved the report to `report.md`."
        elif prompt == "json link":
            if params["sandboxPolicy"]["type"] == "workspaceWrite":
                json_relative.parent.mkdir(parents=True, exist_ok=True)
                json_relative.write_text(
                    json.dumps({"id": 900719925474099312345, "label": "中文结果 · 雪", "complete": True},
                               ensure_ascii=False, separators=(",", ":")) + "\n",
                    encoding="utf-8",
                )
                command = {"type": "commandExecution", "id": "json-command",
                           "command": "python3 write_result.py", "cwd": str(Path.cwd())}
                event("item/started", item={**command, "status": "inProgress"})
                event("item/completed", item={**command, "status": "completed", "exitCode": 0,
                                              "aggregatedOutput": "Wrote JSON result"})
            text = f"Result ready. {json_link}"
        elif prompt == "json outside":
            outside_name = f"{Path(log_root).name}-outside.json"
            text = f"[outside](../{outside_name})"
        elif prompt == "generate":
            text = f"Here is the **report**.\n\n{tick}html filename=report.html\n<!doctype html><html><body><h1>Build results</h1><button onclick=\"this.textContent='Done'\">Check</button></body></html>\n{tick}"
        else:
            text = "Updated the **build report**.\n\n- Four builds completed\n- All checks passed\n- Average run time dropped to 84 seconds"
        event("item/completed", item={"type": "agentMessage", "id": "a", "phase": "final_answer", "text": text})
        complete()
    elif method == "turn/interrupt":
        assert params == {"threadId": thread_id, "turnId": str(turn)}
        Path("interrupted").touch()
        reply({})
        complete("interrupted")
    elif request.get("id") == "approval":
        assert request["result"] == {"decision": "decline"}
        Path("declined").touch()
        complete()
    else:
        raise AssertionError("Unexpected app-server request")
Path("closed").touch()
