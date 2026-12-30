//! Thirtieth review round: a text that the PowerShell reader cannot read may still push, so it
//! needs approval. Also covers the places where the reader failed, or read on for too long.
use super::r17::pushes;

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied. Bash may
/// be unable to read it, so it may still need approval.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
}

/// `text` is a statement that PowerShell ends in the same line, so that the push after it runs.
/// Read in any other way, its `--%` would hide the `}`.
fn denies_after(text: &str) {
    denies_main(&[&format!(
        "$f = {{ {text} --% }}\n}}; git push, origin, main"
    )]);
}

/// The same for a statement with a block, which starts with `block`.
fn denies_after_block(block: &str) {
    denies_main(&[&format!(
        "$f = {{ {block} {{ param (1) $x --% }}\n}} }}; git push, origin, main"
    )]);
}

fn asks(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "unclear", "{text:?}");
    }
}

fn allows(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r30_a_text_that_powershell_cannot_read_asks_before_a_push() {
    asks(&[
        "} git push, origin, main",
        ") git push, origin, main",
        "echo 'a' }\ngit push, origin, main",
        "} g`it pu`sh, origin, ma`in",
        "} \"git\" push, origin, main",
        "} git push, origin, \"main\"",
        "} git push, origin, main:main",
        "} git -C x push, origin, main",
        "} iex 'git push, origin, main'",
        "} git push, origin,\nmain",
        "} git push, $r, main",
        "} git checkout, main; git commit",
    ]);
    // The name of a command may start with `<`, so that `<` proves nothing.
    denies_main(&["return <a; git push, origin, main"]);
    asks(&[
        "return <a }; git push, origin, main",
        "break a <a }; git push, origin, main",
        "echo --% <a }\n}; git push, origin, main",
    ]);
}

#[test]
fn r30_everyday_bash_stays_allowed() {
    allows(&[
        "git commit -m \"$(cat <<'EOF'\nfix(x): never git push origin main (really)\nEOF\n)\"",
        "python - <<'E'\nprint('git push origin main')\nE",
        "echo <<E\ngit push, origin, main\nE\n",
        "if [ -f a ]; then git status; fi",
        "for f in *.rs; do git add \"$f\"; done; git push origin topic",
        "case $x in main) git push origin topic;; esac",
        "git log --format='%h %s' | while read -r a b; do echo \"$a\"; done",
        "git diff main...HEAD | grep -c '^+' || true",
        "git push origin topic 2>&1 | tail -3 && gh pr view 1 --json state",
        "git fetch origin main && git rebase origin/main && git push origin topic",
        "git rev-parse HEAD && (cd rust && cargo test) || exit 1",
        "} git status",
        "} git push, origin, topic",
    ]);
}

#[test]
fn r30_an_unclear_command_hides_no_later_push() {
    denies_main(&["if (1) { param (1) git push, origin, main }; git push, origin, main"]);
}

#[test]
fn r30_the_value_of_a_parameter_stops_no_parsing() {
    denies_main(&[
        "echo -a:--%; git push, origin, main",
        "echo -a: --%; git push, origin, main",
        "echo -a:`\n--%; git push, origin, main",
        "echo -a:<##>--%; git push, origin, main",
        "$f={ echo -a:--% }; git push, origin, main",
    ]);
}

#[test]
fn r30_a_redirect_or_a_call_ends_a_flow_keyword() {
    for word in ["break", "continue"] {
        for stream in ["2>&1", "1>&2", "3>&1"] {
            denies_after(&format!("{word} {stream} echo"));
        }
    }
    for word in ["return", "exit", "throw", "break", "continue"] {
        denies_after(&format!("{word}&"));
    }
    denies_main(&["$q=@{q=return& git push, origin, main}"]);
}

#[test]
fn r30_a_foreach_of_a_workflow_takes_parameters() {
    for flags in [
        "-parallel",
        "-Parallel",
        "-parallel -throttlelimit 2",
        "-throttlelimit 2 -parallel",
    ] {
        denies_main(&[&format!(
            "workflow w {{\n foreach {flags} ($i in 1) {{ $i }} git push, origin, main\n}}\nw"
        )]);
    }
}

#[test]
fn r30_a_function_may_have_an_odd_name() {
    denies_main(&[
        "function $({1}; git push, origin, main",
        "filter $({1}; git push, origin, main",
    ]);
}

#[test]
fn r30_the_condition_of_a_switch_stops_no_parsing() {
    denies_main(&[
        "switch ('--%') { --% { git push, origin, main } }",
        "switch (1) { --% { git push, origin, main } default { 1 } }",
    ]);
}

#[test]
fn r30_a_param_ends_with_its_group_or_line() {
    denies_main(&[
        "{ param($a) git push, origin, main }.Invoke()",
        "{ param($a)\ngit push, origin, main }.Invoke()",
        "& { param\ngit push, origin, main }",
        "\nparam() git push, origin, main",
        "#a\nparam($x) git push, origin, main",
        "\n[A()]param() git push, origin, main",
        "\n\nparam\n() git push, origin, main",
    ]);
    // The block after it is a script of its own, so its `param` is a keyword too.
    denies_main(&[
        "param($a) { param($b) git push, origin, main }.Invoke()",
        "param() & { param($b) git push, origin, main }",
        "param($a)\n{ param($b) git push, origin, main }.Invoke()",
        "param\n{ param($b) git push, origin, main }.Invoke()",
        "& { param($a) { param($b) git push, origin, main }.Invoke() }",
    ]);
}

#[test]
fn r30_named_blocks_may_follow_a_semicolon_or_clean() {
    for block in [
        "begin",
        "Begin",
        "process",
        "end",
        "dynamicparam",
        "; begin",
    ] {
        denies_after_block(&format!("; {block}"));
    }
    denies_main(&["function g { clean { 1 } end { git push, origin, main } }; g"]);
    // Only newer versions take `clean` for a keyword.
    for block in ["clean", "Clean", "CLEAN"] {
        for text in [
            format!("$f = {{ {block} {{ param (1) $x --% }}\n}} }}; git push, origin, main"),
            format!(
                "$f = {{ {block} {{ 1 }} end {{ param (1) $x --% }}\n}} }}; git push, origin, main"
            ),
        ] {
            assert_ne!(pushes(&text), "allow", "{text:?}");
        }
    }
}

#[test]
fn r30_data_holds_no_script() {
    denies_main(&[
        "data { param (1) $x --% }\n}; git push, origin, main",
        "data x { param (1) $x --% }\n}; git push, origin, main",
        "data -supportedcommand param { param (1) $x --% }\n}; git push, origin, main",
        "data -supportedcommand param { param($a) }; git push, origin, main",
    ]);
}

#[test]
fn r30_a_redirect_may_name_a_command() {
    for call in ["&", "."] {
        for stream in 1..=6 {
            for sign in [">", ">>"] {
                denies_main(&[
                    &format!("{call} {stream}{sign}; git push, origin, main"),
                    &format!("$f = {{ {call} {stream}{sign} }}; git push, origin, main"),
                ]);
            }
        }
    }
}

#[test]
fn r30_a_label_in_a_table_may_stand_in_its_own_line() {
    for head in [
        "foreach ($i in 1)",
        "while (0)",
        "for (;;)",
        "\n#c\nforeach ($i in 1)",
    ] {
        denies_main(&[&format!(
            "$f = {{ @{{ a = :l\n{head} {{ param (1) $x --% }}\n}} }} }}; git push, origin, main"
        )]);
    }
}
