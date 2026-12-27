"""Local readiness server for doctor response and deadline tests."""

from __future__ import annotations

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import threading


READY_OK_BODY = json.dumps(
    {"schema_version": 1, "ready": True, "ready_reason": "fresh", "snapshot_age_s": 1.5}
).encode("utf-8")


class _ReadyServer:
    def __init__(
        self,
        status_code: int = 200,
        body: bytes = b'{"schema_version":1,"ready":true}',
        *,
        location: str | None = None,
        raw_response=None,
    ) -> None:
        self.status_code = status_code
        self.body = body
        self.paths_seen: list[str] = []
        parent = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                parent.paths_seen.append(self.path)
                if raw_response is not None:
                    raw_response(self.wfile)
                    return
                self.send_response(parent.status_code)
                if location is not None:
                    self.send_header("Location", location)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(parent.body)))
                self.end_headers()
                self.wfile.write(parent.body)

            def log_message(self, format: str, *args: object) -> None:  # noqa: A002
                return

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> _ReadyServer:
        self._thread.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2)
