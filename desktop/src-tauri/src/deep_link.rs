//! The only `orbis://` links the window acts on: `orbis://view/<name>` for a fixed set of views. Anything else is
//! ignored, so a link can change which tab is shown and nothing more. The names match `View` in the frontend.

use std::ffi::OsString;

const VIEW_PREFIX: &str = "orbis://view/";
/// Longest link considered; every allowlisted link is far shorter.
pub const MAX_LINK_BYTES: usize = 64;
pub const VIEWS: [&str; 15] = [
    "home", "chats", "work", "fleet", "usage", "settings",
    "overview", "providers", "graph", "flowchart", "diagnostics", "updates", "schedules", "panels", "system",
];

/// The allowlisted view name for `name`, borrowed from the list rather than from the input.
pub fn view_named(name: &str) -> Option<&'static str> {
    VIEWS.into_iter().find(|view| *view == name)
}

/// The view an exact allowlisted link names. One trailing slash is accepted because launchers add it.
pub fn parse(link: &str) -> Option<&'static str> {
    if link.len() > MAX_LINK_BYTES {
        return None;
    }
    let name = link.strip_prefix(VIEW_PREFIX)?;
    view_named(name.strip_suffix('/').unwrap_or(name))
}

/// The first allowlisted link among the launch arguments.
pub fn from_args(args: impl IntoIterator<Item = OsString>) -> Option<&'static str> {
    args.into_iter().find_map(|arg| arg.to_str().and_then(parse))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_every_allowlisted_view() {
        for view in VIEWS {
            assert_eq!(parse(&format!("orbis://view/{view}")), Some(view));
            assert_eq!(parse(&format!("orbis://view/{view}/")), Some(view));
        }
    }

    #[test]
    fn primary_destinations_and_compatibility_directory() {
        assert_eq!(&VIEWS[..6], &["home", "chats", "work", "fleet", "usage", "settings"]);
        assert_eq!(parse("orbis://view/overview"), Some("overview"));
        assert_eq!(parse("orbis://view/panels"), Some("panels"));
        assert_eq!(parse("orbis://view/system"), Some("system"));
    }

    #[test]
    fn rejects_other_schemes_hosts_and_paths() {
        let long = format!("orbis://view/{}", "a".repeat(MAX_LINK_BYTES));
        for link in [
            "https://view/overview",
            "file://view/overview",
            "javascript:alert(1)",
            "ORBIS://view/overview",
            "orbis:view/overview",
            "orbis://overview",
            "orbis://exec/overview",
            "orbis://view/",
            "orbis://view/settings/extra",
            "orbis://view/overview//",
            "orbis://view/overview/extra",
            "orbis://view/../overview",
            "orbis://view/overview?run=1",
            "orbis://view/overview#x",
            "orbis://view/%6fverview",
            "orbis://user@view/overview",
            " orbis://view/overview",
            long.as_str(),
        ] {
            assert_eq!(parse(link), None, "{link}");
        }
    }

    #[test]
    fn launch_arguments_use_the_first_valid_link_only() {
        let args = ["--flag", "orbis://view/nope", "orbis://view/graph", "orbis://view/panels"].map(OsString::from);
        assert_eq!(from_args(args), Some("graph"));
        assert_eq!(from_args(["--flag"].map(OsString::from)), None);
    }
}
