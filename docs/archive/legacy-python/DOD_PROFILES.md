# Definition-of-done profiles

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DOD_PROFILES.md)

Cite a profile in a brief, ticket, or handoff, for example "Done when `fw_pr` is complete at the final head."
Use `show` to paste the resolved checklist when the recipient needs the full steps. The tool reads and renders
checklists. The person completing the work records the evidence for each step.

| Profile | Use |
| --- | --- |
| `fw_pr` | Fleet Watch draft, exact-head Smoke and independent blind reviews, bound CORE receipt, and repository merge procedure |
| `fw_install` | Headless Fleet Watch install, rollback backup, and installed runtime checks |
| `blind_review` | Exact-head blind review, focused tests, and a verdict |
| `research_spec` | Read-only investigation and a findings or spec handoff to the designated reviewer |

## Commands

Run from the repo root, or substitute the path to `scripts/dod_profiles.py` in the installed usage-ledger skill.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DOD_PROFILES.md#L18)

- `list` prints the available profile names in sorted order, one per line.
- `show <profile>` prints one Markdown block with unchecked checklist items.
- `validate <config>` checks the given Fleet Watch config's profile block.
- `--config PATH` on `list` or `show` selects a config file. By default those commands read `config.json`
  in the directory containing `scripts/` and use the built-ins if that file is absent.
- `--json` on any subcommand writes one JSON value followed by a newline on success. `list` returns a
  sorted array of names, `show` returns an object with `name` and `checklist`, and `validate` returns an
  object with `ok: true` and the sorted `profiles` array.
- `-h` and `--help` show command usage at the top level or on a subcommand.

Exit status is 0 for success, 1 for an unreadable or invalid config or an unknown profile, and 2 for
incorrect command usage. Config and profile errors go to stderr and leave stdout empty, including in JSON mode.

## Config

Add a `dod_profiles` object to Fleet Watch's `config.json`. A built-in name replaces its whole
checklist. A new name adds a profile. Other built-ins remain available. An absent or empty
`dod_profiles` object uses all built-ins.

Keep existing configured profiles under their current names. To keep using a site-specific
checklist that an earlier version supplied, copy its checklist into your local `dod_profiles`
object under the name your briefs and handoffs use.

```json
{
  "dod_profiles": {
    "research_spec": {
      "checklist": ["Investigate read-only.", "Post findings and evidence to the collaboration channel."]
    },
    "release_notes": {
      "checklist": ["Summarize the user-visible changes.", "Include the covered version range."]
    }
  }
}
```

Profile names start with a lowercase ASCII letter and can also use digits, underscores, and hyphens.
Each profile object accepts exactly one key, `checklist`, whose value is a non-empty array of non-blank,
single-line strings. Items retain their order and surrounding whitespace is trimmed. Other Fleet Watch
settings can appear alongside `dod_profiles`.
