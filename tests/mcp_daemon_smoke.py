"""Run after cargo build -p fw-daemon -p fw-mcp. Uses disposable local state."""
import http.client
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

BIN = Path(__file__).resolve().parents[1] / "rust/target/debug"


def smoke(root):
    env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), FW_SKILL_DIR=str(root),
               CODEX_HOME=str(root / ".codex"), CLAUDE_CONFIG_DIR=str(root / ".claude"))
    repo = root / "repo"
    repo.mkdir()
    (root / "trees").mkdir()
    for args in (["init", "-q"], ["-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                                  "commit", "-qm", "fixture", "--allow-empty"]):
        subprocess.run(["git", *args], cwd=repo, env=env, check=True)
    helper = root / ("claude.exe" if os.name == "nt" else "claude")
    subprocess.run(["rustc", "-", "-o", helper], input=b'fn main(){println!("fixture reply");}', check=True)
    gh = root / ("gh.exe" if os.name == "nt" else "gh")
    gh_source = (b'fn main(){println!("{}",r#"'
                 b'{"number":1,"state":"OPEN","title":"fixture","headRefOid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","statusCheckRollup":[]}"#);}')
    subprocess.run(["rustc", "-", "-o", gh], input=gh_source, check=True)
    env["FW_DAEMON_DIR"] = str(root / "daemon")
    env["GH_CONFIG_DIR"] = str(root / "gh-config")
    env.pop("GH_TOKEN", None)
    env.pop("GITHUB_TOKEN", None)
    env["PATH"] = str(root) + os.pathsep + env["PATH"]
    (root / "index.html").write_text("<html></html>")
    config = root / "config.json"
    config.write_text(json.dumps({
        "daemon_http": {"enabled": True, "port": 0},
        "delegate_runner": {"enabled": True, "allowed_programs": ["claude"],
                            "program_paths": {"claude": str(helper)}},
        "native_harness": {"enabled": True},
        "daemon_web_host": {"enabled": True, "index_html_path": str(root / "index.html")},
        "daemon_schedules": {"enabled": True, "tick_interval_secs": 1},
        "daemon_worktrees": {"enabled": True, "default_repo": str(repo),
                             "allowed_repos": [str(repo)], "worktree_root": str(root / "trees")},
        "pr_watch": {"enabled": True}, "mcp_manager": {"mcp_tool": True},
        "workflow_rules": {"coach": {"mode": "on", "mcp_tools_enabled": True,
                                     "lesson_match": {"enabled": True}, "verifiers": ["TC"]}}
    }))
    (root / "queue.md").write_text("# Test\n")
    (root / "channel.md").write_text("<!-- agent-collab channel owner: TC -->\n## Log\n\n")
    cmd = [BIN / "fw-daemon", "--run", "--skill-dir", root, "--config", config, "--port", "0"]
    daemon = subprocess.Popen(cmd, cwd=root, env=env, stdin=subprocess.DEVNULL)
    try:
        for _ in range(200):
            if (root / "daemon/local-api.json").exists():
                break
            if daemon.poll() is not None:
                raise RuntimeError("daemon stopped")
            time.sleep(.05)
        else:
            raise TimeoutError("daemon did not publish endpoint")

        def rpc(method, **params):
            request = {"jsonrpc": "2.0", "method": method, "id": 1, "params": params}
            proc = subprocess.run([BIN / "fw-mcp", "--skill-dir", root, "--agent", "TC",
                                   "--collab-file", root / "channel.md", "--queue-file", root / "queue.md"],
                                  cwd=root, env=env, input=json.dumps(request)+"\n", text=True,
                                  stdout=subprocess.PIPE, timeout=35, check=True)
            return json.loads(proc.stdout)["result"]

        def call(name, /, **arguments):
            result = rpc("tools/call", name=name, arguments=arguments)
            assert not result.get("isError"), (name, result)
            return json.loads(result["content"][0]["text"])

        names = {tool["name"] for tool in rpc("tools/list")["tools"]}
        assert "mcp_server_update" in names
        assert {"lesson_list", "lesson_match", "lesson_get", "lesson_search", "lesson_verify",
                "lesson_propose", "collab_post", "collab_fetch", "collab_headers", "collab_read",
                "roster_status"} <= names
        call("collab_post", agent="TC", type="NOTE", body="fixture", allow_stale=True)
        call("collab_fetch", indexes=[0])
        for tool in ("collab_read", "collab_headers", "roster_status", "lesson_list"):
            call(tool)
        url = "https://github.com/example/fixture/pull/1"
        legacy = call("pr_watch", url=url)
        watch = call("watch_pull_request", thread_id="thr_live", url=url)
        assert watch["id"] != legacy["id"]
        call("pr_unwatch", id=legacy["id"])
        assert watch["created"]
        call("ci_logs", id=watch["id"], run_id=1)
        call("ci_rerun", id=watch["id"], run_id=1)
        call("unwatch_pull_request", id=watch["id"])
        for name in ("queue_status", "collab_status", "lesson_status", "pr_list", "worktree_list", "schedule_list"):
            call(name)
        launched = call("thread_launch", title="Fixture", id="thr_live", provider="claude", model="claude-opus-4-6", prompt="hello")
        assert launched["dispatch"]["reply"] == "fixture reply"
        assert call("thread_send", id="thr_live", prompt="second")["reply"] == "fixture reply"
        delegate = call("delegate_task", parent_thread_id="thr_live", provider="claude", model="claude-opus-4-6", prompt="test")
        assert delegate["result"]["delegate"]["id"]
        saved = call("schedule_task", name="fixture", prompt="test", cron="0 1 * * *",
                     target_thread_id="thr_live", once=True)["schedule"]
        assert saved["max_iterations"] == 1
        assert saved["id"] in {item["id"] for item in call("schedule_list")["schedules"]}
        endpoint = json.loads((root / "daemon/local-api.json").read_text())
        conn = http.client.HTTPConnection("127.0.0.1", endpoint["http_port"], timeout=5)
        conn.request("POST", "/v1/schedules/" + saved["id"] + "/run", b"{}",
                     {"Authorization": "Bearer " + endpoint["token"], "Content-Type": "application/json"})
        assert json.load(conn.getresponse())["queued"]
        conn.close()
        for _ in range(24):
            item = call("schedule_list", compact=False)["schedules"][0]
            if item.get("last_outcome"):
                break
            time.sleep(.25)
        assert item["last_outcome"] == "fixture reply" and item["status"] == "completed"
        call("schedule_delete", id=saved["id"])
        conn = http.client.HTTPConnection("127.0.0.1", endpoint["http_port"], timeout=5)
        conn.request("POST", "/v1/backlog", json.dumps({"repo": "fixture", "title": "leased"}),
                     {"Authorization": "Bearer " + endpoint["token"], "Content-Type": "application/json"})
        task = json.load(conn.getresponse())["id"]
        conn.close()
        lease = call("backlog_claim", id=task, worker_id="w")["lease_id"]
        call("backlog_heartbeat", id=task, lease_id=lease)
        call("backlog_release", id=task, lease_id=lease)
        lease = call("backlog_claim_next", project_id="fixture", worker_id="w")["lease_id"]
        assert call("backlog_complete", id=task, lease_id=lease)["item"]["status"] == "done"
        assert call("worktree_create", id="fixture", branch="test-fixture")["worktree"]["id"] == "fixture"
        assert call("worktree_remove", id="fixture")["worktree"]["removed"]
        assert call("mcp_server_update", action="list", targets=["codex"])["servers"] == []
    finally:
        daemon.kill()
        daemon.wait()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        smoke(Path(tmp))
