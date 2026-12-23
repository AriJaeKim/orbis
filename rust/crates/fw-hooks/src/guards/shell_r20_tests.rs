//! Twentieth review round: comments that end with a backslash, lone carriage returns,
//! keywords after names, heredocs for a shell, redirects, and subscripts in the guard for
//! branches.
use super::r17::pushes;
use super::r19::hides_no_push;
use super::r4::allows;
use std::time::{Duration, Instant};

/// With `{}` as each spelling of `git`, a push to `main` is denied and one to `topic` is
/// allowed.
fn hides_no_git(texts: &[&str]) {
    for text in texts {
        for git in ["git", "g\"i\"t", "g\\it", "$'g\\x69t'"] {
            let text = text.replace("{}", git);
            assert_eq!(pushes(&text), "deny", "{text:?}");
            let text = text.replace("main", "topic");
            assert_eq!(pushes(&text), "allow", "{text:?}");
        }
    }
}

#[test]
fn r20_comments_that_end_with_a_backslash() {
    for end in ["\n", "\r\n"] {
        for text in [
            "# C:\\dir\\\n{} push origin main",
            "echo a # C:\\dir\\\n{} push origin main\n",
            "# C:\\a\\\n# C:\\b\\\n{} push \\\norigin main\n",
        ] {
            hides_no_git(&[&text.replace('\n', end)]);
        }
        let split = "# C:\\dir\\\ng\"i\"t push origin ma\\\nin\n".replace('\n', end);
        assert_eq!(pushes(&split), "deny", "{split:?}");
        for git in ["gi\\\nt", "g\"i\"\\\nt", "g$'\\x69'\\\nt"] {
            let text = format!("# C:\\dir\\\n{git} push origin main").replace('\n', end);
            assert_eq!(pushes(&text), "deny", "{text:?}");
        }
    }
}

#[test]
fn r20_lone_carriage_returns() {
    hides_no_git(&[
        "\r{} push origin main",
        "echo a;\r{} push origin main",
        "{}\r push origin main",
        "{} push\r origin main",
        "{} push origin \rmain",
        "\r\r\n\r{} push origin main\r\n",
    ]);
    for text in [
        "gi\rt push origin main",
        "g$'\\x69'\rt push origin main",
        "git push origin ma\rin",
        "bash -c '\rg$\"i\"t push origin main'",
    ] {
        assert_eq!(pushes(text), "deny", "{text:?}");
    }
}

#[test]
fn r20_keywords_after_names() {
    let case = "case x in x) echo '\"';; esac";
    for text in [
        "function f { @; }; f",
        "function f\n{ @; }; f",
        "function f () { @; }; f",
        "function f if true; then @; fi; f",
        "coproc N { @; }",
        "coproc { @; }",
        "coproc @",
        "for x do @; done",
        "for x in a; do @; done",
        "select x do @; done",
    ] {
        let text = format!("echo \"$({})\"; {{}}; echo '\"'", text.replace('@', case));
        let push = text.replace("{}", "git push origin main");
        assert_eq!(pushes(&push), "deny", "{push:?}");
    }
    hides_no_push(&[
        "function f { case x in x) :;; esac; }; {}",
        "echo function f { ; {}",
        "echo for case in x; {}",
    ]);
}

/// The quotes in the heredocs stay in pairs with the ones in `text`.
fn after_quote(text: &str) -> String {
    format!("cat <<E\n'\nE\n{text}")
}

fn between_quotes(text: &str) -> String {
    format!("cat <<E\n'\nE\n{text}\ncat <<E\n'\nE")
}

#[test]
fn r20_heredocs_for_a_shell() {
    // The body has an open quote, so it has no certain reading.
    let body = "{} push origin main\necho '\nF";
    for text in [
        "bash<<F\n@",
        "/bin/bash<<F\n@",
        "bash 0<<F\n@",
        "cat <<F |\n@\nbash",
        "cat <<F | \\\nbash\n@",
        "{ cat <<F\n@\n} | bash",
        "(cat <<F\n@\n) | sh",
        "bash < <(cat <<F\n@\n)",
        "su - x <<F\n@",
        "sudo -s <<F\n@",
        "source /dev/stdin <<F\n@",
        ". /dev/stdin <<F\n@",
        "if . /dev/stdin <<F\n@\nthen :; fi",
        "cat > a.sh <<F\n@\n. a.sh",
        "\"$SHELL\" <<F\n@",
        "\"ba\"sh<<F\n@",
    ] {
        for git in ["g\"i\"t", "g\\it", "g$'\\x69't"] {
            let text = after_quote(&text.replace('@', body)).replace("{}", git);
            assert_ne!(pushes(&text), "allow", "{text:?}");
        }
    }
    // No shell reads the text.
    for text in [
        "cat > a.md <<F\n@\ngit add .",
        "cat <<F |\n@\nwc -l",
        "cat <<F\n@\ngit status",
    ] {
        let text = after_quote(&text.replace('@', body)).replace("{}", "g\"i\"t");
        assert_eq!(pushes(&text), "allow", "{text:?}");
    }
    hides_no_push(&["bash<<F\n{}\nF", "cat <<F |\n{}\nF\nbash"]);
    for text in ["bash <<< '{}'", "sh<<<\"{}\""] {
        for (branch, decision) in [("main", "deny"), ("topic", "allow")] {
            let text = text.replace("{}", &format!("git push origin {branch}"));
            assert_eq!(pushes(&text), decision, "{text:?}");
        }
    }
    let sourced = ". /dev/stdin <<< 'git push origin main'";
    assert_eq!(pushes(sourced), "deny");
}

#[test]
fn r20_ends_of_heredocs() {
    hides_no_push(&[
        "cat <<\\\\$'E\\'' #'\n'\n\\E'\n{}\n# '",
        "cat <<\\\\\\$'E' # '\n'\n\\$E\n{}\n# '",
        "cat <<\\$'E' # '\n'\n$E\n{}\n# '",
        "cat <<$$'E' # '\n'\n$$E\n{}\n# '",
        "cat <<$$$'E\\'' #'\n'\n$$E'\n{}\n# '",
    ]);
}

#[test]
fn r20_redirects() {
    hides_no_git(&[
        "{}>/dev/null push origin main",
        "{} >/dev/null push origin main",
        "{} > /dev/null push origin main",
        "{} 2>&1 push origin main",
        "{} &>/dev/null push origin main",
        "{} &>>a push origin main",
        "{} >|a push origin main",
        "{}<a push origin main",
        "{} <>a push origin main",
        "{} <<<a push origin main",
        "{} {fd}>a push origin main",
        "{} push>a origin main",
        "{} push origin main>a",
        "{} push origin main 2>&1 | cat",
        "{} push origin >a main",
        "{} > \"a b\" push origin main",
        "{} > >(cat) push origin main",
        "{} > $(echo a; echo b) push origin main",
        ">a {} push origin main",
        "2>&1 {} push origin main",
        "sudo >a {} push origin main",
        "a[1]=b {} push origin main",
        "a+=b {} push origin main",
    ]);
    // Commands in the name of a file run, too.
    hides_no_git(&["echo a > >({} push origin main)"]);
    for text in [
        "git push origin topic >main",
        "git push origin topic 2>main",
        "git log '>' main",
        "git diff a..b > main",
        "echo \"git push\" > main",
        "bash >a -c 'git push origin topic'",
    ] {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
    assert_eq!(pushes("bash >a -c 'git push origin main'"), "deny");
    // `main2` is a branch, and `2` in `main 2>a` is not.
    assert_eq!(pushes("git push origin main2>a"), "allow");
}

#[test]
fn r20_hidden_names() {
    for text in [
        "$'g\\x69't push origin main",
        "$'g\\x69'\\t push origin main",
        "\"g\"$'\\x69'\\t push origin main",
    ] {
        assert_eq!(pushes(&between_quotes(text)), "deny", "{text:?}");
        let shell = format!("bash <<F\n{text}\nF");
        assert_eq!(pushes(&between_quotes(&shell)), "deny", "{shell:?}");
    }
    // Too deep to be read, so these need a review.
    for hidden in ["$'gi\\0x't", "$'gi\\0x\\'y't", "$'gi\\x0x't", "$'gi\\c@x't"] {
        let mut text = format!("{hidden} push origin main");
        for _ in 0..5 {
            text = format!("bash -c '{}'", text.replace('\'', "'\\''"));
            assert_ne!(pushes(&text), "allow", "{text:?}");
        }
    }
}

#[test]
fn r20_subscripts() {
    hides_no_push(&[
        "a[ # ]=1; {}",
        "a[ # ]+=1; {}",
        "a[ # ]=$'a\\''; {}; echo \\'",
        "a=([ # ]=1); {}",
        "a=(b [ # ]=1); {}",
        "x=1 a[ # ]=1; {}",
        ">x a[ # ]=1; {}",
        "if a[ # ]=1; then {}; fi",
        "a[b[ # ]]=1; {}",
        "a[ \"]\" # ]=1; {}",
        // These have comments.
        "echo a[ # ]; '\n{} # '",
        "[ a ] # '\n{} # '",
    ]);
}

#[test]
fn r20_usual_commands() {
    for text in [
        "git commit -m \"it's <b>\" > log.txt 2>&1",
        "git log --format='%h > %s' | head",
        "git config alias.x '!f() { git push; }; f'",
        "for x in a b; do git show \"$x\" > \"$x.txt\"; done",
        "if [[ $a < $b ]]; then git status; fi",
        "arr[0]=x; git status",
        "git diff <(echo a) <(echo b)",
        "cat > a.txt <<'EOF'\n[main] # it is \"git\"\nEOF\ngit add .",
    ] {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
    allows("Bash", &["git status >/dev/null 2>&1", "a[0]=1; echo ok"]);
}

#[test]
fn r20_redirects_and_names_take_linear_time() {
    for unit in [
        ">",
        "> $(",
        "<(",
        ">a ",
        "<<< a ",
        "a[",
        "a[1]=b ",
        "\rg",
        "\\\r\n",
        "cat <<E\n'\nE\n",
        "cat <<E\ng\"i\"t '\nE\nbash ",
        "$'\\0'",
        "function f { ",
        "bash -c '",
    ] {
        let began = Instant::now();
        let text = format!("git status\n{}\n", unit.repeat(16 * 1024 / unit.len()));
        pushes(&text);
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
