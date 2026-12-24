//! Twenty-seventh review round: PowerShell's own rules decide what PowerShell runs, nothing
//! past a limit is taken for harmless, and a loop may have braces instead of `do ... done`.
use super::r17::pushes;
use std::time::{Duration, Instant};

/// Each text acts on `main`, and with `topic` in its place it is allowed.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_eq!(pushes(&text), "allow", "{text:?}");
    }
}

fn denies(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
    }
}

/// Only PowerShell reads these so.
fn denies_in_powershell(texts: &[&str]) {
    denies(texts);
}

fn all_allowed(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r27_powershell_has_its_own_quotes() {
    denies_in_powershell(&[
        // A backslash escapes nothing.
        r#"git >$($_="\"; $_=")"; $null) push origin main; $_="\""#,
        r#"git >$($_="\"; $_=")"; $null) push origin main"#,
        r#"git >$("\"; ")"; 1) push origin main"#,
        r#"git >$('\'; ')'; 1) push origin main"#,
        r"git >a\ push origin main",
        // A backtick does, and so does a second quote.
        r#"git >$("`")"; 1) push origin main"#,
        r#"git >$(""")"; 1) push origin main"#,
        r#"git >$("""`")"; 1) push origin main"#,
        "git >$(${a`})}; $null) push origin main",
        "git >$(${a`}(}; $null) push origin main",
        // Curly quotes are as good as straight ones.
        "git >$(\u{201c})\u{201d}; 1) push origin main",
        "git >$(\u{2018})\u{2019}; 1) push origin main",
        "git >$('\u{2019}')'; 1) push origin main",
        "git >$(\"\u{201c}\")\"; 1) push origin main",
        "git >$(@'\n)'\n'@; 1) push origin main",
        "git >$(@\"\n)\"\n\"@; 1) push origin main",
        // Comments may stand before the name of a file, and after it.
        "git ><# ) #>a push origin main",
        "git > <# ( #> a push origin main",
        "git > <# ' #> a push origin main",
        "git >a <# \" #> push origin main",
        "git >$(1 <# ) #>) push origin main",
    ]);
}

#[test]
fn r27_powershell_comments_follow_a_value() {
    denies_in_powershell(&[
        "git >$(\"a\"# )\n) push origin main",
        "git >$('a'# )\n) push origin main",
        "git >$(1# )\n) push origin main",
        "git >$({1}# )\n) push origin main",
        "git >$((1)# )\n) push origin main",
        "git >$($x# )\n) push origin main",
        "git >$(${x}# )\n) push origin main",
        "git >$(@(1)# )\n) push origin main",
        "git >$(@{}# )\n) push origin main",
        "git >$($x[0]# )\n) push origin main",
        "git >$($x.a# )\n) push origin main",
        "git >$([int]# )\n) push origin main",
        "git >$(\"a\"# (\n) push origin main",
        "git >$(!# )\n$x) push origin main",
        "git >$(!<# ) #>$x) push origin main",
        "git >$(!-not<# ) #>$x) push origin main",
        "git >$('a'# '\n) push origin main",
        "git >$(\"a\"<# ) #>) push origin main",
        "git >$(1<# ) #>) push origin main",
        "git >$($x<# ) #>) push origin main",
        "git >$({1}<# ) #>) push origin main",
    ]);
}

#[test]
fn r27_powershell_has_its_own_commands() {
    denies_in_powershell(&[
        "$x=git push origin main",
        "$x = git push origin main",
        "g`it push origin main",
        "git pu`sh origin main",
        "git push, origin, main",
        "git push origin 'main'",
        "if(1){}git push origin main",
        "if (1) { git push origin main }",
        "& 'git' push origin main",
        "& {git push origin main}",
        "echo \"$(git push origin main)\"",
        "1,(git push origin main)",
        "echo @(git push origin main)",
        "git --% push origin main",
        "git push origin main`0a",
        "$x.a(1);git push origin main",
        "$x[$(git push origin main)]",
    ]);
    all_allowed(&[
        "$x=git push origin topic",
        "if (1) { git push origin topic }",
        "git log --format='%h' | Select-Object -First 3",
        "Get-ChildItem | Where-Object { $_.Name -like 'main*' }; git status",
        "$env:A = 'main'; git push origin topic",
        "git commit -m @'\nIts (main\n'@; git push origin topic",
    ]);
}

#[test]
fn r27_nothing_past_a_limit_is_harmless() {
    denies(&[
        r#"echo >"$(echo "$(echo "$(echo "$(git >/dev/null $'\x70ush' origin main; echo /dev/null)")")")""#,
        r#"echo >"$(echo "$(echo "$(echo "$(echo "$(git >/dev/null $'\x70ush' origin main; echo /dev/null)")")")")""#,
        r#"echo >$(echo >$(echo >$(echo >$(echo >$(git >/dev/null $'\x70ush' origin main; echo /dev/null)))))"#,
    ]);
    let command = r"git >/dev/null $'\x70ush' origin main; echo /dev/null";
    for depth in 1..40 {
        for (open, close) in [("\"$(echo ", ")\""), ("$(echo >", ")"), ("$(echo ", ")")] {
            let (open, close) = (open.repeat(depth), close.repeat(depth));
            let text = format!("echo >{open}$({command}){close}");
            assert_ne!(pushes(&text), "allow", "{text:?}");
        }
    }
    for depth in 1..20 {
        let open: String = (0..depth).map(|n| format!("cat <<E{n}\n$(")).collect();
        let close: String = (0..depth).rev().map(|n| format!(")\nE{n}\n")).collect();
        let text = format!("{open}{command}{close}");
        assert_ne!(pushes(&text), "allow", "{text:?}");
    }
}

#[test]
fn r27_everyday_nesting_stays_allowed() {
    all_allowed(&[
        r#"git status >"$(dirname "$(readlink "$(echo "$(echo a)")")")/log""#,
        r#"git status >"$(echo "$(echo "$(echo "$(echo "$(echo a)")")")")""#,
        "git status >$(echo $(echo $(echo $(echo a))))",
        "cat <<A >x\n$(cat <<B\n$(git status)\nB\n)\nA\n",
    ]);
}

#[test]
fn r27_a_loop_may_have_braces() {
    denies_main(&[
        "git >$(case x in x) for x in 1; { echo /dev/null; } ;; esac) push origin main",
        "git >$(case x in x) for x in 1; { echo 1; };; esac) push origin main",
        "git >$(case x in x) for x in 1\n{ echo 1; };; esac) push origin main",
        "git >$(case x in x) for x in 1; { { echo 1; }; };; esac) push origin main",
        "git >$(case x in x) for ((i=0;i<1;i++)) { echo 1; };; esac) push origin main",
        "git >$(case x in x) for ((i=0;i<1;i++)); { echo 1; };; esac) push origin main",
        "git >/dev/null$(case x in x) for x; { echo 1; };; esac) push origin main",
        "git >/dev/null$(case x in x) select x in; { echo 1; };; esac) push origin main",
        "git >$(case x in x) for x in 1; { for y in 1; do echo 1; done; };; esac) push origin main",
        "git >$(case x in x) for x in 1; do { echo 1; }; done;; esac) push origin main",
        "git >$(case x in x) for x in 1; { case y in y) echo 1;; esac; };; esac) push origin main",
        "git >$(for x in 1; { case x in x) echo 1;; esac; }) push origin main",
        "for x in 1; { git push origin main; }",
        "for x in 1; { git >/dev/null push origin main; }",
        "for x in {; do git >/dev/null push origin main; done",
        "bash <<'E'\ngit >/dev/null$(case x in x) for x in 1; { :; };; esac) push origin main\nE\n",
        "bash -c 'git >$(case x in x) for x in 1; { echo 1; };; esac) push origin main'",
    ]);
}

#[test]
fn r27_braces_within_a_process_of_a_parameter() {
    denies(&[
        r"echo ${x:-<(echo ${y}; git $'\x70ush' origin main)}",
        r"cat ${x:-<(echo ${y}; git $'\x70ush' origin main)}",
        r"cat ${x:-<(echo ${y:-${z}}; git $'\x70ush' origin main)}",
        r"cat ${x:-<({ echo a; git $'\x70ush' origin main; })}",
        r"cat ${x:-<(f() { echo a; }; git $'\x70ush' origin main)}",
        r"cat ${x:-<(echo {a,b}; git $'\x70ush' origin main)}",
        r#"cat ${x:-<(echo "}"; git $'\x70ush' origin main)}"#,
        r"cat ${x:-<(echo '}'; git $'\x70ush' origin main)}",
        r"cat ${x:-<(echo \}; git $'\x70ush' origin main)}",
        r"cat ${x:-<(echo a}b; git $'\x70ush' origin main)}",
        r"cat ${x:->(git $'\x70ush' origin main; echo ${y})}",
    ]);
    all_allowed(&["cat ${x:-<(echo ${y}; git status)}; git push origin topic"]);
}

#[test]
fn r27_any_mix_of_signs_can_be_read() {
    let signs = [
        "'", "\u{2019}", "\"", "\u{201c}", "`", "$", "(", ")", "{", "@", "#", "<", "\\", "\n", "é",
    ];
    for a in signs {
        for b in signs {
            for c in signs {
                pushes(&format!("git >{a}{b}{c}"));
                pushes(&format!("git >$({a}{b}{c}é) push{a}{c}{b}"));
            }
        }
    }
}

#[test]
fn r27_all_of_it_takes_linear_time() {
    for unit in [
        "\"$(echo ",
        ">\"$(echo ",
        ">$(echo >",
        "for x in 1; { ",
        "for x in 1; { echo; }; ",
        "${x:-<({ a; })}",
        "${x:-<(${y",
        "\"a\"# )\n",
        "${a`})}; ",
        "<# ( #>",
        "$x=",
        "$(\"$(",
        "@{a=",
        "@(1,",
        "{[a](",
        "\"\"\"`",
        "`a",
        "a.b[1]::",
        "@'\n",
        "--% ",
        "& {git status} ",
    ] {
        let text = format!(
            "git status\necho >x {} )\n",
            unit.repeat(16 * 1024 / unit.len())
        );
        let began = Instant::now();
        pushes(&text);
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
