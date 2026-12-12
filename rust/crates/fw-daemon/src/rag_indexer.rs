//! Incremental source inventory for the repositories registered in symbols.sqlite3.
use crate::{
    dynamic_rag::{RagPolicyStore, truncate_utf8_bytes},
    file_policy,
    http::{Head, Response, error, json_response},
    live_routes::LiveServices,
    personal_rag, storage,
};
use fw_core::{redact::scrub_for_export, secrets::redact_string};
use rusqlite::{Transaction, params};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_BYTES: usize = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_SYMBOLS: usize = 500_000;

#[derive(Default, Clone, Serialize)]
struct Progress {
    files_scanned: usize,
    files_updated: usize,
    files_skipped_unchanged: usize,
    files_pruned: usize,
    symbols_indexed: usize,
    languages: BTreeSet<&'static str>,
}

#[derive(Default)]
pub(crate) struct SyncJob(Mutex<Job>);
#[derive(Default)]
struct Job {
    id: u64,
    running: bool,
    error: Option<&'static str>,
    progress: Progress,
}

pub(crate) fn respond(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy: Option<&RagPolicyStore>,
) -> Response {
    let Some(live) = live else {
        return error(503, "rag_unavailable");
    };
    if head.query.is_some()
        || (!head.body.is_empty() && serde_json::from_slice(head.body).ok() != Some(json!({})))
    {
        return error(400, "invalid_request");
    }
    let mut job = live.sync.0.lock().unwrap_or_else(|e| e.into_inner());
    if head.method == "POST" && !job.running {
        let Some(path) = live
            .rag
            .as_ref()
            .and_then(|r| r.symbol_rebuild_path())
            .map(Path::to_owned)
        else {
            return error(503, "symbol_index_unavailable");
        };
        let Some(store) = policy.cloned() else {
            return error(503, "policy_unavailable");
        };
        let state = Arc::clone(&live.sync);
        let worker = std::thread::Builder::new()
            .name("rag-sync".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| sync(&path, &store, &state))
                    .unwrap_or(Err("worker_failed"));
                let mut job = state.0.lock().unwrap_or_else(|e| e.into_inner());
                job.running = false;
                match result {
                    Ok(progress) => job.progress = progress,
                    Err(err) => {
                        job.error = Some(err);
                        job.progress = Progress::default();
                    }
                }
            });
        if worker.is_err() {
            return error(503, "worker_unavailable");
        }
        *job = Job {
            id: job.id + 1,
            running: true,
            ..Job::default()
        };
    }
    let state = if job.running {
        "running"
    } else if job.error.is_some() {
        "failed"
    } else if job.id == 0 {
        "idle"
    } else {
        "complete"
    };
    let mut out = json!(job.progress);
    out["id"] = json!(job.id);
    out["state"] = json!(state);
    out["error"] = json!(job.error);
    json_response(200, &out)
}

fn language(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "rs" => "rust",
            "ts" | "tsx" => "typescript",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "kt" => "kotlin",
            "java" => "java",
            "py" => "python",
            "md" => "markdown",
            _ => return None,
        },
    )
}

#[derive(Debug)]
struct Symbol {
    name: String,
    kind: &'static str,
    signature: String,
    start: usize,
    end: usize,
}

fn clean(s: &str) -> String {
    let scrubbed = redact_string(&scrub_for_export(s, None));
    truncate_utf8_bytes(scrubbed.trim(), 512).to_owned()
}

fn ident(s: &str) -> Option<&str> {
    let name = s
        .trim_start()
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'))
        .next()?;
    (!name.is_empty() && !name.starts_with(|c: char| c.is_numeric())).then_some(name)
}

fn declaration<'a>(line: &'a str, lang: &str) -> Option<(&'static str, &'a str)> {
    let mut tail = line;
    if lang == "rust"
        && let Some(generic) = line.strip_prefix("impl<")
    {
        let (_, ty) = generic.split_once('>')?;
        return Some((
            "impl",
            ident(ty.rsplit_once(" for ").map_or(ty, |(_, ty)| ty))?,
        ));
    }
    let mut public = false;
    let mut exported = false;
    while let Some((word, rest)) = tail.split_once(char::is_whitespace) {
        let rest = rest.trim_start();
        let kind = match (lang, word) {
            ("rust", "fn") => "fn",
            ("rust", "struct") => "struct",
            ("rust", "enum") => "enum",
            ("rust", "trait") => "trait",
            ("rust", "mod") => "mod",
            ("rust", "const") if !rest.starts_with("fn ") => "const",
            ("rust", "impl") => {
                return Some((
                    "impl",
                    ident(rest.rsplit_once(" for ").map_or(rest, |(_, ty)| ty))?,
                ));
            }
            ("python", "def") => "def",
            ("javascript" | "typescript", "function") => "function",
            ("typescript" | "javascript", "const") if exported => "const",
            ("typescript" | "javascript", "type") => "type",
            ("typescript" | "javascript" | "kotlin" | "java", "interface") => "interface",
            ("typescript" | "javascript" | "kotlin" | "java" | "python", "class") => "class",
            ("kotlin", "object") => "object",
            ("kotlin", "fun") => "fun",
            (
                _,
                "export" | "default" | "declare" | "async" | "abstract" | "public" | "private"
                | "protected" | "static" | "final" | "open" | "override" | "internal" | "suspend"
                | "inline" | "data" | "sealed" | "pub" | "pub(crate)" | "pub(super)" | "unsafe"
                | "extern" | "const" | "synchronized",
            ) => {
                public |= word == "public";
                exported |= word == "export";
                tail = rest;
                continue;
            }
            _ => break,
        };
        return Some((kind, ident(rest.trim_start_matches('*'))?));
    }
    if public && lang == "java" {
        let prefix = tail.split_once('(')?.0;
        if !prefix.contains('=') {
            return Some(("method", ident(prefix.split_whitespace().last()?)?));
        }
    }
    None
}

// Blank quoted values and comments before recognizing declarations or counting braces.
#[derive(Default)]
struct Lexer {
    block: bool,
    quote: Option<char>,
    triple: bool,
}
impl Lexer {
    fn code(&mut self, line: &str, lang: &str) -> String {
        let mut result = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            let rest = chars.as_str();
            if self.block {
                if c == '*' && rest.starts_with('/') {
                    chars.next();
                    self.block = false;
                }
            } else if let Some(q) = self.quote {
                if c == '\\' {
                    chars.next();
                } else if c == q && (!self.triple || rest.chars().take(2).eq([q, q])) {
                    if self.triple {
                        chars.next();
                        chars.next();
                    }
                    self.quote = None;
                    self.triple = false;
                }
            } else if (lang == "python" && c == '#')
                || (lang != "python" && c == '/' && rest.starts_with('/'))
            {
                break;
            } else if lang != "python" && c == '/' && rest.starts_with('*') {
                self.block = true;
                chars.next();
                result.push(' ');
            } else if matches!(c, '"' | '`' | '\'')
                && !(lang == "rust" && c == '\'' && rest.chars().nth(1) != Some('\''))
            {
                self.quote = Some(c);
                self.triple = rest.chars().take(2).eq([c, c]);
                if self.triple {
                    chars.next();
                    chars.next();
                }
                result.push(' ');
            } else {
                result.push(c);
            }
        }
        if !self.triple && self.quote != Some('`') {
            self.quote = None;
        }
        result
    }
}

fn extract(text: &str, lang: &str, limit: usize) -> rusqlite::Result<Vec<Symbol>> {
    let mut out: Vec<Symbol> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut lexer = Lexer::default();
    let mut fence = None;
    let mut last = 0;
    for (i, raw) in text.lines().enumerate() {
        last = i + 1;
        let md = lang == "markdown";
        let py = lang == "python";
        let code = if md {
            raw.to_owned()
        } else {
            lexer.code(raw, lang)
        };
        let line = code.trim();
        if line.len() > 8192 {
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let indent = code.len() - code.trim_start().len();
        let (level, decl) = if md {
            if line.starts_with("```") || line.starts_with("~~~") {
                if fence == Some(line.as_bytes()[0]) {
                    fence = None;
                } else if fence.is_none() {
                    fence = Some(line.as_bytes()[0]);
                }
                continue;
            }
            if fence.is_some() {
                continue;
            }
            let Some((hash, title)) = line.split_once(char::is_whitespace) else {
                continue;
            };
            if !matches!(hash, "#" | "##" | "###") {
                continue;
            }
            (hash.len(), Some(("heading", title.trim())))
        } else {
            (indent, declaration(line, lang))
        };
        if md || py {
            while stack.last().is_some_and(|&(n, _)| level <= n) {
                let (_, id) = stack.pop().unwrap();
                out[id].end = i;
            }
        }
        if let Some((kind, name)) = decl
            && !name.is_empty()
        {
            if out.len() >= limit {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let signature = if md {
                line
            } else {
                line.split(['{', ';', '=']).next().unwrap_or(line)
            };
            if md || py {
                stack.push((level, out.len()));
            } else if line.contains('{')
                || (!line.contains([';', '=']) && !matches!(kind, "const" | "type"))
            {
                stack.push((depth, out.len()));
            }
            out.push(Symbol {
                name: clean(name),
                kind,
                signature: clean(signature),
                start: last,
                end: last,
            });
        }
        if !md && !py {
            for c in line.chars() {
                if c == '{' {
                    depth += 1;
                }
                if c == '}' {
                    depth = depth.saturating_sub(1);
                    while stack.last().is_some_and(|&(n, _)| depth <= n) {
                        let (_, id) = stack.pop().unwrap();
                        out[id].end = last;
                    }
                }
            }
        }
    }
    if matches!(lang, "python" | "markdown") {
        for (_, id) in stack {
            out[id].end = last;
        }
    }
    Ok(out)
}

fn sync(path: &Path, store: &RagPolicyStore, state: &SyncJob) -> Result<Progress, &'static str> {
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let policy = store.load().map_err(|_| "policy_unavailable")?;
    let excluded =
        personal_rag::exclusion_keys(&policy.excluded_paths).map_err(|_| "policy_unavailable")?;
    let visibility =
        file_policy::load(Some(store.state_dir())).map_err(|_| "file_policy_blocked")?;
    let mut progress = Progress::default();
    let mut entries = 0;
    let mut bytes = 0;
    crate::rag_rebuild::write_index(path, deadline, "sync_timeout", |tx| {
        let repos = tx
            .prepare("SELECT name,root FROM repos LIMIT 65")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if repos.is_empty() || repos.len() > 64 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let edges: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='edges')",
            [],
            |r| r.get(0),
        )?;
        if edges {
            tx.execute_batch("CREATE INDEX IF NOT EXISTS edges_source ON edges(repo,caller_file)")?;
        }
        let mut insert_file = tx.prepare(
            "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) VALUES(?,?,?,?,?,?,?)",
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words)
             VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?3)"
        )?;
        let mut project = tx.prepare(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path)
             SELECT id,name_words,signature,doc_summary,file FROM symbols WHERE repo=? AND file=?",
        )?;
        for (repo, root) in repos {
            if !personal_rag::valid_path(&root) {
                return Err(rusqlite::Error::InvalidPath(root.into()));
            }
            let root = Path::new(&root);
            let mut old = tx
                .prepare("SELECT file,sha FROM files WHERE repo=? LIMIT 100001")?
                .query_map([&repo], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            if old.len() > MAX_ENTRIES {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let allowed = |p: &Path| {
                !personal_rag::blocked(p, &excluded)
                    && !p.components().any(|c| {
                        matches!(
                            c.as_os_str()
                                .to_string_lossy()
                                .to_ascii_lowercase()
                                .as_str(),
                            "venvs" | ".venvs" | "backups"
                        )
                    })
                    && file_policy::visible_path(p, &visibility)
            };
            let mut dirs = Vec::new();
            if allowed(root) {
                dirs.push(root.to_owned());
            }
            while let Some(dir) = dirs.pop() {
                storage::verify_dir_no_reparse(&dir).map_err(io_error)?;
                for entry in fs::read_dir(&dir).map_err(io_error)? {
                    entries += 1;
                    if entries > MAX_ENTRIES || Instant::now() >= deadline {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    let path = entry.map_err(io_error)?.path();
                    if !allowed(&path) {
                        continue;
                    }
                    let meta = fs::symlink_metadata(&path).map_err(io_error)?;
                    if storage::is_reparse_or_symlink(&meta) {
                        continue;
                    }
                    if meta.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let Some(lang) = language(&path) else {
                        continue;
                    };
                    if !meta.is_file() || meta.len() > MAX_FILE as u64 {
                        continue;
                    }
                    let file = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    let data = storage::read(&path, MAX_FILE).map_err(io_error)?;
                    bytes += data.len();
                    if bytes > MAX_BYTES {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    progress.files_scanned += 1;
                    progress.languages.insert(lang);
                    state.0.lock().unwrap_or_else(|e| e.into_inner()).progress = progress.clone();
                    let hash = format!("blake3:{}", blake3::hash(&data).to_hex());
                    if old.get(&file) == Some(&hash) {
                        old.remove(&file);
                        progress.files_skipped_unchanged += 1;
                        continue;
                    }
                    let Ok(text) = std::str::from_utf8(&data) else {
                        continue;
                    };
                    if text.contains('\0') {
                        continue;
                    }
                    if old.remove(&file).is_some() {
                        remove(tx, &repo, &file, edges)?;
                    }
                    let symbols = extract(text, lang, MAX_SYMBOLS - progress.symbols_indexed)?;
                    let test = file.split('/').any(|part| {
                        matches!(part, "test" | "tests")
                            || part.starts_with("test_")
                            || part.contains(".test.")
                            || part.ends_with("_test.py")
                    });
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos() as i64);
                    insert_file.execute(params![
                        repo,
                        file,
                        lang,
                        hash,
                        modified,
                        data.len() as i64,
                        test
                    ])?;
                    progress.files_updated += 1;
                    progress.symbols_indexed += symbols.len();
                    for sym in symbols {
                        insert.execute(params![
                            repo,
                            file,
                            sym.name,
                            sym.kind,
                            sym.start as i64,
                            sym.end as i64,
                            sym.signature,
                            sym.name.starts_with('_'),
                            test,
                            hash
                        ])?;
                    }
                    project.execute(params![repo, file])?;
                }
            }
            // Only prune after successfully enumerating this entire repository.
            for file in old.keys() {
                if language(Path::new(file)).is_some() {
                    remove(tx, &repo, file, edges)?;
                    progress.files_pruned += 1;
                }
            }
        }
        let current = store.load().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let rules = file_policy::load(Some(store.state_dir())).map_err(io_error)?;
        if current.excluded_paths != policy.excluded_paths || json!(rules) != json!(visibility) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(progress)
    })
}

fn io_error(err: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(err))
}

fn remove(tx: &Transaction<'_>, repo: &str, file: &str, edges: bool) -> rusqlite::Result<()> {
    for sql in [
        "DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE repo=? AND file=?)",
        "DELETE FROM symbols WHERE repo=? AND file=?",
        "DELETE FROM files WHERE repo=? AND file=?",
    ] {
        tx.prepare(sql)?.execute([repo, file])?;
    }
    if edges {
        tx.prepare("DELETE FROM edges WHERE repo=? AND caller_file=?")?
            .execute([repo, file])?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) struct Fixture(pub std::path::PathBuf);

#[cfg(test)]
impl Fixture {
    pub(crate) fn new() -> Self {
        // Windows temp lives under AppData, deliberately outside the scan boundary.
        let fixture = Fixture(
            std::env::current_dir()
                .unwrap()
                .join(format!(".sync-test-{}", storage::nonce().unwrap())),
        );
        fs::create_dir(&fixture.0).unwrap();
        fixture
    }
}

#[cfg(test)]
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_supported_declarations_without_bodies_or_comment_examples() {
        for (ext, src, names) in [
            (
                "rs",
                "/*\nfn hidden() {}\n*/\npub(crate) async fn run() {\n let s = \"}\";\n}\nstruct S;\nenum E {}\ntrait T {}\nimpl T for S {}\nmod m;\nconst N: usize = 2;",
                "run S E T S m N",
            ),
            (
                "ts",
                "export interface User {}\nexport type Id = string;\nexport const get = () => 1;",
                "User Id get",
            ),
            ("tsx", "export default function Page() {}", "Page"),
            (
                "js",
                "export async function load() {}\nclass Model {}",
                "load Model",
            ),
            ("mjs", "export const size = 3;", "size"),
            ("jsx", "function View() {}", "View"),
            ("cjs", "class Service {}", "Service"),
            (
                "kt",
                "data class Card(val id: Int)\ninterface Store {}\nobject Api {\n suspend fun fetch() {}\n}",
                "Card Store Api fetch",
            ),
            (
                "java",
                "public class App {\n public static void run() {}\n}\npublic interface Service {}",
                "App run Service",
            ),
            (
                "py",
                "class Box:\n    async def read(self):\n        pass\ndef start(): pass",
                "Box read start",
            ),
            (
                "md",
                "# Title\n## First step\n### Part\n```md\n# example\n```\n#### deeper",
                "Title First step Part",
            ),
        ] {
            let lang = language(Path::new(&format!("source.{ext}"))).unwrap();
            let found = extract(src, lang, 100).unwrap();
            assert_eq!(
                found
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                names,
                "{ext}"
            );
            assert!(found.iter().all(|s| s.start <= s.end));
            match ext {
                "rs" => assert_eq!((found[0].start, found[0].end, found[0].kind), (4, 6, "fn")),
                "py" => assert_eq!((found[0].end, found[1].end), (3, 3)),
                "md" => assert_eq!(found[1].end, 7),
                _ => {}
            }
        }
    }

    #[test]
    fn incremental_sync_preserves_unchanged_rows_and_prunes_fts() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let state = storage::tests::temp_root("sync-index");
        let store = RagPolicyStore::new(&state);
        let path = state.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        db.execute(
            "INSERT INTO repos VALUES('demo',?)",
            [root.to_str().unwrap()],
        )
        .unwrap();
        let job = SyncJob::default();
        let run = || sync(&path, &store, &job).unwrap();
        fs::write(root.join("one.rs"), "pub fn before() {}").unwrap();
        fs::write(
            root.join("two.py"),
            "def safe(token='sentinel_private_value'): pass",
        )
        .unwrap();
        for name in [
            ".git",
            "node_modules",
            "dist",
            "build",
            "target",
            "venvs",
            "backups",
            "private",
        ] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("secret.md"), "# Hidden").unwrap();
        }
        fs::write(state.join("outside.md"), "# Outside").unwrap();
        storage::tests::create_dir_redirect(&root.join("redirect"), &state).unwrap();
        let exclude = |paths: Vec<std::path::PathBuf>| {
            fs::write(
                store.policy_path(),
                json!({"schema_version":1,"excluded_paths":paths}).to_string(),
            )
            .unwrap()
        };
        exclude(vec![root.join("private")]);
        let first = run();
        assert_eq!((first.files_updated, first.symbols_indexed), (2, 2));
        assert_eq!(first.languages, BTreeSet::from(["python", "rust"]));
        let hits = |q: &str| {
            db.query_row(
                "SELECT count(*) FROM symbols_fts WHERE symbols_fts MATCH ?",
                [q],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(hits("before"), 1);
        assert_eq!(hits("sentinel"), 0);
        db.execute("UPDATE symbols SET in_degree=42 WHERE name='safe'", [])
            .unwrap();
        let second = run();
        assert_eq!(
            (
                second.files_updated,
                second.files_skipped_unchanged,
                second.symbols_indexed
            ),
            (0, 2, 0)
        );
        fs::write(root.join("one.rs"), "pub fn afters() {}").unwrap();
        // Reject a replacement after its old FTS row has been removed.
        db.execute_batch(
            "CREATE UNIQUE INDEX force_failure ON symbols((1)) WHERE name='afters' OR name='safe'",
        )
        .unwrap();
        assert!(sync(&path, &store, &job).is_err());
        assert_eq!((hits("before"), hits("afters")), (1, 0));
        db.execute_batch("DROP INDEX force_failure").unwrap();
        assert_eq!(run().files_updated, 1);
        assert_eq!((hits("before"), hits("afters")), (0, 1));
        assert_eq!(
            db.query_row("SELECT in_degree FROM symbols WHERE name='safe'", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            42
        );
        fs::remove_file(root.join("one.rs")).unwrap();
        exclude(vec![root.join("private"), root.join("two.py")]);
        assert_eq!(run().files_pruned, 2);
        assert_eq!((hits("afters"), hits("safe")), (0, 0));
        for table in ["files", "symbols", "symbols_fts"] {
            assert_eq!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
}
