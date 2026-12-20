"""Collect literal desktop IPC names from reachable modules and local bridges."""
import re


def invocations(source):
    targets = ["invoke"]
    generic = r"(?:<[^;()]+>)?\s*\(\s*"
    # api.ts, daemonPersistence.ts and licenseDiagApi.ts forward command unchanged.
    if re.search(r"\binvoke" + generic + r"command\b", source):
        targets.extend(re.findall(r"\bfunction\s+(call|daemonCall)\b", source))
    calls = r"\b(?:" + "|".join(targets) + ")" + generic
    names = set(re.findall(calls + r"""["'`]([\w-]+)["'`]\s*(?=[,)])""", source))
    table = re.search(r"\bconst COMMANDS\s*=\s*\{([^}]*)}", source)
    if table:
        values = dict(re.findall(r"""(\w+)\s*:\s*["']([\w-]+)["']""", table[1]))
        names.update(values[key] for key in re.findall(calls + r"COMMANDS\.(\w+)", source)
                     if key in values)
    return names
