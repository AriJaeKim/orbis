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
            ("fw-hooks/src/guards", "desktop::load(cli)", "Err(Invalid)"),
            ("page", 'id="fwCfgDlgForm"', 'id="unmounted"'),
        ])
        self.assertNotIn(reality.LIVE, hooks.values())
        self.assertIn("matching config consumer", reasons["guard_commands"])
        self.assertNotIn("compatible CLI event", reasons["guard_commands"])
        self.assertNotIn("compatible CLI event", reasons["usage_hook"])
        loops, reasons = self.classify("Curated loops", [("page", 'id="fwLoopEditForm"', 'id="unmounted"')])
        self.assertNotIn(reality.LIVE, loops.values())
        self.assertEqual({key for key in loops if "canonical Rust prompt" in reasons[key]}, set())
        self.assertEqual(loops["dispatch_queue_tick"], reality.BUILT)

    def hook_fixture(self):
        return []

    def test_non_guard_config_must_match_its_own_arm(self):
        toggle = "web_host_routes/hooks_toggle"
        ready = self.hook_fixture()
        for target_arm, should_fail in (("Some(fw_hooks::inject::CONFIG_KEY)", False), ("None", True)):
            with self.subTest(target_arm=target_arm):
                edits = [*ready, (toggle, '"usage_hook" => Some(fw_hooks::inject::CONFIG_KEY),',
                                  f'"usage_hook" => {target_arm},')]
                statuses, reasons = self.classify("Hook modes", edits)
                self.assertIn("usage_hook", statuses)
                self.assertIn("usage_statusline", statuses)
                failure = "authenticated mode handler"
                self.assertEqual(failure in reasons.get("usage_hook", ""), should_fail)
                self.assertNotIn(failure, reasons.get("usage_statusline", ""))

    def test_hook_requires_each_registration_consumer_and_handler(self):
        cli, guards, main = "fw-cli/src/hooks", "fw-hooks/src/guards", "fw-hooks/src/main"
        toggle = "web_host_routes/hooks_toggle"
        ready = self.hook_fixture()
        result, reasons = self.classify("Hook modes", ready)
        self.assertEqual(result["guard_commands"], reality.LIVE, reasons)
        self.assertEqual(result["guard_paths"], reality.LIVE, reasons)
        for file, remove, reason, isolated in (
            ("fw-hooks/src/cli", "| COMMANDS", "shim", True),
            ("fw-hooks/src/cli", "parse_flags(args)?", "shim", False),
            ("fw-core/src/context_precedence/hook_command", '"--config"', "shim", False),
            (main, "parse_cli(args)", "shim", False),
            (main, "guards::run(&cli)", "shim", False),
            (cli, "shim_command(&req.skill)?", "CLI event", False),
            (cli, "quoted_path(&target)?", "CLI event", False),
            (cli, "register_event(list, entry, managed, req.mode.name)", "CLI event", False),
            (cli, "register_antigravity(doc, req.mode.name, &events, entry, managed)", "CLI event", False),
            (cli, 'format!("fleet-watch:{module}")', "CLI event", False),
            ("fw-hooks/src/registry", "guards::COMMANDS,", "CLI event", True),
            ("fw-hooks/src/registry", "events: &[PRE_TOOL_USE],", "CLI event", False),
            (guards, "COMMANDS => {", "config consumer", True),
            (guards, "commands::evaluate(", "config consumer", True),
            (guards, "run_with_reader(cli, io::stdin().lock())", "config consumer", False),
            (guards, "read_guard(cli, reader, &mut data)", "config consumer", False),
            (guards, "desktop::load(cli)", "config consumer", False),
            (guards, "config_with_switch(&doc, &cli.module, overlay.enabled)", "config consumer", False),
            (guards, "evaluate(&cli.module, &cfg, &event)", "config consumer", False),
            (toggle, "fw_hooks::guards::COMMANDS,", "mode handler", True),
            (toggle, "(fw_dir.or(skill_dir), hook_registry::CANONICAL_CONFIG_FILE)", "mode handler", False),
            ("http/preflighted_dispatch", "return respond_hooks_toggle(", "mode handler", False),
            ("web", 'fetch(V1_ROUTES.postHookModulesToggle', "mounted hook editor", False),
            ("web", 'apiJson("/v1/hooks/config"', "mounted hook editor", False),
            ("http/preflighted_dispatch", "return respond_hooks_config(", "mode handler", False),
            ("web", 'apiJson("/v1/hooks/custom"', "custom hook creation", False),
            ("http/resource_lookup", ".or_else(|| console_paths(path))", "mode handler", False),
            (toggle, "store.create(hook)", "custom hook creation", False),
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
        ready = []
        result, reasons = self.classify("Curated loops", ready)
        self.assertTrue(result)
        self.assertEqual(set(result.values()), {reality.LIVE}, reasons)
        for item in (name, peer):
            self.assertEqual(result[item], reality.LIVE, reasons)
        for file, remove, reason in (
            ("modular_choices", "default_prompt: AUDITOR_PROMPT,", "Rust prompt"),
            ("modular_choices", "AUDITOR_PROMPT,", "Rust prompt"),
            ("modular_choices/store", "entry.enabled = Some(enabled);", "opt-in"),
            ("modular_choices", "let opted_in = ov.and_then(|o| o.enabled) == Some(true);", "opt-in"),
            ("modular_choices/api", "store.toggle_loop(&edit,", "toggle handler"),
            ("http/resource_lookup", ".or_else(|| fleet_paths(path))", "catalog handler"),
            ("http/preflighted_dispatch", "return respond_loops_catalog(", "catalog handler"),
            ("http/preflight", "token.is_some_and(|token| !authorized(head, token, web_host_cookie_auth))", "handler"),
            ("page", 'id="fwLoopEditForm"', "mounted loop editor"),
            ("web", "const sources = [pending, nativeSched, live,", "mounted loop editor"),
            ("web", "promptSource?.prompt", "mounted loop editor"),
            ("web", 'apiJsonLive("/v1/loops/catalog")', "catalog and edit calls"),
            ("web", 'body: JSON.stringify({\n            id: loopId,', "catalog and edit calls"),
            ("web", "addCustomLoopBtn.addEventListener", "custom loop creation"),
            ("schedule_dispatch", "service.store().submit(input, now_ms)", "custom loop creation"),
            ("web", "category: toDaemonScheduleCategory(opts.category)", "custom loop creation"),
            (runtime, ".with_schedules(schedule_access.clone())", "scheduler attachment"),
            ("http/server", "self.modular_choices = Some(ModularChoicesStore::new(&daemon_dir))", "scheduler attachment"),
            (runtime, "SchedulerWorker::spawn_gated(", "scheduler attachment"),
            ("schedules/service/worker", ".with_modular_choices(", "scheduler attachment"),
            ("schedules/service/worker", "worker_service.tick(", "scheduler attachment"),
            (service, "            dispatcher,", "scheduler attachment"),
            (service, "catalog.loops.into_iter().enumerate()", "due collection"),
            (service, "!entry.opted_in || ", "due collection"),
            (service, "self.collect_due_catalog_loops(", "due collection"),
            (service, "runs.extend(loop_runs)", "due collection"),
            (service, "self.dispatch_runs(runs,", "due collection"),
            ("schedule_output", "self.dispatcher.dispatch_observed(run)", "executing prompt dispatcher"),
            (runtime, "        open_schedules()\n", "executing prompt dispatcher"),
            (runtime, "PromptExecutorScheduleDispatcher::for_harness", "executing prompt dispatcher"),
            ("schedule_runner", "self.run_schedule(run, &evidence)", "executing prompt dispatcher"),
            ("schedule_runner", "evidence.execute(&self.executor, &req)", "executing prompt dispatcher"),
            ("schedule_tool_evidence", "executor.execute_with_trace_and_handoff(request, &self.trace,",
             "executing prompt dispatcher"),
        ):
            with self.subTest(remove=remove):
                replacement = "RecordOnlyDispatcher" if file == runtime else ""
                if remove == "catalog.loops.into_iter().enumerate()":
                    replacement = "catalog.loops.into_iter().take(0).enumerate()"
                if remove == "AUDITOR_PROMPT,":
                    replacement = "POLYMATH_PROMPT,"
                result, reasons = self.classify("Curated loops", [*ready, (file, remove, replacement)])
                self.assertNotEqual(result[name], reality.LIVE)
                self.assertIn(reason, reasons[name])
                if "AUDITOR" in remove:
                    self.assertEqual(result[peer], reality.LIVE)
