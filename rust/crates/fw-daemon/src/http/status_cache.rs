//! A heartbeat owns its sanitized bytes and at most one live variant. The live
//! fields can change independently of publication, even outside this process.
use super::*;
use arc_swap::ArcSwap;
use std::sync::OnceLock;

pub(super) fn add_live_fields(
    value: &mut Value,
    estop_store: resource::EstopStore<'_>,
    tls_group: &str,
    toggles: Option<&ToggleStore>,
    web_host: Option<&WebHostConfig>,
) {
    if let Some(active) = estop_store.active() {
        value["estop"] = json!({"active": active});
    }
    value["tls_group"] = json!(tls_group);
    if let Some(store) = toggles
        && let Ok(state) = store.load()
    {
        value["toggles"] = json!({
            "prefer_local_colab_mesh_delegates": state.prefer_local_colab_mesh_delegates,
        });
    }
    if let Some(slots) = web_host
        .and_then(|cfg| cfg.prompt_executor.as_deref())
        .and_then(PromptExecutor::provider_slot_snapshot)
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert(
            "provider_slots".to_owned(),
            serde_json::to_value(slots).expect("serializable provider_slots"),
        );
    }
}

pub(super) struct Published {
    status: Vec<u8>,
    current: ArcSwap<Variant>,
    rebuild: Mutex<()>,
}

struct Variant {
    envelope: Envelope,
    identity: Wire,
    gzip: OnceLock<Option<Wire>>,
    zstd: OnceLock<Option<Wire>>,
}

struct Wire {
    body: Arc<[u8]>,
    tag: String,
}

impl Wire {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            tag: etag(&bytes),
            body: bytes.into(),
        }
    }
}

// Keep the same serde_json map order and escaping as the uncached route.
// Comparing the serialized fields also distinguishes 0.0 from -0.0.
#[derive(PartialEq)]
struct Envelope {
    before: Vec<u8>,
    after: Vec<u8>,
}

impl Envelope {
    fn new(value: Value) -> Self {
        let mut before = vec![b'{'];
        let mut after = Vec::new();
        let mut out = &mut before;
        for (i, (key, field)) in value.as_object().unwrap().iter().enumerate() {
            if i != 0 {
                out.push(b',');
            }
            serde_json::to_writer(&mut *out, key).unwrap();
            out.push(b':');
            if key == "status" {
                out = &mut after;
            } else {
                serde_json::to_writer(&mut *out, field).unwrap();
            }
        }
        after.push(b'}');
        Self { before, after }
    }

    fn encode(self, status: &[u8]) -> Variant {
        let bytes = [self.before.as_slice(), status, &self.after].concat();
        Variant {
            envelope: self,
            identity: Wire::new(bytes),
            gzip: OnceLock::new(),
            zstd: OnceLock::new(),
        }
    }
}

fn fields(environment: RuntimeEnvironment) -> Value {
    json!({"schema_version": SCHEMA_VERSION, "environment": environment.as_str(), "status": null})
}

impl LoopbackServer {
    pub(super) fn status_fields(&self, estop: resource::EstopStore<'_>, tls_group: &str) -> Value {
        let mut value = fields(self.environment);
        add_live_fields(
            &mut value,
            estop,
            tls_group,
            self.toggles.as_ref(),
            Some(&self.web_host),
        );
        value
    }
}

impl Published {
    pub(super) fn new(status: &Value, value: Value) -> Self {
        let status = serde_json::to_vec(&sanitize(status)).unwrap();
        let current = ArcSwap::from_pointee(Envelope::new(value).encode(&status));
        Self { status, current, rebuild: Mutex::new(()) }
    }

    fn select(&self, fields: Value) -> Arc<Variant> {
        let envelope = Envelope::new(fields);
        let current = self.current.load_full();
        if current.envelope == envelope {
            return current;
        }
        // Coalesce simultaneous misses so readers also share the compression slots.
        let _rebuild = self.rebuild.lock().unwrap();
        let current = self.current.load_full();
        if current.envelope == envelope {
            return current;
        }
        let next = Arc::new(envelope.encode(&self.status));
        self.current.store(next.clone());
        next
    }

    pub(super) fn response(&self, head: &Head, fields: Value) -> WireResponse {
        use compression::Coding;
        let variant = self.select(fields);
        let raw = &variant.identity;
        let encoded = compression::negotiate(head.accept_encoding.as_deref(), raw.body.len())
            .and_then(|coding| {
                let slot = match coding {
                    Coding::Gzip => &variant.gzip,
                    Coding::Zstd => &variant.zstd,
                };
                slot.get_or_init(|| coding.compress(&raw.body).ok().map(Wire::new))
                    .as_ref()
                    .map(|wire| (wire, Some(coding.name())))
            });
        let (wire, coding) = encoded.unwrap_or((raw, None));
        tagged_shared(head, &wire.body, coding, &wire.tag, "no-cache")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_matches_uncached_json_and_reuses_each_coding() {
        let status = json!({"data":"x".repeat(4096),"nested":{"api_key":"hidden","meter":12}});
        let snap = Snapshot {
            status: &status.clone().into(),
            providers: &Value::Null,
        };
        let env = RuntimeEnvironment::Production;
        let cache = Published::new(&status, fields(env));
        let mut live = fields(env);
        live["estop"] = json!({"active":false});
        live["tls_group"] = json!("X25519");
        live["toggles"] = json!({"prefer_local_colab_mesh_delegates":true});
        for slots in [json!([{"used":1}]), json!([{"used":2}])] {
            live["provider_slots"] = slots;
            let (mut expected, policy) =
                representation_for(Resource::Status, None, &snap, env, Utc::now());
            for key in ["estop", "tls_group", "toggles", "provider_slots"] {
                expected[key] = live[key].clone();
            }
            for coding in ["identity", "gzip", "zstd"] {
                let raw = format!(
                    "GET /v1/status HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {coding}\r\n\r\n"
                );
                let head = parse_head(raw.as_bytes()).unwrap();
                let uncached = tagged_json(&head, serde_json::to_vec(&expected).unwrap(), policy);
                let WireResponse::Shared { headers, body } = cache.response(&head, live.clone()) else {
                    panic!("expected a shared 200");
                };
                assert_eq!(headers.headers, uncached.headers);
                assert_eq!(&*body, uncached.body);
                assert_eq!(body.as_ptr(), cache.response(&head, live.clone()).body().as_ptr());
            }
        }
    }
}
