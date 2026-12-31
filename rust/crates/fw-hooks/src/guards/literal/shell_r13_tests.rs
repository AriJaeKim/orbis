//! Regressions for commands that only some shells or some option spellings reveal.
#![forbid(unsafe_code)]

use super::r11::{all_denied, asks};
use super::r4::{allows, denies, REPO};
use super::*;
use std::time::{Duration, Instant};

#[test]
fn r13_arithmetic_commands_in_bash() {
    all_denied(
        "Bash",
        &[
            "((1<<X;))\n{}\nX",
            "((1<<X #))\n{}\nX\n))",
            "if ((1<<X;)); then :; fi\n{}\nX",
            "for ((;;1<<X #)); do break; done\n{}\nX",
            "for \\\n((;;1<<X)); do break; done\n{}\nX",
            "f\\\nor ((;;1<<X)); do break; done\n{}\nX",
            "((1<<X\n))\n{}\nX",
            "(( 1 # )); {}",
            "echo $((1<<X #))\n{}\nX\n))",
            "echo $(((1<<X;))\n{}\nX\n)",
            "((1<<X $( # ))\n) ))\n{}\nX",
            "((1<<X $(case a in a) echo 2;; esac) ))\n{}\nX",
            "((1<<X `case a in a) echo 2;; esac` ))\n{}\nX",
            "bash -c '((1<<X;))\n{}\nX'",
        ],
    );
}

#[test]
fn r13_arithmetic_commands_in_dash() {
    all_denied(
        "Bash",
        &[
            "(( cat <<EOF\n'\nEOF\n{}\ncat <<EOF2\n'\nEOF2\n))",
            "echo $( (( cat <<EOF\n'\nEOF\n{}\ncat <<EOF2\n'\nEOF2\n)) )",
            "((cat <<EOF))\n'\nEOF\n{}\n: '",
            "((cat <<EOF #))\n'\nEOF\n{}\n: '\n))",
            "echo $(( ({}) # ))\n))",
            "(( ({}) # ))\n))",
        ],
    );
    allows(
        "Bash",
        &[
            "((1 << 2))\necho ok",
            "((i = 1 << 4)); echo $i",
            "((\n  a = 1,\n  b = a << 2\n))\necho \"$b\"",
            "echo $((\n  (1 << 20) + 1\n))",
            "for ((i = 0; i < (1 << 2); i++)); do echo $i; done\necho ok",
            "for \\\n((i = 0; i < 3; i++)); do echo $i; done",
            "((a; b)); echo ok",
            "x=$((16#ff)); ((x > 3)) && echo big",
        ],
    );
}

#[test]
fn r13_subscripts_in_shells_without_arrays() {
    all_denied(
        "Bash",
        &[
            "a[0; {} ; : ]",
            "a[1 || {} ]=5",
            "sh -c 'a[0; {} ; : ]'",
            "zsh -c 'a[1 || {} ]=5'",
            "echo $[0; {} ; : ]",
            "$[0; {} ; : ]",
            "echo $(a[0; {} ; : ])",
            "a[1 << 2]=5 {}",
            "a[1<<2]=5\n{}",
            "a[1<<2]=5\n'\n2]=5\n{}\n: '",
        ],
    );
    allows(
        "Bash",
        &[
            "a[1<<2]=5",
            "a[1 << 2]=5",
            "a[1 << 2]=5\necho ok",
            "echo $[1<<2]",
            "echo $[1<<2]\necho ok",
            "a[i + 1]=5; echo ${a[i + 1]}",
            "a=([1<<2]=5)\necho ok",
        ],
    );
}

#[test]
fn r13_nested_shell_options() {
    all_denied(
        "Bash",
        &[
            "zsh -oerrexit -c '{}'",
            "zsh -coerrexit '{}'",
            "zsh -oerrexit -co pipefail '{}'",
            "zsh --emulate sh -c '{}'",
            "fish --init-command '{}'",
            "fish --init-command='{}'",
            "fish -C '{}' -c 'echo ok'",
            "fish -c '{}' -c 'echo ok'",
            "fish -iC '{}'",
            "fish -ic'{}'",
            "fish -iC'{}'",
            "fish -d 3 -c '{}'",
            "fish --debug 3 --comm '{}'",
            "mksh -T /dev/tty1 -c '{}'",
            "mksh -T - -c '{}'",
            "mksh -oerrexit -c '{}'",
            "bash -rcfile /dev/null -c '{}'",
            "bash -noprofile -norc -c '{}'",
            "zsh -oerrexit <<'EOF'\n{}\nEOF",
            "fish -C 'source' -d 3 <<'EOF'\n{}\nEOF",
        ],
    );
    for tool in ["Bash", "PowerShell"] {
        denies(
            tool,
            REPO,
            &[
                "pwsh -nop -c 'rm ~/.fleet-watch/x'",
                "pwsh -nol -noni -noe -Com 'rm ~/.fleet-watch/x'",
                "pwsh -ex Bypass -c 'rm ~/.fleet-watch/x'",
                "pwsh -ep Bypass -comma 'rm ~/.fleet-watch/x'",
                "powershell -w hidden -c 'rm ~/.fleet-watch/x'",
                "pwsh -wd C:/work -c 'rm ~/.fleet-watch/x'",
                "pwsh -i -c 'rm ~/.fleet-watch/x'",
                "pwsh -inp Text -o Text -v 5.1 -c 'rm ~/.fleet-watch/x'",
                "pwsh -CommandWithArgs 'rm ~/.fleet-watch/x' a",
                "pwsh /nop /c 'rm ~/.fleet-watch/x'",
                "pwsh -nop 'rm ~/.fleet-watch/x'",
            ],
        );
    }
    allows(
        "Bash",
        &[
            "pwsh -NoProfile",
            "pwsh",
            "pwsh -nop -f build.ps1",
            "pwsh /opt/build.ps1",
            "pwsh -nop -ex Bypass -c 'Get-Date'",
            "fish -C 'echo ok' x.fish",
            "zsh -oerrexit x.sh",
            "zsh --emulate sh -c 'echo ok'",
        ],
    );
    asks(
        "Bash",
        "shell-syntax",
        &["pwsh -Unknown x", "bash -c", "pwsh -ExecutionPolicy"],
    );
}

#[test]
fn r13_powershell_stop_parsing_spellings() {
    for token in [
        "echo -`-%",
        "echo --`%",
        "echo `--%",
        "echo -\"-%\"",
        "echo -'-%'",
        "echo --'%'",
        "& --%",
        ". --%",
        "& '--%'",
        "echo ''--%",
        "echo (1)--%",
        "echo @--%",
        "echo ,--%",
        "echo a; `--%",
    ] {
        let form = format!("{token} '\n{{}}\n#'");
        all_denied("PowerShell", &[&form]);
    }
    // Here `--%` is an ordinary value, so the `;` after it ends the command.
    all_denied(
        "PowerShell",
        &[
            "echo '--%' a; {}",
            "echo \"--%\" a; {}",
            "echo a, --% b; {}",
            "echo 1, <#x#> --% b; {}",
            "echo -a:--% b; {}",
            "echo > --% b; {}",
            "echo $x--% b; {}",
        ],
    );
    allows(
        "PowerShell",
        &[
            "echo '--%' '\nrm ~/.fleet-watch/x\n#'",
            "echo \"--%\" '\nrm ~/.fleet-watch/x\n#'",
            "git log --`% --format=%H",
        ],
    );
}

#[test]
fn r13_heredoc_files_with_unknown_names() {
    all_denied(
        "Bash",
        &[
            "F=/tmp/x.sh; cat > \"$F\" <<'EOF'\n{}\nEOF\nbash /tmp/x.sh",
            "cat > /tmp/x.sh <<'EOF'\n{}\nEOF\nchmod +x /tmp/x.sh; /tmp/x.*",
            "N=x; cat > /tmp/$N.sh <<'EOF'\n{}\nEOF\nbash /tmp/x.sh",
            "F=/tmp/x.sh; cat > \"$F\" <<'EOF'\n{}\nEOF\nchmod +x $F; /tmp/x.sh",
            "F=/tmp/x.sh; tee $F <<'EOF'\n{}\nEOF\nenv -i /tmp/x.sh",
            "cat > /tmp/x.sh <<'EOF'\n{}\nEOF\nchmod +x /tmp/x.sh; timeout 5 /tmp/?.sh",
            "cat > \"${F/a/b}\" <<'EOF'\n{}\nEOF\nbash /tmp/x.sh",
        ],
    );
    allows(
        "Bash",
        &[
            "cat > \"$F\" <<'EOF'\nrm ~/.fleet-watch/x\nEOF\necho done",
            "cat > \"$F\" <<'EOF'\nrm ~/.fleet-watch/x\nEOF\n[ -s \"$F\" ] && cat \"$F\"",
            "cat > \"$D/notes.md\" <<'EOF'\nrm ~/.fleet-watch/x\nEOF\nbash build.sh",
            "cat > notes.md <<'EOF'\nrm ~/.fleet-watch/x\nEOF\n[ -f notes.md ] && ls *.md",
        ],
    );
}

#[test]
fn r13_unicode_blanks_in_powershell() {
    for blank in ['\u{a0}', '\u{85}', '\u{2003}', '\u{3000}', '\u{b}', '\u{c}'] {
        denies(
            "PowerShell",
            REPO,
            &[&format!("Remove-Item{blank}~/.fleet-watch")],
        );
        denies(
            "Bash",
            REPO,
            &[&format!("pwsh -c 'Remove-Item{blank}~/.fleet-watch'")],
        );
    }
}

#[test]
fn r13_disputed_brackets_are_read_in_bounded_time() {
    let nested = |open: &str, close: &str, depth: usize| {
        format!("{}:{}\necho ok", open.repeat(depth), close.repeat(depth))
    };
    let commands = [
        "((1<<X;)) ; ".repeat(3000),
        "(( a # ))\n".repeat(3000),
        "a[1 || 2]=5 ; ".repeat(3000),
        "a[ ".repeat(12000),
        "for \\\n((;;)) ".repeat(2500),
        "((esac ".repeat(5000),
        nested("echo $( ((1;", ")) )", 12),
        nested("(( cat <<E\n'\nE\n", "\n))", 12),
        nested("echo $(a[1;$(", ")]=5)", 10),
        nested("sh -c \"$((1;", "))\"", 10),
    ];
    for command in &commands {
        let start = Instant::now();
        let _ = inspect(command, None, false);
        let took = start.elapsed();
        assert!(
            took < Duration::from_secs(10),
            "{took:?}: {:.60}",
            command.escape_debug().to_string()
        );
    }
}
