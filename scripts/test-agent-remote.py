"""Run the same stdin script used on SSH/WSL against synthetic histories only."""
import base64
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = (Path(__file__).resolve().parent.parent / "src-tauri/src/agent_remote.py").read_bytes()


class AgentSources(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.root = Path(d.name)

    def query(self, **req):
        env = dict(os.environ)
        for key in ("HOME", "USERPROFILE", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "ANTIGRAVITY_CLI_HOME", "OPENCODE_DB_PATH", "XDG_DATA_HOME"):
            env.pop(key, None)
        env.update(HOME=str(self.root), USERPROFILE=str(self.root))
        arg = base64.b64encode(json.dumps(req).encode()).decode()
        out = subprocess.run([sys.executable, "-I", "-B", "-", arg], input=SCRIPT, env=env,
                             stdout=subprocess.PIPE, timeout=10, check=True).stdout
        self.assertTrue(out.startswith(b"NEXTERM-HISTORY "))
        return json.loads(out.split(b" ", 1)[1])

    def write(self, path, *rows):
        f = self.root / path
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text("\n".join(json.dumps(d) for d in rows), encoding="utf8")

    def test_exact_session_metadata_and_partial_token_events(self):
        sid = "12345678-1234-1234-1234-123456789123"
        self.write(".codex/sessions/rollout-test-" + sid + ".jsonl",
                   dict(type="session_meta", payload=dict(id=sid, cwd="/src/project",
                        source=dict(subagent=dict(thread_spawn=dict(parent_thread_id="parent"))))),
                   dict(type="turn_context", payload=dict(model="gpt-6.3-astra", effort="high")),
                   dict(type="event_msg", payload=dict(type="token_count", info=dict(
                        model_context_window=258400, last_token_usage=dict(total_tokens=75890, input_tokens=70000, output_tokens=5890)))),
                   dict(type="event_msg", payload=dict(type="token_count", info=None)))
        self.write(".codex/sessions/rollout-unrelated.jsonl",
                   dict(type="session_meta", payload=dict(id="unrelated", cwd="/other")))
        self.write(".claude/projects/demo/" + sid + ".jsonl",
                   dict(type="user", cwd="/claude", message=dict(content="hi")))
        result = self.query(op="list", app="codex", id=sid, limit=1)
        self.assertEqual(result["total"], 1)
        self.assertEqual(result["sessions"][0]["model"], "gpt-6.3-astra")
        self.assertEqual(result["sessions"][0]["used"], 75890)
        self.assertEqual(result["sessions"][0]["parentId"], "parent")
        self.assertEqual(self.query(op="list", app="codex", id="missing")["total"], 0)

    def test_readers(self):
        sid = "12345678-1234-1234-1234-123456789123"
        self.write(".codex/sessions/2026/12/rollout-test-" + sid + ".jsonl",
                   dict(type="session_meta", payload=dict(id=sid, cwd="/src/project")),
                   dict(type="response_item", payload=dict(type="message", role="user", content=[dict(text="hello")])),
                   dict(type="response_item", payload=dict(type="function_call", name="exec", arguments="check 智能补全")),
                   dict(type="response_item", payload=dict(type="function_call_output", output="ok")),
                   dict(type="response_item", payload=dict(type="message", role="assistant", content=[dict(text="done")])) )
        self.write(".claude/projects/demo/abc.jsonl",
                   dict(type="user", cwd="/test", message=dict(content="hi")),
                   dict(type="assistant", message=dict(content=[dict(type="thinking",text="private"),dict(type="text",text="reply")])))
        self.write(".gemini/antigravity-cli/brain/agy-123/.system_generated/logs/transcript.jsonl",
                   dict(type="USER_INPUT",content="hello"),dict(type="PLANNER_RESPONSE",content="world",model="modelx",input_tokens=100))
        agy = sqlite3.connect(self.root / ".gemini/antigravity-cli/conversation_summaries.db")
        agy.execute("CREATE TABLE conversation_summaries(conversation_id,title,preview,workspace_uris,last_modified_time,app_data_dir)")
        agy.execute("INSERT INTO conversation_summaries VALUES('agy-123','sample','','[\"file:///opt/demo\"]',1000,'antigravity-cli')")
        agy.commit()
        agy.close()
        oc = self.root / ".local/share/opencode/opencode.db"
        oc.parent.mkdir(parents=True)
        db = sqlite3.connect(oc)
        db.executescript("""
            CREATE TABLE session_v2(id,parent_id,title,directory,time_updated,time_archived);
            INSERT INTO session_v2 VALUES('oc2',NULL,'v2','/opt/new',1000,NULL);
            CREATE TABLE session_message(id,session_id,data,seq,type);
            INSERT INTO session_message VALUES('m1','oc2','{"text":"question"}',1,'user');
            INSERT INTO session_message VALUES('m2','oc2','{}',2,'assistant');
            CREATE TABLE session_part(message_id,data,ordinal,type);
            INSERT INTO session_part VALUES('m2','{"text":"v2 response"}',1,'text');
            CREATE TABLE session(id,parent_id,title,directory,time_updated,time_archived);
            INSERT INTO session VALUES('oc',NULL,'demo','/opt/oc',1000,NULL);
            CREATE TABLE message(id,session_id,data,time_created);
            INSERT INTO message VALUES('m','oc','{"role":"assistant"}',10);
            CREATE TABLE part(message_id,data,time_created);
            INSERT INTO part VALUES('m','{"type":"text","text":"OpenCode"}',11);
        """)
        db.close()
        result = self.query(op="list")
        self.assertEqual(result["total"], 5)
        self.assertEqual(self.query(op="messages",app="opencode",id="oc2")["messages"][1]["text"],"v2 response")
        self.write(".gemini/antigravity-cli/cache/conversation_metadata.json",
                   dict(conversations=[dict(id="cache-123",title="cached",workspace_uris=["file:///cache%20sample"])]))
        self.assertEqual(self.query(op="list",q="cached")["sessions"][0]["cwd"],"/cache sample")
        self.assertEqual(self.query(op="list", q="智能补全", fullText=True)["total"], 1)
        self.assertEqual(self.query(op="list", q="private", fullText=True)["total"], 0)
        self.assertEqual(self.query(op="messages", app="codex", id=sid,offset=1,limit=2)["messages"][1]["role"], "result")
        self.assertEqual(self.query(op="messages", app="agy",id="agy-123")["messages"][1]["text"], "world")
        self.assertEqual(self.query(op="messages", app="opencode",id="oc")["messages"][0]["text"], "OpenCode")
        self.assertEqual(len(self.query(op="messages", app="claude",id="abc")["messages"]), 2)


if __name__ == "__main__":
    unittest.main()
