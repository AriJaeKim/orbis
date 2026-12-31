"""End-to-end daemon tests for thread lifecycle, bookmark/restore/clear, and mailbox ML isolation.

Run with: python -I -B -X utf8 -m unittest tests/e2e/test_lifecycle_mailbox_e2e.py -v
Skips cleanly when fw-daemon binary is absent unless FW_E2E_REQUIRE_BINARY is set.
"""
import http.client
import json
import os
import subprocess
from urllib.parse import quote

if __package__:
    from .harness import LiveDaemonCase, child_env
else:
    from harness import LiveDaemonCase, child_env


class LifecycleAndMailboxE2E(LiveDaemonCase):
    def patch(self, path, body, *, expected=200):
        return self.request("PATCH", path, json.dumps(body), expected=expected)

    def _provision_login(self, password):
        """Turn on Login through the terminal command. Browser setup needs an OS confirmation."""
        name = "fleet-watch.exe" if os.name == "nt" else "fleet-watch"
        cli = self.binary.with_name(name)
        if not cli.is_file():
            message = f"Missing {name}. Run cargo build --manifest-path rust/Cargo.toml --bin fleet-watch --locked"
            # The Windows CI job builds only fw-daemon. The Linux job builds both and runs this.
            if "FW_E2E_REQUIRE_BINARY" in os.environ and os.name != "nt":
                raise FileNotFoundError(message)
            self.skipTest(message)
        done = subprocess.run(
            [str(cli), "auth", "init", "--state-dir", str(self.state)],
            input=f"{password}\n".encode(), capture_output=True, cwd=self.home,
            env=child_env(str(self.home)), timeout=60, check=False,
        )
        self.assertEqual(done.returncode, 0, "fleet-watch auth init")
        self.assertIn(b"not confirmed by the operating system", done.stderr)

    def _session_cookie(self):
        password = "e2e-password-123"
        self._provision_login(password)
        origin = f"http://127.0.0.1:{self.port}"
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            conn.request(
                "POST",
                "/v1/auth/login",
                json.dumps({"username": "owner", "password": password}),
                {
                    "Content-Type": "application/json",
                    "Origin": origin,
                },
            )
            response = conn.getresponse()
            response.read()
            self.assertEqual(response.status, 200, "POST /v1/auth/login")
            set_cookie = response.getheader("Set-Cookie")
            self.assertTrue(set_cookie, "Expected Set-Cookie from /v1/auth/login")
            return set_cookie.split(";", 1)[0]
        finally:
            conn.close()

    def _browser_request(self, method, path, cookie, body=None, *, expected=200):
        origin = f"http://127.0.0.1:{self.port}"
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            headers = {
                "Content-Type": "application/json",
                "Cookie": cookie,
                "Origin": origin,
            }
            payload = json.dumps(body) if body is not None else None
            conn.request(method, path, payload, headers)
            response = conn.getresponse()
            raw = response.read()
            self.assertEqual(
                response.status, expected, f"{method} {path}: {raw.decode('utf-8', 'replace')}"
            )
            data = json.loads(raw)
            self.assertIsInstance(data, dict, path)
            return data
        finally:
            conn.close()

    def _create_thread(self, thread_id, *, provider="codex", model="gpt-6.3-astra", title="E2E Thread"):
        return self.request(
            "POST",
            "/v1/threads",
            json.dumps({
                "id": thread_id,
                "title": title,
                "provider": provider,
                "model": model,
                "initial_message": "Initial context message",
            }),
            expected=201,
        )["thread"]

    def test_profile_override_lifecycle_evaluate_and_persistence(self):
        thread = self._create_thread("thr_e2e_life")
        key = quote(f"orbis:{thread['id']}", safe="")

        initial = self.get(f"/v1/threads/{key}/profile")
        self.assertEqual(initial["thread_key"], f"orbis:{thread['id']}")
        self.assertEqual(initial["overridden_fields"], [])

        patched = self.patch(f"/v1/threads/{key}/profile", {
            "overrides": {
                "auto_compact_enabled": True,
                "auto_compact_threshold_pct": 70,
                "compact_rearm_pct": 50,
                "auto_clear_threshold_pct": 55,
            },
            "bindings": {"ml_claude_excluded": True},
        })
        self.assertIn("auto_compact_threshold_pct", patched["overridden_fields"])
        self.assertIn("compact_rearm_pct", patched["overridden_fields"])
        self.assertIs(patched["bindings"]["ml_claude_excluded"], True)

        # Invalid hysteresis (rearm >= compact threshold) returns 400/409
        invalid = self.patch(
            f"/v1/threads/{key}/profile",
            {"overrides": {"compact_rearm_pct": 80}},
            expected=400,
        )
        self.assertIn("error", invalid)

        # Dry-run evaluate works for both orbis: and t3: keys
        for target_key in (f"orbis:{thread['id']}", "t3:mcp:launch:e2e-check"):
            encoded = quote(target_key, safe="")
            eval_res = self.post(f"/v1/threads/{encoded}/lifecycle/evaluate", {
                "provider": "codex",
                "model": "gpt-6.3-astra",
                "context_window": 200000,
                "current_tokens": 160000,
                "cache_state": "warm",
                "bookmark_unavailable": False,
            })
            self.assertIn(eval_res["decision"], {"compact", "clear_bookmark_restore", "defer"})
            self.assertIsInstance(eval_res["trigger_hit"], bool)
            self.assertIsInstance(eval_res["rearm_tokens"], int)
            self.assertIsInstance(eval_res["hard_clear_tokens"], int)
            self.assertIsInstance(eval_res["cost_comparison"], dict)

        # Profile survives daemon restart
        self.restart()
        reloaded = self.get(f"/v1/threads/{key}/profile")
        self.assertEqual(reloaded["overrides"]["auto_compact_threshold_pct"], 70)
        self.assertIs(reloaded["bindings"]["ml_claude_excluded"], True)

    def test_bookmark_clear_and_restore_roundtrip(self):
        thread = self._create_thread("thr_e2e_bm")
        last_msg_id = thread["messages"][-1]["id"]
        key = quote(f"orbis:{thread['id']}", safe="")

        saved = self.post(f"/v1/threads/{key}/bookmark", {
            "source": "manual",
            "summary": "Checkpoint before native clear",
            "active_goals": ["verify clear and restore"],
            "next_step": "restore prompt after clear",
        })
        sha = saved["content_sha256"]
        self.assertTrue(sha)
        self.assertIn("Checkpoint before native clear", saved["markdown_preview"])

        fetched = self.get(f"/v1/threads/{key}/bookmark")
        self.assertEqual(fetched["content_sha256"], sha)
        self.assertIs(fetched["restore_state"]["needs_restore"], True)

        # Native thread clear saves a fresh handoff bookmark and records clear_events
        cleared = self.post(f"/v1/threads/{thread['id']}/clear", {
            "expected_last_message_id": last_msg_id,
            "handoff_summary": "Cleared after verified bookmark",
        })
        self.assertEqual(cleared["thread"]["id"], thread["id"])
        self.assertTrue(cleared["thread"]["clear_events"])

        post_clear = self.get(f"/v1/threads/{key}/bookmark")
        post_sha = post_clear["content_sha256"]
        self.assertTrue(post_sha)

        # Restore with matching expected_sha256 succeeds and returns copyable restore_prompt
        restored = self.post(f"/v1/threads/{key}/restore", {"expected_sha256": post_sha})
        self.assertEqual(restored["content_sha256"], post_sha)
        self.assertTrue(restored["restore_prompt"])

        # Restore with mismatched SHA fails closed with 409
        self.request(
            "POST",
            f"/v1/threads/{key}/restore",
            json.dumps({"expected_sha256": "0" * 64}),
            expected=409,
        )

    def test_mailbox_send_poll_ack_and_claude_ml_refusal(self):
        codex_thread = self._create_thread("thr_e2e_codex", provider="codex", model="gpt-6.3-astra")
        claude_thread = self._create_thread("thr_e2e_claude", provider="claude", model="claude-opus-5-5")

        # Non-ML message to Claude thread succeeds (201)
        sent_clean = self.request(
            "POST",
            "/v1/messages",
            json.dumps({
                "to": f"orbis:{claude_thread['id']}",
                "kind": "note",
                "urgency": "queue",
                "subject": "UI spacing check",
                "body": "Settings panel alignment looks clean.",
                "ml_tainted": False,
            }),
            expected=201,
        )
        msg_id = sent_clean["message"]["id"]
        self.assertFalse(sent_clean["message"]["ml_tainted"])

        # Poll and acknowledge
        polled = self.get(f"/v1/messages?to=orbis:{claude_thread['id']}&since=0&limit=50")
        self.assertTrue(any(m["id"] == msg_id for m in polled["messages"]))
        acked = self.post(f"/v1/messages/{msg_id}/ack", {})
        self.assertEqual(acked["message"]["state"], "acked")

        # Plain API bearer without browser provenance is refused (403) for ML-tainted mail
        self.request(
            "POST",
            "/v1/messages",
            json.dumps({
                "to": f"orbis:{codex_thread['id']}",
                "kind": "handoff",
                "urgency": "queue",
                "subject": "ML embedding eval",
                "body": "Bearer caller lacks ML provenance",
                "ml_tainted": True,
            }),
            expected=403,
        )

        # Enable daemon_web_host so signed-in browser cookie auth is active on the loopback listener
        index_html = self.root / "index.html"
        index_html.write_text("<!doctype html><title>E2E</title>", encoding="utf-8")
        cfg = json.loads(self.config.read_text(encoding="utf-8"))
        cfg["daemon_web_host"] = {"enabled": True, "index_html_path": str(index_html)}
        self.config.write_text(json.dumps(cfg), encoding="utf-8")
        self.restart()

        # Signed-in browser console session has ML provenance:
        # ML-tainted message to Claude thread MUST be refused with 409 and scrubbed receipt
        cookie = self._session_cookie()
        refused = self._browser_request(
            "POST",
            "/v1/messages",
            cookie,
            {
                "to": f"orbis:{claude_thread['id']}",
                "kind": "handoff",
                "urgency": "steer",
                "subject": "ML embedding eval",
                "body": "Sensitive ML pipeline weights",
                "ml_tainted": True,
            },
            expected=409,
        )
        self.assertEqual(refused["error"]["code"], "claude_ml_context_excluded")
        self.assertEqual(refused["receipt"]["state"], "refused")
        self.assertEqual(refused["receipt"]["subject"], "[refused: claude_ml_context_excluded]")
        self.assertEqual(refused["receipt"]["body"], "")

        # ML-tainted message to verified non-Claude thread succeeds (201)
        sent_ml = self._browser_request(
            "POST",
            "/v1/messages",
            cookie,
            {
                "to": f"orbis:{codex_thread['id']}",
                "kind": "handoff",
                "urgency": "queue",
                "subject": "ML embedding eval",
                "body": "Safe non-Claude delivery",
                "ml_tainted": True,
            },
            expected=201,
        )
        self.assertTrue(sent_ml["message"]["ml_tainted"])
