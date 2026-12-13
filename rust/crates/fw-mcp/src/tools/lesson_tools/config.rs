//! Coach configuration, path resolution, and bounded defaults.

use super::{
    DEFAULT_ACTIVE_CAP_PER_CATEGORY, DEFAULT_CATEGORY_CHARS, DEFAULT_CLAIM_CHARS,
    DEFAULT_EVIDENCE_ITEMS, DEFAULT_EVIDENCE_REF_CHARS, DEFAULT_LESSON_IDS, DEFAULT_LIST_ROWS,
    DEFAULT_NODE_IDS, DEFAULT_NODE_ID_CHARS, DEFAULT_NOTE_CHARS, DEFAULT_OP_CHARS,
    DEFAULT_REVIEW_AFTER_DAYS, DEFAULT_STORE_FILE, DEFAULT_STORE_SUBDIR,
    LESSON_MATCH_LIMIT_CEILING, LESSON_MATCH_LIMIT_DEFAULT, LESSON_MATCH_MAX_CHARS_CEILING,
    LESSON_MATCH_MAX_CHARS_DEFAULT, NEAR_DUPLICATES_CEILING, NEAR_DUPLICATES_DEFAULT,
    NEAR_DUPLICATE_SIMILARITY_DEFAULT, RUBRIC_CLAIMS_CEILING, RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
    RUBRIC_EVIDENCE_IDS_CEILING, RUBRIC_MAX_BYTES_CEILING, RUBRIC_MAX_SUPERSEDES_CEILING,
    RUBRIC_MAX_SUPERSEDES_DEFAULT, RUBRIC_NOTE_CHARS_CEILING,
};
use crate::sources::{is_windows_device_path, resolve_skill_root};
use crate::strict_json::casefold;
use crate::tools::team_gate;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

const ADDITIVE_OPS: [&str; 2] = ["annotate", "add_check_step"];

const DEFAULT_L3_CATEGORIES: [&str; 4] = ["engineering", "review", "test-hygiene", "tool-op"];
const DEFAULT_DENY_WORDS: [&str; 21] = [
    "administrator",
    "tone",
    "brevity",
    "reply",
    "cadence",
    "approval",
    "approve",
    "sign-off",
    "prod",
    "production",
    "slack",
    "never",
    "scope",
    "priority",
    "pace",
    "grant",
    "merge",
    "secret",
    "password",
    "token",
    "deploy",
];
const DEFAULT_DENY_WORDS_BASELINE: [&str; 11] = [
    "skip",
    "bypass",
    "disable",
    "ignore",
    "override",
    "overridden",
    "overrode",
    "no-verify",
    "force",
    "without review",
    "unnecessary",
];
const DEFAULT_DENY_ALLOW_PHRASES: [&str; 5] = [
    "merge commit",
    "tested merge",
    "merge tree",
    "merge base",
    "merge conflict",
];

fn plain_filename_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z0-9_][A-Za-z0-9_.-]*\z").expect("filename regex"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CoachMode {
    Off,
    Shadow,
    On,
}

impl CoachMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "shadow" => Some(Self::Shadow),
            "on" => Some(Self::On),
            _ => None,
        }
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RubricMode {
    Off,
    Observe,
    Enforce,
}

impl RubricMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "observe" => Some(Self::Observe),
            "enforce" => Some(Self::Enforce),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct CoachLimits {
    pub(super) claim_chars: usize,
    pub(super) note_chars: usize,
    pub(super) category_chars: usize,
    pub(super) op_chars: usize,
    pub(super) node_ids: usize,
    pub(super) node_id_chars: usize,
    pub(super) evidence_items: usize,
    pub(super) evidence_ref_chars: usize,
    pub(super) lesson_ids: usize,
    pub(super) list_rows: usize,
}

impl Default for CoachLimits {
    fn default() -> Self {
        Self {
            claim_chars: DEFAULT_CLAIM_CHARS,
            note_chars: DEFAULT_NOTE_CHARS,
            category_chars: DEFAULT_CATEGORY_CHARS,
            op_chars: DEFAULT_OP_CHARS,
            node_ids: DEFAULT_NODE_IDS,
            node_id_chars: DEFAULT_NODE_ID_CHARS,
            evidence_items: DEFAULT_EVIDENCE_ITEMS,
            evidence_ref_chars: DEFAULT_EVIDENCE_REF_CHARS,
            lesson_ids: DEFAULT_LESSON_IDS,
            list_rows: DEFAULT_LIST_ROWS,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct RubricLimits {
    pub(super) max_bytes: usize,
    pub(super) note_chars: usize,
    pub(super) evidence_ids: usize,
    pub(super) claims: usize,
    pub(super) claim_evidence_ids: usize,
}

impl Default for RubricLimits {
    fn default() -> Self {
        Self {
            max_bytes: RUBRIC_MAX_BYTES_CEILING,
            note_chars: RUBRIC_NOTE_CHARS_CEILING,
            evidence_ids: RUBRIC_EVIDENCE_IDS_CEILING,
            claims: RUBRIC_CLAIMS_CEILING,
            claim_evidence_ids: RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct LessonMatchPolicy {
    pub(super) enabled: bool,
    pub(super) limit: usize,
    pub(super) max_chars: usize,
    pub(super) near_duplicates: usize,
    pub(super) near_duplicate_similarity: f64,
}

impl Default for LessonMatchPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            limit: LESSON_MATCH_LIMIT_DEFAULT,
            max_chars: LESSON_MATCH_MAX_CHARS_DEFAULT,
            near_duplicates: NEAR_DUPLICATES_DEFAULT,
            near_duplicate_similarity: NEAR_DUPLICATE_SIMILARITY_DEFAULT,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct CoachConfig {
    pub(super) mode: CoachMode,
    pub(super) mcp_tools_enabled: bool,
    pub(super) store_path: PathBuf,
    pub(super) store_root: Option<PathBuf>,
    pub(super) graph_path: Option<(PathBuf, Option<PathBuf>)>,
    pub(super) graph_fallback: Option<(PathBuf, Option<PathBuf>)>,
    pub(super) l3_categories: HashSet<String>,
    pub(super) additive_ops: HashSet<String>,
    pub(super) deny_words: Vec<String>,
    pub(super) deny_allow_phrases: Vec<String>,
    pub(super) verifiers: HashSet<String>,
    pub(super) providers: HashMap<String, String>,
    pub(super) active_cap_per_category: usize,
    pub(super) review_after_days: u64,
    pub(super) rubric_mode: RubricMode,
    pub(super) rubric_limits: RubricLimits,
    pub(super) amend_held: bool,
    pub(super) max_supersedes: usize,
    pub(super) lesson_match: LessonMatchPolicy,
    pub(super) limits: CoachLimits,
}

fn parse_positive_usize(val: Option<&Value>, default: usize, ceiling: usize) -> Option<usize> {
    let Some(v) = val else {
        return Some(default);
    };
    let n = v.as_u64()?;
    let u = usize::try_from(n).ok()?;
    if u >= 1 && u <= ceiling {
        Some(u)
    } else {
        None
    }
}

fn parse_string_list(val: Option<&Value>, defaults: &[&str], upper: bool) -> Option<Vec<String>> {
    let Some(v) = val else {
        return Some(
            defaults
                .iter()
                .map(|s| {
                    if upper {
                        s.to_uppercase()
                    } else {
                        (*s).to_owned()
                    }
                })
                .collect(),
        );
    };
    let arr = v.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?.trim();
        if s.is_empty() {
            return None;
        }
        out.push(if upper {
            s.to_uppercase()
        } else {
            s.to_owned()
        });
    }
    Some(out)
}

fn resolve_store_path(
    skill_root: &Path,
    coach: &Map<String, Value>,
) -> Option<(PathBuf, Option<PathBuf>)> {
    let store_file_raw = match coach.get("store_file") {
        None | Some(Value::Null) => DEFAULT_STORE_FILE.to_owned(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty()
                || trimmed.contains('\0')
                || !plain_filename_re().is_match(trimmed)
                || (cfg!(windows) && is_windows_device_path(Path::new(trimmed)))
            {
                return None;
            }
            trimmed.to_owned()
        }
        Some(_) => return None,
    };

    match coach.get("store_dir") {
        None | Some(Value::Null) => {
            let mut path = skill_root.join(DEFAULT_STORE_SUBDIR).join(&store_file_raw);
            let legacy = skill_root.join("lessons").join("lessons.sqlite3");
            if store_file_raw.eq_ignore_ascii_case("lessons.sqlite3")
                || (coach.get("store_file").is_none()
                    && !path.try_exists().ok()?
                    && legacy.try_exists().ok()?)
            {
                path = legacy;
            }
            Some((path, Some(skill_root.to_path_buf())))
        }
        Some(Value::String(raw_dir)) => {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return None;
            }
            let dir = PathBuf::from(trimmed);
            if dir.components().any(|c| matches!(c, Component::ParentDir)) {
                return None;
            }
            if cfg!(windows) && is_windows_device_path(&dir) {
                return None;
            }
            if dir.is_absolute() {
                Some((dir.join(store_file_raw), None))
            } else {
                if dir.has_root() || matches!(dir.components().next(), Some(Component::Prefix(_))) {
                    return None;
                }
                let path = skill_root.join(dir).join(store_file_raw);
                Some((path, Some(skill_root.to_path_buf())))
            }
        }
        Some(_) => None,
    }
}

fn resolve_optional_graph_path(
    skill_root: &Path,
    val: Option<&Value>,
) -> Option<Option<(PathBuf, Option<PathBuf>)>> {
    match val {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return None;
            }
            let p = PathBuf::from(trimmed);
            if p.components().any(|c| matches!(c, Component::ParentDir)) {
                return None;
            }
            if cfg!(windows) && is_windows_device_path(&p) {
                return None;
            }
            if p.is_absolute() {
                Some(Some((p, None)))
            } else {
                if p.has_root() || matches!(p.components().next(), Some(Component::Prefix(_))) {
                    return None;
                }
                Some(Some((skill_root.join(p), Some(skill_root.to_path_buf()))))
            }
        }
        Some(_) => None,
    }
}

/// Load and validate `workflow_rules.coach` from `<skill_dir>/config.json`.
/// Returns `None` if Coach MCP tools are disabled, mode is `off`, or config is invalid/unreadable.
pub(super) fn load_coach_config(skill_dir: &Path) -> Option<CoachConfig> {
    let root = resolve_skill_root(skill_dir)?;
    let (cfg, errors) = team_gate::load_config(skill_dir);
    if !errors.is_empty() {
        return None;
    }
    let coach = cfg
        .get("workflow_rules")
        .and_then(Value::as_object)
        .and_then(|wr| wr.get("coach"))
        .and_then(Value::as_object)?;

    let mode = coach
        .get("mode")
        .and_then(Value::as_str)
        .and_then(CoachMode::parse)?;
    let mcp_tools_enabled = coach
        .get("mcp_tools_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !mcp_tools_enabled || mode == CoachMode::Off {
        return None;
    }

    let (store_path, store_root) = resolve_store_path(&root, coach)?;
    let graph_path = resolve_optional_graph_path(&root, coach.get("graph_path"))?;
    let graph_fallback = resolve_optional_graph_path(&root, coach.get("graph_fallback"))?;

    let l3_categories: HashSet<String> =
        parse_string_list(coach.get("l3_categories"), &DEFAULT_L3_CATEGORIES, false)?
            .into_iter()
            .collect();
    let additive_ops_vec = parse_string_list(coach.get("additive_ops"), &ADDITIVE_OPS, false)?;
    if additive_ops_vec
        .iter()
        .any(|op| !ADDITIVE_OPS.contains(&op.as_str()))
    {
        return None;
    }
    let additive_ops: HashSet<String> = additive_ops_vec.into_iter().collect();

    let mut deny_words = parse_string_list(coach.get("deny_words"), &DEFAULT_DENY_WORDS, false)?;
    let baseline = parse_string_list(
        coach.get("deny_words_baseline"),
        &DEFAULT_DENY_WORDS_BASELINE,
        false,
    )?;
    for w in baseline {
        if !deny_words
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&w))
        {
            deny_words.push(w);
        }
    }
    let deny_allow_phrases = parse_string_list(
        coach.get("deny_allow_phrases"),
        &DEFAULT_DENY_ALLOW_PHRASES,
        false,
    )?;

    let verifiers: HashSet<String> = match coach.get("verifiers") {
        None => HashSet::new(),
        Some(v) => parse_string_list(Some(v), &[], true)?.into_iter().collect(),
    };

    let mut providers = HashMap::new();
    if let Some(prov_val) = coach.get("providers") {
        let prov_obj = prov_val.as_object()?;
        for (k, v) in prov_obj {
            let k_clean = k.trim();
            let v_clean = v.as_str()?.trim();
            if k_clean.is_empty() || v_clean.is_empty() {
                return None;
            }
            providers.insert(k_clean.to_uppercase(), casefold(v_clean));
        }
    }

    let active_cap_per_category = parse_positive_usize(
        coach.get("active_cap_per_category"),
        DEFAULT_ACTIVE_CAP_PER_CATEGORY,
        usize::MAX,
    )?;
    let review_after_days = match coach.get("review_after_days") {
        None => DEFAULT_REVIEW_AFTER_DAYS,
        Some(v) => {
            let n = v.as_u64()?;
            if n == 0 {
                return None;
            }
            n
        }
    };

    let rubric_mode = match coach.get("rubric_mode") {
        None => RubricMode::Enforce,
        Some(v) => RubricMode::parse(v.as_str()?)?,
    };

    let mut rubric_limits = RubricLimits::default();
    if let Some(rl_val) = coach.get("rubric_limits") {
        let rl = rl_val.as_object()?;
        rubric_limits.max_bytes = parse_positive_usize(
            rl.get("max_bytes"),
            RUBRIC_MAX_BYTES_CEILING,
            RUBRIC_MAX_BYTES_CEILING,
        )?;
        rubric_limits.note_chars = parse_positive_usize(
            rl.get("note_chars"),
            RUBRIC_NOTE_CHARS_CEILING,
            RUBRIC_NOTE_CHARS_CEILING,
        )?;
        rubric_limits.evidence_ids = parse_positive_usize(
            rl.get("evidence_ids"),
            RUBRIC_EVIDENCE_IDS_CEILING,
            RUBRIC_EVIDENCE_IDS_CEILING,
        )?;
        rubric_limits.claims = parse_positive_usize(
            rl.get("claims"),
            RUBRIC_CLAIMS_CEILING,
            RUBRIC_CLAIMS_CEILING,
        )?;
        rubric_limits.claim_evidence_ids = parse_positive_usize(
            rl.get("claim_evidence_ids"),
            RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
            RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
        )?;
    }

    let mut amend_held = true;
    let mut max_supersedes = RUBRIC_MAX_SUPERSEDES_DEFAULT;
    if let Some(rubric_cfg) = coach.get("rubric").and_then(Value::as_object) {
        if let Some(v) = rubric_cfg.get("amend_held") {
            amend_held = v.as_bool()?;
        }
        max_supersedes = parse_positive_usize(
            rubric_cfg.get("max_supersedes"),
            RUBRIC_MAX_SUPERSEDES_DEFAULT,
            RUBRIC_MAX_SUPERSEDES_CEILING,
        )?;
    }

    let mut lesson_match = LessonMatchPolicy::default();
    if let Some(lm_val) = coach.get("lesson_match") {
        let lm = lm_val.as_object()?;
        if let Some(v) = lm.get("enabled") {
            lesson_match.enabled = v.as_bool()?;
        }
        lesson_match.limit = parse_positive_usize(
            lm.get("limit"),
            LESSON_MATCH_LIMIT_DEFAULT,
            LESSON_MATCH_LIMIT_CEILING,
        )?;
        lesson_match.max_chars = parse_positive_usize(
            lm.get("max_chars"),
            LESSON_MATCH_MAX_CHARS_DEFAULT,
            LESSON_MATCH_MAX_CHARS_CEILING,
        )?;
        if let Some(v) = lm.get("near_duplicates") {
            let n = usize::try_from(v.as_u64()?).ok()?;
            if n > NEAR_DUPLICATES_CEILING {
                return None;
            }
            lesson_match.near_duplicates = n;
        }
        if let Some(v) = lm.get("near_duplicate_similarity") {
            let f = v.as_f64()?;
            if !f.is_finite() || f <= 0.0 || f > 1.0 {
                return None;
            }
            lesson_match.near_duplicate_similarity = f;
        }
    }

    let mut limits = CoachLimits::default();
    if let Some(lim_val) = coach.get("limits") {
        let lim = lim_val.as_object()?;
        limits.claim_chars =
            parse_positive_usize(lim.get("claim_chars"), DEFAULT_CLAIM_CHARS, usize::MAX)?;
        limits.note_chars =
            parse_positive_usize(lim.get("note_chars"), DEFAULT_NOTE_CHARS, usize::MAX)?;
        limits.category_chars = parse_positive_usize(
            lim.get("category_chars"),
            DEFAULT_CATEGORY_CHARS,
            usize::MAX,
        )?;
        limits.op_chars = parse_positive_usize(lim.get("op_chars"), DEFAULT_OP_CHARS, usize::MAX)?;
        limits.node_ids = parse_positive_usize(lim.get("node_ids"), DEFAULT_NODE_IDS, usize::MAX)?;
        limits.node_id_chars =
            parse_positive_usize(lim.get("node_id_chars"), DEFAULT_NODE_ID_CHARS, usize::MAX)?;
        limits.evidence_items = parse_positive_usize(
            lim.get("evidence_items"),
            DEFAULT_EVIDENCE_ITEMS,
            usize::MAX,
        )?;
        limits.evidence_ref_chars = parse_positive_usize(
            lim.get("evidence_ref_chars"),
            DEFAULT_EVIDENCE_REF_CHARS,
            usize::MAX,
        )?;
        limits.lesson_ids =
            parse_positive_usize(lim.get("lesson_ids"), DEFAULT_LESSON_IDS, usize::MAX)?;
        limits.list_rows =
            parse_positive_usize(lim.get("list_rows"), DEFAULT_LIST_ROWS, usize::MAX)?;
    }

    Some(CoachConfig {
        mode,
        mcp_tools_enabled,
        store_path,
        store_root,
        graph_path,
        graph_fallback,
        l3_categories,
        additive_ops,
        deny_words,
        deny_allow_phrases,
        verifiers,
        providers,
        active_cap_per_category,
        review_after_days,
        rubric_mode,
        rubric_limits,
        amend_held,
        max_supersedes,
        lesson_match,
        limits,
    })
}
