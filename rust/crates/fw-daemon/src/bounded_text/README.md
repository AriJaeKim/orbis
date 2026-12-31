# Bounded schedule input

The daemon recognizes the five exact name and prompt pairs in [tasks.json](tasks.json).
Only direct custom autopilot runs with the matching explicit provider and model can execute.
No task uses CLI, mesh, tools, automatic retrieval or history. A missing manager or pin fails closed.

## Input contract

An approved device-side producer supplies one read-only JSON object per schedule under
`<daemon-state>/bounded-text/<sha256(schedule_id)>.json`. Hash the UTF-8 ID to lowercase hex.
Use a private device-only directory and atomic writes. The producer owns de-identification,
source authorization and duplicate review against open work and local indexes. No schedule
definition, run artifact or shared folder should contain an excerpt. The adapter does not
scan repositories, read transcripts or create schedules.

```json
{
  "schedule_id": "sched-example",
  "task": "coach",
  "revision": 1,
  "source": "device_deidentified",
  "approved": true,
  "duplicate_checked": true,
  "evidence": "Synthetic rule and example for classification."
}
```

| Task | Provider and model | Source | Payload |
| --- | --- | --- | --- |
| canary, rag, quest | colab / qwen4-35b-abliterated-ud-iq2-xs | synthetic | Omit evidence. Positive revision selects a built-in fixture. |
| coach | qwen4 / qwen4-35b-a3b-colibri | device_deidentified | One de-identified rule and excerpt |
| sweep | qwen4 / qwen4-35b-a3b-colibri | orbis_snapshot or repo_snapshot | One approved evidence item |

Missing, withdrawn and previously scored cases skip. A private digest marker records each
scored input. Replacing a revision with identical evidence cannot cause a replay. The
synthetic retrieval trial pairs odd query generation with even ranking. Ranking uses a
frozen three-passage fixture with the relevant passage second in the baseline. Quest
metrics cover length, distinct lines and unchanged flags. Semantic contradictions and
reviewer-confirmed precision need human review. Model text is discarded.

## Runtime

The daemon embeds [managed.py](managed.py) and invokes isolated Python with the installed
warm managers from the user's Fleet Watch tools directory. The adapter uses authenticated
IPv4 loopback on port 8096 for Colibri and 8099 for the ready T4 profile. T4 ownership,
grant digest, budget, daily commitments and dispatch recommendation must be verifiable.
Colab lifecycle operations are unavailable. Only local Colibri can demand-start.

Each occurrence has 240 seconds, one completion, 256 output tokens and thinking disabled.
The single message is limited to 896 UTF-8 bytes including the exact instructions and
serialized record, leaving a 128-token template allowance for the pinned models.
A held or busy endpoint skips the occurrence. Two consecutive identical bounded failures
pause the schedule with `replan_required`. No manager call is made without a valid new case.

T4 requires absolute paths in `ORBIS_GRANT_PATH` and `ORBIS_GRANT_DIGEST_PATH`. Missing files or a mismatched SHA-256 digest block admission before manager access.
