"""Match settings markup to event targets in individual web scripts."""
from dataclasses import dataclass
import re

EVENT = r"\s*\??\.\s*(?:addEventListener\s*\(|on(?:click|change|input)\s*=(?!=|>|\s*null\b))"
LOOKUP = (r"""(?:(?:\bgetElementById|(?<![\w$])\$)\s*\(\s*["']|\bquerySelector\s*\(\s*["']#)"""
          r"""(?P<id>[\w:-]+)["']\s*\)""")
CONTROL = r"(?:button|input|select|textarea|a)"
ATTRIBUTE = r"""\(\s*["']\[(?P<{}>data-[\w-]+)\]["']\s*\)"""
REFERENCE = re.compile(
    LOOKUP + r"|\bquerySelector\s*" + ATTRIBUTE.format("attribute")
    + r"""|\bgetElementById\s*\(\s*["'](?P<prefix>[\w-]+)["']\s*\+[^();]+\)""")
QUALIFIER = re.compile(r"(?:[\w$]+\.)?")
END = re.compile(r"\s*(?:[,;)]|$)", re.M)
CREATE = re.compile(r"""(?:createElement|el)\s*\(\s*["']([\w-]+)["']""")
CALLBACK = r"(?:async\s+)?(?:function\s*)?\(?\s*(?P<{}>[\w$]+)\s*\)?\s*(?:=>\s*)?"

# Match strings before their contents, and consume opening braces for inline callbacks.
TOKEN = re.compile(
    r""""(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|\x60(?:\\.|[^\x60\\])*\x60|[{}]"""
    r"|\b(?:const|let|var)\s+(?P<alias>[\w$]+)\s*=\s*"
    r"|(?P<direct>" + REFERENCE.pattern + r")(?=" + EVENT + r")"
    r"|(?<![\w$.])(?P<target>[\w$]+)(?=" + EVENT + r")"
    r"|\bquerySelectorAll\s*" + ATTRIBUTE.format("each") + r"\s*\.forEach\s*\(\s*"
    + CALLBACK.format("item") + r"(?:(?P<brace>\{)|(?P=item)" + EVENT + r")"
    r"""|\baddEventListener\s*\(\s*["'][\w:-]+["']\s*,\s*""" + CALLBACK.format("listener") + r"\{"
    r"|\.closest\s*" + ATTRIBUTE.format("closest")
    + r"""|\.id\s*===\s*["'](?P<delegated>[\w:-]+)["']"""
    r"""|(?<![\w$.])(?P<node>[\w$]+)\.id\s*=\s*["'](?P<assigned>[\w:-]+)["']"""
    r"""|(?:\bgetElementById\(\s*["'](?P<host>[\w:-]+)["']\s*\)|(?<![\w$.])(?P<parent>[\w$]+))"""
    r"\.(?:appendChild|append|prepend)\(\s*(?P<child>[\w$]+)\s*\)")


@dataclass
class CreatedNode:
    tag: str
    identifier: str = ""
    listening: bool = False


def reference(match):
    return next((key, match[key]) for key in ("id", "attribute", "prefix") if match[key])


def script_controls(script):
    """Collect typed targets. A lookup alone is not evidence of a listener."""
    bound, scopes, mounts = set(), [{}], []
    listener_depth = 0

    def resolve(name):
        return next((scope[name] for scope in reversed(scopes) if name in scope), None)

    for match in TOKEN.finditer(script):
        if match[0] == "{" or match["listener"]:
            scopes.append({})
            if match["listener"] and not listener_depth:
                listener_depth = len(scopes)
        elif match[0] == "}" and len(scopes) > 1:
            if len(scopes) == listener_depth:
                listener_depth = 0
            scopes.pop()
        elif match["alias"]:
            value = None
            start = QUALIFIER.match(script, match.end()).end()
            lookup = REFERENCE.match(script, start)
            if lookup and END.match(script, lookup.end()):
                value = reference(lookup)
            elif created := CREATE.match(script, start):
                value = CreatedNode(created[1])
            scopes[-1][match["alias"]] = value
        elif match["direct"]:
            bound.add(reference(match))
        elif match["target"]:
            value = resolve(match["target"])
            if isinstance(value, CreatedNode):
                value.listening = True
            elif value:
                bound.add(value)
        elif match["each"]:
            if match["brace"]:
                scopes.append({match["item"]: ("attribute", match["each"])})
            else:
                bound.add(("attribute", match["each"]))
        elif listener_depth and match["closest"]:
            bound.add(("attribute", match["closest"]))
        elif listener_depth and match["delegated"]:
            bound.add(("id", match["delegated"]))
        elif match["node"]:
            node = resolve(match["node"])
            if isinstance(node, CreatedNode):
                node.identifier = match["assigned"]
        elif match["child"]:
            parent = ("id", match["host"]) if match["host"] else resolve(match["parent"])
            child = resolve(match["child"])
            if isinstance(child, CreatedNode) and re.fullmatch(CONTROL, child.tag):
                mounts.append((parent, child))
    # The listener may be attached before or after insertion. Track the actual
    # declaration so another button with the same variable name cannot qualify.
    for parent, child in mounts:
        if isinstance(parent, CreatedNode):
            parent = ("id", parent.identifier)
        if parent and parent[0] == "id" and parent[1] and child.listening:
            bound.add(("mount", parent[1]))
    # Follow helpers that bind their first argument, either a control or its ID.
    for name, param, body in re.findall(r"function\s+(\w+)\s*\(\s*(\w+)\b[^)]*\)\s*\{"
                                        r"((?:[^{}]|\{[^{}]*\})*)", script):
        call = rf"\b{name}\s*\(\s*"
        if re.search(rf"\b{param}" + EVENT, body):
            bound.update(("id", key) for key in re.findall(call + r"(?:[\w$]+\.)?" + LOOKUP, script))
        lookup = rf"(?:\bgetElementById|\$|\bel)\(\s*{param}\s*\)"
        alias = re.search(r"(\w+)\s*=\s*(?:[\w$]+\.)?" + lookup, body)
        if re.search(lookup + EVENT, body) or (alias and re.search(rf"\b{alias[1]}" + EVENT, body)):
            bound.update(("id", key) for key in re.findall(call + r"""["']([\w:-]+)["']""", script))
    return bound


def has_binding(block, bound, previous):
    """Only match control IDs and attributes in this group, or a populated mount."""
    prefixes = tuple(value for kind, value in bound if kind == "prefix")
    for tag in re.findall(r"<[\w-]+\b[^>]*>", block):
        identifier = re.search(r"""\sid\s*=\s*["']([\w:-]+)["']""", tag)
        if identifier and ("mount", identifier[1]) in bound:
            return True
        if identifier and re.match("<" + CONTROL + r"\b", tag):
            if ("id", identifier[1]) in bound or identifier[1].startswith(prefixes):
                return True
        if any(("attribute", name) in bound for name in re.findall(r"\s(data-[\w-]+)(?=[\s=/>])", tag)):
            return True
    # Inventory lines start at the label. Its container may open directly above it.
    container = re.search(r"""<div\b(?=[^>]*class=["']setting-group(?:\s|["']))[^>]*\sid=["']([\w:-]+)["'][^>]*>\s*$""",
                          previous)
    if container and ("mount", container[1]) in bound:
        return True
    generated = re.match(r"""\s*([\w$]+)\.id\s*=\s*["']([\w:-]+)["'];?\s*\n\s*\1\.append(?:Child)?\(""",
                         previous + "\n" + block)
    return bool(generated and ("mount", generated[2]) in bound)
