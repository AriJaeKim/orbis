//! Repository-relative paths that a task may change.
use super::{Error, Result};

const MAX_PATHS: usize = 64;
const MAX_PATH_BYTES: usize = 512;

/// Slash-separated paths without `.` parts or a trailing slash. `.` alone is the whole repository.
pub(super) fn normalize(paths: &[String]) -> Result<Vec<String>> {
    if paths.len() > MAX_PATHS {
        return Err(Error::Invalid);
    }
    let mut scope = Vec::new();
    for path in paths {
        let path = path.trim().replace('\\', "/");
        if path.is_empty()
            || path.len() > MAX_PATH_BYTES
            || path.starts_with('/')
            || path.contains(':')
            || path.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let parts: Vec<_> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.contains(&"..") {
            return Err(Error::Invalid);
        }
        let path = if parts.is_empty() { ".".to_owned() } else { parts.join("/") };
        if !scope.contains(&path) {
            scope.push(path);
        }
    }
    Ok(scope)
}

// Compare only the parts before the first wildcard. This can report an overlap
// that a full match would not, but never misses one. Case is ignored because
// Windows and macOS checkouts treat both spellings as one file.
fn fixed_parts(path: &str) -> Vec<String> {
    path.split('/')
        .take_while(|part| !part.contains(['*', '?', '[', '{']))
        .filter(|part| *part != ".")
        .map(str::to_lowercase)
        .collect()
}

pub(super) fn overlap(a: &[String], b: &[String]) -> bool {
    a.iter().map(|p| fixed_parts(p)).any(|a| {
        b.iter().map(|p| fixed_parts(p)).any(|b| a.iter().zip(&b).all(|(x, y)| x == y))
    })
}

pub(super) fn parse(json: Option<String>) -> Result<Vec<String>> {
    json.map_or(Ok(Vec::new()), |s| serde_json::from_str(&s).map_err(|_| Error::Unavailable))
}

pub(super) fn store(scope: &[String]) -> Result<Option<String>> {
    if scope.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(scope).map(Some).map_err(|_| Error::Invalid)
}

#[test]
fn paths_overlap_when_one_contains_the_other() {
    let scope = |p: &[&str]| normalize(&p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap();
    for (a, b, expected) in [
        ("src/a.rs", "src/a.rs", true),
        ("src", "./src/a.rs", true),
        ("SRC\\A.rs", "src/a.rs", true),
        ("src/*.rs", "src/http/mod.rs", true),
        ("**/*.md", "src/a.rs", true),
        (".", "src/a.rs", true),
        ("src/a", "src/ab", false),
        ("src/a.rs", "src/b.rs", false),
    ] {
        assert_eq!(overlap(&scope(&[a]), &scope(&[b])), expected, "{a} {b}");
        assert_eq!(overlap(&scope(&[b]), &scope(&[a])), expected, "{b} {a}");
    }
    assert!(!overlap(&[], &scope(&["src"])));
    assert_eq!(scope(&["src/", "./src", "src"]), ["src"]);
    for bad in ["", "/etc", "C:\\x", "../x", "a/../b", "a\nb"] {
        assert_eq!(normalize(&[bad.into()]), Err(Error::Invalid), "{bad:?}");
    }
    assert_eq!(normalize(&vec!["a".into(); MAX_PATHS + 1]), Err(Error::Invalid));
}
