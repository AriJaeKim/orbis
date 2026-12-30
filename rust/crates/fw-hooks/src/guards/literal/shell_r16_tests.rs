//! Sixteenth review round: doubled prefixes of PowerShell options, keywords before `{`,
//! split array assignments, and programs that start Git.
use super::r11::{all_denied, asks};
use super::r4::{allows, denies, READ, REPO};
use crate::guards::literal::{protected_branches, ALLOW};
use serde_json::json;

/// The decision of the guard for protected branches.
fn pushes(command: &str) -> &'static str {
    let opts =
        json!({"branches": ["main"], "action": "deny", "unqualified_push": "allow", "message": ""});
    match protected_branches::evaluate(command, &opts).as_deref() {
        Ok(ALLOW) => "allow",
        Ok(text) if text.contains("protected-push") => "deny",
        _ => "unclear",
    }
}

#[test]
fn r16_arithmetic_that_ends_early() {
    all_denied("Bash", &["$((<#(x#>é)a)); {}", "echo $((echo é); {})"]);
    denies("PowerShell", READ, &["$((<#(x#>é)a)); cat ~/.ssh/id_rsa"]);
}

#[test]
fn r16_doubled_prefixes_are_no_options_of_powershell() {
    for option in [
        "/-f", "//f", "/-file", "/-ep", "//ep", "/-w", "//w", "/", "/-", "--ep", "--f", "---f",
        "-/f", "-/ep",
    ] {
        for tool in ["Bash", "PowerShell"] {
            let start = format!("powershell.exe -NoProfile {option}");
            denies(tool, READ, &[&format!("{start} ';cat ~/.ssh/id_rsa'")]);
            denies(
                tool,
                REPO,
                &[&format!("{start} ';Remove-Item ~/.fleet-watch/hooks.json'")],
            );
        }
        let push = format!("powershell.exe -NoProfile {option} ';git push --force origin main'");
        assert_ne!(pushes(&push), "allow", "{push}");
    }
    allows(
        "Bash",
        &["powershell -NoProfile /ep Bypass -Command Get-Date"],
    );
}

#[test]
fn r16_i_is_the_input_format_of_windows_powershell() {
    for tool in ["Bash", "PowerShell"] {
        denies(
            tool,
            READ,
            &[
                "powershell.exe -NoProfile -i Text -c 'cat ~/.ssh/id_rsa'",
                "pwsh -i -c 'cat ~/.ssh/id_rsa'",
            ],
        );
        allows(tool, &["powershell.exe -NoProfile -i Text -c Get-Date"]);
    }
    assert_eq!(
        pushes("powershell -NoProfile -i Text -c 'git push origin main'"),
        "deny"
    );
}

#[test]
fn r16_encoded_text_does_not_hide_what_follows() {
    // The body is `Get-Date` in UTF-16. Windows PowerShell runs all of this as text.
    for start in [
        "powershell -NoProfile -c",
        "powershell -NoProfile /-ec RwBlAHQALQBEAGEAdABlAA==",
        "powershell -NoProfile -SettingsFile -ec RwBlAHQALQBEAGEAdABlAA==",
    ] {
        let line = format!("{start} ';python coach_lessons.py approve x'");
        denies("Bash", "coach-owner-decision", &[&line]);
    }
}

#[test]
fn r16_braces_after_keywords() {
    all_denied(
        "Bash",
        &[
            ": \"${ { echo a; }>/dev/null; {}; }\"",
            ": \"${ { echo a; }</dev/null; {}; }\"",
            ": \"${ { echo a; }>&2; {}; }\"",
            ": \"${ time -p { echo a; }; {}; }\"",
            ": \"${ time -- { echo a; }; {}; }\"",
            ": \"${ time -p -- { echo a; }; {}; }\"",
            ": \"${ {\\\n echo a; }; {}; }\"",
            ": \"${ {\\\n\\\n echo a; }; {}; }\"",
            ": \"${ { echo a; }\\\n; {}; }\"",
            ": \"${ { echo a; }\\\n>/dev/null; {}; }\"",
            ": \"${ coproc N { echo a; }; {}; }\"",
            ": \"${ coproc \"N\" { echo a; }; {}; }\"",
            ": \"${ function \"f\" { echo a; }; {}; }\"",
            ": \"${ f () { echo a; }; {}; }\"",
            ": \"${ f() if { echo a; }; then :; fi; {}; }\"",
            ": \"${ for x do { echo a; }; done; {}; }\"",
            ": \"${ for ((;;)) { echo a; }; {}; }\"",
            ": \"${ if { echo a; }; then :; fi; {}; }\"",
        ],
    );
}

#[test]
fn r16_braces_that_are_plain_words() {
    all_denied(
        "Bash",
        &[
            ": \"${ echo coproc {; } # \"; {}",
            ": \"${ echo function x {; } # \"; {}",
            ": \"${ echo time -p {; } # \"; {}",
            ": \"${ \"function\" x {; } # \"; {}",
            ": \"${ A=1 {; } # \"; {}",
            ": \"${ >/dev/null {; } # \"; {}",
            ": \"${ time \"-p\" {; } # \"; {}",
            ": \"${ coproc A=1 {; } # \"; {}",
            ": \"${ coproc N M {; } # \"; {}",
            ": \"${ echo $(true) {; } # \"; {}",
            ": \"${ a=() {; } # \"; {}",
        ],
    );
}

#[test]
fn r16_split_array_assignments() {
    all_denied(
        "Bash",
        &[
            "echo $(a=\\\n([1<<X\n]=5); {})",
            "echo $(a=\\\n([1<<X\n]=5)\n{}\n)",
            "a=\\\n([1<<X\n]=5); {}",
            "a=\\\n([1<<X\n]=5)\n{}",
            "echo $(a+=\\\n\\\n([1<<X\n]=5); {})",
        ],
    );
    allows("Bash", &["a=\\\n([1<<X\n]=5); echo ok"]);
}

#[test]
fn r16_options_that_fish_does_not_know() {
    all_denied("Bash", &["fish -Z -c '{}'", "fish --what -c '{}'"]);
    asks(
        "Bash",
        "",
        &["fish -Z -c 'echo ok'", "fish --what -c 'echo ok'"],
    );
    allows(
        "Bash",
        &[
            "fish -N -c 'echo ok'",
            "fish --no-config --command='echo ok'",
        ],
    );
    assert_ne!(pushes("fish -Z -c 'git push origin main'"), "allow");
}

#[test]
fn r16_programs_that_start_git() {
    for start in [
        "doas",
        "doas -u root",
        "stdbuf -oL",
        "stdbuf -o L",
        "setsid",
        "setsid -wf",
        "ionice -c 3",
        "ionice --class=3",
        "builtin command",
        "builtin exec",
        "coproc",
        "time -p",
        "time --",
        "sudo stdbuf -oL setsid",
        "if",
        "while",
        "until",
        "true; {",
    ] {
        for git in [
            "git",
            "g\"\"it",
            "g\\it",
            "'git'",
            "gi\\\nt",
            "/usr/bin/g\\it",
            "$'git'",
        ] {
            let push = format!("{start} {git} push origin main");
            assert_ne!(pushes(&push), "allow", "{push}");
        }
        assert_eq!(
            pushes(&format!("{start} git push origin main")),
            "deny",
            "{start}"
        );
        assert_eq!(
            pushes(&format!("{start} git push origin topic")),
            "allow",
            "{start}"
        );
    }
    for git in [
        "g\"\"it",
        "g\\it",
        "'g'it",
        "g\\i\\t",
        "\\git",
        "/usr/bin/g\\it",
    ] {
        assert_eq!(pushes(&format!("{git} push origin main")), "deny", "{git}");
        assert_eq!(
            pushes(&format!("bash -c '{git} push origin main'")),
            "deny",
            "{git}"
        );
    }
    assert_eq!(pushes("if git push origin main; then echo ok; fi"), "deny");
    assert_eq!(
        pushes("\"C:\\Program Files\\Git\\bin\\git.exe\" push origin main"),
        "deny"
    );
    // Bash joins the lines, and PowerShell runs the second one.
    for push in [
        "git push \\\n origin main",
        "git \\\n push origin \\\r\n main",
        "sudo \\\n git push origin main",
        "bash -c 'git push \\\n origin main'",
        "cd C:\\\ngit push origin main",
        "git checkout main \\\n && git push origin main",
    ] {
        assert_eq!(pushes(push), "deny", "{push}");
    }
    assert_eq!(pushes("git push \\\n origin topic"), "allow");
    // Only the whole option name takes an attached value.
    assert_eq!(pushes("ionice --classic=3 git push origin main"), "unclear");
    assert_eq!(pushes("ionice --class=3 ls"), "allow");
}
