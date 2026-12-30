//! Reasons for which shell inspection denies a command or asks for review.
#![forbid(unsafe_code)]
use super::{envelope, hardline, COMMANDS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Finding {
    ParserBudgetExceeded,
    Invisible,
    Escape,
    Windows,
    SelfRepo,
    SensitiveTransfer,
    SensitiveRead,
    Startup,
    Hardline(hardline::HardlineKind),
    Syntax,
}

impl Finding {
    pub(super) fn is_deny(self) -> bool {
        matches!(
            self,
            Self::SensitiveTransfer | Self::SelfRepo | Self::Hardline(_)
        )
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::ParserBudgetExceeded => "ParserBudgetExceeded",
            Self::Invisible => "invisible-control",
            Self::Escape => "shell-escape",
            Self::Windows => "windows-evasion",
            Self::SelfRepo => "self_repo_guard",
            Self::SensitiveTransfer => "credential-transfer",
            Self::SensitiveRead => "credential-read",
            Self::Startup => "startup-write",
            Self::Hardline(kind) => kind.code(),
            Self::Syntax => "shell-syntax",
        }
    }

    pub(super) fn response(self) -> String {
        let message = match self {
            Self::ParserBudgetExceeded => "Shell inspection exceeded its work limit.",
            Self::Invisible => "Hidden Unicode control in shell input.",
            Self::Escape => "Encoded shell escape requires review.",
            Self::Windows => "Shell indirection or escaped command requires review.",
            Self::SensitiveTransfer => "Command may transmit credentials.",
            Self::SensitiveRead => "Credential access requires review.",
            Self::Startup => "Startup or agent instruction changes require review.",
            Self::SelfRepo => "Command may modify protected Orbis controls.",
            Self::Hardline(kind) => kind.message(),
            Self::Syntax => "Incomplete shell quoting requires review.",
        };
        envelope(
            COMMANDS,
            if self.is_deny() { "deny" } else { "ask" },
            self.code(),
            message,
        )
    }
}
