"""E1 v1: pure, synthetic-only phone presentation contract, not a renderer.

prepare accepts supplied Claude meter and normalized daemon status dictionaries,
never paths or raw Codex responses. Codex pct is percent USED and window_min
selects 300/10080 regardless of primary/secondary position. Raw usedPercent /
windowDurationMins must be normalized upstream; no upstream wiring exists here.

Freshness reflects usage_saved_view: Claude 1800 s, Codex 3*max(interval,60),
container/check max(600,3*interval), inclusive source age boundaries. Invalid or
missing interval defaults to 120 as there; overflowing intervals fail closed.
Claude observed/written timestamps remain distinct from daemon as_of/check and
container timestamps. Codex as_of is a local fetch, NOT account observation.
E1 additionally requires all evidence to precede preparation and caps a snapshot
at 60 s or the earliest valid row reset. Missing reset permits a current value;
a malformed/passed reset does not. No last-known number survives invalidation.

Call recheck with an explicit clock on display/resume and connected=False on
disconnect. Retain the returned snapshot: invalidation is sticky and rollback
fails closed. Resume never calls prepare or advances prepared_at. No timer,
clock read, collection, transport, account verification, or runtime integration.
Only a genuinely new supplied snapshot should be prepared again.
"""
from dataclasses import dataclass, replace
from datetime import datetime
import math
from typing import Optional, Tuple


VERSION = 1
WINDOWS = (('five_hour', 300, '5-hour'), ('weekly', 10080, 'Weekly'))


def _number(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    try:
        return value if math.isfinite(value) else None
    except OverflowError:
        return None


def _time(value):
    number = _number(value)
    if number is None and isinstance(value, str):
        try:
            number = _number(float(value.strip()))
        except ValueError:
            try:
                parsed = datetime.fromisoformat(value.strip().replace('Z', '+00:00'))
                if parsed.tzinfo is None or parsed.utcoffset() is None:
                    return None
                number = _number(parsed.timestamp())
            except (ValueError, OverflowError, OSError):
                return None
    return number / 1000 if number is not None and number > 1e11 else number


def _dict(value):
    return value if isinstance(value, dict) else {}


def _fresh(stamp, now, limit):
    return stamp is not None and 0 <= now - stamp <= limit


@dataclass(frozen=True)
class MeterRow:
    provider: str
    window: str
    label: str
    usage_percent: Optional[float]
    observed_at: Optional[float] = None
    written_at: Optional[float] = None
    source_as_of: Optional[float] = None
    fetched_at: Optional[float] = None
    checked_at: Optional[float] = None
    container_at: Optional[float] = None
    reset_at: Optional[float] = None
    current_until: Optional[float] = None

    def unknown(self):
        return MeterRow(self.provider, self.window, self.label, None)

    def to_dict(self):
        known = self.usage_percent is not None
        return {'provider': self.provider, 'window': self.window, 'label': self.label,
                'usage_percent': self.usage_percent, 'show_bar': known,
                'value_label': format(self.usage_percent, 'g') + '% used' if known else 'Unknown',
                'state': 'current' if known else 'unknown',
                'observed_at': self.observed_at, 'written_at': self.written_at,
                'source_as_of': self.source_as_of, 'fetched_at': self.fetched_at,
                'checked_at': self.checked_at, 'container_at': self.container_at,
                'reset_at': self.reset_at}


@dataclass(frozen=True)
class PhoneSnapshot:
    prepared_at: float
    last_checked_at: float
    valid_until: float
    rows: Tuple[MeterRow, ...]
    invalidated: bool = False

    def to_dict(self):
        """Strict allowlist; no caller fields, identifiers, errors or totals."""
        return {'version': VERSION, 'prepared_at': self.prepared_at,
                'last_checked_at': self.last_checked_at, 'valid_until': self.valid_until,
                'invalidated': self.invalidated,
                'account_scope': 'local source label; account identity unverified',
                'rows': [row.to_dict() for row in self.rows]}


def prepare(claude, status, *, prepared_at):
    """Prepare from synthetic supplied records at a finite epoch-seconds clock."""
    if _number(prepared_at) is None or _number(prepared_at + 60) is None:
        raise ValueError('prepared_at must be a finite epoch-seconds number')
    claude, status = _dict(claude), _dict(status)
    interval = _number(status.get('interval_s'))
    interval = interval if interval is not None and interval > 0 else 120
    valid_interval = _number(interval * 3) is not None
    interval = interval if valid_interval else 0
    container_limit = max(600, 3 * interval)
    container = _time(status.get('updated_at'))
    rows = []
    for provider, key, limit in (('anthropic', 'claude', 1800),
                                 ('openai', 'codex', 3 * max(interval, 60))):
        entry = _dict(_dict(status.get('meters')).get(key))
        source, checked = _time(entry.get('as_of')), _time(entry.get('checked_at'))
        current = (valid_interval and entry.get('ok') is True and entry.get('stale') is False
                   and _fresh(source, prepared_at, limit)
                   and _fresh(checked, prepared_at, container_limit)
                   and _fresh(container, prepared_at, container_limit)
                   and source <= checked <= container)
        observed, written = _time(claude.get('observed_at')), _time(claude.get('written_at'))
        if provider == 'anthropic':
            current = (current and _fresh(observed, prepared_at, limit)
                       and written is not None and observed <= written <= prepared_at)
        for window, duration, label in WINDOWS:
            if provider == 'anthropic':
                raw = _dict(_dict(claude.get('rate_limits')).get(
                    'five_hour' if window == 'five_hour' else 'seven_day'))
                pct, reset_value = _number(raw.get('used_percentage')), raw.get('resets_at')
            else:
                matches = [_dict(entry.get(k)) for k in ('primary', 'secondary')
                           if _number(_dict(entry.get(k)).get('window_min')) == duration]
                raw = matches[0] if len(matches) == 1 else {}
                pct = _number(raw.get('pct'))
                reset_value = raw.get('resets_at_epoch')
                if reset_value is None:
                    reset_value = raw.get('resets_at')
            reset = _time(reset_value)
            valid = (current and pct is not None and 0 <= pct <= 100
                     and not raw.get('reset_passed')
                     and (reset_value is None or reset is not None and reset > prepared_at))
            row = MeterRow(provider, window, ('Claude ' if key == 'claude' else 'Codex ') + label + ' usage', None)
            if valid:
                deadline = min(source + limit, checked + container_limit, container + container_limit)
                if provider == 'anthropic':
                    deadline = min(deadline, observed + limit)
                row = replace(row, usage_percent=pct, observed_at=observed if key == 'claude' else None,
                              written_at=written if key == 'claude' else None,
                              source_as_of=source, fetched_at=source if key == 'codex' else None,
                              checked_at=checked, container_at=container, reset_at=reset,
                              current_until=deadline)
            rows.append(row)
    expiry = min([prepared_at + 60] + [r.reset_at for r in rows if r.reset_at is not None])
    return PhoneSnapshot(prepared_at, prepared_at, expiry, tuple(rows))


def recheck(snapshot, *, now, connected=True):
    """Re-evaluate on display/resume. Retain the result, including invalidation.

    Source age is inclusive, but snapshot/reset expiry is exclusive. Unknown
    rows never regain numbers. Invalid clocks/disconnection invalidate all rows.
    """
    valid_clock = _number(now) is not None
    invalid = (snapshot.invalidated or connected is not True or not valid_clock
               or now < snapshot.last_checked_at or now < snapshot.prepared_at
               or now >= snapshot.valid_until)
    rows = tuple(r.unknown() if invalid or r.current_until is None or now > r.current_until
                 else r for r in snapshot.rows)
    return replace(snapshot, rows=rows, invalidated=invalid,
                   last_checked_at=now if valid_clock else snapshot.last_checked_at)
