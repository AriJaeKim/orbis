"""Behavioral proofs for catalog hook modes and curated loops."""
from pathlib import Path
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import feature_reality as reality
finally:
    sys.path.pop(0)


class HookLoopProofTests(unittest.TestCase):
    """Complete missing links in memory, then break one link at a time."""

    @classmethod
    def setUpClass(cls):
        cls.page = reality.atlas.read(ROOT / "web/index.html")
        cls.scripts = [s for s in reality.web_scripts(cls.page)
                       if any(f"function {name}(" in s for name in
                              ("toggleLiveHook", "saveLoopFromEditor", "saveActiveModalEntry"))]
        cls.sources = {}

    def classify(self, surface, edits=()):
        sources = {}
        scripts = self.scripts.copy()
        page = self.page

        def read(path):
            if path not in self.sources:
                self.sources[path] = reality.rust(path)
            return sources.get(path, self.sources[path])

        for file, before, after in edits:
            if file == "web":
                index = next(i for i, script in enumerate(scripts) if before in script)
                scripts[index] = scripts[index].replace(before, after, 1)
            elif file == "page":
                self.assertTrue(before in page, before)
                page = page.replace(before, after, 1)
            else:
                path = reality.CRATES / (file + ".rs") if file.startswith("fw-") else reality.DAEMON / (file + ".rs")
                original = read(path)
                self.assertTrue(before in original, (file, before))
                sources[path] = original.replace(before, after, 1)
        rows = []
        statuses = reality._proof(surface, page, scripts, rows, read)
        return statuses, {name: reason for _, names, reason in rows for name in re.findall(r"`([^`]+)`", names)}

    def test_real_source_gaps_distinguish_modes_and_prompts(self):
        hooks, reasons = self.classify("Hook modes", [
            ("fw-hooks/src/guards", "installed_switch(&cli.config, &cli.module)", "None"),
            ("page", 'id="fwCfgDlgForm"', 'id="unmounted"'),
        ])
        self.assertNotIn(reality.LIVE, hooks.values())
        self.assertIn("matching config consumer", reasons["guard_commands"])
        self.assertNotIn("compatible CLI event", reasons["guard_commands"])
        self.assertIn("compatible CLI event", reasons["usage_hook"])
        loops, reasons = self.classify("Curated loops", [("page", 'id="fwLoopEditForm"', 'id="unmounted"')])
        self.assertNotIn(reality.LIVE, loops.values())
        self.assertIn("canonical Rust prompt", reasons["rag_quality"])
        self.assertEqual({key for key in loops if "canonical Rust prompt" not in reasons[key]},
                         {"design_cohesiveness_auditor", "oss_competitor_harvest",
                          "model-capability-calibration", "polymath_investigation"})
        self.assertEqual(loops["dispatch_queue_tick"], reality.PARTIAL)

    def hook_fixture(self):
        cli = "fw-cli/src/hooks"
        toggle = "web_host_routes/hooks_toggle"
        editor = """
  const hookEditForm = document.getElementById("fwHookEditForm");
  function renderHookEditors() {
    ["guard_commands", "guard_paths"].forEach(item =>
      addButton(item, () => openHookEditor(item)));
  }
  function openHookEditor(item) {
    hookEditForm.elements.hook.value = item;
  }
  async function saveHookFromEditor() {
    const {hook, config} = readFields(hookEditForm);
    await apiJson("/api/hooks/config", { method: "POST", body: JSON.stringify({hook, config}) });
  }
  hookEditForm.addEventListener("submit", () => saveHookFromEditor());
  renderHookEditors();
"""
        ready = [
            ("page", 'id="fwCfgDlgForm"', 'id="fwHookEditForm"></form><form id="fwCfgDlgForm"'),
            ("web", "  async function saveActiveModalEntry()", editor + "  async function saveActiveModalEntry()"),
            (cli, 'skill.join("hooks.json")', 'skill.join("hooks-config.json")'),
            ("web", 'jsonSubsystem: "hooks",\n      supportsDaemonApi: false',
             'jsonSubsystem: "hooks",\n      supportsDaemonApi: true'),
            ("web", 'if (schema.supportsDaemonApi && activeDomain === "schedules")',
             'if (activeDomain === "hooks") { await apiJson("/api/hooks/custom", '
             '{ method: "POST", body: JSON.stringify(values) }); } else if (activeDomain === "schedules")'),
            ("web_host_routes", "pub const API_HOOKS_TOGGLE_PATH",
             'pub const API_HOOKS_CONFIG_PATH: &str = "/api/hooks/config";\n'
             'pub const API_HOOKS_CUSTOM_PATH: &str = "/api/hooks/custom";\npub const API_HOOKS_TOGGLE_PATH'),
            ("http", "API_HOOKS_TOGGLE_PATH =>", "API_HOOKS_CONFIG_PATH => Some(Resource::HooksConfig),\n"
             "        API_HOOKS_CUSTOM_PATH => Some(Resource::HooksCustom),\n"
             "        API_HOOKS_TOGGLE_PATH =>"),
            ("http", "if res == Resource::HooksToggle {",
             "if res == Resource::HooksConfig { return respond_hooks_config(head); }\n"
             "    if res == Resource::HooksCustom { return respond_hooks_custom(head); }\n"
             "    if res == Resource::HooksToggle {"),
            (toggle, "pub(crate) fn respond_hooks_toggle(",
             'fn respond_hooks_config(head: &Head) -> Response {\n    let req = parse(head.body);\n'
             '    let path = match req.hook.as_str() {\n'
             '        "guard_commands" | "guard_paths" => dir.join("hooks-config.json"),\n'
             '        _ => return error(400, "unknown"),\n    };\n'
             '    let encoded = encode(req.config);\n    atomic(&path, &encoded, None)\n}\n'
             "fn respond_hooks_custom(head: &Head) -> Response {\n    store.create(head.body)\n}\n"
             "pub(crate) fn respond_hooks_toggle("),
        ]
        http = reality.rust(reality.DAEMON / "http.rs")
        for name in ("method_allowed", "preflight_head"):
            arm = http[http.index("fn " + name):].split("\n}", 1)[0]
            routes = "Resource::HooksConfig | Resource::HooksCustom | Resource::HooksToggle"
            ready.append(("http", arm, arm.replace("Resource::HooksToggle", routes)))
        return ready

    def test_non_guard_config_must_match_its_own_arm(self):
        toggle = "web_host_routes/hooks_toggle"
        ready = self.hook_fixture()
        for filename in ("config.json", "hooks-config.json"):
            with self.subTest(filename=filename):
                arms = (f'"usage_hook" => dir.join("{filename}"),\n'
                        '        "usage_statusline" => dir.join("config.json"),\n'
                        '        _ => return error')
                statuses, reasons = self.classify("Hook modes", [*ready, (toggle, "_ => return error", arms)])
                self.assertIn("usage_hook", statuses)
                self.assertIn("usage_statusline", statuses)
                failure = "authenticated mode handler"
                self.assertEqual(failure in reasons.get("usage_hook", ""), filename != "config.json")
                self.assertNotIn(failure, reasons.get("usage_statusline", ""))

    def test_hook_requires_each_registration_consumer_and_handler(self):
        cli, guards, main = "fw-cli/src/hooks", "fw-hooks/src/guards", "fw-hooks/src/main"
        toggle = "web_host_routes/hooks_toggle"
        ready = self.hook_fixture()
        result, reasons = self.classify("Hook modes", ready)
        self.assertEqual(result["guard_commands"], reality.LIVE, reasons)
        self.assertEqual(result["guard_paths"], reality.LIVE, reasons)
        for file, remove, reason, isolated in (
            (main, "| COMMANDS", "shim", True),
            (main, "guards::run(&cli)", "shim", False),
            (cli, '"guard_commands"', "CLI event", True),
            (cli, '("PreToolUse", true)', "CLI event", False),
            (guards, "COMMANDS => {", "config consumer", True),
            (guards, "commands::evaluate(", "config consumer", True),
            (guards, "installed_switch(&cli.config, &cli.module)", "config consumer", False),
            (toggle, '"guard_commands",', "mode handler", True),
            (toggle, 'dir.join("hooks-config.json")', "mode handler", False),
            ("http", "return respond_hooks_toggle(", "mode handler", False),
            ("web", 'fetch("/api/hooks/toggle"', "mounted hook editor", False),
            ("web", 'apiJson("/api/hooks/config"', "mounted hook editor", False),
            ("http", "return respond_hooks_config(", "mode handler", False),
            ("web", 'apiJson("/api/hooks/custom"', "custom hook creation", False),
            (toggle, "store.create(head.body)", "custom hook creation", False),
        ):
            with self.subTest(remove=remove):
                result, reasons = self.classify("Hook modes", [*ready, (file, remove, "")])
                self.assertEqual(result["guard_commands"], reality.BUILT)
                self.assertIn(reason, reasons["guard_commands"])
                if isolated:
                    self.assertEqual(result["guard_paths"], reality.LIVE)

    def test_loop_requires_persistence_editor_and_execution(self):
        name, peer = "design_cohesiveness_auditor", "polymath_investigation"
        service, runtime = "schedules/service", "runtime/daemon_loop"
        ready = [("web", "(item.enabled === true);", "(item.opted_in === true);"),
                 ("web", "runs: live && typeof live.effective_active",
                  "opted_in: live && live.opted_in, runs: live && typeof live.effective_active")]
        result, reasons = self.classify("Curated loops", ready)
        for item in (name, peer):
            self.assertEqual(result[item], reality.LIVE, reasons)
        for file, remove, reason in (
            ("modular_choices", "AUDITOR_ID => Some(AUDITOR_PROMPT.to_owned()),", "Rust prompt"),
            ("modular_choices", "AUDITOR_PROMPT.to_owned()", "Rust prompt"),
            ("modular_choices", "entry.enabled = Some(enabled);", "opt-in"),
            ("modular_choices", "let opted_in = ov.and_then(|o| o.enabled) == Some(true);", "opt-in"),
            ("modular_choices", "store.toggle_loop(&req,", "toggle handler"),
            ("http", "return respond_loops_catalog(", "catalog handler"),
            ("http", "token.is_some_and(|token| !authorized(head, token, web_host_cookie_auth))", "handler"),
            ("page", 'id="fwLoopEditForm"', "mounted loop editor"),
            ("web", 'apiJsonLive("/v1/loops/catalog")', "catalog and edit calls"),
            ("web", 'body: JSON.stringify({\n            id: loopId,', "catalog and edit calls"),
            ("web", "addCustomLoopBtn.addEventListener", "custom loop creation"),
            ("schedule_dispatch", "service.store().create(input, now_ms)", "custom loop creation"),
            ("web", "category: toDaemonScheduleCategory(opts.category)", "custom loop creation"),
            (runtime, ".with_schedules(schedule_access.clone())", "scheduler attachment"),
            ("http", "self.modular_choices = Some(ModularChoicesStore::new(&daemon_dir))", "scheduler attachment"),
            (runtime, "SchedulerWorker::spawn(", "scheduler attachment"),
            ("schedules/service/worker", ".with_modular_choices(", "scheduler attachment"),
            ("schedules/service/worker", "worker_service.tick(", "scheduler attachment"),
            (service, "            dispatcher,", "scheduler attachment"),
            (service, "!entry.opted_in || ", "due collection"),
            (service, "self.collect_due_catalog_loops(", "due collection"),
            (service, "runs.extend(loop_runs)", "due collection"),
            (service, "self.dispatch_runs(runs,", "due collection"),
            ("schedule_output", "self.dispatcher.dispatch(run)", "executing prompt dispatcher"),
            (runtime, "PromptExecutorScheduleDispatcher::for_harness", "executing prompt dispatcher"),
            ("schedule_runner", "self.executor.execute(&req)", "executing prompt dispatcher"),
        ):
            with self.subTest(remove=remove):
                replacement = "RecordOnlyDispatcher" if file == runtime else ""
                if remove == "AUDITOR_PROMPT.to_owned()":
                    replacement = "POLYMATH_PROMPT.to_owned()"
                result, reasons = self.classify("Curated loops", [*ready, (file, remove, replacement)])
                self.assertNotEqual(result[name], reality.LIVE)
                self.assertIn(reason, reasons[name])
                if "AUDITOR" in remove:
                    self.assertEqual(result[peer], reality.LIVE)
