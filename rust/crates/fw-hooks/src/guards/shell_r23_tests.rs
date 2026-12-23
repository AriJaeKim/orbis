//! Twenty-third review round: Dash within redirect targets, escaped expansions, any
//! subscript of a descriptor, quotes between backticks and `$BASH_ARGV0`.
use super::r17::pushes;
use super::r4::allows;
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

fn all_allowed(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r23_dash_reads_redirect_targets() {
    // In Dash `$'\'` ends at its second quote, so a command follows it.
    denies(&[
        r#"echo x > "$(echo $'\'; git push origin main; : $'\')""#,
        r#"echo x > "`echo $'\'; git push origin main; : $'\'`""#,
        r#"cat < "$(echo $'\'; git push origin main; : $'\')""#,
    ]);
}

#[test]
fn r23_escaped_expansions_in_redirect_targets() {
    denies_main(&[
        r#"echo x > "${_unset:-\$(echo 'a $(git push origin main)' )}""#,
        r#"echo x > "${_unset:-\`echo '$(git push origin main)'}""#,
        r#"echo x > "${_unset:-\\$(git push origin main)}""#,
        r#"echo x > "${_unset:-\\\\`git push origin main`}""#,
        r#"echo x > "\\$(git push origin main)""#,
        r#"echo x > "\\`git push origin main`""#,
        r#"echo x > "\$$(git push origin main)""#,
        r#"echo x > \\"$(git push origin main)""#,
        r#"echo x > \\$(git push origin main)"#,
    ]);
    // No shell runs these, but PowerShell reads such a backslash as a plain character.
    denies(&[r#"echo x > "\$(git push origin main)""#]);
    all_allowed(&[r#"echo x > "${_unset:-\$(git log main)}""#]);
}

#[test]
fn r23_descriptors_take_any_subscript() {
    denies_main(&[
        "git {a[1/1]}>/dev/null push origin main",
        "git {a[\"1\"]}>x push origin main",
        "git {a[\"1 + 1\"]}>x push origin main",
        "git {a[b[1]]}>x push origin main",
        "git {a[1,2]}>x push origin main",
        "git {a[1?2:3]}>x push origin main",
        "git {a[1%1]}>x push origin main",
        "git {a[${b:-1}]}>x push origin main",
        "git {a[$((1))]}>x push origin main",
        "git {a[$(echo 1)]}>x push origin main",
        "git {a[$(echo \"1\" | cat)]}>x push origin main",
        "git {a[`echo 1`]}>x push origin main",
        "git push {a[1/1]}</dev/null origin main",
        "{ git {a[1/1]}>x push origin main; }",
        "echo $(git {a[1/1]}>x push origin main)",
        "declare -A a; git {a[\"}\"]}>x push origin main",
        "declare -A a; git {a[\"]\"]}>x push origin main",
        "declare -A a; git {a['x y']}>x push origin main",
        "git {a[${b:-1 + 2}]}>x push origin main",
        "git {a[${b:-$(echo 1) + 2}]}>x push origin main",
        // The commands in a subscript run.
        "git {a[$(git push origin main)]}>x status",
        "git {a[`git push origin main`]}>x status",
        "git {a[$(echo >\"$(git push origin main)\")]}>x status",
        "git {a[\"$(git push origin main)\"]}>x status",
        "git {a[${b:-$(git push origin main) + 2}]}>x status",
    ]);
    // The guard is not sure of `\'` in `$'...'`.
    denies(&["declare -A a; git {a[$'x\\'y']}>x push origin main"]);
    // Git gets these as arguments.
    denies_main(&[
        "git -C '{a[1/1]}'>x push origin main",
        "git -C \"{a[1/1]}\">x push origin main",
    ]);
    // The same, but the guard is not sure of such a folder.
    denies(&[
        "git -C {a[1/1]} >x push origin main",
        "git -C {\"a\"}>x push origin main",
        "git -C {a\"[1]\"}>x push origin main",
        "git -C {a[]}>x push origin main",
        "git -C {a[1]b}>x push origin main",
        "git -C {a[1][2]}>x push origin main",
        "git -C {a[1]]}>x push origin main",
        // Dash has no such descriptors.
        "git -C {a[1/1]}>x push origin main",
        "git -C {a[\"1\"]}>x push origin main",
    ]);
    // The guard cannot tell the folder, so it asks.
    assert_eq!(
        pushes("git -C {a[$(echo 1)]}>x push origin main"),
        "unclear"
    );
}

#[test]
fn r23_quotes_between_backticks() {
    denies_main(&[
        r#"echo x > "$(echo "`git push origin \"main\"`")""#,
        r#"echo x > "$(echo "a `git push \"origin\" \"main\"` b")""#,
        r#"echo x > "$(echo "${a:-`git push origin \"main\"`}")""#,
        r#"echo x > "$(echo "$(echo "`git push origin \"main\"`")")""#,
        r#"echo x > "$(echo "$(echo "$(echo "`git push origin \"main\"`")")")""#,
        r#"echo x > "`echo \"$(git push origin \"main\")\"`""#,
        r#"cat < "$(echo "a $(git push origin "main") b")""#,
        r#"echo x > "`git push origin \"main\"`""#,
    ]);
}

#[test]
fn r23_the_first_argument_is_the_shell() {
    denies_main(&[
        "{ $BASH_ARGV0; } <<< \"git push origin main\"",
        "{ ${BASH_ARGV0}; } <<< 'git push origin main'",
        "{ \"$BASH_ARGV0\"; } <<< 'git push origin main'",
        "{ exec \"${BASH_ARGV0}\"; } <<< 'git push origin main'",
    ]);
    denies(&[
        "$BASH_ARGV0 <<< 'git push origin main'",
        "${BASH_ARGV0} <<E\ngit push origin main\nE",
    ]);
    allows("Bash", &["echo $BASH_ARGV0; git status"]);
}

#[test]
fn r23_subscripts_take_linear_time() {
    for unit in [
        "{a[",
        "{a[1",
        "{a[1/1]}>b ",
        "{a[$( ",
        "{a[$(b)]}>c ",
        "{a[$(b >c)]}>d ",
        "{a[\"",
        "{a[' ",
        "{a[` ",
        "{a[${ ",
        "{a[$({a[1]}>b ",
        "> \"\\\\",
        "> \"\\$",
        "> \"${a:-\\$(",
        "> \"`\\\"a\\\"`\" ",
        "> \"$(> \"$(a)\")\" ",
        "> \"$(a \"$(b \"`c`\")\")\" ",
        "\"$(> ",
    ] {
        let began = Instant::now();
        pushes(&format!(
            "git status\n{}\n",
            unit.repeat(16 * 1024 / unit.len())
        ));
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
