# Local Fable token comparison

The ledger's local transcript report shows an **illustrative API-price proxy**
for the exact model ID
`claude-fable-5-1`. Neither figure is an account-wide total, a bill, a plan
usage percentage, an allowance, or a pacing signal. The watcher and its existing
weighting and pacing behavior do not consume the proxy.

The proxy expresses Fable 5.1's published API token prices in units of the
Opus 5.5 input-token price, using the [provider's pricing table](https://platform.claude.com/docs/en/about-claude/pricing):
input 2.5, output 12.5, and cache read 0.0625. Cache writes range from 3.125
to 5 units per token because the local transcript's aggregate write count does
not identify five-minute versus one-hour writes. This is an illustration based
on the published standard API prices, not a claim about the user's billing,
discounts, service plan or quota consumption. Prices can change.

For a meaningful same-basis comparison, the same token mix is also valued at
Opus 5.5 API prices (input 1, output 5, cache read 0.05, cache writes 1.25–2),
and the displayed Fable/Opus ratio uses matching cache-write duration endpoints.
Zero tokens make the ratio unknown. The legacy ledger weighting is shown on a
separate line: it uses a different cache-read basis and must not be divided into
the price proxy to infer a model price ratio.

The local token scan is separate from the legacy scan and may omit account
activity. If any token class is missing or uncertain, or the model is another
Fable ID, the comparison is unknown rather than borrowing these rates. The
separate Fable weekly cap remains unknown. The [provider's plan documentation](https://support.claude.com/en/articles/15424964-claude-fable-models-on-your-plan)
describes plan-dependent limits; API pricing does not establish a conversion
to those limits.
