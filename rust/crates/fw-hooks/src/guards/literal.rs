//! Literal readings shared with the skill threat scanner complement the command policy parser.
use super::*;

mod bash_escapes;
mod bash_quotes;
mod cmd;
pub(super) mod commands;
mod git_names;
mod heredocs;
mod keywords;
mod marks;
mod powershell;
pub(super) mod protected_branches;
mod redirects;
pub(super) mod shell;
mod threats;
