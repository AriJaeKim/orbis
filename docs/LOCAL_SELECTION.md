# Local choice rule

The interim rule selects the first user-approved model/effort pair that also
appears in the supplied supported list for each agent. The rule is local and
deterministic; the agents do not negotiate. It explains this and routes the
result to Advanced for review rather than starting work.

Approval lists and supported lists are supplied by the caller. Their presence
is not authentication, account entitlement or proof that a model is available.
No production source for those lists or account-wide bounded usage evidence is
configured here. The existing usage guard therefore leaves Simplified
unavailable without such evidence. Missing, stale, unbounded or unsafe usage
prevents even the local rule from being called. No provider call is made by
the rule. This initial seam does not complete live selection or configure
credentials, agents or automatic calls.
