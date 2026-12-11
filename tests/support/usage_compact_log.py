"""Frozen transcript reader used by the Rust differential tests."""
import json
import os

MAX_TOKENS = 2 ** 53 - 1

TAIL = 512 * 1024

USAGE = ('input_tokens', 'cache_creation_input_tokens', 'cache_read_input_tokens')

SYNTHETIC = '<synthetic>'

def last_usage(transcript_path):
    """(tokens, model) from the newest main-thread assistant message in the transcript's tail, skipping
    Claude Code's own <synthetic> placeholders; tokens is None when
    that message's usage is missing or incomplete, and (None, None) when there is no such message."""
    try:
        with open(transcript_path, 'rb') as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            f.seek(max(0, size - TAIL))
            data = f.read()
    except (OSError, TypeError, ValueError):
        return None, None
    for line in reversed(data.decode('utf-8', 'replace').splitlines()):
        try:
            obj = json.loads(line)
        except (ValueError, RecursionError):
            continue  # also the cut first line of the tail
        msg = obj.get('message') if isinstance(obj, dict) else None
        if not isinstance(msg, dict) or obj.get('isSidechain') is True:
            continue
        if obj.get('type') != 'assistant' and msg.get('role') != 'assistant':
            continue
        model = msg.get('model') if isinstance(msg.get('model'), str) else None
        if model == SYNTHETIC:
            continue  # a client-written placeholder (all-zero usage), not a model reply; the real one is older
        u = msg.get('usage')
        if not isinstance(u, dict):
            return None, model  # the newest reply has no usage: unknown, never an older reply's
        vals = [u.get(k) for k in USAGE]
        if any(not isinstance(v, int) or isinstance(v, bool) or not 0 <= v <= MAX_TOKENS for v in vals):
            return None, model
        total = sum(vals)
        return (total if total <= MAX_TOKENS else None), model
    return None, None
