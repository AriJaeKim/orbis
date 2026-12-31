"""Independent client and daemon wiring proofs for catalog Live & Wired entries."""
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]


def strip_comments(source, *, rust=False):
    """Remove // and /* */ comments while preserving string/char literals."""
    out = []
    i = 0
    n = len(source)
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        # Line comment
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and source[i] != "\n":
                i += 1
            continue
        # Block comment (nested in Rust)
        if ch == "/" and nxt == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if rust and source[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif source[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    if source[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        # Rust raw string literal: r"..." or r#"..."#
        if rust and ch == "r" and nxt in ('"', "#") and (i == 0 or not (source[i - 1].isalnum() or source[i - 1] == "_")):
            hashes = 0
            j = i + 1
            while j < n and source[j] == "#":
                hashes += 1
                j += 1
            if j < n and source[j] == '"':
                close = '"' + ("#" * hashes)
                end = source.find(close, j + 1)
                if end == -1:
                    out.append(source[i:])
                    break
                end += len(close)
                out.append(source[i:end])
                i = end
                continue
        # Double-quoted or JS backtick string literal
        if ch == '"' or (not rust and ch == "`"):
            quote = ch
            out.append(ch)
            i += 1
            while i < n:
                c = source[i]
                out.append(c)
                if c == "\\" and i + 1 < n:
                    i += 1
                    out.append(source[i])
                elif c == quote:
                    i += 1
                    break
                i += 1
            continue
        # Single-quoted char/string literal
        if ch == "'":
            if rust:
                # Rust lifetime like 'a vs char literal 'x' or '\n'
                if i + 2 < n and source[i + 1] == "\\":
                    end = source.find("'", i + 3)
                    if end != -1 and end - i <= 10:
                        out.append(source[i : end + 1])
                        i = end + 1
                        continue
                if i + 2 < n and source[i + 2] == "'":
                    out.append(source[i : i + 3])
                    i += 3
                    continue
                out.append(ch)
                i += 1
                continue
            out.append(ch)
            i += 1
            while i < n:
                c = source[i]
                out.append(c)
                if c == "\\" and i + 1 < n:
                    i += 1
                    out.append(source[i])
                elif c == "'":
                    i += 1
                    break
                i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def strip_rust_tests(code):
    """Truncate production code before any #[cfg(test)] mod block."""
    match = re.search(r"(?m)^\s*#\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{", code)
    if not match:
        return code
    return code[: match.start()]


def _extract_brace_block(code, start_pattern):
    match = re.search(start_pattern, code)
    if not match:
        return ""
    brace = code.find("{", match.start())
    if brace == -1:
        return ""
    depth = 0
    in_str = None
    i = brace
    n = len(code)
    while i < n:
        ch = code[i]
        if in_str:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == in_str:
                in_str = None
        else:
            if ch in ('"', "'", "`"):
                in_str = ch
            elif ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    return code[brace : i + 1]
        i += 1
    return ""


def parse_v1_routes(source):
    """Parse V1_ROUTES key -> path entries from generated v1-routes.js."""
    code = strip_comments(source, rust=False)
    block = _extract_brace_block(code, r"\bexport\s+const\s+V1_ROUTES\s*=")
    return dict(re.findall(r"""\b([A-Za-z_]\w*)\s*:\s*["'](/[^"']+)["']""", block))


def _read_text(root, rel):
    path = root / rel
    if not path.is_file():
        return None
    return path.read_text(encoding="utf-8")


def _extract_rust_str_consts(code):
    return dict(re.findall(r"""\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&str\s*=\s*"([^"]+)"\s*;""", code))


def _failure(entry_id, client, operation, reason):
    return {"entry": entry_id, "client": client, "operation": operation, "reason": reason}


def check_token_efficiency_client_wiring(root=ROOT):
    """Require independent Web, CLI, and daemon handler proof for Token Efficiency."""
    entry_id = "token-efficiency"
    ops = (
        ("GET", "/v1/token-efficiency/status", "getTokenEfficiencyStatus", "EfficiencyStatus", False),
        ("POST", "/v1/token-efficiency/apply", "postTokenEfficiencyApply", "EfficiencyApply", True),
        ("POST", "/v1/token-efficiency/rollback", "postTokenEfficiencyRollback", "EfficiencyRollback", True),
    )
    failures = []

    # 1. Daemon dispatch proof
    dispatch_src = _read_text(root, "rust/crates/fw-daemon/src/http/preflighted_dispatch.rs")
    if dispatch_src is None:
        failures.append(_failure(entry_id, "daemon", "ALL", "missing preflighted_dispatch.rs"))
    else:
        dispatch_code = strip_rust_tests(strip_comments(dispatch_src, rust=True))
        handler_blocks = re.findall(
            r"if\s+matches!\s*\(\s*res\s*,([^)]+)\)\s*\{([^}]*)\}",
            dispatch_code,
            flags=re.S,
        )
        dispatched_variants = set()
        for variants_src, body in handler_blocks:
            if re.search(r"\btoken_efficiency::respond\s*\(\s*res\b", body):
                dispatched_variants.update(re.findall(r"\bResource::(\w+)\b", variants_src))
        for method, path, _, variant, _ in ops:
            if variant not in dispatched_variants:
                failures.append(_failure(
                    entry_id, "daemon", f"{method} {path}",
                    f"Resource::{variant} is not dispatched to token_efficiency::respond",
                ))

    # 2. Web client proof (reachable dynamic import + registered routes + live calls with matching method)
    loader_src = _read_text(root, "web/assets/bundles/custom-config/02-build-form-fields.js")
    if loader_src is None:
        failures.append(_failure(entry_id, "web", "ALL", "missing custom-config loader"))
    else:
        loader_code = strip_comments(loader_src, rust=False)
        if not re.search(r"""\bimport\s*\(\s*["']/assets/token_efficiency\.js["']\s*\)""", loader_code):
            failures.append(_failure(entry_id, "web", "ALL", "token_efficiency.js is not dynamically imported"))

    routes_src = _read_text(root, "web/assets/generated/v1-routes.js")
    routes = parse_v1_routes(routes_src) if routes_src is not None else {}
    web_src = _read_text(root, "web/assets/token_efficiency.js")
    if routes_src is None:
        failures.append(_failure(entry_id, "web", "ALL", "missing v1-routes.js"))
    if web_src is None:
        failures.append(_failure(entry_id, "web", "ALL", "missing web/assets/token_efficiency.js"))
    else:
        web_code = strip_comments(web_src, rust=False)
        imports_routes = bool(re.search(
            r"""\bimport\s*\{[^}]*\bV1_ROUTES\b[^}]*\}\s*from\s*["']\./generated/v1-routes\.js["']""",
            web_code,
        ))
        req_body = _extract_brace_block(web_code, r"\basync\s+function\s+request\s*\(\s*url\s*,\s*body\s*\)")
        request_ok = (
            imports_routes
            and bool(re.search(
                r"""\bconst\s+opts\s*=\s*body\s*\?\s*\{\s*method\s*:\s*["']POST["']"""
                r"""[^;]*\}\s*:\s*undefined\s*;""", req_body,
            ))  # api(url, undefined) uses the default GET.
            and bool(re.search(r"\bapi\s*\(\s*url\s*,\s*opts\s*\)", req_body))
        )
        # Strip string/template literals before matching request(V1_ROUTES.*) call sites so inert strings cannot pass.
        code_no_strings = re.sub(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|`(?:\\.|[^`\\])*`', '""', web_code)
        for method, path, route_key, _, expects_body in ops:
            if routes.get(route_key) != path:
                failures.append(_failure(
                    entry_id, "web", f"{method} {path}",
                    f"V1_ROUTES.{route_key} is not registered to {path}",
                ))
                continue
            if not request_ok:
                failures.append(_failure(
                    entry_id, "web", f"{method} {path}",
                    "web request helper does not import V1_ROUTES and issue api(url, opts) with default GET and POST body semantics",
                ))
                continue
            if expects_body:
                pat = rf"\brequest\s*\(\s*V1_ROUTES\.{route_key}\s*,\s*[^)\s][^)]*\)"
            else:
                pat = rf"\brequest\s*\(\s*V1_ROUTES\.{route_key}\s*\)"
            if not re.search(pat, code_no_strings):
                failures.append(_failure(
                    entry_id, "web", f"{method} {path}",
                    f"missing live request(V1_ROUTES.{route_key}) call with method {method}",
                ))

    # 3. CLI client proof (reachable subcommand + production parse/exchange calls with matching method & path)
    cli_lib_src = _read_text(root, "rust/crates/fw-cli/src/lib.rs")
    if cli_lib_src is None:
        failures.append(_failure(entry_id, "cli", "ALL", "missing fw-cli/src/lib.rs"))
    else:
        cli_lib_code = strip_rust_tests(strip_comments(cli_lib_src, rust=True))
        if not re.search(r'"token-efficiency"\s*=>\s*token_efficiency::run\s*\(', cli_lib_code):
            failures.append(_failure(
                entry_id, "cli", "ALL", "fw-cli/src/lib.rs does not route token-efficiency to token_efficiency::run",
            ))

    cli_src = _read_text(root, "rust/crates/fw-cli/src/token_efficiency.rs")
    if cli_src is None:
        failures.append(_failure(entry_id, "cli", "ALL", "missing fw-cli/src/token_efficiency.rs"))
    else:
        cli_code = strip_rust_tests(strip_comments(cli_src, rust=True))
        consts = _extract_rust_str_consts(cli_code)
        parse_body = _extract_brace_block(cli_code, r"\bfn\s+parse\s*\(")
        run_body = _extract_brace_block(cli_code, r"\bfn\s+run\s*\(")
        run_ok = bool(
            re.search(r"\bparse\s*\(\s*args\s*\)", run_body)
            and re.search(r"\bexchange\s*\([^)]*\bmethod\b[^)]*\bpath\b", run_body, flags=re.S)
        )
        # Collect actual (method, target, body_kind) tuples inside parse().
        calls = []
        for m, target, payload in re.findall(
            r'\(\s*"(GET|POST|PUT|PATCH|DELETE)"\s*,\s*([A-Z][A-Z0-9_]*|"[^"]+")\s*,\s*(None|Some\s*\()',
            parse_body,
        ):
            resolved = target[1:-1] if target.startswith('"') else consts.get(target, "")
            calls.append((m, resolved, payload != "None"))
        for method, path, _, _, expects_body in ops:
            if not run_ok:
                failures.append(_failure(
                    entry_id, "cli", f"{method} {path}",
                    "token_efficiency::run does not forward parse(args) to exchange(..., method, path, ...)",
                ))
            elif (method, path, expects_body) not in calls:
                failures.append(_failure(
                    entry_id, "cli", f"{method} {path}",
                    f"missing live CLI call tuple ({method}, {path}, body={expects_body})",
                ))

    return failures


CLIENT_WIRING_SPECS = {
    "token-efficiency": check_token_efficiency_client_wiring,
}


def verify_client_wiring(entry_id, root=ROOT):
    """Raise ValueError listing entry, client, and missing operation when proof is incomplete."""
    checker = CLIENT_WIRING_SPECS.get(entry_id)
    if checker is None:
        return
    failures = checker(root=root)
    if failures:
        details = "; ".join(
            f"{item['entry']} [{item['client']}] {item['operation']}: {item['reason']}"
            for item in failures
        )
        raise ValueError(f"Live & Wired proof failed: {details}")
