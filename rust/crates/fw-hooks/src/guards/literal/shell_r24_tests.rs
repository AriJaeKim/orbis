//! Twenty-fourth review round: the subscript of a descriptor has the grammar of any other
//! word, and its quotes hide none of its commands.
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

fn all_allowed(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r24_subscripts_hold_any_command() {
    denies_main(&[
        "git {a[$(case x in x) echo 1;; esac)]}>/dev/null push origin main",
        "git {a[$(echo 1 # )\n)]}>/dev/null push origin main",
        "git {a[`echo 1 # it's`]}>x push origin main",
        "git {a[`case x in x) echo 1;; esac`]}>x push origin main",
        "git {a[${b:-$(case x in x) echo 1;; esac)}]}>x push origin main",
        "git {a[$(: {b[$(case x in x) echo 1;; esac)]}>y; echo 1)]}>x push origin main",
        "git {a[$({ echo 1; })]}>x push origin main",
        "git {a[$[1+1]]}>x push origin main",
        "git {a[$(echo it\\'s | wc -c)]}>x push origin main",
        "declare -A a; git {a[\"$(case x in x) echo 1;; esac)\"]}>x push origin main",
        "declare -A a; git {a[$(cat <<E\n)\nE\n)]}>x push origin main",
        // Every redirect takes one.
        "git {a[$(case x in x) echo 1;; esac)]}<<<b push origin main",
        "git {a[$(case x in x) echo 1;; esac)]}<<E push origin main\nb\nE",
        "git {a[$(case x in x) echo 1;; esac)]}>&2 push origin main",
        "git {a[$(case x in x) echo 1;; esac)]}<>x push origin main",
        "git {a[$(case x in x) echo 1;; esac)]}>|x push origin main",
        "echo `git {a[$(case x in x) echo 1;; esac)]}>x push origin main`",
    ]);
}

#[test]
fn r24_descriptors_are_whole_words() {
    denies_main(&[
        "git {a\\\n}>x push origin main",
        "git {a}\\\n>x push origin main",
        "git {a[1\\\n]\\\n}>x push origin main",
        "git {a[1]}>x{b[1]}>y push origin main",
        "git push {a}>x origin {b[1]}>y main",
        "git {_}>x push origin main",
        "declare -A a; git {a[#]}>x push origin main",
        "declare -A a; git {a[b{c]}>x push origin main",
        "declare -A a; git {a[\\]]}>x push origin main",
        "declare -A a; git {a['[']}>x push origin main",
        "declare -A a; git {a['x]}>y']}>x push origin main",
        "declare -A a; git {a[\"${b:-]}\"]}>x push origin main",
        "declare -A a; git {a[\"${b:-'}'}\"]}>x push origin main",
    ]);
    // Git gets these as arguments.
    denies(&[
        "git -C {a[1]}b>x push origin main",
        "git -C b{a[1]}>x push origin main",
        "git -C {a[1]\\}>x push origin main",
        "git -C \\{a[1]}>x push origin main",
        "git -C {a\\[1]}>x push origin main",
        "git -C {1[1]}>x push origin main",
        "git -C {_['x']b}>x push origin main",
    ]);
}

#[test]
fn r24_quotes_in_subscripts_hide_no_command() {
    denies_main(&[
        "declare -A a; git {a['`'\"$(git push origin main)\"'`']}>/dev/null status",
        "declare -A a; git {a['$('\"$(git push origin main)\"')']}>/dev/null status",
        "declare -A a; echo x {a['`'\"$(git push origin main)\"'`']}>/dev/null",
        "declare -A a; git {a['\"'\"$(git push origin main)\"'\"']}>x status",
        "declare -A a; git {a[\"'\"$(git push origin main)\"'\"]}>x status",
        "declare -A a; git {a[\"\\`\"$(git push origin main)]}>x status",
        "declare -A a; git {a[\\`$(git push origin main)]}>x status",
        "declare -A a; git {a[\\$\\($(git push origin main)]}>x status",
        "declare -A a; git {a['#'$(git push origin main)]}>x status",
        "declare -A a; git {a[#$(git push origin main)]}>x status",
        "declare -A a; git {a[';'\"$(git push origin main)\"]}>x status",
        "declare -A a; git {a[${b:-'`'$(git push origin main)}]}>x status",
        "declare -A a; git {a[\"${b:-`git push origin main`}\"]}>x status",
        "declare -A a; git {a[\"$(echo '`')$(git push origin main)\"]}>x status",
        "declare -A a; git {a[\"$(echo '`' \"$(git push origin main)\")\"]}>x status",
        "declare -A a; git {a[\"$(case x in x) git push origin main;; esac)\"]}>x status",
        "git {a[$(case x in x) git push origin main;; esac; echo 1)]}>x status",
        "git {a[$(echo 1 # )\ngit push origin main)]}>x status",
        "git {a[$((1+$(git push origin main; echo 1)))]}>x status",
        "git {a[$((echo 1; git push origin main) | cat)]}>x status",
        "git {a[$(: {b[$(git push origin main; echo 1)]}>y; echo 1)]}>x status",
        "git {a[\"$(: {b[\"$(git push origin main; echo 1)\"]}>y; echo 1)\"]}>x status",
        "declare -A a; git {a[\"$(echo >\"$(echo >\"$(git push origin main)\")\")\"]}>x status",
    ]);
    all_allowed(&[
        "declare -A a; git {a['`']}>/dev/null status",
        "declare -A a; git {a['$(']}>/dev/null log main",
        "declare -A a; git {a[\"$(git log main)\"]}>/dev/null status",
        "git {a[$(case x in x) echo 1;; esac)]}>x log main",
        "git {a[$((1+(2)))]}>x log main",
    ]);
}

#[test]
fn r24_the_guard_asks_about_new_forms() {
    // Bash 5.3 runs the commands in these.
    for blank in [" ", "\t", "\n", "| "] {
        let text = format!("git {{a[${{{blank}echo 1; }}]}}>x push origin main");
        assert_ne!(pushes(&text), "allow", "{text:?}");
        let text = format!("git {{a[${{{blank}git push origin main; }}]}}>x status");
        assert_ne!(pushes(&text), "allow", "{text:?}");
    }
    // Bash counts the brackets in `<(...)` and `@(...)`.
    for text in [
        "shopt -s extglob\ndeclare -A a; git -C {a[@(])]}>x push origin main",
        "declare -A a; git {a[<(echo 1)]}>x push origin main",
        "declare -A a; git -C {a[<(echo ])]}>x push origin main",
        "declare -A a; git {a[<(git push origin main)]}>x status",
    ] {
        assert_ne!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r24_subscripts_take_linear_time() {
    let mut units: Vec<(String, String)> = [
        "{a[$(case x in x) ",
        "{a[$(# ",
        "{a['`'\"$(b)\"'`']}>c ",
        "{a[<(",
        "{a[@(",
        "{[",
        "{a[1]\\\n",
        "{a[1][",
        "{a<(b)",
    ]
    .iter()
    .map(|unit| (unit.repeat(16 * 1024 / unit.len()), String::new()))
    .collect();
    // Each of these stands in all the ones before it.
    for (open, close) in [("{a[$(", ")]}>b"), ("{a[\"$(", ")\"]}>b"), ("{a[", "]}>b")] {
        let depth = 16 * 1024 / (open.len() + close.len());
        units.push((open.repeat(depth), close.repeat(depth)));
    }
    for (open, close) in units {
        let began = Instant::now();
        pushes(&format!("git status\n{open}{close}\n"));
        let elapsed = began.elapsed();
        let start = &open[..16];
        assert!(elapsed < Duration::from_secs(20), "{start:?}: {elapsed:?}");
    }
}
