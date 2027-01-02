"""Behavioral tests for the additive, transport-backed catalog scan."""
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.feature_reality import tool_probe_callers
    from tools.feature_reality_callers import (
        deadline_callers, desktop_callers, mobile_callers, peer_callers, web_callers)
    from tools.probe_callers import python_probe_callers
finally:
    sys.path.pop(0)

WEB = ROOT / "web"
DESKTOP = ROOT / "desktop/src"
MOBILE = ROOT / "mobile/src"
FEEDS = DESKTOP / "panelWorkbench/panelFeeds.ts"
CLIENT = DESKTOP / "generated/v1-client.ts"
BROWSER = DESKTOP / "browserDaemonTransport.ts"
AUTH_TAG = '<script src="auth_gate.js" defer></script>'
RAG = """
    const CFG = Object.freeze({sync: "/v1/rag/sync", unused: "/v1/unused"});
    async function requestRag(url, method, body = {}) { return fetch(url, {method, body}); }
"""
API = 'function apiJson(url, opts) { return fetch(url, opts); }'
IMPORT = 'import { V1_ROUTES, V1_CLIENT } from "../generated/v1-client";'
ADAPTER = 'async function apiJson(method, route) { return fetch(route, {method}); }'
INVOKE = 'V1_CLIENT.getBacklog(apiJson);'


def read(path):
    return path.read_text(encoding="utf-8")


class WebCallers(unittest.TestCase):
    def test_auth_external_script_and_both_conditional_paths(self):
        self.assertEqual(web_callers(AUTH_TAG, []), {
            "/v1/auth/status", "/v1/auth/login", "/v1/auth/reset", "/v1/auth/logout"})

    def test_auth_needs_an_executable_local_script_reference(self):
        for page in ("", "<!--" + AUTH_TAG + "-->", '<link href="auth_gate.js">',
                     '<script>const demo = \'<script src="auth_gate.js">\';</script>',
                     '<script type="application/json" src="auth_gate.js"></script>',
                     '<script src="https://example.org/auth_gate.js"></script>',
                     '<script src="../auth_gate.js"></script>'):
            with self.subTest(page=page):
                self.assertFalse(web_callers(page, []))

    def test_auth_needs_the_path_argument(self):
        with tempfile.TemporaryDirectory() as directory:
            web = Path(directory)
            self.assertFalse(web_callers(AUTH_TAG, [], web))
            (web / "auth_gate.js").write_text(
                'const login = "/v1/login"; const reset = "/v1/reset";'
                'const path = resetting ? reset : login; fetch(other, {body: path});',
                encoding="utf-8")
            self.assertFalse(web_callers(AUTH_TAG, [], web))

    def test_config_needs_exact_property_and_transport(self):
        use = 'requestRag(CFG.sync + "?again=1", "POST");'
        self.assertEqual(web_callers("", [RAG + use]), {"/v1/rag/sync"})
        for block in (RAG, RAG + use.replace("CFG.", "OTHER."),
                      RAG.replace("fetch(url", "fetch(other") + use,
                      RAG.replace("fetch(url", "log(url") + use,
                      RAG + 'requestRag(other, CFG.sync);'):
            with self.subTest(block=block):
                self.assertFalse(web_callers("", [block]))

    def test_rag_callback_must_be_passed_and_called(self):
        admin = """
            function mountRagAdmin(host, request) {
                request("/v1/rag/query", "POST");
            }
        """
        for call, expected in (("mountRagAdmin(root, requestRag)", {"/v1/rag/query"}),
                               ("mountRagAdmin(requestRag, noop)", set()), ("", set())):
            with self.subTest(call=call):
                self.assertEqual(web_callers("", [RAG + admin + call]), expected)

    def test_config_and_helpers_are_lexically_scoped(self):
        script = RAG + """
            function other() {
                const CFG = {sync: "/v1/local"};
                requestRag(CFG.sync);
            }
            function shadowed() {
                function requestRag(url) { log(url); }
                requestRag(CFG.sync);
            }
            function alsoShadowed(requestRag) { requestRag("/v1/param"); }
        """
        self.assertEqual(web_callers("", [script, 'requestRag("/v1/other-script")']), {"/v1/local"})

    def test_examples_and_unrelated_fetch_do_not_prove_a_helper(self):
        script = """
            function apiJson(path) { return label(path); }
            function other() { return fetch(path); }
            apiJson("/v1/example");
            // fetch("/v1/comment");
            /* fetch('/v1/block'); */
            const fake = 'fetch("/v1/quoted")';
            const text = `fetch("/v1/template")`;
            const label = "/v1/string";
            fake.fetch("/v1/member");
        """
        self.assertFalse(web_callers("", [script]))

    def test_overwritten_or_shadowed_transport_is_not_evidence(self):
        for source in (
            'function apiJson(url) { url = other; fetch(url); } apiJson("/v1/discarded");',
            'const CFG = {url: "/v1/old"}; CFG.url = next; fetch(CFG.url);',
            'import { fetch } from "./demo"; fetch("/v1/import");',
            'items.map(fetch => fetch("/v1/shadow"));',
            'items.map((fetch) => { fetch("/v1/shadow"); });',
            'function fake(fetch) { fetch("/v1/shadow"); }',
        ):
            with self.subTest(source=source):
                self.assertFalse(web_callers("", [source]))

    def test_helper_recursion_does_not_cross_calls(self):
        source = """
            function request(path, retry) {
                if (retry) return request(path, false);
                return fetch("/api/local-llm/" + path);
            }
            request("status", true);
            request("start", false);
        """
        self.assertEqual(web_callers("", [source]), {"/api/local-llm/status", "/api/local-llm/start"})

    def test_composed_suffix_needs_forwarding_and_actual_call(self):
        source = API + """
            const path = "/v1/file-policy";
            function request(action) { return apiJson(path + action); }
            request("/check");
        """
        self.assertEqual(web_callers("", [source]), {"/v1/file-policy/check"})
        self.assertEqual(web_callers("", [source.replace(" + action", "")]), {"/v1/file-policy"})
        self.assertFalse(web_callers("", [source.replace('request("/check")', 'log("/check")')]))

    def test_default_argument_dynamic_item_and_static_suffix(self):
        script = """
            function request(method, suffix = "") { return fetch("/v1/items" + suffix); }
            request("GET");
            request("POST", edit ? "/" + encodeURIComponent(id) + "/run" : "/create");
        """
        self.assertEqual(web_callers("", [script]), {"/v1/items", "/v1/items/", "/v1/items/create"})

    def test_scoped_path_and_retry_callback(self):
        script = API + """
            const apiJsonLive = url => retry(() => apiJson(url));
            function live() { const path = "/v1/grants"; apiJsonLive(path + "/session"); }
            function demo() { const path = "/v1/demo"; log(path); }
        """
        self.assertEqual(web_callers("", [script]), {"/v1/grants/session"})

    def test_safety_panel_transport_chain(self):
        panel = read(WEB / "assets/safety_hooks_panel.js")
        expected = {"/v1/file-policy", "/v1/file-policy/session", "/v1/file-policy/check"}
        for base in ("hook-timers", "custom-scripts", "memory-files", "feature-requests"):
            expected.update({"/v1/" + base, "/v1/" + base + "/"})
        self.assertEqual(web_callers("", [panel]), expected)
        # The panel has two transports (fetch and the private bearer fetch), so
        # disconnecting them means breaking both. A stale needle must fail loudly.
        for breaks in ((("send(url, opts)", "send(other, opts)"),),
                       (("fetch.bind(globalThis)", "noop.bind(globalThis)"),
                        ("globalThis.fwPrivateFetch", "globalThis.noopPrivate"))):
            broken = panel
            for needle, replacement in breaks:
                self.assertIn(needle, broken)
                broken = broken.replace(needle, replacement)
            self.assertFalse(web_callers("", [broken]))

    def test_fetch_argument_and_route_must_belong_to_same_invocation(self):
        script = """
            function apiJson(fetchFn, method, url) { return fetchFn(url, {method}); }
            apiJson(noop, "GET", "/v1/unreachable");
            apiJson(fetch, "POST", "/v1/live");
        """
        self.assertEqual(web_callers("", [script]), {"/v1/live"})

    def test_generated_web_import_scope_and_consumers(self):
        script = """
            import("./assets/generated/v1-routes.js").then(({ V1_ROUTES }) => {
                function readJson(path) { return fetch(path); }
                readJson(V1_ROUTES.getDelegates);
                fetch(V1_ROUTES.getDelegates + "/" + encodeURIComponent(id) + "/cancel");
                label(V1_ROUTES.getBacklog);
            });
            fetch(V1_ROUTES.getHealth);
        """
        self.assertEqual(web_callers("", [script]), {"/v1/delegates", "/v1/delegates/"})
        self.assertFalse(web_callers("", [script.replace("v1-routes.js", "wrong.js")]))
        self.assertFalse(web_callers("", [script.replace("fetch(", "log(")]))

    def test_generated_route_builder_reaches_fetch_through_thumbnail(self):
        script = """
            function thumbnail(parent, url) { fwPrivateFetch(url); }
            async function show(id) {
                const { v1Route } = await import("./assets/generated/v1-routes.js");
                const url = v1Route("getIntegrationsT3AttachmentsId", id);
                thumbnail(document.body, url);
            }
        """
        self.assertEqual(web_callers("", [script]), {"/v1/integrations/t3/attachments/"})
        for old, new in (("v1-routes.js", "wrong.js"), ("fwPrivateFetch(url)", "log(url)"),
                         ('"getIntegrationsT3AttachmentsId", id', '"getIntegrationsT3AttachmentsId"'),
                         ("getIntegrationsT3AttachmentsId", "unknownOperation")):
            with self.subTest(old=old):
                self.assertFalse(web_callers("", [script.replace(old, new)]))

    def test_logical_or_precedence_and_empty_fallbacks(self):
        cases = (
            ('const base = "/v1/old"; fetch(base || fallback ? "/v1/new" : "/v1/alt");',
             {"/v1/new", "/v1/alt"}),
            ('fetch("" || "/v1/fallback");', {"/v1/fallback"}),
            ('fetch((flag ? unknownA : unknownB) || "/v1/fallback");', {"/v1/fallback"}),
            ('fetch((flag ? "/v1/a" : "") || "/v1/b");', {"/v1/a", "/v1/b"}),
            ('fetch(unknown || "/v1/a" + "/b");', {"/v1/a/b"}),
            ('const known = "/v1/a"; fetch(known || "/v1/b");', {"/v1/a"}),
        )
        for script, expected in cases:
            with self.subTest(script=script):
                self.assertEqual(web_callers("", [script]), expected)


class ProbeCallers(unittest.TestCase):
    def test_doctor_probe_ast_detection(self):
        self.assertEqual(tool_probe_callers(), {"/v1/ready"})
        source = read(ROOT / "tools/doctor_probe.py")
        self.assertEqual(python_probe_callers(source), {"/v1/ready"})
        for bad in (
            '# urllib.request.Request("/v1/ready")\n"""urllib.request.Request("/v1/ready")"""',
            'import urllib.request\nreq = urllib.request.Request("/v1/ready")',
            'import urllib.request\nreq = urllib.request.Request("/v1/ready")\nreq = other\nopener.open(req)',
            source.replace('"/v1/ready"', '"/other"'),
            source.replace("opener.open(req,", "log(req,"),
        ):
            with self.subTest(snippet=bad[:40]):
                self.assertEqual(python_probe_callers(bad), set())
        inline = 'import urllib.request\nopener.open(urllib.request.Request("/v1/health"))\nurllib.request.urlopen("/v1/status")'
        self.assertEqual(python_probe_callers(inline), {"/v1/health", "/v1/status"})


class NativeCallers(unittest.TestCase):
    def test_peer_transport_requires_owner_action_and_request(self):
        daemon = ROOT / "rust/crates/fw-daemon/src"
        owner = read(daemon / "http/peers.rs")
        transport = read(daemon / "tailnet_dispatch.rs")
        route = "/v1/peers/estop"
        self.assertIn(route, peer_callers(owner, transport))
        self.assertNotIn(route, peer_callers(owner.replace("tailnet_dispatch::estop(", "other("), transport))
        self.assertNotIn(route, peer_callers(owner, transport.replace("request(store,", "other(store,")))
        self.assertNotIn(route, peer_callers(owner.replace('("POST", None) => change(', 'removed('), transport))

    def test_image_transport_requires_a_returned_route_and_its_consumer(self):
        source = read(ROOT / "desktop/src-tauri/src/daemon_client/media.rs")
        local = "/v1/media/local"
        attachment = "/v1/integrations/t3/attachments/"
        workspace = "/v1/workspace/file"
        self.assertEqual(deadline_callers(source), {local, attachment, workspace})
        for old, new, expected in (
            ("&target,", "&other,", set()),
            ("let target = image_target(", "let target = unused(", {workspace}),
            ("exchange_with_stage_deadline(", "debug(", set()),
            ("Ok(target)", "Ok(other)", {attachment}),
            ('Ok(T3_ATTACHMENT.replace(', 'debug(T3_ATTACHMENT.replace(', {local, workspace}),
            ('/attachments/{id}"', '/attachments/old"', {local, workspace}),
            ('"{ROUTE_MEDIA_LOCAL}?', '"{UNKNOWN}?', {attachment, workspace}),
            ("let reply = exchange_", "let target = other();\n    let reply = exchange_", {workspace}),
        ):
            with self.subTest(old=old):
                self.assertIn(old, source)
                self.assertEqual(deadline_callers(source.replace(old, new)), expected)


class DesktopCallers(unittest.TestCase):
    def test_mounted_panel_and_browser_transport(self):
        graph = {file: read(file) for file in (FEEDS, CLIENT, BROWSER)}
        self.assertTrue({"/v1/backlog", "/v1/providers/auth"} <= desktop_callers(graph))
        for broken in (graph[BROWSER].replace("authenticatedRequest(options)", "log(options)"),
                       graph[BROWSER].replace("fetch(url,", "log(url,"),
                       graph[BROWSER].replace("fetchWithTimeout(", "log(", 2)):
            self.assertFalse(desktop_callers({**graph, BROWSER: broken}))

    def test_generated_method_requires_a_bound_transport_callback(self):
        for adapter, call, expected in (
            (ADAPTER, INVOKE, {"/v1/backlog"}),
            (ADAPTER, "V1_CLIENT.getBacklog;", set()),
            (ADAPTER, "V1_CLIENT.getBacklog(noop);", set()),
            (ADAPTER, "V1_CLIENT.missing(apiJson);", set()),
            (ADAPTER.replace("fetch(route", "fetch(method"), INVOKE, set()),
            (ADAPTER.replace("fetch(", "render("), INVOKE, set()),
        ):
            with self.subTest(adapter=adapter, call=call):
                graph = {FEEDS: IMPORT + adapter + call, CLIENT: read(CLIENT)}
                self.assertEqual(desktop_callers(graph), expected)

    def test_generated_route_use_requires_import_and_transport(self):
        script = IMPORT + 'const labels = [V1_ROUTES.getBacklog]; fetch(V1_ROUTES.getHealth);'
        graph = {CLIENT: read(CLIENT), FEEDS: script}
        self.assertEqual(desktop_callers(graph), {"/v1/health"})
        self.assertFalse(desktop_callers({FEEDS: script}))
        self.assertFalse(desktop_callers({CLIENT: graph[CLIENT]}))
        self.assertFalse(desktop_callers({**graph, FEEDS: script.replace("v1-client", "other")}))

    def test_generated_method_body_is_authoritative(self):
        graph = {FEEDS: IMPORT + ADAPTER + INVOKE}
        client = read(CLIENT)
        for change in ('return log("GET", V1_ROUTES.getBacklog);', 'return request("GET", other);'):
            broken = client.replace('return request("GET", V1_ROUTES.getBacklog);', change)
            self.assertFalse(desktop_callers({**graph, CLIENT: broken}))



class MobileCallers(unittest.TestCase):
    def test_route_needs_the_transport_and_a_mounted_consumer(self):
        api, session = MOBILE / "api/daemonClient.ts", MOBILE / "api/hostSession.ts"
        client = MOBILE / "generated/v1-client.ts"
        graph = {file: read(file) for file in (api, session, client)}
        self.assertIn("/v1/pairing/device", mobile_callers(graph))
        for file, old, new in (
            (api, "V1_CLIENT.postPairingDevice(", "log("),
            (api, "(method, path) => request(path, parseDeviceKey", "(method, path) => log(path, parseDeviceKey"),
            (session, "client.issueDeviceKey(", "log("),
            (client, 'postPairingDevice: "/v1/pairing/device",', ""),
        ):
            with self.subTest(old=old):
                self.assertIn(old, graph[file])
                self.assertNotIn("/v1/pairing/device", mobile_callers({**graph, file: graph[file].replace(old, new)}))
        self.assertFalse(mobile_callers({}))


if __name__ == "__main__":
    unittest.main()
