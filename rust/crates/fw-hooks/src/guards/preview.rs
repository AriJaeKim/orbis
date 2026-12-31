use super::{shell, unwinding};

/// Built-in deobfuscated command-guard verdict for daemon guard preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinPreviewVerdict {
    pub decision: &'static str,
    pub rule_id: &'static str,
}

/// Tool names under which a preview evaluates only its own rules, without the built-in shell
/// findings. The second one reads the command in the PowerShell dialect.
pub const PREVIEW_TOOL: &str = "Preview";
pub const PREVIEW_POWERSHELL_TOOL: &str = "PreviewPowerShell";

/// Evaluate a shell command with the shared deobfuscated hardline / Windows / Unicode /
/// budgeted-lexer engine used by `guard_commands`.
pub fn preview_builtin_command(command: &str) -> Option<BuiltinPreviewVerdict> {
    preview_builtin_command_with_shell(command, false)
}

/// Evaluate a shell command with an explicit PowerShell dialect flag so daemon previews
/// match live `Bash` and `PowerShell` hook verdicts.
pub fn preview_builtin_command_with_shell(
    command: &str,
    powershell: bool,
) -> Option<BuiltinPreviewVerdict> {
    let Some((finding, literal)) = unwinding(|| {
        (
            shell::inspect(command, None, powershell),
            super::literal::commands::inspect(command, None, false, powershell),
        )
    }) else {
        return Some(BuiltinPreviewVerdict {
            decision: "require_approval",
            rule_id: "guard_error",
        });
    };
    if let Some(extra) = literal
        .filter(|f| finding.is_none() || f.is_deny() && !finding.is_some_and(|v| v.is_deny()))
    {
        return Some(BuiltinPreviewVerdict {
            decision: if extra.is_deny() {
                "block"
            } else {
                "require_approval"
            },
            rule_id: extra.details().0,
        });
    }
    finding.map(|finding| BuiltinPreviewVerdict {
        decision: if finding.is_deny() {
            "block"
        } else {
            "require_approval"
        },
        rule_id: finding.code(),
    })
}
