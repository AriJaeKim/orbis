"""Conservative source proofs for hook modes and curated loops in the generated catalog."""
from functools import lru_cache
import re

from tools.generate_architecture_map import routing_source


FUNCTION_CACHE_SIZE = 96


@lru_cache(maxsize=FUNCTION_CACHE_SIZE)
def fn(source, name):
    """Restrict evidence to a named production function, ending at its own indentation."""
    m = re.search(rf"(?ms)^([ \t]*)(?:pub(?:\(\w+\))? )?(?:(?:async|const) )?(?:fn|function) {name}"
                  r"(?:<[^>\n]+>)?\s*\(.*?^\1}", source)
    return " ".join(m[0].split()) if m else ""


def has(source, *parts):
    return all(part in source for part in parts)


def http_bundle(daemon):
    source = routing_source(daemon)
    for module in ("preflight", "head", "hook_timer_routes", "resource", "server", "service_routes"):
        if f"mod {module};" in source:
            source += "\n" + daemon("http/" + module)
    return source


def authenticated(http, key, resource, method, handler):
    """Follow the exact route through method checks, mandatory auth and dispatch."""
    tag = "Resource::" + resource
    route = fn(http, "resource")
    method_arm = re.search(rf'{tag}\b[^=]*=> (matches!\(method, [^)]+\)|method == "\w+")', fn(http, "method_allowed"))
    pre = fn(http, "preflight_head")
    guarded = re.search(r'else if !matches!\( res, (.*?)\) && \(matches!\( res, (.*?)\) && token.is_none\(\)'
                        r' \|\| token.is_some_and\(\|token\| !authorized\(head, token, web_host_cookie_auth\)\)\)'
                        r' \{ return Err\(error\(401, "unauthorized"\)\)', pre)
    full = fn(http, "route_full")
    if not (re.search(rf'\b{key}\b[^=,]*=> Some\({tag}\)', route)
            and method_arm and f'"{method}"' in method_arm[1]
            and guarded and tag not in guarded[1] and re.search(rf'{tag}\b', guarded[2])
            and 'token.authorizes(head.authorization)' in fn(http, "authorized")
            and has(pre, "worktree_routes::request_resource(head)", "if !method_allowed(res, head.method)")
            and has(full, "match preflight_head(", "Ok(res) =>", "respond_preflighted(")):
        return False
    if resource == "Schedules":
        return tag in fn(http, "is_schedule_resource") and "is_schedule_resource(res) { respond_schedules(" in full
    return f"if res == {tag} {{ return {handler}(" in fn(http, "respond_preflighted")


def mounted_form(page, script, element, form, save):
    return (f'id="{element}"' in page and f'{form} = document.getElementById("{element}")' in script
            and re.search(rf'{form}\.addEventListener\("submit",[^}}]*\b{save}\(\)', script))


def post(body, url, *fields):
    call = re.search(r'apiJson\("' + re.escape(url) + r'",\s*\{([^;]+?)\}\s*\)', body)
    return call and has(call[1], 'method: "POST"', 'body: JSON.stringify(', *fields)


def api_client(script):
    return has(fn(script, "apiJson"), 'credentials: "same-origin"', 'fetch(url, req)')


def loop_editor(page, scripts, daemon):
    script = next((s for s in scripts if "function saveLoopFromEditor(" in s), "")
    save = fn(script, "saveLoopFromEditor")
    merged = fn(script, "resolveMergedLoops")
    editor = (mounted_form(page, script, "fwLoopEditForm", "loopEditForm", "saveLoopFromEditor")
              and has(page, 'id="fwLoopEditPrompt"', 'id="fwImprovementLoopsGrid"', 'id="fwAutopilotLoopsGrid"')
              and has(fn(script, "openLoopEditor"), "loopEditPrompt.value", "item.prompt")
              and "openLoopEditor(item)" in fn(script, "buildLoopCard")
              and "item.opted_in === true" in fn(script, "openLoopEditor")
              and has(merged, "live.opted_in", "opted_in: enabled")
              and has(save, "loopEditPrompt.value", "activeEditingLoop.id")
              and 'loopEditPrompt = document.getElementById("fwLoopEditPrompt")' in script
              and has(fn(script, "renderAllLoops"), "resolveMergedLoops()", "buildLoopCard(it)")
              and has(merged, "Object.keys(loopsLiveMap)", "const sources = [pending, nativeSched, live,",
                      "const promptSource = sources.find(source => source.prompt != null",
                      "const prompt = String(promptSource?.prompt ?? promptSource?.instructions"))
    client = (api_client(script) and 'apiJsonLive = url => fwRetryRead(() => apiJson(url))' in script
              and 'loadLoopsCatalog();' in script and 'fetchLoopsCatalog()' in fn(script, "loadLoopsCatalog")
              and has(fn(script, "fetchLoopsCatalog"), 'apiJsonLive("/v1/loops/catalog")',
                      "loopsLiveMap[String(item.id)] = item", "renderAllLoops()")
              and post(save, "/v1/loops/toggle", "id: loopId", "enabled", "prompt"))
    create = (has(page, 'id="fwAddCustomLoopBtn"')
              and 'addCustomLoopBtn.addEventListener("click", () => openLoopEditor(null))' in script
              and "payload: createSchedulePayload, parsedCadence } = buildDaemonCreateSchedulePayload(" in save
              and has(fn(script, "buildDaemonCreateSchedulePayload"), "prompt: opts.prompt",
                      "category: toDaemonScheduleCategory(opts.category)", "return { payload, parsedCadence }")
              and post(save.partition("else if (isNew) {")[2].partition("} else {")[0],
                       "/v1/schedules", "createSchedulePayload")
              and authenticated(http_bundle(daemon), "SCHEDULES_PATH", "Schedules", "POST", "respond_schedules")
              and 'const SCHEDULES_PATH: &str = "/v1/schedules"' in daemon("http")
              and has(fn(daemon("schedule_dispatch"), "respond_schedules"),
                      '(Resource::Schedules, "POST") =>', 'service.store().submit(input, now_ms)'))
    shows_default = "initialActive = isNew ? true : (item.enabled === true)" in fn(script, "openLoopEditor")
    return {"mounted loop editor": editor, "authenticated catalog and edit calls": client,
            "custom loop creation": create}, shows_default


def scheduler(daemon):
    runtime = fn(daemon("runtime/daemon_loop"), "run_loop")
    worker, service = daemon("schedules/service/worker"), daemon("schedules/service")
    opener = fn(worker, "open_with_limits")
    attached = (has(runtime, ".with_rw_options(dir.to_path_buf(), skill_dir)", ".with_schedules(schedule_access.clone())")
                and "self.modular_choices = Some(ModularChoicesStore::new(&daemon_dir))" in fn(http_bundle(daemon), "with_rw_options")
                and has(opener, "ScheduleService::new(store, dispatcher)",
                    ".with_modular_choices(crate::modular_choices::ModularChoicesStore::new(")
                and "Self { store, dispatcher," in fn(service, "new")
                and "Self::Ready(service) => Some(service)" in fn(worker, "service")
                and "self.modular_choices = Some(store)" in fn(service, "with_modular_choices")
                and ("schedule_access .service() .map(|service| "
                     "SchedulerWorker::spawn(Arc::clone(service)" in runtime
                     or "if let Some(service) = schedule_access.service() { "
                        "Some(SchedulerWorker::spawn_gated( Arc::clone(service)," in runtime)
                and has(fn(worker, "spawn_gated"), "let worker_service = Arc::clone(&service)", "worker_service.tick("))
    due, tick = fn(service, "collect_due_catalog_loops"), fn(service, "tick")
    prompt = (has(due, "due.push(DueScheduleRun {", "let mut loop_prompt = entry .prompt",
                 "loop_prompt_header(&entry.name, &entry.id), loop_prompt,", "loop_dispatch_prompt(&entry)")
              and "entry.prompt.as_deref()" in fn(service, "loop_dispatch_prompt"))
    if "mod catalog;" in service and "due.push(self.catalog_run(modular_choices, &entry," in due:
        catalog = daemon("schedules/service/catalog")
        prompt = ("prompt: dispatch_prompt(store, entry)" in fn(catalog, "catalog_run")
                  and "entry.prompt.as_str()" in fn(catalog, "dispatch_prompt"))
    collected = (prompt and has(due, "modular_choices.resolved_catalog(None)", "for entry in catalog.loops",
                                "if !entry.opted_in || !entry.enabled {", "states.remove(&entry.id); continue;",
                                "if state.next_run_at_ms > now_ms { continue;", "Ok(due)")
                 and has(tick, "self.collect_due_catalog_loops( modular_choices,",
                         "Ok(loop_runs) => runs.extend(loop_runs)", "self.dispatch_runs(runs,"))
    # The sibling RecordOnlyDispatcher branch never establishes execution.
    after_sched = runtime.partition("let schedule_access =")[2]
    branch = after_sched.partition("if let Some(ref service) = harness_service {")[2]
    branch = branch.partition("} else {")[0]
    open_block = runtime.partition("let open_schedules = || {")[2]
    open_block = open_block.partition("let schedule_access =")[0]
    open_branch = open_block.partition("if let Some(ref service) = harness_service {")[2]
    open_branch = open_branch.partition("} else {")[0]
    disp_prefix = (
        "PromptExecutorScheduleDispatcher::for_harness("
        "Arc::clone(service), &fw_dir)"
    )
    open_exec = (
        open_branch.startswith(" let mut dispatcher = " + disp_prefix)
        and "Box::new(dispatcher)" in open_branch
        and "RecordOnlyDispatcher" not in open_branch
        and "ScheduleAccess::open_with_limits( dir, dispatcher," in open_block
        and "} else if options.schedules.enabled && http.is_some() { open_schedules() }" in after_sched
    )
    direct_exec = (
        branch.startswith(
            " ScheduleAccess::open_with_limits( dir, Box::new({ "
            "let mut dispatcher = " + disp_prefix
        )
        and "dispatcher })," in branch
        and "RecordOnlyDispatcher" not in branch
    )
    runner = daemon("schedule_runner")
    executing = (
        (direct_exec or open_exec)
        and has(
            fn(daemon("schedule_output"), "dispatch_runs"),
            "for run in &runs",
            "self.dispatcher.dispatch_observed(run)",
        )
        and "ScheduleDispatcher for PromptExecutorScheduleDispatcher" in runner
        and "self.run_schedule(run, &evidence)" in fn(runner, "dispatch_observed")
        and has(fn(runner, "run_schedule"), "run.prompt.clone()", "evidence.execute(&self.executor, &req)")
        and "executor.execute_with_trace_and_handoff(request, &self.trace," in daemon("schedule_tool_evidence")
    )
    return {"scheduler attachment": attached, "opted-in due collection and prompt delivery": collected,
            "executing prompt dispatcher": executing}


def loops(daemon, page, scripts):
    source = daemon("modular_choices")
    for module in ("prompts", "store", "api"):
        if f"mod {module};" in source:
            source += "\n" + daemon("modular_choices/" + module)
    for module in sorted(set(re.findall(r"use crate::(\w+)::\{[^}]*\w+_ID\b", source))):
        source += "\n" + daemon(module)
    ids = dict(re.findall(r'const (\w+_ID): &str = "([\w-]+)"', source))
    prompts = {key for key, value in re.findall(
        r'const (\w+_PROMPT): &str = (?:concat!\(\s*)?"((?:[^"\\]|\\.)*)"', source, re.S) if re.search(r'\w', value)}
    resolve = fn(source, "resolve_entry")
    toggle = fn(source, "toggle_loop")
    write = fn(source, "update_loop") if "self.update_loop(" in toggle else toggle
    opt_in = (has(toggle, "let spec = req.validate()?", "config.overrides.entry(spec.id.to_owned())",
                  "if let Some(enabled) = req.enabled { entry.enabled = Some(enabled);")
              and (write == toggle or "update(&mut config)" in write)
              and has(write, "self.load_loops_config_unlocked()", "self.loops_config_path()",
                      "to_vec_pretty(&config)", "atomic(&path, &bytes, None)")
              and has(fn(source, "load_loops_config_unlocked"), "self.loops_config_path()", "read(&path,", "Ok(config)")
              and has(fn(source, "resolved_catalog"), "self.load_loops_config()", "resolve_catalog(&config,")
              and has(fn(source, "resolve_catalog"), "for spec in LOOP_CATALOG", "resolve_entry(spec, config)", "loops.push(entry)")
              and has(resolve, "config.overrides.get(spec.id)", "let opted_in = ov.and_then(|o| o.enabled) == Some(true)",
                      "opted_in,", "effective_active: enabled && opted_in"))
    checks, uses_enabled = loop_editor(page, scripts, daemon)
    for action, method, call in (("catalog", "GET", "resolved_catalog"), ("toggle", "POST", "toggle_loop")):
        key, handler = f"LOOPS_{action.upper()}_PATH", "respond_loops_" + action
        checks["authenticated loop " + action + " handler"] = (
            f'const {key}: &str = "/v1/loops/{action}"' in source
            and authenticated(http_bundle(daemon), key, "Loops" + action.title(), method, handler)
            and f"store.{call}(" in fn(source, handler))
    checks.update(scheduler(daemon))
    checks["persisted explicit opt-in"] = opt_in
    result, drift = {}, set()
    catalog = source.partition("const LOOP_CATALOG:")[2].partition("];")[0]
    for spec in catalog.split("LoopCatalogSpec {")[1:]:
        key = re.search(r'id:\s*("?[\w-]+"?),', spec)[1]
        name = key.strip('"') if key.startswith('"') else ids[key]
        canonical = re.search(r'default_prompt:\s*(\w+_PROMPT),', spec)
        if canonical:
            resolved = has(resolve, "prompt: ov .and_then(|o| o.prompt.as_deref()) .unwrap_or(spec.default_prompt)")
        else:
            canonical = re.search(rf'(?<!\w){re.escape(key)} => Some\((\w+_PROMPT)\.to_owned\(\)\)', resolve)
            resolved = "prompt: ov .and_then(|o| o.prompt.clone()) .or_else(|| match spec.id {" in resolve
        stem = name.upper().replace("-", "_") if key.startswith('"') else key.removesuffix("_ID")
        checks["resolved canonical Rust prompt"] = (resolved and canonical and canonical[1] == stem + "_PROMPT"
                                                     and canonical[1] in prompts)
        # The default only diagnoses a misleading switch. It never provides positive wiring evidence.
        if uses_enabled and "default_enabled: true" in spec and "unwrap_or(spec.default_enabled)" in resolve:
            drift.add(name)
        result[name] = [reason for reason, ok in checks.items() if not ok]
        if name in drift:
            result[name].append("editor reflects the template default before enrollment")
    if not result:
        raise ValueError("Missing Rust loop catalog")
    return result, drift


# Independent expectations prevent an incorrect registration from certifying itself.
OPTIONAL_CONFIG_MODES = ("lesson_prompt_inject", "rag_inject", "handoff_snapshot", "child_checkpoint")
CONFIG_MODES = frozenset({"usage_hook", "usage_statusline", "auto_refill", "dispatch_gate_hook"})
CONFIG_FILE = "config.json"
HOOKS_CONFIG_FILE = "hooks-config.json"
TOGGLES_FILE = "hooks_toggles.json"
HOOK_METHODS = {"auto_refill": "advisory", "usage_hook": "run_with", "usage_statusline": "run_with"}
GUARD_EVALUATORS = {
    "guard_paths": "paths(&cfg.opts,",
    "guard_commands": "commands::evaluate(",
    "guard_protected_branches": "protected_branches::evaluate(",
}
EVENTS = {
    "guard_paths": "PreToolUse", "guard_commands": "PreToolUse", "guard_protected_branches": "PreToolUse",
    "prompt_cache_guard": "PreToolUse UserPromptSubmit", "surgical_read_guard": "PreToolUse",
    "write_security_scan": "PreToolUse",
    "usage_hook": "UserPromptSubmit SessionStart PostToolUse", "usage_statusline": "statusLine",
    "dispatch_gate_hook": "PreToolUse", "auto_refill": "PreToolUse", "rag_inject": "UserPromptSubmit",
    "lesson_prompt_inject": "UserPromptSubmit",
    "handoff_snapshot": "Stop UserPromptSubmit PreCompact PostToolUse SessionStart",
    "child_checkpoint": "SessionStart UserPromptSubmit PostToolUse",
}


def registrations(cli, registry, aliases):
    install = fn(cli, "install")
    result = {}
    if not registry:
        arms = install.partition("match module {")[2].partition("_ =>")[0]
        pattern = r'((?:"\w+"\s*(?:\|\s*)?)+)(?:if client == "claude" )?=> \("(\w+)", (true|false)\)'
        for keys, event, guard in re.findall(pattern, arms):
            for key in re.findall(r'"(\w+)"', keys):
                ok = ('doc[event] = entry' in install and f'"{key}" if client == "claude"' in arms
                      if event == "statusLine" else has(install, ".entry(event)", "list.push(group)"))
                if ok and has(install, "fw-hook-shim --module {module} {flag}", "write_private(&temp, &bytes)",
                              "serde_json::to_vec_pretty(&doc)"):
                    result[key] = ({event}, guard == "true")
        return result
    apply = fn(cli, "apply")
    if not (has(fn(cli, "parse"), "registry::find(module.", "m.supports(client)")
            and "write_private(&temp, &bytes)" in fn(cli, "commit")
            and has(install, "parse(args)?", "req.mode.shim_target(&req.skill)", "quoted_command(req.mode.name, flag,",
                    "apply(&mut doc, &req, &entry, &managed)", "commit(&root, &path, exists, &original, &doc, &plan)")
            and "{SHIM_BINARY} --module {module} {flag}" in fn(cli, "quoted_command")
            and has(registry, 'SHIM_BINARY: &str = "fw-hook-shim"', 'HOOK_MODES.iter().find(|m| m.name == name)')
            and "client.events().contains(e)" in fn(registry, "supported_events")
            and "req.mode.supported_events(req.client)" in apply):
        return result
    values = dict(re.findall(r'const (\w+): &str = "(\w+)"', registry))
    modes = registry.partition("const HOOK_MODES:")[2].partition("];")[0]
    supported = re.search(r'Client::Claude => &\[([^]]+)]', fn(registry, "events"))
    for entry in re.split(r'(?m)^    (?=guard\(|independent\(|HookMode \{)', modes)[1:]:
        call = re.search(r'(guard|independent)\(\s*("[\w]+"|[\w:]+),', entry)
        if not call or not supported:
            continue
        key = aliases.get(call[2], call[2].strip('"'))
        guard = call[1] == "guard"
        fields = fn(registry, call[1])
        events = re.search(r'&\[([\w,\s]+)]', entry if "&[" in entry else fields)
        if not events or ("ShimArg::Config" if guard else "ShimArg::SkillDir") not in fields:
            continue
        if key == "usage_statusline":
            ok = "claude_only: true" in entry and "doc[STATUS_LINE] = entry.clone()" in apply
        else:
            ok = (has(apply, "for event in &events", ".entry(*event)", "register_event(list, &entry, managed, req.mode.name)")
                  and 'list.push(json!({"hooks":[entry]}))' in fn(cli, "register_event"))
        if ok:
            allowed = re.findall(r'\w+', supported[1])
            result[key] = ({values.get(e) for e in re.findall(r'\w+', events[1]) if e in allowed}, guard)
    return result


def consumer(name, guard, cli, registry, hook):
    if guard:
        guards = hook("guards")
        if "mod desktop;" in guards:
            guards += "\n" + hook("guards/desktop")
        switch = fn(guards, "load") or fn(guards, "installed_switch")
        if "= daemon_dir(cli)?" in switch:
            switch += " " + fn(guards, "daemon_dir")
        if registry:
            path = (has(registry, f'CANONICAL_CONFIG_FILE: &str = "{HOOKS_CONFIG_FILE}"', 'ShimArg::Config => "--config"',
                        "ShimArg::Config => canonical_config_path(skill_dir)", "skill_dir.join(CANONICAL_CONFIG_FILE)",
                        "OVERLAY_CONFIG_FILES: [&str; 2] = [CANONICAL_CONFIG_FILE", f'TOGGLES_FILE_NAME: &str = "{TOGGLES_FILE}"')
                    and has(switch, "registry::is_overlay_config(", "registry::TOGGLES_FILE_NAME,"))
        else:
            path = (f'("--config", skill.join("{HOOKS_CONFIG_FILE}"))' in fn(cli, "install")
                    and has(switch, f'"{HOOKS_CONFIG_FILE}"', f'bounded_read("{TOGGLES_FILE}",'))
        return (path and ('.get(module)' in switch or '.get(&cli.module)' in switch)
                and has(fn(guards, "run_with_reader"), "desktop::load(cli)",
                        "config_with_switch(&doc, &cli.module, overlay.enabled)", "evaluate(&cli.module, &cfg, &event)")
                and "m.get(module)" in fn(guards, "config_with_switch"))
    path = (has(registry, 'ShimArg::SkillDir => "--skill-dir"', "ShimArg::SkillDir => skill_dir.to_path_buf()")
            if registry else '("--skill-dir", skill)' in fn(cli, "install"))
    if not path:
        return False
    module = hook(name)
    if name in OPTIONAL_CONFIG_MODES:
        body = fn(module, "run" if name == "handoff_snapshot" else "load_config")
        return (f'HOOKS_CONFIG_FILE: &str = "{HOOKS_CONFIG_FILE}"' in module and ".join(HOOKS_CONFIG_FILE)" in body
                and ("if let Some(path) = cfg_file" in body if name == "handoff_snapshot"
                     else "load_config(config_path, skill_dir)" in fn(module, "run_io")))
    if name == "usage_hook":
        return ("InjectConfig::load(&abspath(skill)" in fn(module, "run_with")
                and f'CONFIG_FILE: &str = "{CONFIG_FILE}"' in hook("inject")
                and "File::open(skill.join(CONFIG_FILE))" in fn(hook("inject"), "read_config"))
    if name == "usage_statusline":
        return f'load_object(&skill.join("{CONFIG_FILE}"))' in module
    return ((name != "auto_refill" or "advisory_at(skill_dir, now)" in fn(module, "advisory"))
            and f'CONFIG_FILE: &str = "{CONFIG_FILE}"' in hook("team_gate")
            and ".join(CONFIG_FILE)" in fn(module, "advisory_at" if name == "auto_refill" else "load_config"))


def hook_editor(page, scripts):
    script = next((s for s in scripts if "function toggleLiveHook(" in s), "")
    if not (has(page, 'id="safetyGranularHooksList"')
            and has(fn(script, "renderGuardSettings"), "guardModules(hooks)", "data-hook-key=", "escapeHtml(m.key)")
            and has(script, 'granularHooksHost.addEventListener("click"', 'btn.getAttribute("data-hook-key")',
                    "toggleLiveHook(hookKey, nextEnabled, btn)")
            and has(fn(script, "toggleLiveHook"), "fetch(V1_ROUTES.postHookModulesToggle", 'method: "POST"',
                    "JSON.stringify({ key: hookKey, enabled: !!nextEnabled })")):
        return set()
    modules = fn(script, "guardModules")
    if "Object.values(SAFETY_TO_HOOK_KEY).includes(m?.key)" in modules:
        return set(re.findall(r': "(\w+)"', script.partition("const SAFETY_TO_HOOK_KEY = {")[2].partition("};")[0]))
    return set(EVENTS) if "return hooks.modules;" in modules else set()


def custom_hooks(page, scripts, daemon):
    script = next((s for s in scripts if "function saveActiveModalEntry(" in s), "")
    schema = script.partition("const DOMAIN_SCHEMAS = {")[2].partition("skills: {")[0]
    save = fn(script, "saveActiveModalEntry").partition('activeDomain === "hooks"')[2].partition("} else")[0]
    return (mounted_form(page, script, "fwCfgDlgForm", "dlgForm", "saveActiveModalEntry")
            and 'data-custom-config-add="hooks"' in page and "openCustomConfigModal(domainKey, null)" in script
            and has(schema, 'key: "hooks"', "supportsDaemonApi: true") and api_client(script)
            and post(save, "/v1/hooks/custom", "values")
            and authenticated(http_bundle(daemon), "API_HOOKS_CUSTOM_PATH", "HooksCustom", "POST", "respond_hooks_custom")
            and 'API_HOOKS_CUSTOM_PATH: &str = "/v1/hooks/custom"' in daemon("web_host_routes")
            and "store.create(" in fn(daemon("web_host_routes/hooks_toggle"), "respond_hooks_custom"))


def config_editor(name, page, scripts):
    script = next((s for s in scripts if "function saveHookFromEditor(" in s), "")
    return (mounted_form(page, script, "fwHookEditForm", "hookEditForm", "saveHookFromEditor")
            and f'"{name}"' in fn(script, "renderHookEditors")
            and 'renderHookEditors();' in script and 'hookEditForm' in fn(script, "openHookEditor")
            and "openHookEditor(item)" in fn(script, "renderHookEditors")
            and api_client(script) and post(fn(script, "saveHookFromEditor"), "/v1/hooks/config", "hook", "config"))


def config_handler(name, daemon):
    """Require a per-mode config write. A guard switch only establishes the overlay."""
    source = daemon("web_host_routes/hooks_toggle")
    handler = fn(source, "respond_hooks_config")
    is_config_mode = name in CONFIG_MODES
    if is_config_mode:
        arm_ok = (re.search(rf'"{re.escape(name)}"[^,;=>]*=> Some\(', handler)
                  and has(handler, f'(skill_dir.or(fw_dir), "{CONFIG_FILE}")', "dir.join(filename)"))
    else:
        arm_ok = (re.search(rf'"{re.escape(name)}"[^,;=>]*=> None', handler)
                  and has(handler, "(fw_dir.or(skill_dir), hook_registry::CANONICAL_CONFIG_FILE)", "dir.join(filename)"))
    return (authenticated(http_bundle(daemon), "API_HOOKS_CONFIG_PATH", "HooksConfig", "POST", "respond_hooks_config")
            and 'API_HOOKS_CONFIG_PATH: &str = "/v1/hooks/config"' in daemon("web_host_routes")
            and bool(arm_ok)
            and has(handler, "match req.hook.as_str()", "atomic(&path, &encoded, None)"))


def hooks(hook, cli, daemon, page, scripts, cli_connected):
    main, guards, registry = hook("main"), hook("guards"), hook("registry")
    parse, run = fn(hook("cli"), "parse_cli"), fn(main, "main")
    parses_mode = ("pub mod cli;" in hook("lib") and "use fw_hooks::cli::{Mode, parse_cli};" in main
                   and "Some((module, mode))" in parse and "match parse_cli(args).map(|(_, mode)| mode)" in run)
    aliases = dict(re.findall(r'const (\w+): &str = "(\w+)"', guards))
    aliases.update({"guards::" + k: v for k, v in aliases.items()})
    for module in sorted(set(re.findall(r'(\w+)::MODULE_NAME', parse + registry))):
        value = re.search(r'const MODULE_NAME: &str = "(\w+)"', hook(module))
        if value:
            aliases[module + "::MODULE_NAME"] = value[1]
    modes = {}
    arms = parse.partition("match module.as_str() {")[2].partition("_ =>")[0]
    for keys, body in re.findall(r'([\w":]+(?: \| [\w":]+)*) => \{ (.*?) \}(?= [\w":]+(?: \| [\w":]+)* =>| $)', arms):
        variant = re.search(r'Some\(Mode::(\w+)', body)
        for token in keys.split(" | "):
            modes[aliases.get(token, token.strip('"'))] = variant[1] if variant else None
    registered = registrations(cli, registry, aliases)
    toggle = daemon("web_host_routes/hooks_toggle")
    allowed = toggle.partition("const ALLOWED_HOOK_NAMES:")[2].partition("];")[0]
    tokens = re.findall(r'(?:fw_hooks::)?(guards::\w+|\w+::MODULE_NAME|"\w+")', allowed)
    names = {aliases.get(token, token.strip('"')) for token in tokens}
    api = (authenticated(http_bundle(daemon), "V1_HOOK_MODULES_TOGGLE_PATH", "HooksToggle", "POST", "respond_hooks_toggle")
           and has(daemon("web_host_routes"), 'V1_HOOK_MODULES_TOGGLE_PATH: &str = "/v1/hook-modules/toggle"',
                   f'HOOKS_TOGGLES_FILE_NAME: &str = "{TOGGLES_FILE}"')
           and "ALLOWED_HOOK_NAMES.contains(&hook)" in fn(toggle, "is_valid_hook_name")
           and has(fn(toggle, "respond_hooks_toggle"), "is_valid_hook_name(&req.hook)", "dir.join(HOOKS_TOGGLES_FILE_NAME)",
                   "state.hooks.insert(req.hook.clone(), req.enabled)", "atomic(&store_path, &encoded, None)"))
    editor = hook_editor(page, scripts)
    custom = custom_hooks(page, scripts, daemon)
    result = {}
    for name in sorted(set(EVENTS) | modes.keys() | registered.keys()):
        mode = modes.get(name)
        guard = name.startswith("guard_") or name.endswith("_guard") or name == "write_security_scan"
        module = "guards" if guard else name
        method = HOOK_METHODS.get(name, "run")
        arm = run.partition(f"Some(Mode::{mode}")[2].partition("Some(Mode::")[0]
        events, config = registered.get(name, (set(), None))
        config_link = config == guard and consumer(name, guard, cli, registry, hook)
        if guard:
            alias = next((key for key, value in aliases.items() if value == name), None)
            config_link = config_link and f"{alias} =>" in fn(guards, "config_with_switch")
            config_link = config_link and GUARD_EVALUATORS.get(name, name + "::evaluate(") in fn(guards, "evaluate")
        expected_arg = "&cli" if guard else "&skill_dir"
        if name in OPTIONAL_CONFIG_MODES:
            expected_arg = "config.as_deref(), skill_dir.as_deref()"
        checks = {
            "shim parse and dispatch": (mode and has(parse, '"--module"', '"--config"' if guard else '"--skill-dir"')
                                        and parses_mode and f"{module}::{method}({expected_arg}" in arm
                                        and fn(hook(module), method)),
            "compatible CLI event registration": (cli_connected and name in EVENTS and events == set(EVENTS[name].split())
                                                  and "install(args)" in fn(cli, "run")),
            "matching config consumer": config_link,
            "authenticated mode handler": (not guard or api and name in names) and config_handler(name, daemon),
            "mounted hook editor": (not guard or name in editor) and config_editor(name, page, scripts),
            "custom hook creation": custom,
        }
        result[name] = [reason for reason, ok in checks.items() if not ok]
    return result, set()


def token_efficiency(wiring_status):
    efficiency_status = wiring_status((
        ("web/index.html", 'import("./assets/token_efficiency.js")'),
        ("web/assets/token_efficiency.js", "V1_ROUTES.getTokenEfficiencyStatus"),
        ("web/assets/token_efficiency.js", "V1_ROUTES.postTokenEfficiencyApply"),
        ("web/assets/token_efficiency.js", "V1_ROUTES.postTokenEfficiencyRollback"),
        ("rust/crates/fw-cli/src/lib.rs", "token_efficiency::run"),
        ("rust/crates/fw-daemon/src/http/preflighted_dispatch.rs", "token_efficiency::respond"),
    ))
    return (
        f"**Token Efficiency ({efficiency_status}).** In Settings under Safety & Hooks, "
        "[Token Efficiency](../web/assets/token_efficiency.js) previews and applies editable Claude "
        "and Codex limits. Gemini and rtk are inspection only. "
        "[fleet-watch token-efficiency](../rust/crates/fw-cli/src/token_efficiency.rs) uses the same "
        "daemon routes. Run `apply --dry-run --provider codex` to preview defaults. "
        "Rollback requires one provider and restores the entire selected file from "
        "`~/.fleet-watch/backups/token-efficiency/`, or undoes creation of an unchanged file. "
        "Each restore saves the previous state. Orbis keeps the latest 20 backups per provider "
        "and destination. Claude launches default to `MAX_MCP_OUTPUT_TOKENS=12000` unless overridden."
    )


T3_DELIVERY_AND_RESTORE = (
    "**T3 delivery and mailbox** — Live & Wired. The bridge reads SQLite projections in read-only mode. "
    "Auto and Queue can use the installed T3 CLI after an explicit MCP runtime refusal. Steer keeps its "
    "runtime restriction. Restricted transfers return HTTP 403. Check T3 runtime permissions before "
    "retrying the same takeover. An uncertain send stays in the delivery journal. POST /v1/messages "
    "queues T3 delivery independently of admission. The daemon sends queued envelopes in batches of "
    "eight, rechecks restricted recipients and records each delivery in `delivery-obligations.sqlite3`. "
    "A failed send is tried up to six times. An uncertain send is repeated only by the operator. Urgent messages notify verified native threads and "
    "delegates without copying the body into a wake.",
    "**Bookmark restore** — Live & Wired. With automatic restore enabled, the next recorded prompt uses "
    "the verified bookmark once and saves its digest with the user turn. An existing clear snapshot can "
    "supply the same summary. Auto routing can replace older conversation with a verified summary. It "
    "preserves system instructions, pinned turns and handoffs, and stops if required context exceeds "
    "the model or CLI budget. T3 checkpoints carry up to 4 KiB of portable summary with the full "
    "bookmark digest and generation. After launch, the receiving node retries pending profile writes on "
    "reopen and during recovery without relaunching. The profile retains inherited ML restrictions even "
    "without a bookmark.",
)
