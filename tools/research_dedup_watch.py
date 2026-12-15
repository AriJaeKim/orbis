"""Re-check rules for actively watched repositories marked ``[WATCH]``.

A watched repository is never settled for good. Its log line records when it
was last checked and, optionally, the release it was checked at::

    - `[WATCH]` `owner/repo` | last_checked: `2026-12-08` (`v1.2.0`) | watch for: ...

A candidate that names a watched repository is due for another look when a
different release is observed, when ``WATCH_RECHECK_INTERVAL_DAYS`` have
passed since ``last_checked``, or when ``last_checked`` is absent or unusable.

The date must open ``last_checked``. A release given for a whole candidate is
used only when the candidate names one watched repository. A path inside
another repository, or a URL on another host, does not name a watched one.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from datetime import date
from typing import Iterable, Mapping

WATCH_MARKER = "[WATCH]"
WATCH_RECHECK_INTERVAL_DAYS = 7

REASON_LAST_CHECKED_MISSING = "watch_last_checked_missing"
REASON_LAST_CHECKED_INVALID = "watch_last_checked_invalid"
REASON_NEW_RELEASE = "watch_new_release"
REASON_INTERVAL_ELAPSED = "watch_interval_elapsed"
REASON_RECENTLY_CHECKED = "watch_recently_checked"

LAST_CHECKED_KEYS = frozenset({"last_checked"})
RELEASE_KEYS = frozenset({"release", "last_release", "tag", "last_tag", "version", "last_version"})
MIN_COMMIT_ID_LENGTH = 7
MAX_COMMIT_ID_LENGTH = 40

_SLUG = r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+"
WATCH_LINE_RE = re.compile(
    r"^\s*(?:[-*+]\s+)?`?" + re.escape(WATCH_MARKER) + r"`?\s+`?(?P<repo>" + _SLUG + r")`?(?P<rest>.*)$"
)
# The date must open the field, so a date mentioned later in a note is not read as the check.
# A time may follow it, as in ``2026-12-08T10:00Z``.
LEADING_DATE_RE = re.compile(r"[`'\"\s]*(\d{4}-\d{2}-\d{2})(?!\d)")
PARENTHETICAL_RE = re.compile(r"\(([^)]*)\)")
BACKTICKED_RE = re.compile(r"`([^`]+)`")
# A commit id is hex with at least one letter. Digits alone are a version or a date tag.
COMMIT_ID_RE = re.compile(r"(?=[0-9]*[a-f])[0-9a-f]{%d,%d}" % (MIN_COMMIT_ID_LENGTH, MAX_COMMIT_ID_LENGTH))
TAG_REF_PREFIX = "refs/tags/"
QUOTE_CHARS = "`'\""
_NAME_START = r"(?<![A-Za-z0-9_.\-@])"
_NAME_END = r"(?:\.git)?(?![A-Za-z0-9_-]|\.[A-Za-z0-9_-])"
GITHUB_HOSTS = frozenset({"github.com", "www.github.com"})
# What may stand directly before ``owner/repo`` when a slash precedes it.
GITHUB_ROOT_RE = re.compile(
    r"(?:(?<![A-Za-z0-9_.\-/])|(?<=://))"
    r"(?:(?:www\.)?github\.com/|api\.github\.com/repos/|raw\.githubusercontent\.com/)\Z",
    re.IGNORECASE,
)
SCP_HOST_RE = re.compile(r"@(?P<host>[A-Za-z0-9.-]+):\Z")
URL_PREFIX_WINDOW = 80


@dataclass(frozen=True)
class WatchEntry:
    repo: str
    last_checked: date | None
    last_checked_raw: str
    last_release: str
    line: int


@dataclass(frozen=True)
class WatchDecision:
    repo: str
    recheck: bool
    reason: str
    last_checked: str
    days_since_checked: int | None
    last_release: str
    observed_release: str
    interval_days: int

    def to_dict(self) -> dict[str, object]:
        return {
            "repo": self.repo,
            "recheck": self.recheck,
            "reason": self.reason,
            "last_checked": self.last_checked,
            "days_since_checked": self.days_since_checked,
            "last_release": self.last_release,
            "observed_release": self.observed_release,
            "interval_days": self.interval_days,
        }


def _unquote(value: str) -> str:
    return value.strip().strip(QUOTE_CHARS).strip()


def normalize_release(value: str) -> str:
    """Reduce a release, tag or version label to a comparable form."""
    cleaned = _unquote(value).casefold()
    if cleaned.startswith(TAG_REF_PREFIX):
        cleaned = cleaned[len(TAG_REF_PREFIX):]
    if len(cleaned) > 1 and cleaned[0] == "v" and cleaned[1].isdigit():
        cleaned = cleaned[1:]
    return cleaned


def _commit_id(value: str) -> str:
    """Return the label when it is a commit id, else an empty string.

    A label with a leading ``v`` or a tag ref is a version, so it is never a commit id.
    """
    cleaned = _unquote(value).casefold()
    return cleaned if COMMIT_ID_RE.fullmatch(cleaned) else ""


def same_release(left: str, right: str) -> bool:
    """Compare two labels. Only a short commit id may equal a longer form of itself.

    Every other label must match exactly, so ``v20261208`` and ``v202612081`` differ.
    """
    if normalize_release(left) == normalize_release(right):
        return True
    a, b = _commit_id(left), _commit_id(right)
    return bool(a and b) and (a.startswith(b) or b.startswith(a))


def _parse_date(raw: str) -> date | None:
    match = LEADING_DATE_RE.match(raw)
    if not match:
        return None
    try:
        return date.fromisoformat(match.group(1))
    except ValueError:
        return None


def _explicit_release(value: str) -> str:
    """Read a ``release:`` field: its backticked label, else its text without a trailing note."""
    label = BACKTICKED_RE.search(value)
    if label:
        return label.group(1).strip()
    return _unquote(PARENTHETICAL_RE.sub("", value))


def _release_beside_date(raw: str) -> str:
    """Read the first backticked label in the note that follows the date."""
    note = PARENTHETICAL_RE.search(raw)
    label = BACKTICKED_RE.search(note.group(1)) if note else None
    return label.group(1).strip() if label else ""


def parse_watch_line(line: str, line_no: int = 0) -> WatchEntry | None:
    """Parse one ``[WATCH]`` log line, or return None for any other line."""
    match = WATCH_LINE_RE.match(line)
    if not match:
        return None
    fields: dict[str, str] = {}
    for part in match.group("rest").split("|"):
        key, sep, value = part.partition(":")
        if sep:
            fields.setdefault(re.sub(r"[\s-]+", "_", key.strip().casefold()), value.strip())
    raw = next((fields[k] for k in fields if k in LAST_CHECKED_KEYS), "")
    explicit = next((fields[k] for k in fields if k in RELEASE_KEYS), "")
    release = _explicit_release(explicit) or _release_beside_date(raw)
    return WatchEntry(
        repo=match.group("repo"),
        last_checked=_parse_date(raw),
        last_checked_raw=raw,
        last_release=release,
        line=line_no,
    )


def parse_watchlist(text: str) -> list[WatchEntry]:
    """Return every ``[WATCH]`` line in a log, in file order."""
    entries = []
    for line_no, line in enumerate(text.splitlines(), 1):
        entry = parse_watch_line(line, line_no)
        if entry is not None:
            entries.append(entry)
    return entries


def latest_watch_entries(
    entries: Iterable[WatchEntry], *, today: date | None = None
) -> tuple[WatchEntry, ...]:
    """Keep one record per repository: the most recent dated one, else the last seen.

    A record dated after ``today`` is a typo. It never replaces a record with a usable date.
    """

    def usable(entry: WatchEntry) -> bool:
        return entry.last_checked is not None and (today is None or entry.last_checked <= today)

    chosen: dict[str, WatchEntry] = {}
    for entry in entries:
        key = entry.repo.casefold()
        current = chosen.get(key)
        if current is None or not usable(current):
            chosen[key] = entry
        elif usable(entry) and entry.last_checked >= current.last_checked:
            chosen[key] = entry
    return tuple(chosen.values())


def _names_repository(pattern: re.Pattern[str], text: str) -> bool:
    """Tell whether the text names the repository itself, not a path that contains its name."""
    for match in pattern.finditer(text):
        start = match.start()
        before = text[start - 1] if start else ""
        window = max(0, start - URL_PREFIX_WINDOW)
        if before == "/":
            # After a slash, only the first two segments of a GitHub URL name a repository.
            if GITHUB_ROOT_RE.search(text, window, start):
                return True
        elif before == ":" and (host := SCP_HOST_RE.search(text, window, start)):
            # ``git@host:owner/repo`` names a repository on that host only.
            if host.group("host").casefold() in GITHUB_HOSTS:
                return True
        else:
            return True
    return False


def evaluate_watch(
    entry: WatchEntry,
    *,
    today: date,
    observed_release: str = "",
    interval_days: int = WATCH_RECHECK_INTERVAL_DAYS,
) -> WatchDecision:
    """Decide whether a watched repository is due for another look."""
    observed = observed_release.strip()
    days = (today - entry.last_checked).days if entry.last_checked is not None else None

    if days is None:
        # No usable date: re-check instead of trusting an unknown age.
        missing = not entry.last_checked_raw.strip()
        recheck, reason = True, REASON_LAST_CHECKED_MISSING if missing else REASON_LAST_CHECKED_INVALID
    elif days < 0:
        # A date in the future would otherwise postpone the next look indefinitely.
        recheck, reason = True, REASON_LAST_CHECKED_INVALID
    elif observed and not same_release(observed, entry.last_release):
        recheck, reason = True, REASON_NEW_RELEASE
    elif days >= interval_days:
        recheck, reason = True, REASON_INTERVAL_ELAPSED
    else:
        recheck, reason = False, REASON_RECENTLY_CHECKED

    return WatchDecision(
        repo=entry.repo,
        recheck=recheck,
        reason=reason,
        last_checked=entry.last_checked.isoformat() if entry.last_checked is not None else "",
        days_since_checked=days,
        last_release=entry.last_release,
        observed_release=observed,
        interval_days=interval_days,
    )


class Watchlist:
    """Watched repositories plus the date and observed releases to judge them by."""

    def __init__(
        self,
        entries: Iterable[WatchEntry],
        *,
        today: date | None = None,
        observed_releases: Mapping[str, str] | None = None,
        interval_days: int = WATCH_RECHECK_INTERVAL_DAYS,
    ) -> None:
        if interval_days < 1:
            raise ValueError("interval_days must be >= 1")
        self.today = today if today is not None else date.today()
        self.entries = latest_watch_entries(entries, today=self.today)
        self.interval_days = interval_days
        self._observed = {
            repo.casefold(): release for repo, release in (observed_releases or {}).items()
        }
        # A repository name must stand alone: "owner/repo" does not match "owner/repo-next".
        # _names_repository then rejects a match that is only part of a longer path.
        self._patterns = tuple(
            re.compile(_NAME_START + re.escape(entry.repo) + _NAME_END, re.IGNORECASE)
            for entry in self.entries
        )

    def __len__(self) -> int:
        return len(self.entries)

    def decide(self, *texts: str, observed_release: str = "") -> WatchDecision | None:
        """Judge the watched repository named in the texts, preferring one that is due."""
        haystack = "\n".join(text for text in texts if text)
        named = [
            entry
            for entry, pattern in zip(self.entries, self._patterns)
            if _names_repository(pattern, haystack)
        ]
        # A release given for the whole candidate belongs to a repository only when
        # one is named. With several, each is judged by its own observed release.
        shared_release = observed_release if len(named) == 1 else ""
        held: WatchDecision | None = None
        for entry in named:
            decision = evaluate_watch(
                entry,
                today=self.today,
                observed_release=shared_release or self._observed.get(entry.repo.casefold(), ""),
                interval_days=self.interval_days,
            )
            if decision.recheck:
                return decision
            held = held or decision
        return held
