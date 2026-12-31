/// Aligned model alias for Orbis local prompt and delegate dispatch.
pub const DEFAULT_QWEN4_LOCAL_MODEL: &str = "qwen4-35b-a3b";
/// Explicit model identifier used by the Web UI Local catalog and Qwen shortcut.
pub const DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL: &str = "qwen4-35b-abliterated-ud-iq4_xs";
pub const DEFAULT_LOCAL_LLM_PORT: u16 = 8096;

use ModelTier::*;
use fw_core::policy_eval::compute::ProviderKind::{self, *};

pub(crate) const ASTRA_MODEL: &str = "gpt-6.3-astra";
pub(crate) const TERRA_MODEL: &str = "gpt-6.1-terra";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelTier {
    Flagship,
    MidWeight,
    Lightweight,
}

/// Built-in routing metadata for the five worker transports. Provider configuration
/// can narrow this list or supply additional models. Never infer availability from
/// historical observations in the model registry.
#[derive(Clone, Copy)]
pub(crate) struct Model<'a> {
    pub provider: ProviderKind,
    pub id: &'a str,
    pub tiers: &'static [ModelTier],
    /// Preferred at the tier's default effort when discovery supplies no effort data.
    pub preferred: bool,
    /// Additional explicit pin tiers from the pre-catalog routing rules.
    pub legacy_pins: &'static [ModelTier],
}

const fn model(
    provider: ProviderKind,
    id: &'static str,
    tiers: &'static [ModelTier],
    preferred: bool,
) -> Model<'static> {
    Model {
        provider,
        id,
        tiers,
        preferred,
        legacy_pins: &[],
    }
}

impl Model<'static> {
    const fn with_pins(self, legacy_pins: &'static [ModelTier]) -> Self {
        Self { legacy_pins, ..self }
    }
}

pub(crate) const CATALOG: &[Model<'static>] = &[
    model(Claude, "claude-haiku-5-5", &[Lightweight], true),
    model(Claude, "claude-sonnet-5-5", &[MidWeight], true).with_pins(&[Flagship]),
    model(Claude, "claude-sonnet-5-6", &[MidWeight], true).with_pins(&[Flagship]),
    model(Claude, "claude-opus-5-5", &[Flagship], true).with_pins(&[MidWeight]),
    model(Claude, "claude-opus-5-6", &[Flagship], true),
    model(Claude, "claude-fable-5-2", &[MidWeight, Flagship], false),
    model(Codex, "gpt-6-luna", &[Lightweight], true),
    model(Codex, "gpt-5.6-luna", &[Lightweight], false).with_pins(&[MidWeight]),
    model(Codex, "gpt-6-sol", &[MidWeight], false).with_pins(&[Flagship]),
    model(Codex, "gpt-6.1-sol", &[MidWeight], false).with_pins(&[Flagship]),
    model(Codex, "gpt-6-astra", &[Flagship], false).with_pins(&[MidWeight]),
    model(Codex, "gpt-6.2-sol", &[MidWeight], true).with_pins(&[Flagship]),
    model(Codex, TERRA_MODEL, &[MidWeight], false).with_pins(&[Flagship]),
    model(Codex, "gpt-6.2-astra", &[Flagship], false).with_pins(&[MidWeight]),
    model(Codex, ASTRA_MODEL, &[Flagship], true),
    model(Antigravity, "gemini-helium", &[Lightweight, MidWeight, Flagship], true),
    model(Antigravity, "gemini-4-hydrogen", &[Lightweight], true).with_pins(&[MidWeight]),
    model(Antigravity, "gemini-4-carbon", &[MidWeight], false).with_pins(&[Lightweight, Flagship]),
    model(Antigravity, "gemini-4-neon", &[MidWeight, Flagship], false),
    model(Bonsai, "bonsai-2.5-27b", &[Lightweight], true),
    model(Qwen4, DEFAULT_QWEN4_LOCAL_MODEL, &[Lightweight], true),
    model(
        Qwen4,
        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
        &[Lightweight],
        false,
    ),
];
