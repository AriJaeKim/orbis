//! Regressions for option spellings, line breaks within an operator and array elements
//! that hid a command from the guard.
#![forbid(unsafe_code)]

use super::r11::{all_denied, asks};
use super::r4::{allows, denies, READ, REPO};
use super::*;
use std::time::{Duration, Instant};

#[test]
fn r14_powershell_reads_unknown_options_as_a_command() {
    for tool in ["Bash", "PowerShell"] {
        denies(
            tool,
            REPO,
            &[
                "powershell.exe -NoProfile '-c:;Remove-Item ~/.fleet-watch/x'",
                "powershell.exe -NoProfile '-c=;Remove-Item ~/.fleet-watch/x'",
                "powershell.exe '/c:;Remove-Item ~/.fleet-watch/x'",
                "pwsh -NoProfile '-f:;Remove-Item ~/.fleet-watch/x'",
                "pwsh '-w:Hidden;Remove-Item ~/.fleet-watch/x'",
                "pwsh '-Unknown;Remove-Item ~/.fleet-watch/x'",
            ],
        );
        denies(
            tool,
            READ,
            &[
                "pwsh '-NoProfile:;cat ~/.ssh/id_rsa'",
                "pwsh '-Unknown;cat ~/.ssh/id_rsa'",
            ],
        );
        asks(tool, "", &["pwsh -Unknown x"]);
        allows(tool, &["pwsh -NoProfile -Command Get-Date"]);
    }
}

#[test]
fn r14_line_breaks_within_an_operator() {
    all_denied(
        "Bash",
        &[
            "(\\\n(1<<X))\n{}\nX",
            "(\\\n\\\n(1<<X))\n{}\nX",
            "for (\\\n(;;1<<X)); do break; done\n{}\nX",
            "echo $((\\\n1<<X))\n{}\nX",
            "echo $(\\\n(1<<X))\n{}\nX",
            "echo $((1<<X)\\\n)\n{}\nX",
            "echo \"$\\\n({})\"",
            "echo $\\\n({})",
            "echo \"$\\\n{x:-$({})}\"",
            "bash -c 'echo \"$\\\n({})\"'",
            "echo \"$(echo \"$\\\n({})\")\"",
            "cat <<EOF\n$\\\n({})\nEOF",
            "cat <<EOF\n$\\\n{x:-$({})}\nEOF",
            "cat <\\\n<EOF\n'\nEOF\n{}\n: '",
            "cat <<\\\n-EOF\n'\n\tEOF\n{}\n: '",
            "cat <\\\n<<X\n{}\nX",
            "cat <<\\\n<X\n{}\nX",
            "cat <\\\n({})",
            "echo $\\\n[1<<X]\n{}\nX]",
            "a\\\n[1<<X]=5\n{}\nX]=5",
            "a[1<<X]\\\n=5\n{}\nX]=5",
        ],
    );
    allows(
        "Bash",
        &[
            "echo \"$\\\n(date)\"",
            "(\\\n(1 << 2))\necho ok",
            "cat <\\\n<EOF\nhello\nEOF",
            "git status \\\n  --short \\\n  -b",
        ],
    );
}

#[test]
fn r14_array_elements_after_a_prefix() {
    for prefix in [
        ">/dev/null",
        "2>&1",
        "<<<q",
        "{fd}>o",
        ">/dev/null b=1",
        "time",
        "time -p",
        "time --",
        "! time",
        "coproc",
    ] {
        let text = format!("{prefix} a[1<<X]=5\n{{}}\nX]=5");
        let nested = format!("echo $({text}\n)");
        all_denied("Bash", &[&text, &nested]);
    }
}

#[test]
fn r14_heredoc_scripts() {
    for (file, run) in [
        ("/tmp/x.sh", ". -- /tmp/x.sh"),
        ("/tmp/x.sh", "source -- /tmp/x.sh"),
        ("/dev/shm/x.sh", "/dev/shm/x.sh"),
        ("/dev/shm/x.sh", "chmod +x /dev/shm/x.sh && /dev/shm/x.sh"),
    ] {
        let text = format!("cat > {file} <<'EOF'\n{{}}\nEOF\n{run}");
        all_denied("Bash", &[&text]);
    }
    allows("Bash", &["cat > /dev/null <<'EOF'\nhello\nEOF"]);
}

#[test]
fn r14_programs_that_run_a_command() {
    all_denied(
        "Bash",
        &[
            "su -lc '{}'",
            "su -c'{}'",
            "su --command='{}'",
            "su --command '{}' root",
            "su root -c '{}'",
            "su - root -c '{}'",
            "setsid {}",
            "setsid -w {}",
            "ionice -c 3 {}",
            "ionice -c3 -n 7 {}",
            "coproc {}",
            "eval -- '{}'",
        ],
    );
    denies(
        "Bash",
        REPO,
        &["builtin eval 'rm ~/.fleet-watch/hooks.json'"],
    );
    asks(
        "Bash",
        "",
        &[
            "su --what 'x'",
            "fish -c \"echo '\\\\'' ; rm ~/.fleet-watch/hooks.json #'\"",
        ],
    );
    allows(
        "Bash",
        &["ionice -c 3 ls", "setsid ls", "fish -c 'echo ok'"],
    );
}

#[test]
fn r14_unclosed_brackets_take_bounded_time() {
    let start = Instant::now();
    for unit in ["(", "; $[ ", "; ((", "; a[ ", "; $\\\n("] {
        let text = unit.repeat(32 * 1024 / unit.len()) + "\n";
        for tool in ["Bash", "PowerShell"] {
            let out = &decision(tool, &text)["hookSpecificOutput"];
            assert_ne!(out["permissionDecision"], "allow", "{tool} {unit:?}");
        }
    }
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_secs(20), "{elapsed:?}");
}

#[test]
fn r14_commands_between_braces() {
    all_denied(
        "Bash",
        &[
            ": ${ {}; }",
            ": ${\t{}; }",
            ": ${\n{}\n}",
            ": ${|{}; }",
            ": ${({}) }",
            ": ${\\\n {}; }",
            ": \"${ {}; }\"",
            ": \"$\\\n{ {}; }\"",
            "echo $(( ${ {}; echo 1; } ))",
            "echo $(echo \"${\n{}\n}\")",
            "echo ${x:-${ {}; }}",
            "cat <<EOF\n${\n{}\n}\nEOF",
        ],
    );
    asks("Bash", "", &["echo ${ date; }"]);
    allows(
        "Bash",
        &[
            "echo ${x} ${#x} ${x:-a b} ${x[@]} ${!x} ${(f)x}",
            "echo '${ date; }'",
        ],
    );
}
