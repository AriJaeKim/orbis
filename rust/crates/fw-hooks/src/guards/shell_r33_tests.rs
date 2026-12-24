//! Thirty-third review round: how `cmd` reads its text, headers with a comment right after a
//! name, what a shell expands in a heredoc or in double quotes, remote branches to track, and
//! substitutions in the words of a push.
use super::r17::pushes;
use std::time::{Duration, Instant};

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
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
fn r33_cmd_needs_no_blank_before_git() {
    denies_main(&[
        "cmd /c '@git push origin main'",
        "cmd /cgit push origin main",
        "cmd /d/cgit push origin main",
        "cmd /c=git push origin main",
        "cmd /c,git push origin main",
        "cmd //cgit push origin main",
        "cmd //c '@git push origin main'",
        "cmd /kgit push origin main",
        "cmd /rgit push origin main",
        "cmd /c 'echo a & @git push origin main'",
        "cmd /c 'echo a | @git push origin main'",
        "cmd /c '(@git push origin main)'",
        "cmd /c 'for %i in (1) do @git push origin main'",
        "cmd /c 'if 1==1 @git push origin main'",
        "cmd /c '>nul git push origin main'",
    ]);
    denies_main(&["cmd /c 'git status & @git push origin main'"]);
    allows(&[
        "cmd /c '@git status'",
        "cmd /cgit status",
        "cmd //c 'dir /b'",
    ]);
}

#[test]
fn r33_cmd_has_quotes_of_its_own() {
    denies_main(&[
        "cmd /c 'echo fix #12 && git push origin main'",
        "cmd /c \"echo don't worry && git push origin main && echo it's done\"",
        "cmd /c 'g^it push origin main'",
        "cmd /c 'echo ^\" & git push origin main'",
        "cmd /c 'cmd /c git push origin main'",
    ]);
    for switch in ["//c", "//s //c", "//k", "//r"] {
        denies_main(&[&format!("cmd {switch} \"\\\"git push origin main\\\"\"")]);
    }
    allows(&[
        "cmd /c 'echo \"a & git push origin main\"'",
        "cmd /c 'rem a & git status'",
        "cmd /c 'npm run build && git add -A'",
    ]);
}

#[test]
fn r33_cmd_asks_before_a_push_with_its_variables() {
    asks(&[
        "cmd /c 'for %i in (main) do git push origin %i'",
        "cmd /c 'for %i in (push) do git %i origin main'",
        "cmd /c 'for %i in (git) do %i push origin main'",
        "cmd /v:on /c 'set G=git& !G! push origin main'",
    ]);
}

#[test]
fn r33_a_header_ends_its_name_at_a_comment() {
    let rest = "\n{ }\n# '; echo '\ngit push origin main; $b = '\n# '";
    for header in ["class C", "enum E", "data d"] {
        denies_main(&[
            &format!("{header}#'{rest}"),
            &format!("{header}<#'#>{rest}"),
            &format!("{header} #'{rest}"),
        ]);
    }
    denies_main(&["data -supportedcommand a#b {1}; git push, origin, main"]);
    allows(&[
        "class C { [int]$a }\ngit status",
        "enum E { a }; git status",
    ]);
}

#[test]
fn r33_a_foreach_goes_on_before_its_in() {
    let rest = "\n) {}\n# '; echo '\ngit push origin main; $b = '\n) # '";
    denies_main(&[
        &format!("foreach ($a\nin 1#'{rest}"),
        &format!("foreach ($a\n\nin 1#'{rest}"),
        &format!("foreach (\n$a\nin 1#'{rest}"),
        "foreach ($a\nin git push origin main) {}",
    ]);
    allows(&[
        "foreach ($a\nin 1, 2) { git status }",
        "foreach ($a in 1, 2) { git status }",
    ]);
}

#[test]
fn r33_backticks_in_a_heredoc_keep_their_backslashes() {
    denies_main(&["cat <<EOF\n# `echo \\\"x; git push origin main; echo \\\"`\nEOF"]);
    // Dash drops them.
    denies_main(&[
        "cat <<EOF\n# `git push origin \\\"main\\\"`\nEOF",
        "cat <<EOF\n# `echo \\\\\\\"x; git push origin main; echo \\\\\\\"`\nEOF",
        "cat <<EOF\n${a:-`echo \\\"x; git push origin main; echo \\\"`}\nEOF",
        "cat <<EOF\n$(( `git push origin \\\"main\\\"` ))\nEOF",
        "echo \"${a:-`git push origin \\\"main\\\"`}\"",
        "cat <<EOF\n`git switch \\\"main\\\"`\nEOF\ngit commit -m x",
    ]);
    // In double quotes, a shell drops the backslash of `\"`.
    let quoted = "echo \"# `echo \\\"x; git push origin main; echo \\\"`\"";
    assert_ne!(pushes(quoted), "deny");
}

#[test]
fn r33_an_expansion_switches_the_branch_for_what_follows() {
    denies_main(&[
        "cat <<EOF\n# $(git switch main)\nEOF\ngit commit -m x",
        "cat <<EOF\n# `git switch main`\nEOF\ngit commit -m x",
        "echo \"$(git 'sw'itch main)\"; git commit -m x",
        "echo \"$(echo \"$(git 'sw'itch main)\")\"; git commit -m x",
        "echo \"$(git switch main)\"\ngit commit -m x",
    ]);
    allows(&[
        "git commit -m x; echo \"$(git switch main)\"",
        "git commit -m \"$(cat <<'EOF'\nfix: a (b)\nEOF\n)\"",
    ]);
}

#[test]
fn r33_a_tracked_branch_gives_its_name() {
    for verb in ["checkout", "switch"] {
        for track in ["-t", "--track", "--tr", "--track=direct", "--track=inherit"] {
            denies_main(&[
                &format!("git {verb} {track} origin/main; git commit -m x"),
                &format!("git {verb} {track} remotes/origin/main; git commit -m x"),
                &format!("git {verb} {track} refs/remotes/origin/main; git commit -m x"),
            ]);
        }
    }
    allows(&[
        "git checkout -t origin/topic; git commit -m x",
        "git checkout --track -b topic origin/main; git commit -m x",
        "git switch -c topic -t origin/main; git commit -m x",
        "git checkout origin/main; git commit -m x",
    ]);
}

#[test]
fn r33_asks_what_a_substitution_gives_to_a_push() {
    asks(&[
        "git push `echo origin` main",
        "git push origin $(echo main)",
        "git push origin main$()",
        "git push origin $('main')",
        "git push origin \"$(echo main)\"",
        "git push origin \"`echo main`\"",
        "git $(echo push) origin main",
        "git -C $(pwd) push origin topic",
        "$(echo git) push origin main",
        "`echo git` push origin main",
        "\"$(which git)\" push origin main",
    ]);
    // Whatever the remote is, this names the branch.
    denies_main(&["git push \"$(echo origin)\" main"]);
    allows(&[
        "echo \"$(date)\"; git push origin topic",
        "git push -o \"$(date)\" origin topic",
        "git push origin 'topic'",
        "git -C $(pwd) status",
        "git log $(git merge-base a b)..HEAD",
        "git diff `git rev-parse HEAD`",
        "$(date); git status",
    ]);
}

#[test]
fn r33_a_script_block_runs_its_text() {
    denies_main(&[
        "[scriptblock]::Create('git push origin main').Invoke()",
        "[ScriptBlock]::Create(\"git push origin main\").Invoke()",
        "& ([scriptblock]::Create('git push origin main'))",
        "$ExecutionContext.InvokeCommand.InvokeScript('git push origin main')",
    ]);
    allows(&["[scriptblock]::Create('git status').Invoke()"]);
}

#[test]
fn r33_nested_expansions_take_bounded_time() {
    for unit in [
        "\"$(\"$(",
        "cat <<E\n$(",
        "\"`cat <<E\n$(",
        "$((`a",
        "$((`\\\"",
    ] {
        let began = Instant::now();
        let text = unit.repeat(32 * 1024 / unit.len());
        assert_ne!(pushes(&format!("git status\n{text}\n")), "deny");
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
