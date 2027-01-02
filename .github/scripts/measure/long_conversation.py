"""A project with a long conversation in the data of a stopped ember-server, for SPEC NFR-L1.

The rows are what an agent leaves (`AgentEvent` in ember-server's events.rs): questions, answers with
Markdown and code, tool calls and their output. The same every time.
"""
import json
import os
import sqlite3
import time

PROJECT = "nfr-project"
SESSION = "nfr-long"
TITLE = "메모리 측정 대화"
SCREEN = "nfr-screen"
TURNS = 300

CODE = "\n".join("    let value_%d = measure(%d)?; // 측정 %d" % (i, i * 7, i) for i in range(20))
OUTPUT = "\n".join("src/module_%02d.rs:%d: fn step_%d() -> Result<(), Error>" % (i, i * 13, i) for i in range(60))


def events():
    for turn in range(TURNS):
        call = "call-%d" % turn
        yield {"kind": "user_message", "text": "%d번째 질문입니다. 모듈 %d의 흐름을 설명하고 고쳐 주세요." % (turn, turn)}
        yield {"kind": "tool_call", "call_id": call, "name": "Bash", "input": {"command": "grep -rn 'fn step' src/module_%d" % turn}}
        yield {"kind": "tool_result", "call_id": call, "output": OUTPUT, "is_error": False}
        yield {"kind": "assistant_message", "text":
               "## 결과 %d\n\n모듈은 **세 단계**로 나뉩니다. The second step owns the buffer.\n\n"
               "- 첫 단계는 입력을 읽습니다.\n- 둘째 단계는 값을 바꿉니다.\n- 셋째 단계는 결과를 적습니다.\n\n"
               "```rust\nfn run_%d() -> Result<(), Error> {\n%s\n    Ok(())\n}\n```\n\n"
               "| 단계 | 시간 |\n|---|---|\n| 읽기 | %d ms |\n| 쓰기 | %d ms |\n" % (turn, turn, CODE, turn, turn * 2)}
        yield {"kind": "usage", "input_tokens": 1000 + turn, "output_tokens": 300}
        yield {"kind": "turn_ended", "outcome": "completed"}


def write(data, folder):
    """Adds the project, its conversation and one web screen to `data`/ember.db."""
    now = int(time.time() * 1000)
    rows = [(SESSION, seq, now - 86400000 + seq * 1000, json.dumps(e, ensure_ascii=False))
            for seq, e in enumerate(events(), 1)]
    page = os.path.join(folder, "screen")
    os.makedirs(page, exist_ok=True)
    with open(os.path.join(page, "index.html"), "w", encoding="utf-8") as f:
        f.write("<!doctype html><meta charset=utf-8><title>측정</title><h1>웹 화면</h1><p>메모리 측정</p>")
    db = sqlite3.connect(os.path.join(data, "ember.db"))
    with db:
        db.execute("INSERT INTO projects (name, created_at) VALUES (?, ?)", (PROJECT, now))
        db.execute("INSERT INTO sessions (id, project, agent, cwd, status, title, created_at, updated_at, last_seq,"
                   " chat_mode)"
                   " VALUES (?, ?, 'claude-code', ?, 'idle', ?, ?, ?, ?, 'agent')",
                   (SESSION, PROJECT, folder, TITLE, now - 86400000, now, len(rows)))
        db.executemany("INSERT INTO events (session_id, seq, at, event) VALUES (?, ?, ?, ?)", rows)
        source = {"kind": "files", "computer": "local", "root": page, "entry": "index.html"}
        db.execute("INSERT INTO web_screens (id, title, source_json, session, created_at) VALUES (?, ?, ?, ?, ?)",
                   (SCREEN, "측정 화면", json.dumps(source), SESSION, now))
    db.close()
    return len(rows)


def record_open_screen(client_data):
    """The web screen's window in the client's record (FR-P8), so the app opens it at its start."""
    with open(os.path.join(client_data, "open-windows.json"), "w", encoding="utf-8") as f:
        json.dump({"version": 1, "windows": [{"kind": "web", "computer": "", "project": "측정 화면", "folder": SCREEN,
                                              "session": SESSION, "opened_at_ms": int(time.time() * 1000)}]}, f)
