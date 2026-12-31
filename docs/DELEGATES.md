# Delegate results and recovery

## Ask for a structured result

`POST /v1/delegates` and the MCP tool `delegate_task` accept an optional `output_schema`. Orbis adds the schema to the prompt and checks the redacted reply against it.

A reply that does not match gets one repair attempt. The repair is read-only and only fixes the format. It uses the same slot and the time left on the original run. If it also fails, the parent gets the original reply and the delegate stays `completed`. A provider without a read-only mode gets no repair.

`GET /v1/delegates/{id}` then includes `structured_output`:

| Field | Meaning |
| --- | --- |
| `status` | `pending`, `correcting`, `valid`, `invalid`, `not_validated` (no reply to check) or `unknown` (state unreadable) |
| `schema_valid` | `true` or `false` once checked, otherwise `null` |
| `attempts` | 1, or 2 after a repair |
| `errors` | Up to 10 messages such as `$.items[0]: expected string`. They never repeat the rejected value. |
| `value` | The parsed result when it is valid |

Supported keywords are `type`, `properties`, `required`, `additionalProperties`, `items`, `enum`, `const`, `minItems`, `maxItems`, `minLength`, `maxLength`, `minimum`, `maximum`, `anyOf`, `oneOf`, `allOf`, `$defs` and local `$ref`. `title`, `description`, `default`, `examples` and `$schema` are ignored. Any other keyword returns HTTP 400 `output_schema_unsupported` with its path. The limit is 16 KiB and 32 levels.

A peer computer cannot check a schema yet. A request that names a peer returns HTTP 409 `peer_output_schema_unsupported`. Automatic placement keeps the delegate on this computer.

## Retry after a provider outage

This is part of `usage_limit_recovery`, which is off by default. It applies when a CLI reports HTTP 500, 502, 503, 504 or 529, or `overloaded_error`. A refused or reset connection does not count.

Orbis retries only when the failed attempt produced no assistant text and no tool output, and its captured output is complete. It waits 30 seconds, then 1, 2, 4, 8, 15 and 15 minutes. A thread gets up to seven retries in one hour. A delegate stops waiting after 15 minutes. A `Retry-After` value can make a wait longer, never shorter.

After two failures in a row on one provider route, automatic retries on that route take turns. Prompts you send and new delegates are never blocked by this.

While a thread or delegate waits, its `GET` response includes `provider_outage` with `state`, `attempts_used`, `max_attempts`, `next_attempt_at_ms` and `parked`. Numbers that could not be read are `null`. `parked: true` means there are no more automatic retries: they are used up, or the next one would come too late. The state survives a restart for threads. A delegate that was waiting does not resume after a restart.

## Space out similar launches

Several delegates that start together on one model all pay for the same uncached prompt prefix. Set **Gap Between Similar Launches** under the Engine settings, or `delegate_runner.prefix_stagger_ms` in `config.json`, to start them one after another. The default is 0, which is off, and the maximum is 30,000 ms. The saved setting wins over `config.json`.

A delayed delegate shows as `starting`, holds its slot and can be cancelled. Other models and your own prompts are not delayed. Automatic refill never waits, but it counts as a launch for the delegates that follow it.
