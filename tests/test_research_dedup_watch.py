import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from datetime import date, timedelta
from pathlib import Path


TOOL = Path(__file__).resolve().parents[1] / "tools" / "research_dedup.py"
SPEC = importlib.util.spec_from_file_location("research_dedup_watch_entry", TOOL)
research_dedup = importlib.util.module_from_spec(SPEC)
sys.modules["research_dedup_watch_entry"] = research_dedup
SPEC.loader.exec_module(research_dedup)


LAST_CHECKED = date(2026, 12, 8)
WATCHED_ACTION = (
    "Review the google/ax v1alpha1 Gateway spec and record which agent routing "
    "fields changed before adopting it in the fleet adapter."
)
PLAIN_ACTION = (
    "Pilot incremental FTS5 row updates for the doc index so a changed file no "
    "longer triggers a rebuild of every indexed row."
)
RESEARCH_LOG = f"""# Online research log

## Run: 2026-12-08

### 1. Track the google/ax Gateway spec
- **Action**: {WATCHED_ACTION}

### 2. Update doc index rows incrementally
- **Action**: {PLAIN_ACTION}
"""
WATCH_LINE = "- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (`v1alpha1`) | watch for: stable v1"
WATCHED = "Track the google/ax Gateway spec"
PLAIN = "Update doc index rows incrementally"


def watchlist(*lines, days=0, **options):
    """Build a watchlist judged ``days`` after the recorded check."""
    entries = research_dedup.parse_watchlist("\n".join(lines or (WATCH_LINE,)))
    return research_dedup.Watchlist(entries, today=LAST_CHECKED + timedelta(days=days), **options)


def decide(heading, action, *, watch=None, release=""):
    entries = research_dedup.parse_research_log(RESEARCH_LOG)
    index = research_dedup.ResearchDedupIndex(entries, watchlist=watch)
    candidate = research_dedup.Candidate(index=0, heading=heading, action=action, release=release)
    return index.evaluate(candidate)


class WatchRecheckRuleTest(unittest.TestCase):
    def test_interval_is_a_named_seven_day_constant(self):
        self.assertEqual(research_dedup.WATCH_RECHECK_INTERVAL_DAYS, 7)
        self.assertEqual(watchlist().interval_days, research_dedup.WATCH_RECHECK_INTERVAL_DAYS)

    def test_entry_without_watch_marker_stays_deduplicated(self):
        plain = decide(PLAIN, PLAIN_ACTION)
        # A stale watchlist is loaded, but the candidate names no watched repository.
        watched = decide(PLAIN, PLAIN_ACTION, watch=watchlist(days=400), release="v9.9.9")
        self.assertEqual(watched.status, "duplicate")
        self.assertEqual(watched.reason, "exact_action")
        self.assertIsNone(watched.watch)
        self.assertEqual(watched, plain)
        self.assertEqual(watched.to_dict(), plain.to_dict())
        self.assertNotIn("watch", watched.to_dict())

    def test_watched_repo_is_deduplicated_like_any_entry_when_no_watchlist_is_given(self):
        dec = decide(WATCHED, WATCHED_ACTION, release="v2.0.0")
        self.assertEqual((dec.status, dec.reason), ("duplicate", "exact_action"))
        self.assertIsNone(dec.watch)

    def test_watched_repo_within_interval_and_same_release_stays_deduplicated(self):
        for release in ("", "v1alpha1", "V1alpha1", "refs/tags/v1alpha1", "`v1alpha1`"):
            with self.subTest(release=release):
                dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(days=3), release=release)
                self.assertEqual(dec.status, "duplicate")
                self.assertEqual(dec.reason, "exact_action")
                self.assertIsNotNone(dec.matched_entry)
                self.assertFalse(dec.watch.recheck)
                self.assertEqual(dec.watch.reason, "watch_recently_checked")
                self.assertEqual(dec.watch.days_since_checked, 3)

    def test_watched_repo_within_interval_with_new_release_is_rechecked(self):
        dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(days=3), release="v1alpha2")
        self.assertEqual(dec.status, "recheck")
        self.assertEqual(dec.reason, "watch_new_release")
        self.assertFalse(dec.needs_semantic_check)
        self.assertTrue(dec.watch.recheck)
        self.assertEqual(dec.watch.repo, "google/ax")
        self.assertEqual(dec.watch.last_release, "v1alpha1")
        self.assertEqual(dec.watch.observed_release, "v1alpha2")
        # The earlier entry is still reported so the reader can see what was known.
        self.assertEqual(dec.matched_entry.heading, WATCHED)

    def test_longer_tag_that_starts_with_the_recorded_tag_is_a_new_release(self):
        for recorded, seen in (("v20261208", "v202612081"), ("20261208", "202612081")):
            with self.subTest(recorded=recorded):
                line = f"- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (`{recorded}`)"
                dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line, days=1), release=seen)
                self.assertEqual((dec.status, dec.reason), ("recheck", "watch_new_release"))
                self.assertEqual((dec.watch.last_release, dec.watch.observed_release), (recorded, seen))
                held = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line, days=1), release=recorded)
                self.assertEqual((held.status, held.reason), ("duplicate", "exact_action"))

    def test_new_release_can_be_supplied_per_repository_on_the_watchlist(self):
        watch = watchlist(days=0, observed_releases={"Google/AX": "v1beta1"})
        dec = decide(WATCHED, WATCHED_ACTION, watch=watch)
        self.assertEqual((dec.status, dec.reason), ("recheck", "watch_new_release"))
        same = watchlist(days=0, observed_releases={"google/ax": "v1alpha1"})
        self.assertEqual(decide(WATCHED, WATCHED_ACTION, watch=same).status, "duplicate")

    def test_watched_repo_is_rechecked_from_the_seventh_day_without_a_new_release(self):
        expected = {0: False, 1: False, 6: False, 7: True, 8: True, 30: True, 400: True}
        for days, due in expected.items():
            with self.subTest(days=days):
                dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(days=days), release="v1alpha1")
                self.assertEqual(dec.watch.recheck, due)
                self.assertEqual(dec.watch.days_since_checked, days)
                if due:
                    self.assertEqual((dec.status, dec.reason), ("recheck", "watch_interval_elapsed"))
                else:
                    self.assertEqual((dec.status, dec.reason), ("duplicate", "exact_action"))

    def test_interval_can_be_overridden_and_must_be_positive(self):
        dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(days=3, interval_days=3))
        self.assertEqual((dec.status, dec.reason), ("recheck", "watch_interval_elapsed"))
        self.assertEqual(dec.watch.interval_days, 3)
        with self.assertRaises(ValueError):
            watchlist(interval_days=0)

    def test_watched_repo_with_missing_last_checked_is_rechecked(self):
        lines = (
            "- `[WATCH]` `google/ax`",
            "- `[WATCH]` `google/ax` | watch for: stable v1",
            "- `[WATCH]` `google/ax` | last_checked: | watch for: stable v1",
            "[WATCH] google/ax",
        )
        for line in lines:
            with self.subTest(line=line):
                dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line))
                self.assertEqual(dec.status, "recheck")
                self.assertEqual(dec.reason, "watch_last_checked_missing")
                self.assertIsNone(dec.watch.days_since_checked)
                self.assertEqual(dec.watch.last_checked, "")

    def test_watched_repo_with_unusable_last_checked_is_rechecked(self):
        lines = (
            "- `[WATCH]` `google/ax` | last_checked: `last week` (`v1alpha1`)",
            "- `[WATCH]` `google/ax` | last_checked: `2026-13-45` (`v1alpha1`)",
            "- `[WATCH]` `google/ax` | last_checked: `12/08/2026` (`v1alpha1`)",
            # A date after "today" must not postpone the next look.
            "- `[WATCH]` `google/ax` | last_checked: `2027-06-01` (`v1alpha1`)",
        )
        for line in lines:
            with self.subTest(line=line):
                dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line), release="v1alpha1")
                self.assertEqual((dec.status, dec.reason), ("recheck", "watch_last_checked_invalid"))

    def test_date_later_in_the_note_is_not_the_date_of_the_check(self):
        lines = (
            "- `[WATCH]` `google/ax` | last_checked: unknown (next check 2026-12-08)",
            "- `[WATCH]` `google/ax` | last_checked: `unknown` (`2026-12-08`, `v1alpha1`)",
            "- `[WATCH]` `google/ax` | last_checked: due 2026-12-08 (`v1alpha1`)",
            "- `[WATCH]` `google/ax` | last_checked: `2026-12-081` (`v1alpha1`)",
        )
        for line in lines:
            with self.subTest(line=line):
                self.assertIsNone(research_dedup.parse_watch_line(line).last_checked)
                for release in ("", "v1alpha1"):
                    dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line), release=release)
                    self.assertEqual((dec.status, dec.reason), ("recheck", "watch_last_checked_invalid"))
                    self.assertEqual((dec.watch.last_checked, dec.watch.days_since_checked), ("", None))

    def test_last_checked_may_carry_a_time_after_the_date(self):
        stamps = ("2026-12-08T10:00Z", "`2026-12-08T10:00:00+00:00`", "2026-12-08 10:00", "'2026-12-08'")
        for stamp in stamps:
            with self.subTest(stamp=stamp):
                line = f"- `[WATCH]` `google/ax` | last_checked: {stamp} (`v1alpha1`) | watch for: v1"
                entry = research_dedup.parse_watch_line(line)
                self.assertEqual((entry.last_checked, entry.last_release), (LAST_CHECKED, "v1alpha1"))
                held = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line, days=6), release="v1alpha1")
                self.assertEqual((held.status, held.watch.reason), ("duplicate", "watch_recently_checked"))
                due = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line, days=7), release="v1alpha1")
                self.assertEqual((due.status, due.reason), ("recheck", "watch_interval_elapsed"))

    def test_release_seen_for_a_repo_with_no_recorded_release_is_rechecked(self):
        line = "- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (early MIT Rust MCP)"
        dec = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line, days=1), release="v0.1.0")
        self.assertEqual((dec.status, dec.reason), ("recheck", "watch_new_release"))
        self.assertEqual(dec.watch.last_release, "")
        held = decide(WATCHED, WATCHED_ACTION, watch=watchlist(line, days=1))
        self.assertEqual(held.status, "duplicate")

    def test_exception_lifts_a_dedupe_but_never_creates_one(self):
        fresh_action = "Compare google/ax conformance tests against our own adapter contract suite."
        for days in (1, 30):
            with self.subTest(days=days):
                base = decide("Benchmark google/ax conformance", fresh_action)
                dec = decide("Benchmark google/ax conformance", fresh_action, watch=watchlist(days=days))
                self.assertEqual(base.status, "distinct")
                self.assertEqual((dec.status, dec.reason), (base.status, base.reason))
                self.assertEqual(dec.watch.recheck, days >= 7)

    def test_near_match_that_needs_review_is_rechecked_when_due(self):
        action = "Review the google/ax Gateway spec routing fields again before the fleet adapter adopts it."
        base = decide("Revisit google/ax", action)
        self.assertEqual(base.status, "ambiguous")
        held = decide("Revisit google/ax", action, watch=watchlist(days=2))
        self.assertEqual((held.status, held.needs_semantic_check), ("ambiguous", True))
        due = decide("Revisit google/ax", action, watch=watchlist(days=9))
        self.assertEqual((due.status, due.reason), ("recheck", "watch_interval_elapsed"))
        self.assertFalse(due.needs_semantic_check)
        self.assertEqual(due.closest_priors, base.closest_priors)

    def test_repository_name_must_match_as_a_whole(self):
        due = watchlist(days=30)
        named = (
            "See https://github.com/google/ax/releases for the changelog.",
            "Clone git@github.com:google/ax.git and diff the spec.",
            "Re-read Google/AX.",
            "Compare (google/ax) with the adapter.",
            "Open HTTPS://www.GitHub.com/Google/AX.",
            "Read github.com/google/ax/issues/12.",
            "Fetch ssh://git@github.com/google/ax.git.",
            "Poll https://api.github.com/repos/google/ax/releases/latest.",
            "Diff https://raw.githubusercontent.com/google/ax/main/spec.md.",
            "Read https://github.com/google/ax/blob/main/google/ax/spec.md.",
            "Repos:google/ax, acme/other.",
        )
        for text in named:
            with self.subTest(text=text):
                self.assertEqual(due.decide(text).repo, "google/ax")
        other = (
            "Evaluate google/ax-tools for routing.",
            "Evaluate google/axe for routing.",
            "Evaluate google/ax.js bindings.",
            "Evaluate notgoogle/ax for routing.",
            "Evaluate google / ax for routing.",
            # The name is only a path inside another repository or on another host.
            "Read https://github.com/acme/mono/blob/main/google/ax/README.md.",
            "Read https://github.com/acme/mono/tree/main/google/ax.",
            "Vendored under third_party/google/ax/ in acme/mono.",
            "Mirror at https://gitlab.com/google/ax.",
            "Clone git@forge.example.com:google/ax.git.",
            "See https://evil.example/github.com/google/ax.",
            "See https://notgithub.com/google/ax.",
            "See https://github.com.evil.example/google/ax.",
            "",
        )
        for text in other:
            with self.subTest(text=text):
                self.assertIsNone(due.decide(text))

    def test_due_repository_wins_when_a_candidate_names_several(self):
        watch = watchlist(
            "- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (`v1alpha1`)",
            "- `[WATCH]` `acme/router` | last_checked: `2026-11-01` (`v0.3.0`)",
            days=1,
        )
        dec = watch.decide("Compare google/ax with acme/router")
        self.assertEqual((dec.repo, dec.reason), ("acme/router", "watch_interval_elapsed"))
        self.assertEqual(watch.decide("Read google/ax").reason, "watch_recently_checked")

    def test_candidate_release_is_not_applied_to_several_repositories(self):
        lines = (
            "- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (`v1alpha1`)",
            "- `[WATCH]` `acme/router` | last_checked: `2026-12-08` (`v0.3.0`)",
        )
        both = "Compare google/ax with acme/router"
        for release in ("v0.3.0", "v1alpha1", "v9.9.9"):
            with self.subTest(release=release):
                # The release cannot be tied to either repository, so neither is judged by it.
                dec = watchlist(*lines, days=1).decide(both, observed_release=release)
                self.assertEqual(
                    (dec.recheck, dec.reason, dec.observed_release), (False, "watch_recently_checked", "")
                )
                held = decide(both, WATCHED_ACTION, watch=watchlist(*lines, days=1), release=release)
                self.assertEqual((held.status, held.reason), ("duplicate", "exact_action"))

        # Named alone, the repository is judged by the candidate's release.
        for text, repo, release in (("Read acme/router", "acme/router", "v0.4.0"), (WATCHED, "google/ax", "v1")):
            with self.subTest(text=text):
                one = watchlist(*lines, days=1).decide(text, observed_release=release)
                self.assertEqual((one.repo, one.reason), (repo, "watch_new_release"))
                self.assertEqual(one.observed_release, release)

        # With several named, each is judged by the release given for it.
        mapped = watchlist(*lines, days=1, observed_releases={"acme/router": "v0.4.0", "google/ax": "v1alpha1"})
        dec = mapped.decide(both, observed_release="v1alpha1")
        self.assertEqual(
            (dec.repo, dec.reason, dec.last_release, dec.observed_release),
            ("acme/router", "watch_new_release", "v0.3.0", "v0.4.0"),
        )
        unchanged = watchlist(*lines, days=1, observed_releases={"acme/router": "v0.3.0", "google/ax": "v1alpha1"})
        self.assertFalse(unchanged.decide(both, observed_release="v0.4.0").recheck)


class WatchlistParsingTest(unittest.TestCase):
    def test_parses_the_recorded_line_shapes(self):
        text = "\n".join(
            (
                "## Active watchlist",
                "Rule: `[WATCH]` repos are never permanently deduped.",
                "- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (`v1alpha1`) | watch for: stable v1",
                "- `[WATCH]` `acme/router` | last_checked: `2026-12-07` (`v0.1.0`, 79 commits) | watch for: v1",
                "- `[WATCH]` `acme/shell` | last_checked: `2026-12-06` (alpha, `87cb54cd`) | watch for: beta",
                "- `[WATCH]` `acme/win-mcp` | last_checked: `2026-12-05` (early MIT Rust MCP) | watch for: tags",
                "* [WATCH] acme/plain | Last-Checked: 2026-12-04 | release: v2.1.0",
                "- `[SKIP]` `acme/ignored` | last_checked: `2026-12-08`",
                "- mentions [WATCH] in passing but names no repository first",
            )
        )
        entries = research_dedup.parse_watchlist(text)
        found = [(e.repo, e.last_checked.isoformat(), e.last_release, e.line) for e in entries]
        self.assertEqual(
            found,
            [
                ("google/ax", "2026-12-08", "v1alpha1", 3),
                ("acme/router", "2026-12-07", "v0.1.0", 4),
                ("acme/shell", "2026-12-06", "87cb54cd", 5),
                ("acme/win-mcp", "2026-12-05", "", 6),
                ("acme/plain", "2026-12-04", "v2.1.0", 7),
            ],
        )
        self.assertIsNone(research_dedup.parse_watch_line("### 1. Track google/ax"))

    def test_latest_record_for_a_repository_wins(self):
        watch = watchlist(
            "- `[WATCH]` `google/ax` | last_checked: `2026-12-01` (`v1alpha1`)",
            "- `[WATCH]` `Google/AX` | last_checked: `2026-12-08` (`v1alpha2`)",
            "- `[WATCH]` `google/ax` | last_checked: `2026-12-03` (`v1alpha1`)",
            "- `[WATCH]` `google/ax` | last_checked: `unknown`",
            days=2,
        )
        self.assertEqual(len(watch), 1)
        dec = watch.decide("google/ax", observed_release="v1alpha2")
        self.assertEqual((dec.recheck, dec.last_checked, dec.last_release), (False, "2026-12-08", "v1alpha2"))

    def test_future_dated_record_does_not_replace_a_usable_one(self):
        usable = "- `[WATCH]` `google/ax` | last_checked: `2026-12-08` (`v1alpha1`)"
        typo = "- `[WATCH]` `google/ax` | last_checked: `2027-12-08` (`v1alpha2`)"
        for lines in ((usable, typo), (typo, usable)):
            with self.subTest(first=lines[0]):
                dec = watchlist(*lines, days=2).decide("google/ax")
                self.assertEqual(
                    (dec.recheck, dec.last_checked, dec.last_release), (False, "2026-12-08", "v1alpha1")
                )
        # With no usable record the typo still forces a look.
        only = watchlist(typo, "- `[WATCH]` `google/ax`", typo, days=2).decide("google/ax")
        self.assertEqual((only.recheck, only.reason), (True, "watch_last_checked_invalid"))
        # A record dated today is usable.
        today = watchlist("- `[WATCH]` `google/ax` | last_checked: `2026-12-01`", usable, days=0)
        self.assertEqual(today.decide("google/ax").days_since_checked, 0)

    def test_explicit_release_field_drops_notes_and_quotes(self):
        cases = {
            "release: `v2.1.0` (79 commits)": "v2.1.0",
            "release: v2.1.0 (stable)": "v2.1.0",
            "tag: 'v2.1.0'": "v2.1.0",
            'version: "v2.1.0"': "v2.1.0",
            "release: alpha, `87cb54cd`": "87cb54cd",
            "release: v2.1.0 rc1": "v2.1.0 rc1",
            "release: (none yet)": "v1",
            "release:": "v1",
        }
        for field, expected in cases.items():
            with self.subTest(field=field):
                line = f"- [WATCH] acme/plain | last_checked: `2026-12-04` (`v1`) | {field} | watch for: v3"
                self.assertEqual(research_dedup.parse_watch_line(line).last_release, expected)

    def test_release_labels_compare_by_meaning(self):
        same = (
            ("v1.2.0", "1.2.0"),
            ("V1.2.0", "v1.2.0"),
            ("refs/tags/v1.2.0", "v1.2.0"),
            (" `v1.2.0` ", "v1.2.0"),
            ("87cb54cd", "87cb54cd9f0e1a2b3c4d5e6f708192a3b4c5d6e7"),
            ("87CB54C", "`87cb54cd9f0e`"),
            ("v20261208", "20261208"),
            ("", ""),
        )
        for left, right in same:
            with self.subTest(left=left, right=right):
                self.assertTrue(research_dedup.same_release(left, right))
        different = (
            ("v1.2.0", "v1.2.1"),
            ("v1alpha1", "v1alpha2"),
            ("v1.2.0", "v1.2.0-rc1"),
            ("87cb54cd", "87cb54ce"),
            ("abc", "abcdef0"),
            ("vault", "ault"),
            ("v1.2.0", ""),
            # Only a commit id has a short form. A tag that starts with another tag is another tag.
            ("v20261208", "v202612081"),
            ("20261208", "202612081"),
            ("v1234567", "v12345678"),
            ("v87cb54cd", "87cb54cd9f0e1a2b3c4d5e6f708192a3b4c5d6e7"),
            ("refs/tags/87cb54cd", "87cb54cd9f0e1a2b3c4d5e6f708192a3b4c5d6e7"),
            ("87cb54c", "87cb54"),
            # 41 hex digits are not a commit id.
            ("87cb54cd9f0e1a2b3c4d5e6f708192a3b4c5d6e7", "87cb54cd9f0e1a2b3c4d5e6f708192a3b4c5d6e7a"),
        )
        for left, right in different:
            with self.subTest(left=left, right=right):
                self.assertFalse(research_dedup.same_release(left, right))


class WatchReportTest(unittest.TestCase):
    def setUp(self):
        self.entries = research_dedup.parse_research_log(RESEARCH_LOG)
        self.candidates = research_dedup.parse_candidates(
            json.dumps(
                [
                    {"heading": WATCHED, "action": WATCHED_ACTION, "release": "v1alpha2"},
                    {"heading": PLAIN, "action": PLAIN_ACTION},
                    {"title": "Add a retry budget", "action": "Cap webhook retries with a per-tenant token bucket."},
                ]
            )
        )

    def test_json_candidates_carry_the_observed_release(self):
        self.assertEqual([c.release for c in self.candidates], ["v1alpha2", "", ""])
        for key in ("tag", "version"):
            parsed = research_dedup.parse_candidates(json.dumps([{"action": "x", key: " v3 "}]))
            self.assertEqual(parsed[0].release, "v3")
        self.assertEqual(research_dedup.Candidate(index=0, heading="h", action="a").release, "")

    def test_report_counts_rechecks_apart_from_duplicates(self):
        report = research_dedup.prefilter_candidates(self.entries, self.candidates, watchlist=watchlist(days=1))
        self.assertEqual([d.status for d in report.decisions], ["recheck", "duplicate", "distinct"])
        self.assertEqual(report.watch_entries_count, 1)
        self.assertEqual(report.watch_rechecks, 1)
        self.assertEqual(report.local_duplicates, 1)
        self.assertEqual(report.local_distinct, 1)
        self.assertEqual(report.needs_semantic_check, 0)
        payload = report.to_dict()
        self.assertEqual(payload["watch_entries_count"], 1)
        self.assertEqual(payload["watch_rechecks"], 1)
        self.assertEqual(payload["semantic_candidates"], [])
        self.assertEqual(
            payload["decisions"][0]["watch"],
            {
                "repo": "google/ax",
                "recheck": True,
                "reason": "watch_new_release",
                "last_checked": "2026-12-08",
                "days_since_checked": 1,
                "last_release": "v1alpha1",
                "observed_release": "v1alpha2",
                "interval_days": 7,
            },
        )
        self.assertNotIn("watch", payload["decisions"][1])
        self.assertNotIn("watch", payload["decisions"][2])

    def test_report_is_unchanged_when_nothing_is_watched(self):
        plain = research_dedup.prefilter_candidates(self.entries, self.candidates)
        self.assertEqual([d.status for d in plain.decisions], ["duplicate", "duplicate", "distinct"])
        self.assertIsNone(plain.watch_entries_count)
        self.assertEqual(
            sorted(plain.to_dict()),
            [
                "decisions",
                "local_distinct",
                "local_duplicates",
                "needs_semantic_check",
                "prior_entries_count",
                "reduction_pct",
                "semantic_candidates",
                "total_candidates",
            ],
        )
        empty = research_dedup.Watchlist([], today=LAST_CHECKED)
        with_empty = research_dedup.prefilter_candidates(self.entries, self.candidates, watchlist=empty)
        self.assertEqual(with_empty.to_dict(), plain.to_dict())


class WatchCliTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.log = self.dir / "online-research-log.md"
        self.log.write_text(RESEARCH_LOG, encoding="utf-8")
        self.candidates = self.dir / "candidates.md"
        self.candidates.write_text(
            f"### 1. {WATCHED}\n- **Action**: {WATCHED_ACTION}\n\n### 2. {PLAIN}\n- **Action**: {PLAIN_ACTION}\n",
            encoding="utf-8",
        )

    def run_tool(self, *args):
        cmd = [sys.executable, "-I", "-B", "-X", "utf8", str(TOOL), "--log", str(self.log)]
        cmd += ["--candidates", str(self.candidates), *args]
        return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", timeout=60)

    def statuses(self, *args):
        res = self.run_tool(*args)
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        return [d["status"] for d in payload["decisions"]], payload

    def write_watchlist(self, name="link-triage-log.md", line=WATCH_LINE):
        path = self.dir / name
        path.write_text(f"# Link triage\n\n## Active watchlist\n{line}\n", encoding="utf-8")
        return path

    def test_output_is_unchanged_without_watch_lines(self):
        baseline = self.run_tool("--today", "2027-01-01")
        self.assertEqual(baseline.returncode, 0, baseline.stderr)
        payload = json.loads(baseline.stdout)
        self.assertEqual([d["status"] for d in payload["decisions"]], ["duplicate", "duplicate"])
        self.assertNotIn("watch_entries_count", payload)
        self.assertNotIn("watch_rechecks", payload)
        self.assertTrue(all("watch" not in d for d in payload["decisions"]))
        # Switching the exception off gives the same bytes as having nothing to watch.
        self.write_watchlist()
        disabled = self.run_tool("--today", "2027-01-01", "--no-watchlist")
        self.assertEqual(disabled.stdout, baseline.stdout)

    def test_observed_tag_against_stored_tag(self):
        for checked, tag, status, age in (
            ("2026-12-08", "v1", "duplicate", 1),
            ("2026-12-08", "v2", "recheck", 1),
            ("2026-12-02", "v1", "recheck", 7),
            ("bad", "v1", "recheck", None),
            (None, "v1", "recheck", None),
        ):
            with self.subTest(checked=checked, tag=tag):
                line = "- [WATCH] google/ax | last_tag: v1"
                if checked:
                    line += f" | last_checked: {checked}"
                self.write_watchlist(line=line)
                statuses, report = self.statuses("--today", "2026-12-09", "--observed-tag", f"google/ax={tag}")
                self.assertEqual(statuses, [status, "duplicate"])
                watch = report["decisions"][0]["watch"]
                self.assertEqual(watch["last_release"], "v1")
                self.assertEqual(watch["days_since_checked"], age)

    def test_colab_watch_smoke_schedule(self):
        path = TOOL.parents[1] / "examples/starter-config/schedules.example.json"
        schedules = json.loads(path.read_text(encoding="utf-8"))["schedules"]
        schedule, = [s for s in schedules if s["name"] == "Tier-0 watch dedup smoke check"]
        self.assertEqual([schedule[k] for k in ("provider", "execution_mode", "status")],
                         ["colab", "direct", "paused"])
        self.assertEqual(schedule["cadence"], {"kind": "interval", "interval_secs": 86400})
        self.assertIn(f">= {research_dedup.WATCH_RECHECK_INTERVAL_DAYS} days", schedule["prompt"])
        cases = json.loads(schedule["prompt"].rsplit(": ", 1)[1])
        today = date(2026, 12, 9)
        decisions = []
        for age, stored, observed in cases:
            line = f"- [WATCH] google/ax | last_tag: {stored}"
            if age is not None:
                line += f" | last_checked: {today - timedelta(days=age)}"
            self.write_watchlist(line=line)
            args = ("--today", today.isoformat())
            tag = f"google/ax={observed}"
            statuses, report = self.statuses(*args, "--observed-tag", tag)
            self.assertEqual(self.statuses(*args, "--observed-release", tag)[1], report)
            self.assertEqual(statuses[1], "duplicate")
            decisions.append("skip" if statuses[0] == "duplicate" else statuses[0])
        self.assertEqual(decisions, ["skip", "recheck", "recheck", "recheck"])

    def test_sibling_watchlist_is_found_and_applied(self):
        self.write_watchlist()
        statuses, payload = self.statuses("--today", "2026-12-10")
        self.assertEqual(statuses, ["duplicate", "duplicate"])
        self.assertEqual((payload["watch_entries_count"], payload["watch_rechecks"]), (1, 0))
        self.assertEqual(payload["decisions"][0]["watch"]["reason"], "watch_recently_checked")
        self.assertNotIn("watch", payload["decisions"][1])

        statuses, payload = self.statuses("--today", "2026-12-15")
        self.assertEqual(statuses, ["recheck", "duplicate"])
        self.assertEqual(payload["decisions"][0]["reason"], "watch_interval_elapsed")
        self.assertEqual(payload["watch_rechecks"], 1)
        self.assertEqual(payload["local_duplicates"], 1)

        statuses, payload = self.statuses("--today", "2026-12-10", "--observed-release", "google/ax=v1alpha2")
        self.assertEqual(statuses, ["recheck", "duplicate"])
        self.assertEqual(payload["decisions"][0]["reason"], "watch_new_release")

        statuses, _ = self.statuses("--today", "2026-12-10", "--observed-release", "google/ax=v1alpha1")
        self.assertEqual(statuses, ["duplicate", "duplicate"])

    def test_default_date_is_the_current_day(self):
        stale = (date.today() - timedelta(days=7)).isoformat()
        self.write_watchlist(line=f"- `[WATCH]` `google/ax` | last_checked: `{stale}` (`v1alpha1`)")
        self.assertEqual(self.statuses()[0], ["recheck", "duplicate"])
        fresh = date.today().isoformat()
        self.write_watchlist(line=f"- `[WATCH]` `google/ax` | last_checked: `{fresh}` (`v1alpha1`)")
        self.assertEqual(self.statuses()[0], ["duplicate", "duplicate"])

    def test_explicit_watchlist_and_watch_lines_inside_the_research_log(self):
        elsewhere = self.write_watchlist(name="watched.md", line="- `[WATCH]` `google/ax`")
        statuses, payload = self.statuses("--watchlist", str(elsewhere))
        self.assertEqual(statuses, ["recheck", "duplicate"])
        self.assertEqual(payload["decisions"][0]["reason"], "watch_last_checked_missing")

        elsewhere.unlink()
        self.log.write_text(RESEARCH_LOG + "\n## Watchlist\n" + WATCH_LINE + "\n", encoding="utf-8")
        statuses, payload = self.statuses("--today", "2026-12-20")
        self.assertEqual(statuses, ["recheck", "duplicate"])
        self.assertEqual(payload["prior_entries_count"], 2)

    def test_json_candidate_release_field_triggers_recheck(self):
        self.write_watchlist()
        self.candidates.write_text(
            json.dumps([{"heading": WATCHED, "action": WATCHED_ACTION, "tag": "v1"}]), encoding="utf-8"
        )
        statuses, payload = self.statuses("--today", "2026-12-09")
        self.assertEqual(statuses, ["recheck"])
        self.assertEqual(payload["decisions"][0]["watch"]["observed_release"], "v1")

    def test_text_report_names_rechecks_only_when_something_is_watched(self):
        plain = self.run_tool("--text")
        self.assertEqual(plain.returncode, 0, plain.stderr)
        self.assertNotIn("Watch", plain.stdout)
        self.assertNotIn("watch", plain.stdout)
        self.write_watchlist()
        res = self.run_tool("--text", "--today", "2026-12-16")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("| Watch re-checks: 1", res.stdout.splitlines()[0])
        self.assertIn(f"[0] RECHECK (watch_interval_elapsed): {WATCHED}", res.stdout)
        self.assertIn("-> watch google/ax: watch_interval_elapsed, last checked 2026-12-08 (8d ago)", res.stdout)
        self.assertIn(f"[1] DUPLICATE (exact_action): {PLAIN}", res.stdout)

    def test_bad_watch_arguments_fail_with_exit_code_two(self):
        self.write_watchlist()
        missing = self.run_tool("--watchlist", str(self.dir / "absent.md"))
        self.assertEqual(missing.returncode, 2)
        self.assertIn("watchlist not found", missing.stderr)
        for value in ("google/ax", "=v1", "google/ax="):
            with self.subTest(value=value):
                res = self.run_tool("--observed-release", value)
                self.assertEqual(res.returncode, 2)
                self.assertIn("--observed-release expects REPO=TAG", res.stderr)
        bad_date = self.run_tool("--today", "tomorrow")
        self.assertEqual(bad_date.returncode, 2)
        self.assertIn("--today", bad_date.stderr)

    def assert_input_error(self, res, message):
        self.assertEqual(res.returncode, 2, res.stderr)
        self.assertEqual(res.stdout, "")
        self.assertTrue(res.stderr.startswith("error: "), res.stderr)
        self.assertIn(message, res.stderr)
        self.assertNotIn("Traceback", res.stderr)
        self.assertEqual(len(res.stderr.splitlines()), 1, res.stderr)

    def test_observed_release_is_checked_even_when_the_watchlist_is_off(self):
        for value in ("google/ax", "=v1", "google/ax="):
            with self.subTest(value=value):
                res = self.run_tool("--no-watchlist", "--observed-release", value)
                self.assert_input_error(res, "--observed-release expects REPO=TAG")
        ok = self.run_tool("--no-watchlist", "--observed-release", "google/ax=v1alpha2")
        self.assertEqual(ok.returncode, 0, ok.stderr)

    def test_directory_or_undecodable_input_fails_with_exit_code_two(self):
        folder = self.dir / "folder"
        folder.mkdir()
        binary = self.dir / "binary.md"
        binary.write_bytes(b"- `[WATCH]` `google/ax` \xff\xfe\n")
        for flag, label in (("--watchlist", "watchlist"), ("--log", "research log"), ("--candidates", "candidates file")):
            with self.subTest(flag=flag):
                self.assert_input_error(self.run_tool(flag, str(folder)), f"{label} is not a file")
                self.assert_input_error(self.run_tool(flag, str(binary)), f"{label} is not valid UTF-8")
                self.assert_input_error(self.run_tool(flag, str(self.dir / "absent.md")), f"{label} not found")
        # The watchlist is not read at all when the rule is switched off.
        off = self.run_tool("--no-watchlist", "--watchlist", str(folder))
        self.assertEqual(off.returncode, 0, off.stderr)

    def test_sibling_watchlist_must_be_a_readable_file(self):
        sibling = self.dir / "link-triage-log.md"
        sibling.write_bytes(b"\xff\xfe")
        self.assert_input_error(self.run_tool(), "watchlist is not valid UTF-8")
        sibling.unlink()
        # A folder with the default name is not a watchlist, so there is nothing to watch.
        sibling.mkdir()
        statuses, payload = self.statuses()
        self.assertEqual(statuses, ["duplicate", "duplicate"])
        self.assertNotIn("watch_entries_count", payload)


if __name__ == "__main__":
    unittest.main()
