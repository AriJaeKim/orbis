impl BotLoopGuard {
    pub(crate) fn reset_for(&mut self, target: &str) {
        self.pairs
            .retain(|(first, second), _| first != target && second != target);
    }

    pub(crate) fn prune(&mut self, now_ms: i64) {
        let cutoff_ms = now_ms.saturating_sub(BOT_LOOP_WINDOW_SECS * MILLIS_PER_SEC);
        self.pairs.retain(|_, pair| {
            pair.last.is_some_and(|(_, at_ms)| at_ms > cutoff_ms)
                || pair.hold_until_ms.is_some_and(|until_ms| until_ms > now_ms)
        });
    }

    pub(crate) fn trim_to(&mut self, max_pairs: usize) {
        while self.pairs.len() > max_pairs {
            let oldest = self
                .pairs
                .iter()
                .min_by_key(|(_, pair)| {
                    pair.hold_until_ms
                        .or_else(|| pair.last.map(|(_, at)| at))
                        .unwrap_or(i64::MIN)
                })
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else { break };
            self.pairs.remove(&key);
        }
    }

    fn pair_key(sender: &str, target: &str) -> (String, String) {
        if sender < target {
            (sender.into(), target.into())
        } else {
            (target.into(), sender.into())
        }
    }

    pub(crate) fn hold_until(&self, sender: &str, target: &str, now_ms: i64) -> Option<i64> {
        let pair = self.pairs.get(&Self::pair_key(sender, target))?;
        pair.hold_until_ms.filter(|&until_ms| now_ms < until_ms)
    }

    pub(crate) fn is_held(&self, sender: &str, target: &str, now_ms: i64) -> bool {
        self.hold_until(sender, target, now_ms).is_some()
    }

    pub(crate) fn admit(&mut self, sender: &str, target: &str, now_ms: i64) -> bool {
        let key = Self::pair_key(sender, target);
        let forward = sender < target;
        let pair = self.pairs.entry(key).or_default();
        if pair.hold_until_ms.is_some_and(|until_ms| now_ms < until_ms) {
            return false;
        }
        pair.hold_until_ms = None;
        let window_ms = BOT_LOOP_WINDOW_SECS * MILLIS_PER_SEC;
        let cutoff_ms = now_ms.saturating_sub(window_ms);
        while pair
            .exchanges_ms
            .front()
            .is_some_and(|&at_ms| at_ms <= cutoff_ms)
        {
            pair.exchanges_ms.pop_front();
        }
        if pair
            .last
            .is_some_and(|(last_forward, at_ms)| last_forward != forward && at_ms > cutoff_ms)
        {
            if pair.exchanges_ms.len() == MAX_BOT_EXCHANGES_IN_WINDOW {
                pair.hold_until_ms = pair
                    .exchanges_ms
                    .front()
                    .map(|at_ms| at_ms.saturating_add(window_ms));
                return false;
            }
            pair.exchanges_ms.push_back(now_ms);
        }
        pair.last = Some((forward, now_ms));
        true
    }

    fn active_holds(&self, now_ms: i64) -> Vec<BotLoopHold<'_>> {
        self.pairs
            .iter()
            .filter_map(|((first, second), pair)| {
                let until_ms = pair.hold_until_ms.filter(|&until_ms| until_ms > now_ms)?;
                Some(BotLoopHold {
                    first,
                    second,
                    reason: WakeHoldReason::BotLoop,
                    until_ms,
                })
            })
            .collect()
    }
}

#[derive(Serialize)]
struct BotLoopHold<'a> {
    first: &'a str,
    second: &'a str,
    reason: WakeHoldReason,
    until_ms: i64,
}

#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum WakeDeliveryFeedback {
    Failed {
        target: String,
        provider: String,
        http_status: Option<u16>,
        code: Option<String>,
    },
    Cleared {
        target: String,
        provider: String,
    },
}

fn auth_billing_failure(status: Option<u16>, code: Option<&str>) -> Option<DeliveryHoldReason> {
    match (status, code) {
        (Some(HTTP_SERVER_ERROR_START..=HTTP_SERVER_ERROR_END), _) => None,
        (Some(HTTP_PAYMENT_REQUIRED), _)
        | (_, Some("insufficient_quota" | "credit_balance_too_low")) => {
            Some(DeliveryHoldReason::Billing)
        }
        (Some(HTTP_UNAUTHORIZED | HTTP_FORBIDDEN), _) | (_, Some("invalid_api_key")) => {
            Some(DeliveryHoldReason::Authentication)
        }
        _ => None,
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Event {
    sequence: u64,
    recipients: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    human_originated: bool,
    #[serde(flatten)]
    wake: Wake,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Cursor {
    count: usize,
    anchor: Option<String>,
    recent: VecDeque<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct State {
    version: u32,
    sequence: u64,
    events: VecDeque<Event>,
    channels: BTreeMap<String, Cursor>,
    repos: BTreeMap<String, BTreeMap<u64, PrState>>,
    #[serde(skip)]
    bot_loops: BotLoopGuard,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            sequence: 0,
            events: VecDeque::new(),
            channels: BTreeMap::new(),
            repos: BTreeMap::new(),
            bot_loops: BotLoopGuard::default(),
        }
    }
}
