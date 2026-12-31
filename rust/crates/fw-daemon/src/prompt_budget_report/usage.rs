//! Size-only telemetry for the last completed interactive CLI turn. No
//! transcripts, tool names, arguments or environment values are retained.
use crate::threads::ThreadRecord;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Copy, Default)]
struct Usage {
    sources: [Option<u64>; 4],
    read: Option<u64>,
    write: Option<u64>,
}

impl Usage {
    fn from_counters(counters: &Value) -> Self {
        let count = |key: &str| counters.get(key).and_then(Value::as_u64);
        Self {
            sources: ["tools_bytes", "skills_bytes", "rag_bytes", "hooks_bytes"].map(count),
            read: count("cache_read_input_tokens")
                .or_else(|| count("cached_input_tokens"))
                .or_else(|| count("cache_read_tokens")),
            write: count("cache_creation_input_tokens").or_else(|| count("cache_write_tokens")),
        }
    }

    fn json(self) -> Value {
        let [tools, skills, rag, hooks] = self.sources;
        let total = self
            .read
            .zip(self.write)
            .and_then(|(read, write)| read.checked_add(write))
            .filter(|&n| n > 0);
        let share = |tokens: Option<u64>| tokens.zip(total).map(|(n, d)| n as f64 / d as f64);
        json!({
            "tools_bytes": tools, "skills_bytes": skills, "rag_bytes": rag, "hooks_bytes": hooks,
            "cache_read_tokens": self.read, "cache_write_tokens": self.write,
            "cache_read_share": share(self.read), "cache_write_share": share(self.write),
        })
    }
}

struct Entry {
    dir: PathBuf,
    thread: String,
    provider: String,
    usage: Usage,
}

static RECENT: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

pub(crate) fn record_cli(
    dir: &Path,
    thread: &str,
    provider: &str,
    counters: &Value,
    rag: Option<usize>,
) {
    let mut usage = Usage::from_counters(counters);
    if let Some(bytes) = rag {
        usage.sources[2] = Some(bytes as u64);
    }
    let mut recent = RECENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    recent.retain(|e| e.dir != dir || e.thread != thread);
    if recent.len() >= crate::web_host_routes::MAX_PROMPT_TRACE_PROMPTS {
        recent.pop_front();
    }
    recent.push_back(Entry {
        dir: dir.into(),
        thread: thread.into(),
        provider: provider.into(),
        usage,
    });
}

pub(super) fn report(dir: Option<&Path>, thread: Option<&ThreadRecord>) -> Value {
    let observed = dir.zip(thread).and_then(|(dir, thread)| {
        let recent = RECENT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recent
            .iter()
            .find(|e| e.dir == dir && e.thread == thread.id && e.provider == thread.provider)
            .map(|e| e.usage)
    });
    // A recorded harness can supply the same numeric counters on its assistant receipt.
    let saved = || {
        let message = thread?
            .post_clear_messages()
            .0
            .iter()
            .rev()
            .find(|m| m.role == "assistant")?;
        Some(Usage::from_counters(
            message.metadata.as_ref()?.get("usage")?,
        ))
    };
    observed.or_else(saved).unwrap_or_default().json()
}
