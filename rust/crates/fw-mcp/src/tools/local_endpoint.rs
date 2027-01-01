//! Single-entry cache for the stdio server's active daemon.
#![forbid(unsafe_code)]

use super::rag_search::{
    checked_response, exchange_json, read_local_api, DaemonError, Exchange, LocalApiEndpoint, DAEMON_DIR, LOCAL_API_FILE,
};
use crate::sources::{cache_stamp, resolve_skill_root};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

struct Cached {
    root: PathBuf,
    stamp: (SystemTime, u64, u64, u64),
    endpoint: LocalApiEndpoint,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

fn lookup(root: &Path, force: bool) -> Result<LocalApiEndpoint, &'static str> {
    let path = root.join(DAEMON_DIR).join(LOCAL_API_FILE);
    let before = cache_stamp(&path, root);
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.as_ref().filter(|entry| entry.root == root) {
            if !force && Some(entry.stamp) == before {
                return Ok(entry.endpoint.clone());
            }
            *cache = None;
        }
    }
    let endpoint = read_local_api(root)?;
    if let Some(stamp) = before.filter(|_| cache_stamp(&path, root) == before) {
        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Cached {
            root: root.to_owned(),
            stamp,
            endpoint: endpoint.clone(),
        });
    }
    Ok(endpoint)
}

pub(super) struct Endpoint {
    pub(super) current: LocalApiEndpoint,
    root: Option<PathBuf>,
}

impl Endpoint {
    pub(super) fn load(skill_dir: &Path) -> Result<Self, &'static str> {
        let root = resolve_skill_root(skill_dir).ok_or("local_api_unsafe_path")?;
        Ok(Self {
            current: lookup(&root, false)?,
            root: Some(root),
        })
    }

    pub(super) fn fixed(current: LocalApiEndpoint) -> Self {
        Self {
            current,
            root: None,
        }
    }

    pub(super) fn request(
        &self,
        method: &str,
        route: &str,
        body: &str,
        deadline: Instant,
        max_bytes: usize,
    ) -> Result<Value, DaemonError> {
        checked_response(self.exchange(method, route, body, deadline, max_bytes)?)
    }

    pub(super) fn exchange(
        &self,
        method: &str,
        route: &str,
        body: &str,
        deadline: Instant,
        max_bytes: usize,
    ) -> Result<Exchange, DaemonError> {
        let send =
            |ep: &LocalApiEndpoint| exchange_json(ep, method, route, body, deadline, max_bytes);
        let result = send(&self.current);
        // Only connection failures before writing and explicit 401s can be replayed.
        // In particular a timeout on a POST may have committed a side effect.
        if matches!(
            result,
            Ok((401, _)) | Err(DaemonError::Unreachable)
        ) && Instant::now() < deadline
        {
            if let Some(root) = &self.root {
                if let Ok(fresh) = lookup(root, true) {
                    let retry = send(&fresh);
                    // A failed reconnect must not erase an explicit rejection.
                    if matches!(result, Ok((401, _)))
                        && retry == Err(DaemonError::Unreachable)
                    {
                        return result;
                    }
                    return retry;
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn rotation_reloads_once_on_401_or_connect_failure_only() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("fw-ep-{}-{port}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join(DAEMON_DIR)).unwrap();
        let file = dir.join(DAEMON_DIR).join(LOCAL_API_FILE);
        let publish = |port, token: &str| {
            fs::write(
                &file,
                json!({"http_port": port, "token": token.repeat(48)}).to_string(),
            )
            .unwrap();
        };
        let unused = TcpListener::bind("127.0.0.1:0").unwrap();
        publish(unused.local_addr().unwrap().port(), "a");
        let disconnected = Endpoint::load(&dir).unwrap();
        drop(unused);
        publish(port, "a");
        let stale = Endpoint::load(&dir).unwrap();
        assert_eq!(stale.current.addr.port(), port);
        let stamp = fs::metadata(&file).unwrap().modified().unwrap();
        publish(port, "b");
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(stamp)
            .unwrap();

        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let stop = Instant::now() + Duration::from_secs(10);
            for (status, token) in [
                (401, "a"),
                (200, "b"),
                (200, "b"),
                (403, "b"),
                (401, "b"),
                (401, "b"),
            ] {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < stop =>
                        {
                            std::thread::sleep(Duration::from_millis(1))
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                // Windows can inherit nonblocking mode from the listener.
                // Read headers with the timeout even when accept beats the first write.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let expected = format!("Authorization: Bearer {}", token.repeat(48));
                // Read every header before replying.
                let matches = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .filter(|s| *s == expected)
                    .count();
                assert_eq!(matches, 1);
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 2\r\n\r\n{{}}"
                )
                .unwrap();
            }
        });
        let get = |client: &Endpoint| {
            client.request(
                "GET",
                "/test",
                "",
                Instant::now() + Duration::from_secs(3),
                256,
            )
        };
        assert_eq!(get(&stale), Ok(json!({})));
        assert_eq!(get(&disconnected), Ok(json!({})));
        let current = Endpoint::load(&dir).unwrap();
        assert_eq!(get(&current), Err(DaemonError::AuthRejected));
        assert_eq!(get(&current), Err(DaemonError::Unauthorized));
        server.join().unwrap();
        fs::write(&file, "{}").unwrap();
        assert!(Endpoint::load(&dir).is_err());
        fs::remove_file(file).unwrap();
        assert!(Endpoint::load(&dir).is_err());
        fs::remove_dir(dir.join(DAEMON_DIR)).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
