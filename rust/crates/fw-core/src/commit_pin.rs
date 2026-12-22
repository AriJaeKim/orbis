//! Validators for a pinned source: a full commit ID, a plain `https` repository
//! URL, and an optional folder inside it. These check text only. Nothing here
//! fetches the repository or proves that content came from it.

#![forbid(unsafe_code)]

/// Hex digits in a full SHA-1 commit ID. Short IDs and refs can move.
pub const COMMIT_PIN_HEX_CHARS: usize = 40;
/// Longest accepted repository URL.
pub const MAX_SOURCE_REPO_BYTES: usize = 512;
/// Longest accepted folder inside a repository.
pub const MAX_SUBDIR_BYTES: usize = 256;

/// A full, lowercase commit ID that is not the all-zero placeholder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitPin(String);

impl CommitPin {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        (value.len() == COMMIT_PIN_HEX_CHARS
            && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && value.bytes().any(|b| b != b'0'))
        .then(|| Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An `https://host/owner/repo` URL with no other URL parts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceRepo {
    url: String,
    match_key: String,
}

impl SourceRepo {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if value.len() > MAX_SOURCE_REPO_BYTES {
            return None;
        }
        let rest = value.strip_prefix("https://")?;
        let mut parts = rest.strip_suffix('/').unwrap_or(rest).split('/');
        let (host, owner, repo) = (parts.next()?, parts.next()?, parts.next()?);
        let name = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        };
        let host_ok = host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        let lower = repo.to_ascii_lowercase();
        let bare = lower.strip_suffix(".git").unwrap_or(&lower);
        if parts.next().is_some() || !host_ok || !name(owner) || !name(repo) || !name(bare) {
            return None;
        }
        let host = match host.to_ascii_lowercase() {
            alias if alias == "www.github.com" => "github.com".to_owned(),
            host => host,
        };
        let match_key = format!("https://{host}/{}/{bare}", owner.to_ascii_lowercase());
        Some(Self { url: value.to_owned(), match_key })
    }

    /// The URL as it was entered.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// Comparison key: lowercase, without a trailing `/` or `.git`, and with
    /// `www.github.com` read as `github.com`.
    #[must_use]
    pub fn match_key(&self) -> &str {
        &self.match_key
    }
}

/// True for a relative, `/`-separated folder that cannot leave the repository. Only
/// printable ASCII is accepted, so the path shown is the path stored.
#[must_use]
pub fn valid_subdir(value: &str) -> bool {
    (1..=MAX_SUBDIR_BYTES).contains(&value.len())
        && value.bytes().all(|b| matches!(b, b' '..=b'~') && !matches!(b, b'\\' | b':'))
        && value.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_pin_needs_a_full_lowercase_id() {
        let pin = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(CommitPin::parse(pin).unwrap().as_str(), pin);
        for bad in [
            "",
            "main",
            "0123456",
            &pin[1..],
            &format!("{pin}0"),
            &pin.to_uppercase(),
            &format!(" {}", &pin[1..]),
            &"0".repeat(COMMIT_PIN_HEX_CHARS),
            &"g".repeat(COMMIT_PIN_HEX_CHARS),
        ] {
            assert!(CommitPin::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn source_repo_accepts_only_plain_https_repository_urls() {
        for (url, key) in [
            ("https://github.com/Owner/Repo", "https://github.com/owner/repo"),
            ("https://GitHub.com/owner/repo.git", "https://github.com/owner/repo"),
            ("https://github.com/owner/Repo.GIT/", "https://github.com/owner/repo"),
            ("https://WWW.github.com/owner/repo", "https://github.com/owner/repo"),
            ("https://www.example.com/owner/repo", "https://www.example.com/owner/repo"),
            ("https://git.example.co.uk/a_b/c.d-e", "https://git.example.co.uk/a_b/c.d-e"),
        ] {
            let repo = SourceRepo::parse(url).unwrap();
            assert_eq!((repo.as_str(), repo.match_key()), (url, key));
        }
        for bad in [
            "http://github.com/o/r",
            "HTTPS://github.com/o/r",
            "git@github.com:o/r",
            "https://user@github.com/o/r",
            "https://user:pw@github.com/o/r",
            "https://github.com:443/o/r",
            "https://github.com/o/r?x=1",
            "https://github.com/o/r#main",
            "https://github.com/o/r/tree/main",
            "https://github.com/o",
            "https://github.com//r",
            "https://github.com/o/r//",
            "https://github.com/./r",
            "https://github.com/o/..",
            "https://github.com/o/.git",
            "https://github.com/o/...git",
            "https://github.com/o/r%2e",
            "https://github.com/o\\r/x",
            "https://github.com./o/r",
            "https://-a.com/o/r",
            "https:///o/r",
            "https://github.com/o/r ",
            "https://gith\u{fc}b.com/o/r",
        ] {
            assert!(SourceRepo::parse(bad).is_none(), "{bad}");
        }
        let long = format!("https://github.com/o/{}", "r".repeat(MAX_SOURCE_REPO_BYTES));
        assert!(SourceRepo::parse(&long).is_none());
    }

    #[test]
    fn subdir_stays_inside_the_repository() {
        assert!(valid_subdir("packs/music"));
        assert!(valid_subdir("My packs/v1.0_a-b"));
        assert!(valid_subdir(&"a".repeat(MAX_SUBDIR_BYTES)));
        for bad in [
            "",
            "/packs",
            "packs/",
            "a//b",
            "a/../b",
            "./a",
            "a\\b",
            "C:/a",
            "a\nb",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{feff}",
            "a\u{e0041}",
            "caf\u{e9}",
            &"a".repeat(MAX_SUBDIR_BYTES + 1),
        ] {
            assert!(!valid_subdir(bad), "{bad}");
        }
    }
}
