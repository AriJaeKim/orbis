//! Fifteenth review round: operators that are split twice, commands in `${ ...; }`,
//! options that Windows PowerShell does not know, and bundled short flags.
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
        _ => "stop",
    }
}

#[test]
fn r15_operators_split_twice() {
    all_denied(
        "Bash",
        &[
            "echo $\\\n(\\\n(1<<A\n))\n{}\nA\n))",
            "echo \"$\\\n(\\\n(1<<X))\"\n{}\nX",
            "echo $(echo $\\\n(\\\n(1<<X))\n{}\nX\n)",
            "(\\\n(\\\n1<<X))\n{}\nX",
            "(\\\n\\\n(1<<X))\n{}\nX",
            "cat <\\\n<\\\n-A\nx\nA\n{}\n-A",
            "cat <\\\n<\\\n-EOF\n'\n\tEOF\n{}\n#'",
            "cat <\\\n<\\\n<A\n{}\nA",
            "( ((1))\\\n\\\n\\\n\\\n\\\n\\\n)\ncat <<EOF\n'\nEOF\n{}\n#'",
        ],
    );
    allows("Bash", &["cat <\\\n<\\\n-EOF\n\thello\n\tEOF"]);
}

#[test]
fn r15_commands_between_braces() {
    all_denied(
        "Bash",
        &[
            ": ${ {} # '\n}",
            ": ${\n# '\n{}\n}",
            ": \"${ echo '}'; {}; }\"",
            ": \"${ echo a }; {}; }\"",
            ": \"${ { echo a; }; {}; }\"",
            ": \"${ f() { echo a; }; {}; }\"",
            ": \"${ coproc { echo a; }; {}; }\"",
            ": \"${ cat <<A\n}\nA\n{}\n}\"",
            ": ${ {}",
        ],
    );
    denies("Bash", REPO, &[": ${(echo>~/.fleet-watch/hooks.json)}"]);
    denies(
        "Bash",
        READ,
        &[": ${(cat<~/.ssh/id_rsa)}", ": ${(cat)<~/.ssh/id_rsa}"],
    );
    asks("Bash", "", &["echo ${ date; }", "echo \"${ date; }\""]);
    allows(
        "Bash",
        &["echo ${(f)name} ${(@k)map} \"${(f)x}\"", "echo '${ x }'"],
    );
}

#[test]
fn r15_options_new_to_windows_powershell() {
    for option in [
        "-SettingsFile",
        "-CustomPipeName",
        "-ConfigurationFile",
        "-login",
        "-login -ep",
        "-v",
        "-Version",
        "-Interactive -ep",
    ] {
        for tool in ["Bash", "PowerShell"] {
            let start = format!("powershell.exe -NoProfile {option}");
            let delete = format!("{start} ';Remove-Item ~/.fleet-watch/hooks.json'");
            denies(tool, REPO, &[&delete]);
            denies(tool, READ, &[&format!("{start} ';cat ~/.ssh/id_rsa'")]);
            let push = format!("{start} ';git push --force origin main'");
            assert_ne!(pushes(&push), "allow", "{push}");
        }
    }
    for tool in ["Bash", "PowerShell"] {
        allows(
            tool,
            &[
                "powershell -Version 5.1 -NoProfile -Command Get-Date",
                "powershell -NoProfile -WorkingDirectory C:/work -Command Get-Date",
                "pwsh -NoProfile -SettingsFile x.json -Command Get-Date",
            ],
        );
    }
}

#[test]
fn r15_quotes_of_fish() {
    let hidden = r#"fish -c "echo '\' ; echo ' ; git push origin main #'""#;
    assert_ne!(pushes(hidden), "allow");
    assert_eq!(pushes("fish -c 'echo ok'"), "allow");
    // The text is still read, and the rest needs approval.
    denies(
        "Bash",
        REPO,
        &[r#"fish -c "echo '\\'; rm ~/.fleet-watch/x""#],
    );
    asks("Bash", "", &[r#"fish -c "echo '\\'""#]);
}

#[test]
fn r15_programs_that_run_a_command() {
    all_denied(
        "Bash",
        &[
            "setsid -wf {}",
            "setsid -cfw {}",
            "ionice -tc3 {}",
            "ionice -tc 3 {}",
            "ionice -ttn7 {}",
            "ionice --class 3 {}",
            "ionice --class=3 --classdata=1 {}",
            "ionice --ignore {}",
            "cat > x.sh <<'EOF'\n{}\nEOF\n. -p . x.sh",
            "cat > x.sh <<'EOF'\n{}\nEOF\nsource -p . x.sh",
        ],
    );
    asks(
        "Bash",
        "",
        &["setsid -wx ls", "ionice -tx3 ls", ". --what x.sh"],
    );
    allows(
        "Bash",
        &["setsid -wf ls", "ionice -tc3 ls", ". -p . x.sh", ". ./x.sh"],
    );
}
