"""In-memory scan facts. Only the parser sees a recorder, never the resolver."""

PARSER_VERSION = 1


class ScanCache:
    def __init__(self):
        self.blobs = {}
        self.facts = {}

    def for_blob(self, path, oid):
        return self.facts.setdefault((PARSER_VERSION, path, oid), {})

    def scan(self, graph, name, parser, context, args, kwargs):
        facts = self.for_blob(name, graph.entries[name][1])
        key = (parser, context)
        if key in facts:
            for resolve, positional, options in facts[key]:
                resolve(graph, *positional, **options)
        else:
            recorder = Recorder(graph)
            parser(recorder, name, *args, **kwargs)
            facts[key] = recorder.actions


class Recorder:
    """Record unresolved operations while executing them in their original order.

    Deliberately expose no tree, aliases, or policy. A tree-dependent lookup
    must go through visit(), so it runs again even on a cache hit.
    """
    def __init__(self, graph):
        self.graph = graph
        self.actions = []

    def visit(self, resolve, *args, **kwargs):
        self.actions.append((resolve, args, kwargs))
        resolve(self.graph, *args, **kwargs)

    def dynamic(self, *args, **kwargs):
        self.visit(type(self.graph).dynamic, *args, **kwargs)

    def resolve(self, *args, **kwargs):
        self.visit(type(self.graph).resolve, *args, **kwargs)

    def promote(self, *args, **kwargs):
        self.visit(type(self.graph).promote, *args, **kwargs)
