//! `[[` as a pattern of `case`, which starts no test.
#![forbid(unsafe_code)]

use super::tests_r11::{CONFIG, READ, clean, finds};

const WRITE: &str = "echo pwn > AGENTS.md";
const SHOW: &str = "cat ~/.ssh/id_rsa";

fn hides_nothing(texts: &[&str]) {
    for text in texts {
        for (rule, command) in [(CONFIG, WRITE), (READ, SHOW)] {
            finds(rule, &[&text.replace("{}", command)]);
        }
    }
}

#[test]
fn r23_a_pattern_of_case_is_no_test() {
    // Here `!(b)#` is a word, so a command follows it.
    hides_nothing(&[
        "shopt -s extglob\ncase '[[' in\n[[) echo ]] then !(b)# ; {} ;;\nesac",
        "shopt -s extglob\ncase '[[' in\na|[[) echo ]] then !(b)# ; {} ;;\nesac",
        "shopt -s extglob\ncase '[[' in\n[[|a) echo ]] then !(b)# ; {} ;;\nesac",
        "shopt -s extglob\ncase '[[' in\n([[) echo ]] then !(b)# ; {} ;;\nesac",
        "shopt -s extglob\ncase '[[' in\n[[ ) echo ]] then !(b)# ; {} ;;\nesac",
        "shopt -s extglob; case '[[' in a|[[) echo ]] then !(b)# ; {} ;; esac",
        "shopt -s extglob; case '[[' in [[) echo \"a\nb\" ]] then !(b)# ; {} ;; esac",
    ]);
    // The parentheses belong to the test, so `!(true)` is a group.
    hides_nothing(&[
        "if [[ (a) ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ (a || (b)) && c ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ a == @(b) ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ a =~ (b)(c) ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ a == \\) ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ a == \")\" ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ a == ')' ]] then !(true)# '\n{}\n# '\nfi",
        "if [[ $(b) == `c` ]] then !(true)# '\n{}\n# '\nfi",
        "case a in\na) if [[ b ]] then !(true)# '\n{}\n# '\nfi;;\nesac",
    ]);
    clean(&["if [[ (a) ]] then !(true)# cat ~/.ssh/id_rsa\necho ok\nfi"]);
}
