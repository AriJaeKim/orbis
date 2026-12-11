"""E3a offline wire contract. No I/O, clock reads, authentication or transport.

The exporter projects a RETAINED E1 snapshot, never prepares it again. A source
revision belongs to new source evidence, not a request or encoding. The future
exporter must retain both that revision and every E1 recheck result.
MeterClock is a reference for the matching Java monotonic receiver.
"""
from dataclasses import dataclass, replace
import json
import math
import re

from . import phone_meter_view as e1


MAX_BYTES = 4096
MAX_INTEGER = 9007199254740991
MAX_RTT_MS = 5000
IDENTITIES = (('anthropic', 'five_hour'), ('anthropic', 'weekly'),
              ('openai', 'five_hour'), ('openai', 'weekly'))
_TOP = {'version', 'request_id', 'source_revision', 'snapshot_remaining_s', 'rows'}
_ROW = {'provider', 'window', 'usage_percent', 'current_remaining_s'}


def _number(value, low, high):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(value) and low <= value <= high
    except OverflowError:
        return False


def _integer(value, low=0):
    return type(value) is int and low <= value <= MAX_INTEGER


def _keys(value, keys):
    if type(value) is not dict or set(value) != keys:
        raise ValueError('invalid meter shape')


def _pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate meter key')
        result[key] = value
    return result


def _constant(_):
    raise ValueError('nonfinite meter number')


@dataclass(frozen=True)
class Row:
    provider: str
    window: str
    usage_percent: object
    current_remaining_s: object

    def unknown(self):
        return replace(self, usage_percent=None, current_remaining_s=None)


@dataclass(frozen=True)
class Envelope:
    request_id: str
    source_revision: int
    snapshot_remaining_s: float
    rows: tuple


def decode(raw):
    """Strict ASCII JSON, bounded bytes, exact keys/types/order; rejects as a unit."""
    if type(raw) is not bytes or not 0 < len(raw) <= MAX_BYTES:
        raise ValueError('invalid meter size')
    if any(c not in (9, 10, 13) and not 32 <= c <= 126 for c in raw):
        raise ValueError('invalid meter encoding')
    try:
        data = json.loads(raw, object_pairs_hook=_pairs, parse_constant=_constant)
    except (ValueError, RecursionError) as exc:
        raise ValueError('invalid meter JSON') from exc
    _keys(data, _TOP)
    if type(data['version']) is not int or data['version'] != 1:
        raise ValueError('unsupported meter version')
    request_id = data['request_id']
    if type(request_id) is not str or not re.fullmatch('[0-9a-f]{48}', request_id):
        raise ValueError('invalid meter correlation')
    revision, remaining = data['source_revision'], data['snapshot_remaining_s']
    if not _integer(revision, 1) or not _number(remaining, 0, 60):
        raise ValueError('invalid meter lifetime')
    if type(data['rows']) is not list or len(data['rows']) != 4:
        raise ValueError('invalid meter rows')
    rows = []
    for item, identity in zip(data['rows'], IDENTITIES):
        _keys(item, _ROW)
        if (item['provider'], item['window']) != identity:
            raise ValueError('invalid meter identity')
        pct, current = item['usage_percent'], item['current_remaining_s']
        if pct is None:
            if current is not None:
                raise ValueError('unknown meter has lifetime')
        elif (not _number(pct, 0, 100) or not _number(current, 0, 60) or remaining == 0):
            raise ValueError('invalid current meter')
        rows.append(Row(*identity, pct, current))
    return Envelope(request_id, revision, remaining, tuple(rows))


def encode(snapshot, *, now, request_id, source_revision):
    """Return (retained E1 recheck result, JSON bytes), without renewing evidence.

    Only an E1 PhoneSnapshot from prepare/recheck is accepted. The clock and
    correlation are supplied, not read/generated. The E3b owner must not assign
    a new revision or call prepare just because another request arrived.
    """
    if not isinstance(snapshot, e1.PhoneSnapshot):
        raise ValueError('expected E1 snapshot')
    checked = e1.recheck(snapshot, now=now)
    remaining = 0 if checked.invalidated else min(60, checked.valid_until - now)
    rows = []
    for row in checked.rows:
        current = None if row.usage_percent is None else min(60, row.current_until - now)
        rows.append({'provider': row.provider, 'window': row.window,
                     'usage_percent': row.usage_percent, 'current_remaining_s': current})
    raw = json.dumps({'version': 1, 'request_id': request_id, 'source_revision': source_revision,
                      'snapshot_remaining_s': remaining, 'rows': rows},
                     allow_nan=False, separators=(',', ':')).encode('ascii')
    decode(raw)  # Never produce a payload the strict receiver would reject.
    return checked, raw


@dataclass(frozen=True)
class Display:
    rows: tuple
    invalidated: bool


class MeterClock:
    """Injected monotonic milliseconds only. Retain this state across requests.

    A future host supplies a fresh unpredictable 128-bit session nonce per
    process, then calls begin immediately before sending. No session persistence
    or nonce generation exists here. A new instance has no outstanding request
    and accepts no stored response. Pause/disconnect must call invalidate.
    """
    def __init__(self, session):
        if type(session) is not str or not re.fullmatch('[0-9a-f]{32}', session):
            raise ValueError('invalid meter session')
        self._session = session
        self._sequence = 0
        self._revision = 0
        self._pending = None
        self._last = None
        self._origin = 0
        self._remaining = 0
        self.display = Display(tuple(Row(*key, None, None) for key in IDENTITIES), True)

    def _tick(self, now_ms):
        if not _integer(now_ms) or self._last is not None and now_ms < self._last:
            return False
        self._last = now_ms
        return True

    def _clear(self):
        self.display = Display(tuple(row.unknown() for row in self.display.rows), True)
        return self.display

    def _abort(self):
        self._pending = None
        return self._clear()

    def invalidate(self, now_ms):
        self._tick(now_ms)
        return self._abort()

    def begin(self, sent_ms):
        """Return a fresh correlation, or None on overlapping/bad-clock requests."""
        if self._pending is not None or not self._tick(sent_ms) or self._sequence == MAX_INTEGER:
            self._abort()
            return None
        self.recheck(sent_ms)
        self._sequence += 1
        request_id = self._session + format(self._sequence, '016x')
        self._pending = (request_id, sent_ms)
        return request_id

    def accept(self, raw, received_ms):
        pending, self._pending = self._pending, None  # Consume even malformed responses.
        if not self._tick(received_ms) or pending is None:
            return self._clear()
        rtt = received_ms - pending[1]
        try:
            envelope = decode(raw)
        except ValueError:
            return self._clear()
        if (not 0 <= rtt <= MAX_RTT_MS or envelope.request_id != pending[0]
                or envelope.source_revision < self._revision):
            return self._clear()
        if envelope.source_revision == self._revision:
            # A correlated poll can retain current evidence, never replace it
            # or renew its origin/budgets. recheck also preserves invalidation.
            return self.recheck(received_ms)
        self._revision = envelope.source_revision
        # Count RTT + subsequent elapsed in integer ms before one conversion.
        # Subtracting floats first can keep .8 - .1 alive at the .7 boundary.
        self._origin = pending[1]
        self._remaining = envelope.snapshot_remaining_s
        self.display = Display(envelope.rows, False)
        return self.recheck(received_ms)

    def recheck(self, now_ms, connected=True):
        if not self._tick(now_ms) or connected is not True:
            return self._abort()
        if self.display.invalidated:
            return self.display
        elapsed = (now_ms - self._origin) / 1000
        if elapsed >= self._remaining:
            return self._clear()
        self.display = Display(tuple(row.unknown() if row.current_remaining_s is None
                                     or elapsed > row.current_remaining_s else row
                                     for row in self.display.rows), False)
        return self.display
