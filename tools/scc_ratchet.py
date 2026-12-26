"""Ratchet the largest production SCC in fw-daemon without invoking Cargo."""

import argparse
import json
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from scc_graph import scan

SOURCE = Path(__file__).resolve().parents[1] / "rust/crates/fw-daemon/src"
CEILING = 88


def tarjan(vertices, edges):
    adjacency = {v: [] for v in vertices}
    for source, target in sorted(edges):
        adjacency[source].append(target)
    index, low, stack = {}, {}, []
    active, pending = set(), set()
    components, back_edges = [], []

    def visit(v):
        index[v] = low[v] = len(index)
        stack.append(v)
        pending.add(v)
        active.add(v)
        for w in adjacency[v]:
            if w in active:
                back_edges.append((v, w))
            if w not in index:
                visit(w)
                low[v] = min(low[v], low[w])
            elif w in pending:
                low[v] = min(low[v], index[w])
        active.remove(v)
        if low[v] == index[v]:
            component = []
            while True:
                w = stack.pop()
                pending.remove(w)
                component.append(w)
                if w == v:
                    break
            components.append(sorted(component))

    for v in sorted(vertices):
        if v not in index:
            visit(v)
    return sorted(components, key=lambda c: (-len(c), c[0])), sorted(back_edges)


def report(graph):
    components, back = tarjan(graph.vertices, graph.edges)
    largest = components[0] if components else []
    return dict(vertices=len(graph.vertices), files=len(graph.owners), edges=len(graph.edges),
                back_edges=len(back), largest=len(largest), ceiling=CEILING,
                digest=graph.digest, members=largest)


def main(argv=None, root=SOURCE):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    for opt in ("check", "edges", "json"):
        mode.add_argument("--" + opt, action="store_true")
    args = parser.parse_args(argv)
    try:
        graph = scan(root)
        stats = report(graph)
    except (OSError, ValueError, IndexError, KeyError, RecursionError) as exc:
        print(f"Invalid Rust dependency graph: {exc}", file=sys.stderr)
        return 2
    failed = stats["largest"] > CEILING
    members = set(stats["members"])
    witnesses = [f"{a}>{b} {loc}" for (a, b), loc in sorted(graph.edges.items())
                 if args.edges or failed and a in members and b in members]
    if args.json:
        print(json.dumps(dict(stats, witnesses=witnesses)))
    else:
        print(" ".join(f"{k}={v}" for k, v in stats.items() if k != "members"))
        print("Largest component:", ", ".join(stats["members"]))
        for witness in witnesses:
            print(witness)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
