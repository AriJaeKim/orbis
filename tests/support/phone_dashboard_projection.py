"""Offline dashboard view data; inputs are supplied explicitly, never collected here.

This is a local presentation contract, not the companion wire schema or an
authentication boundary. Account labels are unverified and never aggregated.
"""
import math


def project(rows):
    if not isinstance(rows, list):
        raise ValueError('rows must be a list')
    output = []
    for row in rows:
        if not isinstance(row, dict):
            continue
        source, window = row.get('source'), row.get('window')
        if source not in ('claude', 'codex') or window not in ('session', 'weekly'):
            continue
        state = row.get('state') if row.get('state') in ('recent', 'stale') else 'unknown'
        value = row.get('used_percent')
        if isinstance(value, bool) or not isinstance(value, (float, int)):
            value = None
        else:
            try:
                value = value if math.isfinite(value) and 0 <= value <= 100 else None
            except OverflowError:
                value = None
        if value is None:
            state = 'unknown'
        reset = row.get('reset_label')
        if not isinstance(reset, str) or not reset or len(reset) > 80:
            reset = None
        output.append({'source': source, 'window': window, 'state': state,
                       'used_percent': value if state != 'unknown' else None,
                       'reset_label': reset, 'account_scope': 'unverified'})
    counts = {}
    for row in output:
        key = (row['source'], row['window'])
        counts[key] = counts.get(key, 0) + 1
    for row in output:
        if counts[(row['source'], row['window'])] > 1:
            row.update(state='unknown', used_percent=None, reset_label=None)
    return {'rows': output, 'account_scope': 'unverified',
            'note': 'Agents may share an allowance; totals are not combined.'}
