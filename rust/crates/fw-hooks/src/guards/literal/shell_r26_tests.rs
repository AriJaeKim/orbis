//! Twenty-sixth review round: a word is a keyword only where the shell takes it for one, a
//! heredoc starts at a line break of its own commands, and no quote hides another command.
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

#[test]
fn r26_case_may_be_an_operand() {
    denies_main(&[
        "git >$(echo $((case))) push origin main",
        "git >$(a=(case); echo 1) push origin main",
        "git >$([[ x || case == case ]]; echo 1) push origin main",
        "git >$(a+=(case); echo 1) push origin main",
        "git >$(declare a=(case); echo 1) push origin main",
        "git >$([[ x && case ]]; echo 1) push origin main",
        "git >$([[ x ||\ncase ]]; echo 1) push origin main",
        "git >$([[ x && (case) ]]; echo 1) push origin main",
        "git >$([[ x =~ a|case ]]; echo 1) push origin main",
        "git >$(if [[ x ]]; then case x in x) echo 1;; esac; fi) push origin main",
        "git >\"$(a=(case); echo 1)\" push origin main",
    ]);
    denies(&[
        "git >$(((case)); echo 1) push origin main",
        "git >$(echo $((1+(case)))) push origin main",
        "git >$(echo $((esac+1))) push origin main",
        // PowerShell runs `git (case)` here.
        "git >`a=(case); echo 1` push origin main",
        "bash -c 'git >$(echo $((case))) push origin main'",
        "bash <<'E'\ngit >$(a=(case); echo 1) push origin main\nE\n",
    ]);
}

#[test]
fn r26_parameters_may_hold_a_parenthesis() {
    denies_main(&[
        "git >$(echo ${x#(}1) push origin main",
        "git >$(echo ${x%)}1) push origin main",
        "git >$(echo ${x//(/b}1) push origin main",
        "git >$(echo ${x%%)*}1) push origin main",
        "git >`echo ${x#(}1` push origin main",
        "git >/dev/null${x#(} push origin main",
        "echo >$(echo ${x#(}1); git push origin main",
    ]);
    denies(&[
        // Only Dash can read it.
        "git >$(echo ${x#<(}1) push origin main",
        // Bash runs these once it has found the brace.
        ": ${x:-<(git push origin main)}",
        ": ${x:-a <(git push origin main)}",
        "echo ${x:-$(git push origin main)}",
    ]);
}

#[test]
fn r26_heredocs_start_at_their_own_line_break() {
    denies_main(&[
        "git >/dev/null$(cat >/dev/null <<E `echo a\necho b`\n)\nE\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<E `echo a\necho b`\n(\nE\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<E $((1+\n2))\n(\nE\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<E; ((1+\n2))\n(\nE\n) push origin main",
    ]);
    denies(&[
        "cat <<E `echo a\necho b`\n(\nE\ngit >/dev/null push origin main",
        "cat <<E `cat <<F\n(\nF\n`\n)\nE\ngit >/dev/null push origin main",
        "git >/dev/null$(cat >/dev/null <<E $(echo a\necho b)\n)\nE\n) push origin main",
        "echo >/dev/null$(cat >/dev/null <<E) x\n(\nE\ngit push origin main",
    ]);
}

#[test]
fn r26_backticks_end_what_is_open_in_them() {
    denies(&[
        "git >$(echo `case x in x) echo 1;; esac`) push origin main",
        "echo `echo a >/dev/null`; git push origin main",
        "echo `: >/dev/null` $(git push origin main)",
    ]);
}

#[test]
fn r26_words_before_a_command_keep_their_place() {
    denies_main(&[
        "git >$(-p case; echo 1) push origin main",
        "git >$(-- case; echo 1) push origin main",
        "git >$(! -p case; echo 1) push origin main",
        "git >$(time -p -p case; echo 1) push origin main",
        "git >$(: | time case; echo 1) push origin main",
        "git >$(time -p\n-- case; echo 1) push origin main",
        "git >$(coproc a=1 case; echo 1) push origin main",
        "git >$(coproc N time case; echo 1) push origin main",
        // These do start a `case`.
        "git >$(time case x in x) echo 1;; esac) push origin main",
        "git >$(time -p case x in x) echo 1;; esac) push origin main",
        "git >$(time -p -- case x in x) echo 1;; esac) push origin main",
        "git >/dev/null$(coproc case x in x) :;; esac) push origin main",
        "git >/dev/null$(coproc N case x in x) :;; esac) push origin main",
        "git >$({ :; } 2>/dev/null; case x in x) echo 1;; esac) push origin main",
    ]);
    // Only Dash can read these.
    denies(&[
        "git >$(coproc echo case; echo 1) push origin main",
        "git >$(>/dev/null case; echo 1) push origin main",
        "git >$(time case; echo 1) push origin main",
        "git >$(coproc case; echo 1) push origin main",
        "git >$(f() time case; echo 1) push origin main",
    ]);
}

#[test]
fn r26_subscripts_hide_no_command() {
    let main = [
        r#"{a['$('"$(git push origin main)"]}"#,
        r#"{a['`'"$(git push origin main)"'`']}"#,
        r#"{a['`'"$(git push origin main)"]}"#,
        r#"{a['$(true'"$(git push origin main)"]}"#,
        r#"{a['$('$(echo "$(git push origin main)")]}"#,
        r#"{a['$(('"$(git push origin main)"]}"#,
        r#"{a['$("'"$(git push origin main)"]}"#,
        r#"{a["$(echo ')')$(git push origin main)"]}"#,
        r#"{a[\$\("$(git push origin main)"]}"#,
    ];
    for word in main {
        let text = format!("declare -A a; git {word}>/dev/null status");
        denies(&[&text]);
    }
}

#[test]
fn r26_powershell_has_other_keywords_and_escapes() {
    denies_in_powershell(&[
        "git >$(case; 1) push origin main",
        "git >$(if (case) {1}; 1) push origin main",
        "git >$(a=(case); 1) push origin main",
        "git >$(${a(}; 1) push origin main",
        "git >$(${a)}; 1) push origin main",
        "git >$(echo `)1) push origin main",
        "git >$(echo `(1) push origin main",
        "git >$(1; <# ( #>) push origin main",
        "git >(1) push origin main",
        "git >1`(2 push origin main",
        "git >1`)2 push origin main",
    ]);
}

#[test]
fn r26_a_reading_that_stops_early_allows_nothing() {
    for text in [
        "echo >x $(a; git push origin topic",
        "echo >x; case x in x) git push origin topic",
        "echo >x; esac; git push origin topic",
    ] {
        assert_eq!(pushes(text), "unclear", "{text:?}");
    }
}

#[test]
fn r26_keywords_and_parameters_take_linear_time() {
    for unit in [
        "case ",
        "${x#<(}",
        "${x:-<(a)}",
        "time -p -- ",
        "coproc ",
        "a=(case) ",
        "$((case)) ",
        "[[ x || case ]];",
        "`a <<E`",
        "{a['$('\"$(b)\"]}>x ",
        "{a['$(']}>x ",
        "${x:-<(",
        "$(${x#<(",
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
