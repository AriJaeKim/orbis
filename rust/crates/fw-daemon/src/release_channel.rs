//! Single release-channel eligibility policy shared by GitHub update notices
//! and signed program-slot selection.
//!
//! Production defaults to [`ReleaseChannel::Stable`]. On the stable channel,
//! drafts, prereleases, malformed flags, invalid SemVer strings, and
//! development/RC tags are all rejected before ranking or display.
#![forbid(unsafe_code)]

use semver::Version;
use sha2::{Digest, Sha256};

/// Release channel governing update eligibility and notice cache isolation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ReleaseChannel {
    /// Production releases only (no drafts, prereleases, or dev/RC tags).
    #[default]
    Stable,
    /// Opt-in development/prerelease feed (still rejects drafts and invalid SemVer).
    Dev,
}

impl ReleaseChannel {
    /// Stable lowercase identifier used in cache keys and persisted metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Dev => "dev",
        }
    }
}

/// Tag/metadata markers that identify development or prerelease artifacts even
/// when mistakenly published without a SemVer prerelease suffix.
const DEV_TAG_MARKERS: &[&str] = &[
    "dev", "nightly", "canary", "alpha", "beta", "rc", "pre", "preview", "snapshot",
];

/// Strip at most one leading ASCII `v` or `V` from a release tag.
#[must_use]
pub fn strip_version_prefix(raw: &str) -> &str {
    raw.trim()
        .strip_prefix('v')
        .or_else(|| raw.trim().strip_prefix('V'))
        .unwrap_or_else(|| raw.trim())
}

/// Return `true` if `text` contains a standalone development/prerelease marker
/// token separated by non-alphanumeric delimiters (e.g. `-dev`, `.rc`, `_nightly`).
fn contains_dev_marker(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| {
            let lower = tok.to_ascii_lowercase();
            DEV_TAG_MARKERS.iter().any(|marker| {
                lower == *marker
                    || lower
                        .strip_prefix(marker)
                        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            })
        })
}

/// Return `true` when `raw` represents a prerelease or development version/tag.
#[must_use]
pub fn is_dev_or_prerelease_tag(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = strip_version_prefix(trimmed);
    if let Ok(ver) = Version::parse(stripped) {
        if !ver.pre.is_empty() {
            return true;
        }
        if !ver.build.is_empty() && contains_dev_marker(ver.build.as_str()) {
            return true;
        }
        return false;
    }
    contains_dev_marker(trimmed)
}

/// Parse a strict SemVer version eligible for `channel` from a raw version or tag.
///
/// On [`ReleaseChannel::Stable`], prereleases, dev/RC build metadata, and
/// non-SemVer dev tags are rejected. On [`ReleaseChannel::Dev`], any valid
/// SemVer (including prereleases) is accepted.
pub fn eligible_version(channel: ReleaseChannel, raw: &str) -> Result<Version, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("missing version");
    }
    let stripped = strip_version_prefix(trimmed);
    let version = Version::parse(stripped).map_err(|_| "invalid semver version")?;
    if channel == ReleaseChannel::Stable && is_dev_or_prerelease_tag(trimmed) {
        return Err("prerelease or development release is not eligible on stable channel");
    }
    Ok(version)
}

/// Validate a GitHub release entry against `channel` before ranking or caching.
pub fn eligible_github_release(
    channel: ReleaseChannel,
    tag_name: &str,
    draft: bool,
    prerelease: bool,
) -> Result<Version, &'static str> {
    if draft {
        return Err("draft releases are not eligible");
    }
    if channel == ReleaseChannel::Stable && prerelease {
        return Err("prerelease releases are not eligible on stable channel");
    }
    eligible_version(channel, tag_name)
}

/// Filter signed slot target versions by `channel`.
#[must_use]
pub fn eligible_slot_version(channel: ReleaseChannel, raw_version: &str) -> Option<Version> {
    eligible_version(channel, raw_version).ok()
}

/// Derive a deterministic, collision-resistant cache key scoped to both feed URL
/// and explicit release channel so dev notices never leak into stable state.
#[must_use]
pub fn cache_key(feed_url: &str, channel: ReleaseChannel) -> String {
    let mut hasher = Sha256::new();
    hasher.update(channel.as_str().as_bytes());
    hasher.update(b"\n");
    hasher.update(feed_url.trim().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{}:{}", channel.as_str(), &digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_policy_defaults_to_stable_and_filters_dev_and_prerelease() {
        assert_eq!(ReleaseChannel::default(), ReleaseChannel::Stable);
        assert_eq!(
            eligible_github_release(ReleaseChannel::Stable, "v1.9.0", false, false).unwrap(),
            Version::parse("1.9.0").unwrap()
        );
        for bad_tag in [
            "v2.0.0-rc.1",
            "2.0.0-alpha.1",
            "2.0.0-beta.2",
            "2.0.0-dev.3",
            "1.9.1+nightly.1",
            "1.9.1+dev",
            "dev-latest",
            "nightly",
            "not-a-version",
            "",
        ] {
            assert!(
                eligible_github_release(ReleaseChannel::Stable, bad_tag, false, false).is_err(),
                "stable must reject {bad_tag:?}"
            );
        }
        assert!(eligible_github_release(ReleaseChannel::Stable, "v1.9.0", true, false).is_err());
        assert!(eligible_github_release(ReleaseChannel::Stable, "v1.9.0", false, true).is_err());
        assert!(eligible_github_release(ReleaseChannel::Dev, "v2.0.0-rc.1", false, true).is_ok());
        assert!(eligible_github_release(ReleaseChannel::Dev, "v2.0.0-rc.1", true, true).is_err());
        assert!(eligible_github_release(ReleaseChannel::Dev, "dev-latest", false, true).is_err());
    }

    #[test]
    fn channel_policy_isolates_cache_keys_by_feed_and_channel() {
        let feed_a = "https://api.github.com/repos/AriJaeKim/orbis/releases/latest";
        let feed_b = "https://api.github.com/repos/other/orbis/releases/latest";
        let stable_a = cache_key(feed_a, ReleaseChannel::Stable);
        let dev_a = cache_key(feed_a, ReleaseChannel::Dev);
        let dev_b = cache_key(feed_b, ReleaseChannel::Dev);
        assert_ne!(stable_a, dev_a);
        assert_ne!(dev_a, dev_b);
        assert_eq!(stable_a, cache_key(feed_a, ReleaseChannel::Stable));
        assert!(stable_a.starts_with("stable:"));
        assert!(dev_a.starts_with("dev:"));
    }
}
