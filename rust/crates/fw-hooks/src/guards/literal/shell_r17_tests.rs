//! Seventeenth review round: `[[ ... ]]` in substitutions, Windows line breaks after `${`,
//! escaped names of Git actions and branches, and readings that fail.
use super::r11::{all_denied, asks};
use super::r4::{allows, denies, READ};
use crate::guards::literal::{protected_branches, ALLOW};
use serde_json::json;

/// The decision of the guard for protected branches.
pub(super) fn pushes(command: &str) -> &'static str {
    let opts =
        json!({"branches": ["main"], "action": "deny", "unqualified_push": "allow", "message": ""});
    let literal = protected_branches::evaluate(command, &opts);
    if literal.is_err() && command.len() <= 4096 {
        // A computed branch must not become an allow when both readers run.
        let live = crate::guards::protected_branches::evaluate(command, &opts, false);
        assert_ne!(live.as_deref().ok(), Some(ALLOW), "{command:?}");
    }
    match literal.as_deref() {
        Ok(ALLOW) => "allow",
        Ok(text) if text.contains("protected-") => "deny",
        _ => "unclear",
    }
}

#[test]
fn r17_conditionals_in_substitutions() {
    all_denied(
        "Bash",
        &[
            ": \"${ [[ 1 == 1 && } == } ]]; {}; }\"",
            ": \"${ { [[ 1 == 1 ]] }; }\"; {}; : \"; }\"",
            ": \"${ [[ 1 == 1 && { == { ]]; }\"; {}; : \"; }\"",
            ": \"${ case x in x) [[ 1 == 1 ]] esac; }\"; {}; : \"; esac; }\"",
            ": \"${ if [[ a ]] then { :; } fi; {}; }\"",
            ": \"${ [[ (1 == 1) && } == } ]]; {}; }\"",
            ": \"${ [[ a =~ (}|b) ]]; {}; }\"",
            ": \"${ [[ a =~ (#) ]]; }\"; {}; : \"; }\"",
            ": \"${ [[ a == @(# |}) ]]; }\"; {}; : \"; }\"",
            ": \"${ [[ a ||\n } ]]; {}; }\"",
            ": \"$( [[ a || case < in ]] )\"; {}; : \"\"",
            "echo $( [[ a || case x in x) :;; esac; {} )",
            "echo $(a=(case b in); {})",
            ": \"${ a=({); }\"; {}; : \"; }\"",
        ],
    );
    // A command in `${ ...; }` always needs a review.
    asks("Bash", "", &[": \"${ [[ 1 == 1 && } == } ]]; echo ok; }\""]);
    allows(
        "Bash",
        &["echo \"$(if [[ $x == @(a|b) ]]; then echo ok; fi)\""],
    );
}

#[test]
fn r17_windows_line_breaks_after_the_brace() {
    for tool in ["Bash", "PowerShell"] {
        denies(tool, READ, &[": \"${\r\n cat ~/.ssh/id_rsa\r\n}\""]);
    }
}

#[test]
fn r17_escaped_git_actions_and_branches() {
    for push in [
        "git pu\\sh origin main",
        "git push origin ma\\in",
        "git push origin \\main",
        "git $'push' origin $'main'",
        "git $\"push\" origin $\"main\"",
        "git push origin $'main'",
        "git push origin HEAD:ma\\in",
        "git push origin HEAD:$'main'",
        "git push origin +refs/heads/ma\\in",
        "git push \\--force origin main",
        "git \\-C repo push origin main",
        "git -\\C repo pu\\sh origin main",
        "g\\it pu\\sh ori\\gin \\m\\a\\i\\n",
        "$'git' push origin main",
        "bash -c 'git pu\\sh origin ma\\in'",
        "git checkout ma\\in && git commit -m x",
        "git switch $'main' && git commit -m x",
        "git push --al\\l",
        "git push origin $'m\\x61in'",
        "git push origin $'\\155ain'",
        "git $'p\\u0075sh' origin main",
        "$'g\\x69t' push origin main",
        "cmd /c \"git pu^sh origin ma^in\"",
    ] {
        assert_eq!(pushes(push), "deny", "{push}");
    }
    for push in [
        "git push origin topic\\x",
        "git push origin $'topic'",
        "git push origin $'t\\x6fpic'",
        "git push origin 'm\\x61in'",
        "git checkout topic && git commit -m 'a\\b'",
        "git commit -m 'say $' && git push origin topic",
    ] {
        assert_eq!(pushes(push), "allow", "{push}");
    }
}

#[test]
fn r17_a_reading_that_fails_hides_no_push() {
    // The joined line leaves the quote open, so only the text as written can be read.
    for push in [
        "echo \"C:\\\n\"; git push origin main",
        "echo \"C:\\\\\n\"; git push origin main",
        "echo \"C:\\\\\\\n\"; git push origin main",
        "echo \"C:\\\r\n\"; git push origin main",
    ] {
        assert_eq!(pushes(push), "deny", "{push:?}");
    }
    assert_eq!(pushes("echo \"C:\\\n\"; git push origin topic"), "allow");
}
#[test]
fn r17_keywords_without_a_separator_before_them() {
    all_denied(
        "Bash",
        &[
            "if [[ a ]] then {}; fi",
            "while [[ a ]] do {}; done",
            "until [[ a ]] do {}; done",
            "if true; then :; elif [[ a ]] then {}; fi",
            "for x do {}; done",
            "select x do {}; done",
            "echo \"$(if [[ a ]] then {}; fi)\"",
        ],
    );
    allows(
        "Bash",
        &[
            "if [[ a ]] then echo ok; fi",
            "for x do echo ok; done",
            "echo then do",
        ],
    );
    assert_eq!(pushes("if [[ a ]] then git push origin main; fi"), "deny");
}
