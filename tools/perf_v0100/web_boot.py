"""Cold navigation via a dedicated local ChromeDriver. No browser installation."""
import base64
import gzip
import hashlib
from http.client import HTTPConnection
from contextlib import closing
import json
import time
from urllib.parse import urlsplit


def driver(method, path, params=None, port=9515):
    with closing(HTTPConnection("127.0.0.1", port, timeout=45)) as conn:
        conn.request(method, path, None if params is None else json.dumps(params),
                     headers={"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"ChromeDriver request failed ({response.status})")
        return json.loads(response.read())["value"]


STATIC_SUFFIXES = (".js", ".mjs", ".css", ".html", ".wasm", ".woff", ".woff2", ".ttf",
                   ".svg", ".png", ".jpg", ".jpeg", ".webp", ".avif", ".ico", ".json",
                   ".webmanifest", ".bin", ".map")


def fetched_asset(path, response):
    mime = response.get("mimeType", "").partition(";")[0].strip().lower()
    return (path.lower().endswith(STATIC_SUFFIXES)
            or mime.startswith(("image/", "font/", "audio/", "video/"))
            or mime in {"text/css", "text/javascript", "application/javascript", "text/html",
                        "application/wasm", "application/octet-stream", "application/manifest+json"})


def collect(events, fetch):
    fetched = {}
    pending, responses, complete = set(), {}, set()
    for entry in events:
        event = json.loads(entry["message"])["message"]
        method, params = event["method"], event["params"]
        key = params.get("requestId")
        if method == "Network.requestWillBeSent":
            url = urlsplit(params["request"]["url"])
            if (url.scheme in ("http", "https") and not url.path.startswith("/v1/")
                    and params.get("type") not in ("Ping", "EventSource")):
                if key in pending:
                    raise ValueError("redirected static request")
                pending.add(key)
                if params.get("type") in ("Fetch", "XHR"):
                    fetched[key] = url.path
        elif key in pending:
            if method == "Network.responseReceived":
                response = params["response"]
                if key in fetched and not fetched_asset(fetched[key], response):
                    pending.remove(key)
                    continue
                if (response["status"] != 200 or response.get("fromDiskCache")
                        or response.get("fromServiceWorker")):
                    raise ValueError("missing cold asset")
                responses[key] = params["type"]
            elif method == "Network.loadingFinished":
                complete.add(key)
            elif method == "Network.loadingFailed":
                raise ValueError("static request failed")
    if pending != complete or pending != responses.keys() or "Document" not in responses.values():
        raise ValueError("incomplete cold navigation")
    assets = []
    for key, kind in responses.items():
        body = fetch(key)
        raw = (base64.b64decode(body["body"], validate=True) if body["base64Encoded"]
               else body["body"].encode("utf-8"))
        assets.append({"type": kind, "sha256": hashlib.sha256(raw).hexdigest(),
                       "raw_bytes": len(raw), "gzip_bytes": len(gzip.compress(raw, mtime=0))})
    total = sum(a["raw_bytes"] for a in assets)
    return {"static_requests": len(assets), "raw_bytes": total, "assets": assets,
            "gzip_bytes": sum(a["gzip_bytes"] for a in assets),
            "status": "PASS" if 0 < total <= 420 * 1024 and len(assets) <= 6 else "FAIL"}


def measure(url, port=9515, settle_s=1):
    target = urlsplit(url)
    if (target.scheme not in ("http", "https") or not target.hostname or target.username is not None
            or target.query or target.fragment or not 0 <= settle_s <= 60):
        raise ValueError("expected an HTTP(S) boot URL without credentials, query or fragment")
    session = driver("POST", "/session", {"capabilities": {"alwaysMatch": {
        "browserName": "chrome", "goog:loggingPrefs": {"performance": "ALL"},
        "goog:chromeOptions": {"args": ["--headless=new", "--no-first-run"]}}}}, port)
    root = "/session/" + session["sessionId"]

    def send(path, data):
        return driver("POST", root + path, data, port)

    def cdp(command, **params):
        return send("/goog/cdp/execute", {"cmd": "Network." + command, "params": params})

    try:
        cdp("enable")
        cdp("setCacheDisabled", cacheDisabled=True)
        send("/se/log", {"type": "performance"})
        send("/url", {"url": url})
        time.sleep(settle_s)
        return collect(send("/se/log", {"type": "performance"}),
                       lambda key: cdp("getResponseBody", requestId=key))
    finally:
        driver("DELETE", root, port=port)
