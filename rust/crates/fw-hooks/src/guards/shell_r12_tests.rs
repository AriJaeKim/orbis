//! Twelfth review round, through the live hook: carriage returns, disputed heredoc
//! ends, comments in arithmetic, and heredocs that reach a shell through a file.
#![forbid(unsafe_code)]

use super::r4::{REPO, allows, denies};
use super::r11::{all_denied, asks};
use super::*;

#[test]
fn r12_carriage_returns_are_text_to_a_posix_shell() {
    all_denied(
        "Bash",
        &[
            ": #\r cat <<X\n{}\nX",
            "echo $(: #\r cat <<X\n{}\nX\n)",
            ": \x0c#; {}",
            ": \r#; {}",
            "echo $(: \r#; {})",
            // The Bash of Git for Windows drops them.
            "sudo \r {}",
            "{}\r\n",
        ],
    );
    allows(
        "Bash",
        &["echo a\r\necho b # it's fine\r\nif true; then\r\n  echo c\r\nfi\r\n"],
    );
}

#[test]
fn r12_heredoc_delimiters_with_carriage_returns() {
    all_denied(
        "Bash",
        &[
            "cat <<EOF\nEOF\r\ncat <<X\nEOF\n{}\nX",
            "cat <<EOF\nE\rOF\n{}\nEOF",
            "cat <<EOF\nx\\\r\nEOF\n{}\nEOF",
            "echo $(cat <<EOF\nEOF\r\ncat <<X\nEOF\n{}\nX\n)",
            "cat <<EOF\r\nx\nEOF\n{}\nEOF\r\n",
        ],
    );
    asks(
        "Bash",
        "shell-syntax",
        &[
            "cat <<EOF\r\nx\nEOF\necho ok\n",
            "cat <<EOF\nEOF\r\necho ok\nEOF\n",
        ],
    );
    allows(
        "Bash",
        &[
            "cat <<EOF\r\nit's\r\nEOF\r\necho ok\r\n",
            "cat <<'EOF' > notes.md\r\nit's\r\nEOF\r\necho ok\r\n",
        ],
    );
}

#[test]
fn r12_disputed_heredoc_ends_are_read_both_ways() {
    denies(
        "Bash",
        REPO,
        &["sh -c \"cat <<EOF\n\\\\ \\\nEOF\nrm -rf ~/.fleet-watch\nEOF\n\""],
    );
    let long = "x".repeat(70);
    let bodies = [
        "\\\\ \\".to_owned(),
        "$HOME \\".to_owned(),
        "$(echo) \\".to_owned(),
        "`echo` \\".to_owned(),
        format!("{long}\\"),
        "\\$x \\".to_owned(),
    ];
    for body in bodies {
        all_denied(
            "Bash",
            &[
                &format!("cat <<EOF\n{body}\nEOF\n{{}}\nEOF\n"),
                &format!("echo $(cat <<EOF\n{body}\nEOF\n{{}}\nEOF\n)"),
                &format!("echo $(cat <<EOF\n{body}\nEOF\n)\n{{}}\nEOF\n)"),
            ],
        );
    }
    all_denied(
        "Bash",
        &[
            // Bash looks for the delimiter before it reads the substitution.
            "cat <<EOF\n$(cat <<'X'\nEOF\n{}\nX\n)\nEOF",
            "cat <<EOF\n${x:-\nEOF\n{}\nEOF\n}\nEOF",
            "cat <<EOF\n`cat <<'X'\nEOF\n{}\nX\n`\nEOF",
            "echo $(cat <<EOF\n$(cat <<'X'\nEOF\n{}\nX\n)\nEOF\n)",
            // Bash joins these lines to the delimiter. Dash does not.
            "cat <<EOF\nEOF\\\n\n{}\nEOF",
            "cat <<EOF\nE\\\nOF\ncat <<'X'\nEOF\n{}\nX",
            "cat <<-EOF\n\t\\\n\tEOF\ncat <<'X'\nEOF\n{}\nX",
            // The brace reading follows each of them too.
            "cat <<EOF\n$x \\\nEOF\n{ {}; }\nEOF",
        ],
    );
    // More of them than nested commands may go deep.
    let many = "cat <<EOF\nx \\\nEOF\necho\nEOF\n".repeat(8);
    all_denied("Bash", &[&format!("{many}cat <<EOF\nx \\\nEOF\n{{}}\nEOF")]);
}

#[test]
fn r12_each_reading_starts_in_the_same_directory() {
    let cmd = "cat <<EOF\nx \\\nEOF\nrm hooks.json\nEOF\ncd /tmp";
    let cwd = Some("C:/work/.fleet-watch");
    assert_eq!(inspect(cmd, cwd, false), Some(Finding::SelfRepo));
    assert_eq!(inspect(cmd, Some("C:/work"), false), Some(Finding::Syntax));
}

#[test]
fn r12_comments_and_separators_in_arithmetic() {
    all_denied(
        "Bash",
        &[
            "case x in x) echo $(( ({}) # ))\n)) ;; esac",
            "echo $(( ({}) # ))\n))",
            "\"${x:-$(( ({}) # ))\n))}\"",
            "echo \"$(( ({}); echo ))\"",
            "(( ({}) # ))\n))",
            "echo $( (( ({}) # ))\n)) )",
        ],
    );
    allows(
        "Bash",
        &[
            "echo $(( 16#ff + (1 << 2) ))",
            "echo $(for ((i = 0; i < (1 << 2); i++)); do echo $i; done)",
            "echo $(( (a & b) | (c << 2) ))",
            "echo ${#x} $(( ${#x} << 2 ))",
        ],
    );
}

#[test]
fn r12_powershell_stop_parsing() {
    denies(
        "PowerShell",
        REPO,
        &[
            "echo --% \u{201c}a\" | Remove-Item ~/.fleet-watch",
            "echo --% \u{201c}a\" && Remove-Item ~/.fleet-watch",
        ],
    );
    all_denied(
        "PowerShell",
        &[
            "echo --% \"a\u{201d} | {}",
            "echo --% \u{201e}a\u{201c} && {}",
            "echo \u{2013}-% ; {}",
            "echo \u{2014}-% ; {}",
            "echo \u{2015}-% ; {}",
        ],
    );
    denies(
        "PowerShell",
        super::r4::CONFIG,
        &["echo \u{2014}-% ; Set-Content AGENTS.md pwn"],
    );
}

#[test]
fn r12_heredocs_run_from_a_file() {
    all_denied(
        "Bash",
        &[
            "cat > /tmp/x.sh <<'EOF'\n{}\nEOF\nbash /tmp/x.sh",
            "cat <<'EOF' > /tmp/x.sh && bash /tmp/x.sh\n{}\nEOF",
            "cat > f <<'EOF'\n{}\nEOF\n. f",
            "cat > f <<'EOF'\n{}\nEOF\nsource ./f",
            "tee f <<'EOF'\n{}\nEOF\nsh f",
            "sudo tee -a /tmp/f >/dev/null <<'EOF'\n{}\nEOF\nsudo bash -x /tmp/f",
            "cat > f <<'EOF'\n{}\nEOF\nchmod +x f; ./f",
            "cat > f <<'EOF'\n{}\nEOF\nchmod +x f && nohup ./f &",
            "cat > /tmp/f <<'EOF'\n{}\nEOF\ncd /tmp; bash f",
            "F=/tmp/f; cat > $F <<'EOF'\n{}\nEOF\nbash \"$F\"",
            "cat > a <<'EOF'\n{}\nEOF\nmv a b; bash b",
            "dd of=f <<'EOF'\n{}\nEOF\nbash f",
            "cat > f <<'EOF'\n{}\nEOF\nbash -c 'bash f'",
            "bash -c 'cat > f' <<'EOF'\n{}\nEOF\nbash f",
            "cat > f <<'EOF'\n{}\nEOF\nBASH_ENV=f bash -c :",
            "cat > f <<'EOF'\n{}\nEOF\nbash --rcfile f -i",
            "cat > x.ps1 <<'EOF'\n{}\nEOF\npwsh -File x.ps1",
            "cat > x.ps1 <<'EOF'\n{}\nEOF\npwsh -c '& ./x.ps1'",
            "(cat > f <<'EOF'\n{}\nEOF\n); bash f",
        ],
    );
    denies(
        "Bash",
        REPO,
        &[
            "pwsh -c 'pwsh' <<'EOF'\nRemove-Item ~/.fleet-watch\nEOF",
            "pwsh -Command '& pwsh -NoProfile -' <<'EOF'\nRemove-Item ~/.fleet-watch\nEOF",
            "pwsh -c 'iex ([Console]::In.ReadToEnd())' <<'EOF'\nRemove-Item ~/.fleet-watch\nEOF",
        ],
    );
    all_denied("Bash", &["pwsh -c 'bash' <<'EOF'\n{}\nEOF"]);
    allows(
        "Bash",
        &[
            "cat > notes.md <<'EOF'\nrm ~/.fleet-watch/hooks.json\nEOF\nbash build.sh",
            "cat > x.py <<'EOF'\nprint(\"it's\")\nEOF\npython3 x.py",
            "cat > x.sh <<'EOF'\nset -e\necho \"it's fine\"\nEOF\nbash x.sh",
        ],
    );
}

#[test]
fn r12_every_shell_is_inspected() {
    for shell in [
        "sh", "bash", "rbash", "dash", "ash", "zsh", "ksh", "mksh", "fish", "csh", "tcsh",
    ] {
        all_denied(
            "Bash",
            &[
                &format!("{shell} -c '{{}}'"),
                &format!("/usr/bin/{shell} -c '{{}}'"),
                &format!("busybox {shell} -c '{{}}'"),
                &format!("{shell} <<'EOF'\n{{}}\nEOF"),
            ],
        );
    }
    all_denied(
        "Bash",
        &[
            "fish -c'{}'",
            "fish --command='{}'",
            "fish --command '{}'",
            "fish -C '{}'",
        ],
    );
}

#[test]
fn r12_nested_disputes_are_read_in_bounded_time() {
    let nest = |open: &str, close: &str, line_end: &str| {
        (0..14).fold("echo".to_owned(), |inner, i| {
            format!("echo {open}cat <<E{i}{line_end}\nx \\\nE{i}\n{inner}\nE{i}\n){close}")
        })
    };
    let start = std::time::Instant::now();
    for command in [
        nest("$(", "", ""),
        nest("\"$(", "\"", "\r"),
        nest("<(", "", "\r"),
    ] {
        let found = inspect(&command, None, false);
        assert_eq!(found, Some(Finding::ParserBudgetExceeded));
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}
