//! Secret references: strict parsing and validation, redaction-safe display, and a pluggable
//! resolver contract that reads secrets at spawn time without persisting them.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//!
//! A [`SecretReference`] *points at* a secret held by a provider (`op://vault/item/field`,
//! `env://VAR_NAME`, `keychain://service/account`); it is not itself a secret and is stored and
//! shown as written. The resolved value only ever lives in a [`ResolvedSecret`], whose `Debug`
//! and `Display` always print `[redacted]`. A [`ResolverRegistry`] dispatches a reference to the
//! resolver registered for its scheme; nothing here writes a resolved value anywhere.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

/// Maximum length, in characters, of a whole reference (matches the upstream path bound).
pub const MAX_REFERENCE_CHARS: usize = 1024;
/// Maximum length, in characters, of one path segment.
pub const MAX_SEGMENT_CHARS: usize = 256;
/// Maximum length, in characters, of an environment variable name.
pub const MAX_ENV_VAR_CHARS: usize = 256;
/// Maximum length, in characters, of a provider slug (upstream `SecretProviderSlug`).
pub const MAX_PROVIDER_SLUG_CHARS: usize = 64;
/// Maximum number of secrets resolved by one [`ResolverRegistry::resolve_all`] call.
pub const MAX_RESOLVE_BATCH: usize = 256;
/// Text printed in place of any resolved secret.
pub const REDACTED: &str = "[redacted]";

const SCHEME_SEPARATOR: &str = "://";
const PATH_SEPARATOR: char = '/';
const OP_SEGMENT_COUNT: usize = 3;
const KEYCHAIN_SEGMENT_COUNT: usize = 2;
const ENV_SEGMENT_COUNT: usize = 1;
/// Characters never allowed in a segment (backslash, query and fragment markers).
const FORBIDDEN_SEGMENT_CHARS: [char; 3] = ['\\', '?', '#'];
/// Percent-encoded `.`, `/`, `\` (lowercase hex) that would smuggle path traversal.
const ENCODED_TRAVERSAL: [&str; 3] = ["%2e", "%2f", "%5c"];
const PERCENT_ESCAPE_CHARS: usize = 3;

/// The kind of secret store a reference points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SecretScheme {
    /// 1Password: `op://vault/item/field`.
    Op,
    /// Process environment: `env://VAR_NAME`.
    Env,
    /// OS keychain: `keychain://service/account`.
    Keychain,
}

impl SecretScheme {
    /// Every supported scheme.
    pub const ALL: [SecretScheme; 3] = [Self::Op, Self::Env, Self::Keychain];

    /// The scheme text before `://`; also its provider slug.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Op => "op",
            Self::Env => "env",
            Self::Keychain => "keychain",
        }
    }

    fn from_str(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scheme| scheme.as_str() == text)
    }

    fn segment_count(self) -> usize {
        match self {
            Self::Op => OP_SEGMENT_COUNT,
            Self::Env => ENV_SEGMENT_COUNT,
            Self::Keychain => KEYCHAIN_SEGMENT_COUNT,
        }
    }
}

impl fmt::Display for SecretScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a reference was rejected. Messages never echo the offending input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretReferenceError {
    /// Empty after trimming.
    Empty,
    /// Longer than [`MAX_REFERENCE_CHARS`].
    TooLong,
    /// Contains a control character (including CR, LF, NUL).
    ControlCharacter,
    /// No `scheme://` prefix.
    MissingScheme,
    /// Scheme is not `op`, `env` or `keychain`.
    UnknownScheme,
    /// Wrong number of path segments for the scheme.
    WrongSegmentCount,
    /// A segment is empty.
    EmptySegment,
    /// A segment is longer than its bound.
    SegmentTooLong,
    /// A segment is `.`/`..`, or contains a backslash or an encoded separator.
    PathTraversal,
    /// A segment contains `?` or `#`.
    ForbiddenCharacter,
    /// An `env://` name is not `[A-Za-z_][A-Za-z0-9_]*`.
    InvalidEnvName,
    /// A provider slug is not `[A-Za-z0-9][A-Za-z0-9_-]*` within its bound.
    InvalidProviderSlug,
}

impl fmt::Display for SecretReferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Empty => "secret reference is empty",
            Self::TooLong => "secret reference is too long",
            Self::ControlCharacter => "secret reference contains a control character",
            Self::MissingScheme => "secret reference has no scheme (expected scheme://...)",
            Self::UnknownScheme => "secret reference scheme is not supported",
            Self::WrongSegmentCount => "secret reference has the wrong number of path segments",
            Self::EmptySegment => "secret reference has an empty path segment",
            Self::SegmentTooLong => "secret reference has a path segment that is too long",
            Self::PathTraversal => "secret reference contains path traversal",
            Self::ForbiddenCharacter => "secret reference contains a forbidden character",
            Self::InvalidEnvName => "environment variable name is invalid",
            Self::InvalidProviderSlug => "secret provider slug is invalid",
        };
        f.write_str(text)
    }
}

impl std::error::Error for SecretReferenceError {}

/// A validated pointer to a secret. Holds no secret value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SecretReference {
    scheme: SecretScheme,
    segments: Vec<String>,
}

impl SecretReference {
    /// Parse and strictly validate `input` (surrounding whitespace is trimmed first).
    pub fn parse(input: &str) -> Result<Self, SecretReferenceError> {
        let text = input.trim();
        if text.is_empty() {
            return Err(SecretReferenceError::Empty);
        }
        if text.chars().count() > MAX_REFERENCE_CHARS {
            return Err(SecretReferenceError::TooLong);
        }
        if text.chars().any(char::is_control) {
            return Err(SecretReferenceError::ControlCharacter);
        }
        let (scheme_text, rest) = text
            .split_once(SCHEME_SEPARATOR)
            .ok_or(SecretReferenceError::MissingScheme)?;
        let scheme = SecretScheme::from_str(scheme_text).ok_or(SecretReferenceError::UnknownScheme)?;
        let segments: Vec<&str> = rest.split(PATH_SEPARATOR).collect();
        if segments.len() != scheme.segment_count() {
            return Err(SecretReferenceError::WrongSegmentCount);
        }
        for segment in &segments {
            validate_segment(scheme, segment)?;
        }
        Ok(Self {
            scheme,
            segments: segments.into_iter().map(str::to_owned).collect(),
        })
    }

    /// The scheme (also the resolver slug).
    pub fn scheme(&self) -> SecretScheme {
        self.scheme
    }

    /// The validated path segments after `scheme://`.
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// The canonical text, e.g. `op://vault/item/field`. Safe to log and persist.
    pub fn canonical(&self) -> String {
        format!(
            "{}{}{}",
            self.scheme,
            SCHEME_SEPARATOR,
            self.segments.join(&PATH_SEPARATOR.to_string())
        )
    }

    /// A display form safe for UI and logs: scheme plus segment count, never the path.
    pub fn redacted(&self) -> String {
        format!("{}{}{}", self.scheme, SCHEME_SEPARATOR, REDACTED)
    }
}

/// Reference text itself is not a secret, so `Display` shows it as written (canonical form).
impl fmt::Display for SecretReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

impl std::str::FromStr for SecretReference {
    type Err = SecretReferenceError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

fn validate_segment(scheme: SecretScheme, segment: &str) -> Result<(), SecretReferenceError> {
    if segment.is_empty() {
        return Err(SecretReferenceError::EmptySegment);
    }
    let bound = if scheme == SecretScheme::Env { MAX_ENV_VAR_CHARS } else { MAX_SEGMENT_CHARS };
    if segment.chars().count() > bound {
        return Err(SecretReferenceError::SegmentTooLong);
    }
    if segment == "." || segment == ".." || segment.contains('\\') {
        return Err(SecretReferenceError::PathTraversal);
    }
    if has_encoded_traversal(segment) {
        return Err(SecretReferenceError::PathTraversal);
    }
    if segment.contains(FORBIDDEN_SEGMENT_CHARS) {
        return Err(SecretReferenceError::ForbiddenCharacter);
    }
    if scheme == SecretScheme::Env && !is_valid_env_name(segment) {
        return Err(SecretReferenceError::InvalidEnvName);
    }
    Ok(())
}

fn has_encoded_traversal(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.windows(PERCENT_ESCAPE_CHARS).any(|window| {
        ENCODED_TRAVERSAL
            .iter()
            .any(|encoded| window.eq_ignore_ascii_case(encoded.as_bytes()))
    })
}

/// `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Validate a secret provider slug: `[A-Za-z0-9][A-Za-z0-9_-]*`, at most
/// [`MAX_PROVIDER_SLUG_CHARS`] (may start with a digit, so `1Password` fits).
pub fn validate_provider_slug(slug: &str) -> Result<(), SecretReferenceError> {
    let mut chars = slug.chars();
    let ok = match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {
            slug.chars().count() <= MAX_PROVIDER_SLUG_CHARS
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }
        _ => false,
    };
    if ok { Ok(()) } else { Err(SecretReferenceError::InvalidProviderSlug) }
}

/// A resolved secret value. `Debug` and `Display` always print `[redacted]`; the value is
/// only reachable through [`ResolvedSecret::expose`]. Intentionally not `Clone`/`Serialize`.
pub struct ResolvedSecret(String);

impl ResolvedSecret {
    /// Wrap a freshly resolved value.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The raw value; use only to hand it to the spawned process.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ResolvedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for ResolvedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Why a reference could not be resolved. Never contains a secret value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// No resolver is registered for the reference's scheme.
    MissingProvider(SecretScheme),
    /// The provider could not read the secret (locked, absent, denied...).
    Unresolved { scheme: SecretScheme, detail: String },
    /// Too many references in one batch.
    BatchTooLarge,
    /// A resolver for this scheme is already registered.
    DuplicateProvider(SecretScheme),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingProvider(s) => write!(f, "no secret provider registered for \"{s}\""),
            Self::Unresolved { scheme, detail } => write!(
                f,
                "could not read the credential from the secret provider \"{scheme}\": {detail}"
            ),
            Self::BatchTooLarge => write!(f, "more than {MAX_RESOLVE_BATCH} secrets requested"),
            Self::DuplicateProvider(s) => write!(f, "a resolver for \"{s}\" is already registered"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// A provider that turns references of one scheme into values.
pub trait SecretResolver {
    /// The one scheme this resolver handles.
    fn scheme(&self) -> SecretScheme;
    /// Read the secret now. Must not persist or log the value.
    fn resolve(&self, reference: &SecretReference) -> Result<ResolvedSecret, ResolveError>;
}

/// Dispatches references to the resolver registered for their scheme.
#[derive(Default)]
pub struct ResolverRegistry {
    resolvers: BTreeMap<SecretScheme, Box<dyn SecretResolver>>,
}

impl ResolverRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a resolver; a second one for the same scheme is rejected.
    pub fn register(&mut self, resolver: Box<dyn SecretResolver>) -> Result<(), ResolveError> {
        let scheme = resolver.scheme();
        if self.resolvers.contains_key(&scheme) {
            return Err(ResolveError::DuplicateProvider(scheme));
        }
        self.resolvers.insert(scheme, resolver);
        Ok(())
    }

    /// Whether a resolver is registered for `scheme`.
    pub fn has(&self, scheme: SecretScheme) -> bool {
        self.resolvers.contains_key(&scheme)
    }

    /// Resolve one reference through its scheme's resolver.
    pub fn resolve(&self, reference: &SecretReference) -> Result<ResolvedSecret, ResolveError> {
        self.resolvers
            .get(&reference.scheme())
            .ok_or(ResolveError::MissingProvider(reference.scheme()))?
            .resolve(reference)
    }

    /// Resolve named references (e.g. env var name -> reference) at spawn time. The result is
    /// meant for the child's environment only and must not be stored. Fails on the first error.
    pub fn resolve_all<'a, I>(&self, entries: I) -> Result<Vec<(String, ResolvedSecret)>, ResolveError>
    where
        I: IntoIterator<Item = (&'a str, &'a SecretReference)>,
    {
        let mut out = Vec::new();
        for (name, reference) in entries {
            if out.len() >= MAX_RESOLVE_BATCH {
                return Err(ResolveError::BatchTooLarge);
            }
            out.push((name.to_owned(), self.resolve(reference)?));
        }
        Ok(out)
    }
}

impl fmt::Debug for ResolverRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.resolvers.keys()).finish()
    }
}

/// A credential setting: a literal (kept in a secret store, redacted everywhere) or a reference
/// to read it from. Mirrors upstream `SettingsSecretValue`.
pub enum SettingsSecretValue {
    /// The literal secret.
    Literal(ResolvedSecret),
    /// A pointer to the secret.
    Reference(SecretReference),
}

impl fmt::Debug for SettingsSecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(_) => f.write_str("Literal([redacted])"),
            Self::Reference(r) => write!(f, "Reference({r})"),
        }
    }
}

impl SettingsSecretValue {
    /// The literal once resolved. A reference still in place fails instead of passing for a
    /// missing token, so callers cannot silently fall back to another credential.
    pub fn require_literal(&self) -> Result<&ResolvedSecret, ResolveError> {
        match self {
            Self::Literal(secret) => Ok(secret),
            Self::Reference(r) => Err(ResolveError::Unresolved {
                scheme: r.scheme(),
                detail: "reference has not been resolved; unlock or fix the provider".to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET_VALUE: &str = "hunter2-very-secret";

    struct FakeResolver {
        scheme: SecretScheme,
        fail: bool,
    }

    impl SecretResolver for FakeResolver {
        fn scheme(&self) -> SecretScheme {
            self.scheme
        }
        fn resolve(&self, reference: &SecretReference) -> Result<ResolvedSecret, ResolveError> {
            if self.fail {
                return Err(ResolveError::Unresolved {
                    scheme: self.scheme,
                    detail: "locked".to_owned(),
                });
            }
            Ok(ResolvedSecret::new(format!("{SECRET_VALUE}:{}", reference.canonical())))
        }
    }

    fn parse(s: &str) -> Result<SecretReference, SecretReferenceError> {
        SecretReference::parse(s)
    }

    #[test]
    fn valid_references_parse() {
        let op = parse("op://vault/item/field").unwrap();
        assert_eq!(op.scheme(), SecretScheme::Op);
        assert_eq!(op.segments(), ["vault", "item", "field"]);
        assert_eq!(parse("env://API_TOKEN").unwrap().scheme(), SecretScheme::Env);
        assert_eq!(parse("env://_x1").unwrap().canonical(), "env://_x1");
        let kc = parse("  keychain://my service/acct  ").unwrap();
        assert_eq!(kc.canonical(), "keychain://my service/acct");
        assert_eq!("op://a/b/c".parse::<SecretReference>().unwrap().to_string(), "op://a/b/c");
    }

    #[test]
    fn rejects_empty_and_bad_scheme() {
        assert_eq!(parse("   "), Err(SecretReferenceError::Empty));
        assert_eq!(parse("op:/a/b/c"), Err(SecretReferenceError::MissingScheme));
        assert_eq!(parse("vault://a/b/c"), Err(SecretReferenceError::UnknownScheme));
        assert_eq!(parse("OP://a/b/c"), Err(SecretReferenceError::UnknownScheme));
    }

    #[test]
    fn rejects_wrong_segment_counts_and_empty_segments() {
        assert_eq!(parse("op://a/b"), Err(SecretReferenceError::WrongSegmentCount));
        assert_eq!(parse("op://a/b/c/d"), Err(SecretReferenceError::WrongSegmentCount));
        assert_eq!(parse("env://A/B"), Err(SecretReferenceError::WrongSegmentCount));
        assert_eq!(parse("keychain://svc"), Err(SecretReferenceError::WrongSegmentCount));
        assert_eq!(parse("op://a//c"), Err(SecretReferenceError::EmptySegment));
        assert_eq!(parse("env://"), Err(SecretReferenceError::EmptySegment));
    }

    #[test]
    fn rejects_control_characters() {
        for bad in ["op://a/b/c\nd", "op://a/b\0/c", "keychain://a/\tb", "env://A\u{7f}"] {
            assert_eq!(parse(bad), Err(SecretReferenceError::ControlCharacter), "{bad:?}");
        }
        // Surrounding whitespace is trimmed, not rejected.
        assert!(parse("env://A\r\n").is_ok());
    }

    #[test]
    fn rejects_path_traversal() {
        assert_eq!(parse("op://../b/c"), Err(SecretReferenceError::PathTraversal));
        assert_eq!(parse("op://a/./c"), Err(SecretReferenceError::PathTraversal));
        assert_eq!(parse("keychain://svc/.."), Err(SecretReferenceError::PathTraversal));
        assert_eq!(parse("op://a\\b/c/d"), Err(SecretReferenceError::PathTraversal));
        assert_eq!(parse("op://%2E%2e/b/c"), Err(SecretReferenceError::PathTraversal));
        assert_eq!(parse("keychain://svc/a%2Fb"), Err(SecretReferenceError::PathTraversal));
        assert_eq!(parse("keychain://svc/a%5cb"), Err(SecretReferenceError::PathTraversal));
    }

    #[test]
    fn rejects_forbidden_chars_and_bad_env_names() {
        assert_eq!(parse("op://a/b/c?attr=x"), Err(SecretReferenceError::ForbiddenCharacter));
        assert_eq!(parse("keychain://a/b#frag"), Err(SecretReferenceError::ForbiddenCharacter));
        assert_eq!(parse("env://1ABC"), Err(SecretReferenceError::InvalidEnvName));
        assert_eq!(parse("env://A-B"), Err(SecretReferenceError::InvalidEnvName));
        assert_eq!(parse("env://A B"), Err(SecretReferenceError::InvalidEnvName));
    }

    #[test]
    fn enforces_length_bounds() {
        let long_segment = "a".repeat(MAX_SEGMENT_CHARS + 1);
        assert_eq!(parse(&format!("op://{long_segment}/b/c")), Err(SecretReferenceError::SegmentTooLong));
        let ok_segment = "a".repeat(MAX_SEGMENT_CHARS);
        assert!(parse(&format!("op://{ok_segment}/b/c")).is_ok());
        let huge = format!("op://{}/b/c", "a".repeat(MAX_REFERENCE_CHARS));
        assert_eq!(parse(&huge), Err(SecretReferenceError::TooLong));
        let long_env = "A".repeat(MAX_ENV_VAR_CHARS + 1);
        assert_eq!(parse(&format!("env://{long_env}")), Err(SecretReferenceError::SegmentTooLong));
    }

    #[test]
    fn provider_slug_validation() {
        assert!(validate_provider_slug("1Password").is_ok());
        assert!(validate_provider_slug("my-vault_2").is_ok());
        assert!(validate_provider_slug(&"a".repeat(MAX_PROVIDER_SLUG_CHARS)).is_ok());
        assert!(validate_provider_slug(&"a".repeat(MAX_PROVIDER_SLUG_CHARS + 1)).is_err());
        assert!(validate_provider_slug("").is_err());
        assert!(validate_provider_slug("-lead").is_err());
        assert!(validate_provider_slug("a b").is_err());
    }

    #[test]
    fn redacted_display_hides_path() {
        let r = parse("op://vault/item/field").unwrap();
        assert_eq!(r.redacted(), "op://[redacted]");
        assert!(!r.redacted().contains("vault"));
    }

    #[test]
    fn resolved_secret_is_always_redacted() {
        let s = ResolvedSecret::new(SECRET_VALUE.to_owned());
        assert_eq!(format!("{s:?}"), REDACTED);
        assert_eq!(format!("{s}"), REDACTED);
        assert_eq!(format!("{s:#?}"), REDACTED);
        assert_eq!(s.expose(), SECRET_VALUE);
        let wrapped = SettingsSecretValue::Literal(ResolvedSecret::new(SECRET_VALUE.to_owned()));
        assert!(!format!("{wrapped:?}").contains(SECRET_VALUE));
    }

    #[test]
    fn registry_dispatches_by_scheme() {
        let mut reg = ResolverRegistry::new();
        reg.register(Box::new(FakeResolver { scheme: SecretScheme::Op, fail: false })).unwrap();
        reg.register(Box::new(FakeResolver { scheme: SecretScheme::Env, fail: false })).unwrap();
        assert!(reg.has(SecretScheme::Op));
        assert!(!reg.has(SecretScheme::Keychain));
        let op = parse("op://v/i/f").unwrap();
        let env = parse("env://TOKEN").unwrap();
        assert_eq!(reg.resolve(&op).unwrap().expose(), format!("{SECRET_VALUE}:op://v/i/f"));
        let batch = reg.resolve_all([("A", &op), ("B", &env)]).unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[1].0, "B");
        assert!(!format!("{batch:?}").contains(SECRET_VALUE));
    }

    #[test]
    fn registry_reports_missing_and_failing_providers() {
        let mut reg = ResolverRegistry::new();
        let kc = parse("keychain://s/a").unwrap();
        assert_eq!(reg.resolve(&kc).unwrap_err(), ResolveError::MissingProvider(SecretScheme::Keychain));
        reg.register(Box::new(FakeResolver { scheme: SecretScheme::Keychain, fail: true })).unwrap();
        let err = reg.resolve(&kc).unwrap_err();
        assert!(matches!(err, ResolveError::Unresolved { scheme: SecretScheme::Keychain, .. }));
        assert!(err.to_string().contains("keychain"));
        let dup = reg.register(Box::new(FakeResolver { scheme: SecretScheme::Keychain, fail: false }));
        assert_eq!(dup, Err(ResolveError::DuplicateProvider(SecretScheme::Keychain)));
        assert_eq!(format!("{reg:?}"), "[Keychain]");
    }

    #[test]
    fn resolve_all_bounds_batch_and_fails_fast() {
        let mut reg = ResolverRegistry::new();
        reg.register(Box::new(FakeResolver { scheme: SecretScheme::Env, fail: false })).unwrap();
        let env = parse("env://T").unwrap();
        let many = (0..=MAX_RESOLVE_BATCH).map(|_| ("K", &env));
        assert_eq!(reg.resolve_all(many).unwrap_err(), ResolveError::BatchTooLarge);
        let op = parse("op://a/b/c").unwrap();
        let err = reg.resolve_all([("X", &env), ("Y", &op)]).unwrap_err();
        assert_eq!(err, ResolveError::MissingProvider(SecretScheme::Op));
    }

    #[test]
    fn settings_value_requires_resolved_literal() {
        let lit = SettingsSecretValue::Literal(ResolvedSecret::new("x".to_owned()));
        assert_eq!(lit.require_literal().unwrap().expose(), "x");
        let reference = SettingsSecretValue::Reference(parse("op://a/b/c").unwrap());
        assert!(matches!(
            reference.require_literal(),
            Err(ResolveError::Unresolved { scheme: SecretScheme::Op, .. })
        ));
        assert_eq!(format!("{reference:?}"), "Reference(op://a/b/c)");
    }
}
