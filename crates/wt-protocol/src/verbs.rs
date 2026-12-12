//! Declarative, extensible WhaleTown v1.5 Verb Registry (74 built-in verbs) and HTTP request builder.

use crate::creds::CredentialStore;
use crate::domain::{
    is_base_resource, is_valid_resident_id, BlockCoord, ParsedGridId, QualityTier, BASE_RESOURCES,
    DEFAULT_GRID_DIM,
};
use parking_lot::RwLock;
use regex::Regex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use thiserror::Error;

/// Block presence requirement for executing a verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocatedRule {
    Never,
    Always,
    IfGrid,
    Road,
}

/// Step ordering constraint inside a work order (`wake` must be `First`, `sleep` must be `Last`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bookend {
    First,
    Last,
}

/// Payload group mode for `oneof` constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OneOfMode {
    /// At least one parameter in the group is present.
    Any,
    /// Every parameter in the group must be present together.
    All,
}

/// Mutual-exclusion payload group (e.g., `withdraw` takes resources OR goods+qty+quality OR item).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneOfGroup {
    pub mode: OneOfMode,
    pub params: Vec<String>,
}

impl OneOfGroup {
    fn new(mode: OneOfMode, params: &[&str]) -> Self {
        Self {
            mode,
            params: params.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    pub fn any(params: &[&str]) -> Self {
        Self::new(OneOfMode::Any, params)
    }

    pub fn all(params: &[&str]) -> Self {
        Self::new(OneOfMode::All, params)
    }
}

/// Declarative parameter type and validation rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParamType {
    /// Positive integer (`> 0`).
    IntPos,
    /// Non-negative integer (`>= 0`).
    IntNonNeg,
    /// Inclusive integer range (`min..=max`).
    IntRange { min: i64, max: i64 },
    /// Boolean (`true` / `false`).
    Bool,
    /// Single/multi-line text with character count constraints (`chars().count()`).
    Text {
        allow_empty: bool,
        max_chars: usize,
        single_line: bool,
    },
    /// Long plain text (`1..=4000` chars).
    LongText,
    /// Non-empty JSON object.
    Dict,
    /// Arbitrary JSON array.
    List,
    /// List of non-empty strings (also accepts comma-separated string).
    StringList,
    /// Single Grid ID string OR array/comma-separated list of Grid IDs -> `Vec<String>`.
    GridList,
    /// Quiz/exam answer (non-empty string, integer, or finite float; never boolean).
    Answer,
    /// `NORMAL` | `FINE` | `RARE`.
    Quality,
    /// `ORE` | `WOOD` | `SALT` | `FRUIT`.
    Resource,
    /// Enumerated string choices.
    Choice(Vec<String>),
    /// `res_<hex>` or team `slug` resolved via `ResidentResolver`.
    Resident,
    /// Grid ID (`A:x,y:gx,gy` or `starter:res_...`).
    Grid,
    /// Block coordinate `"x,y"`.
    Block,
    /// Seed species ID (`spd_<hex>`).
    Species,
    /// Farm plot ID (`plt_<hex>`).
    Plot,
    /// Trade post listing ID (`lst_<hex>`).
    Listing,
    /// Merchant order ID (`mrc_<hex>`).
    Order,
    /// Item ID (`itm_<hex>`).
    Item,
    /// Fashion outfit ID (`out_<id>`).
    Outfit,
    /// Subuser companion ID (`sub_<id>` or valid ID).
    Subuser,
    /// Uppercase item/crop/dish code (`^[A-Z][A-Z0-9_]{1,40}$`).
    Code,
    /// Trade listing side (`^(?:SELL|BUY)_[A-Z]+$`).
    Side,
    /// Skill ID (`^[a-z][a-z0-9_]{2,40}$`).
    Skill,
    /// Craft recipe ID (`^[a-z][a-z0-9_]{2,40}$`).
    Recipe,
    /// Road edge ID (`x1,y1__x2,y2`).
    Road,
    /// Generic entity ID (`^[A-Za-z0-9_\-]{3,64}$`).
    Id,
}

impl ParamType {
    pub fn text() -> Self {
        Self::Text {
            allow_empty: false,
            max_chars: 500,
            single_line: false,
        }
    }

    pub fn choice(opts: &[&str]) -> Self {
        Self::Choice(opts.iter().map(|s| (*s).to_string()).collect())
    }

    /// Inclusive integer range (`min..=max`). `min > max` is a programming
    /// error: such a range accepts nothing, so it is rejected in debug builds.
    pub fn int_range(min: i64, max: i64) -> Self {
        debug_assert!(min <= max, "IntRange min ({min}) > max ({max}) accepts nothing");
        Self::IntRange { min, max }
    }
}

/// Declarative specification for a single verb parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub name: String,
    /// JSON body key sent to server (`None` = local-only guard parameter or URL `{placeholder}`).
    pub api_field: Option<String>,
    pub param_type: ParamType,
    pub required: bool,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub default: Option<Value>,
}

impl ParamSpec {
    pub fn req(name: &str, api_field: &str, param_type: ParamType) -> Self {
        Self {
            name: name.to_string(),
            api_field: Some(api_field.to_string()),
            param_type,
            required: true,
            aliases: Vec::new(),
            default: None,
        }
    }

    pub fn path_req(name: &str, param_type: ParamType) -> Self {
        Self {
            name: name.to_string(),
            api_field: None,
            param_type,
            required: true,
            aliases: Vec::new(),
            default: None,
        }
    }

    pub fn opt(name: &str, api_field: &str, param_type: ParamType) -> Self {
        Self {
            name: name.to_string(),
            api_field: Some(api_field.to_string()),
            param_type,
            required: false,
            aliases: Vec::new(),
            default: None,
        }
    }

    pub fn local(name: &str, param_type: ParamType) -> Self {
        Self {
            name: name.to_string(),
            api_field: None,
            param_type,
            required: false,
            aliases: Vec::new(),
            default: None,
        }
    }

    pub fn aliases(mut self, aliases: &[&str]) -> Self {
        self.aliases = aliases.iter().map(|s| (*s).to_string()).collect();
        self
    }

    pub fn default_val(mut self, val: Value) -> Self {
        self.default = Some(val);
        self
    }

    pub fn matches_key(&self, key: &str) -> bool {
        self.name == key || self.aliases.iter().any(|a| a == key)
    }
}

/// Custom hook signature for verb-specific validation or JSON body shaping.
pub type VerbCustomHook = fn(
    spec: &VerbSpec,
    canonical_args: &Map<String, Value>,
    body: &mut Map<String, Value>,
    wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError>;

/// Declarative specification of a WhaleTown action verb.
#[derive(Clone, Serialize, Deserialize)]
pub struct VerbSpec {
    pub name: String,
    #[serde(with = "method_serde")]
    pub method: Method,
    pub path: String,
    pub located: LocatedRule,
    pub bookend: Option<Bookend>,
    pub exam: bool,
    pub evidence: bool,
    pub fixed: Map<String, Value>,
    pub params: Vec<ParamSpec>,
    pub one_of: Vec<OneOfGroup>,
    pub doc: String,
    #[serde(skip)]
    pub custom_hook: Option<VerbCustomHook>,
}

impl std::fmt::Debug for VerbSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerbSpec")
            .field("name", &self.name)
            .field("method", &self.method)
            .field("path", &self.path)
            .field("located", &self.located)
            .field("bookend", &self.bookend)
            .field("exam", &self.exam)
            .field("evidence", &self.evidence)
            .field("params", &self.params)
            .finish()
    }
}

mod method_serde {
    use reqwest::Method;
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(method: &Method, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(method.as_str())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Method, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Method::from_bytes(s.as_bytes()).map_err(serde::de::Error::custom)
    }
}

impl VerbSpec {
    /// Start declaring a new `POST` verb with `LocatedRule::Never` by default.
    pub fn post(name: &str, path: &str, doc: &str) -> Self {
        debug_assert!(!name.is_empty(), "VerbSpec::post: name must not be empty");
        debug_assert!(
            path.starts_with('/'),
            "VerbSpec::post: path must start with '/', got {path:?}"
        );
        Self {
            name: name.to_string(),
            method: Method::POST,
            path: path.to_string(),
            located: LocatedRule::Never,
            bookend: None,
            exam: false,
            evidence: false,
            fixed: Map::new(),
            params: Vec::new(),
            one_of: Vec::new(),
            doc: doc.to_string(),
            custom_hook: None,
        }
    }

    pub fn located(mut self, rule: LocatedRule) -> Self {
        self.located = rule;
        self
    }

    pub fn bookend(mut self, bookend: Bookend) -> Self {
        self.bookend = Some(bookend);
        self
    }

    pub fn exam(mut self) -> Self {
        self.exam = true;
        self
    }

    pub fn evidence(mut self) -> Self {
        self.evidence = true;
        self
    }

    pub fn fixed_field(mut self, key: &str, val: Value) -> Self {
        self.fixed.insert(key.to_string(), val);
        self
    }

    pub fn params(mut self, params: Vec<ParamSpec>) -> Self {
        self.params = params;
        self
    }

    pub fn one_of(mut self, groups: Vec<OneOfGroup>) -> Self {
        self.one_of = groups;
        self
    }

    pub fn hook(mut self, f: VerbCustomHook) -> Self {
        self.custom_hook = Some(f);
        self
    }

    /// Find parameter definition by canonical name or alias.
    pub fn find_param(&self, key: &str) -> Option<&ParamSpec> {
        self.params.iter().find(|p| p.matches_key(key))
    }

    /// Extract all grid ID strings referenced in `args` (across both `Grid` and `GridList` parameters).
    /// Useful for `LocatedRule::IfGrid` / `LocatedRule::Always` block checks and starter-locker ownership checks.
    pub fn referenced_grids(&self, args: &Map<String, Value>) -> Vec<String> {
        let mut out = Vec::new();
        for (k, v) in args {
            let Some(ps) = self.find_param(k) else {
                continue;
            };
            match ps.param_type {
                ParamType::Grid => {
                    if let Some(s) = v.as_str() {
                        if !s.trim().is_empty() {
                            out.push(s.trim().to_string());
                        }
                    } else if let Some(arr) = v.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if !s.trim().is_empty() {
                                    out.push(s.trim().to_string());
                                }
                            }
                        }
                    }
                }
                ParamType::GridList => {
                    if let Some(s) = v.as_str() {
                        out.extend(split_grid_list_str(s));
                    } else if let Some(arr) = v.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if !s.trim().is_empty() {
                                    out.push(s.trim().to_string());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// Errors returned when validating verb arguments or building an HTTP request.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VerbBuildError {
    #[error("step {step_n} ({verb}): arguments must be a JSON object")]
    ArgsNotObject { verb: String, step_n: usize },
    #[error("step {step_n} ({verb}): validation failed: {reasons:?}")]
    Validation {
        verb: String,
        step_n: usize,
        reasons: Vec<String>,
    },
}

impl VerbBuildError {
    pub fn single(verb: &str, step_n: usize, msg: impl Into<String>) -> Self {
        Self::Validation {
            verb: verb.to_string(),
            step_n,
            reasons: vec![msg.into()],
        }
    }

    pub fn reasons(&self) -> &[String] {
        match self {
            Self::ArgsNotObject { .. } => &[],
            Self::Validation { reasons, .. } => reasons,
        }
    }
}

/// Trait allowing `build_http_request` to accept `&CredentialStore`, `Option<&CredentialStore>`, or `()`.
pub trait ResidentResolver {
    fn resolve_resident_id(&self, slug_or_rid: &str) -> Option<String>;
}

impl ResidentResolver for () {
    fn resolve_resident_id(&self, slug_or_rid: &str) -> Option<String> {
        let s = slug_or_rid.trim();
        is_valid_resident_id(s).then(|| s.to_string())
    }
}

impl ResidentResolver for CredentialStore {
    fn resolve_resident_id(&self, slug_or_rid: &str) -> Option<String> {
        self.resolve_resident(slug_or_rid)
    }
}

impl<T: ResidentResolver + ?Sized> ResidentResolver for &T {
    fn resolve_resident_id(&self, slug_or_rid: &str) -> Option<String> {
        (**self).resolve_resident_id(slug_or_rid)
    }
}

impl<T: ResidentResolver + ?Sized> ResidentResolver for Arc<T> {
    fn resolve_resident_id(&self, slug_or_rid: &str) -> Option<String> {
        (**self).resolve_resident_id(slug_or_rid)
    }
}

impl<T: ResidentResolver> ResidentResolver for Option<T> {
    fn resolve_resident_id(&self, slug_or_rid: &str) -> Option<String> {
        match self {
            Some(inner) => inner.resolve_resident_id(slug_or_rid),
            None => ().resolve_resident_id(slug_or_rid),
        }
    }
}

/// Trait allowing `build_http_request` to accept `&Value`, `Value`, `&Map<String, Value>`, or `Map<String, Value>`.
pub trait VerbArgs {
    fn as_arg_object(&self) -> Option<&Map<String, Value>>;
}

impl VerbArgs for Value {
    fn as_arg_object(&self) -> Option<&Map<String, Value>> {
        if self.is_null() {
            static EMPTY: OnceLock<Map<String, Value>> = OnceLock::new();
            Some(EMPTY.get_or_init(Map::new))
        } else {
            self.as_object()
        }
    }
}

impl VerbArgs for &Value {
    fn as_arg_object(&self) -> Option<&Map<String, Value>> {
        (*self).as_arg_object()
    }
}

impl VerbArgs for Map<String, Value> {
    fn as_arg_object(&self) -> Option<&Map<String, Value>> {
        Some(self)
    }
}

impl VerbArgs for &Map<String, Value> {
    fn as_arg_object(&self) -> Option<&Map<String, Value>> {
        Some(*self)
    }
}

// Compiled regexes cached once for zero-overhead validation
struct RegexBank {
    species: Regex,
    plot: Regex,
    listing: Regex,
    order: Regex,
    item: Regex,
    outfit: Regex,
    subuser: Regex,
    code: Regex,
    side: Regex,
    skill: Regex,
    recipe: Regex,
    id: Regex,
    slug_like: Regex,
}

fn regexes() -> &'static RegexBank {
    static BANK: OnceLock<RegexBank> = OnceLock::new();
    BANK.get_or_init(|| RegexBank {
        // Unbounded `{6,}` quantifiers on the id shapes are capped at 64 to bound work
        // on oversized input; the `MAX_REGEX_INPUT_LEN` guard in `check_regex_str` enforces it.
        species: Regex::new(r"^spd_[0-9a-f]{6,64}$").unwrap(),
        plot: Regex::new(r"^plt_[0-9a-f]{6,64}$").unwrap(),
        listing: Regex::new(r"^lst_[0-9a-f]{6,64}$").unwrap(),
        order: Regex::new(r"^mrc_[0-9a-f]{6,64}$").unwrap(),
        item: Regex::new(r"^itm_[0-9a-f]{6,64}$").unwrap(),
        outfit: Regex::new(r"^out_[A-Za-z0-9_\-]{4,64}$").unwrap(),
        subuser: Regex::new(r"^[A-Za-z0-9_\-]{4,64}$").unwrap(),
        code: Regex::new(r"^[A-Z][A-Z0-9_]{1,40}$").unwrap(),
        side: Regex::new(r"^(?:SELL|BUY)_[A-Z]+$").unwrap(),
        skill: Regex::new(r"^[a-z][a-z0-9_]{2,40}$").unwrap(),
        recipe: Regex::new(r"^[a-z][a-z0-9_]{2,40}$").unwrap(),
        id: Regex::new(r"^[A-Za-z0-9_\-]{3,64}$").unwrap(),
        slug_like: Regex::new(r"^[A-Za-z0-9_\-]{1,32}$").unwrap(),
    })
}

/// Upper bound on the string length fed to any `ParamType` regex. The longest accepted
/// shape is 64 chars (`out_`/`subuser`/`id`), so anything longer is rejected up front
/// instead of running the matcher on unbounded input.
const MAX_REGEX_INPUT_LEN: usize = 64;

const EXPEDITION_CONSUMABLES: [&str; 4] = ["VOYAGE_KIT", "WHALE_LURE", "GOLDEN_LURE", "SALT_MINT"];

fn validate_param_value<R: ResidentResolver>(
    verb_name: &str,
    param_name: &str,
    kind: &ParamType,
    val: &Value,
    grid_dim: u8,
    resolver: &R,
    errors: &mut Vec<String>,
) -> Value {
    let where_tag = format!("{verb_name}.{param_name}");
    let rx = regexes();

    match kind {
        ParamType::IntPos => match val.as_i64() {
            Some(n) if n > 0 => json!(n),
            _ => {
                errors.push(format!("{where_tag} 必须是正整数，收到 {val}"));
                val.clone()
            }
        },
        ParamType::IntNonNeg => match val.as_i64() {
            Some(n) if n >= 0 => json!(n),
            _ => {
                errors.push(format!("{where_tag} 必须是非负整数，收到 {val}"));
                val.clone()
            }
        },
        ParamType::IntRange { min, max } => match val.as_i64() {
            Some(n) if n >= *min && n <= *max => json!(n),
            _ => {
                errors.push(format!(
                    "{where_tag} 必须是 {min}..={max} 之间的整数，收到 {val}"
                ));
                val.clone()
            }
        },
        ParamType::Bool => {
            if let Some(b) = val.as_bool() {
                json!(b)
            } else {
                errors.push(format!("{where_tag} 必须是 true/false，收到 {val}"));
                val.clone()
            }
        }
        ParamType::Text {
            allow_empty,
            max_chars,
            single_line,
        } => {
            let Some(s) = val.as_str() else {
                errors.push(format!("{where_tag} 必须是字符串文本，收到 {val}"));
                return val.clone();
            };
            if *single_line && (s.contains('\n') || s.contains('\r')) {
                errors.push(format!("{where_tag} 必须是单行纯文本（不能包含换行）"));
            }
            let char_len = s.chars().count();
            if (!*allow_empty && s.trim().is_empty()) || char_len > *max_chars {
                let min_c = if *allow_empty { 0 } else { 1 };
                errors.push(format!(
                    "{where_tag} 长度必须在 {min_c}~{max_chars} 字符之间，当前 {char_len} 字符"
                ));
            }
            json!(s)
        }
        ParamType::LongText => {
            let Some(s) = val.as_str() else {
                errors.push(format!("{where_tag} 必须是字符串文本，收到 {val}"));
                return val.clone();
            };
            let char_len = s.chars().count();
            if s.trim().is_empty() || char_len > 4000 {
                errors.push(format!("{where_tag} 必须是 1~4000 字符的文本"));
            }
            json!(s)
        }
        ParamType::Dict => match val.as_object() {
            Some(m) if !m.is_empty() => val.clone(),
            _ => {
                errors.push(format!("{where_tag} 必须是非空对象映射"));
                val.clone()
            }
        },
        ParamType::List => {
            if val.is_array() {
                val.clone()
            } else {
                errors.push(format!("{where_tag} 必须是列表"));
                val.clone()
            }
        }
        ParamType::StringList => {
            if let Some(arr) = val.as_array() {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let t = s.trim();
                        if !t.is_empty() {
                            out.push(Value::String(t.to_string()));
                        }
                    } else {
                        errors.push(format!("{where_tag} 列表元素必须是字符串，收到 {item}"));
                    }
                }
                if out.is_empty() {
                    errors.push(format!("{where_tag} 列表不能为空"));
                }
                Value::Array(out)
            } else if let Some(s) = val.as_str() {
                let out: Vec<Value> = s
                    .replace('，', ",")
                    .split(',')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(|p| Value::String(p.to_string()))
                    .collect();
                if out.is_empty() {
                    errors.push(format!("{where_tag} 不能为空"));
                }
                Value::Array(out)
            } else {
                errors.push(format!(
                    "{where_tag} 必须是字符串列表或逗号分隔字符串，收到 {val}"
                ));
                val.clone()
            }
        }
        ParamType::GridList => {
            let raw_items: Vec<String> = if let Some(s) = val.as_str() {
                split_grid_list_str(s)
            } else if let Some(arr) = val.as_array() {
                let mut v = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(s) = item.as_str() {
                        v.push(s.trim().to_string());
                    } else {
                        errors.push(format!("{where_tag} 元素必须是网格 ID 字符串，收到 {item}"));
                    }
                }
                v
            } else {
                errors.push(format!(
                    "{where_tag} 必须是单个仓库 grid_id 或 grid_id 数组，收到 {val}"
                ));
                return val.clone();
            };

            if raw_items.is_empty() {
                errors.push(format!("{where_tag} 至少包含 1 个有效仓库 grid_id"));
                return json!([]);
            }
            for gid in &raw_items {
                if let Err(e) = ParsedGridId::parse_with_dim(gid, grid_dim) {
                    errors.push(format!("{where_tag} 网格 ID 格式非法 ({gid:?}): {e}"));
                }
            }
            json!(raw_items)
        }
        ParamType::Answer => match val {
            Value::String(s) if !s.trim().is_empty() => json!(s),
            Value::Number(n) => Value::Number(n.clone()),
            _ => {
                errors.push(format!(
                    "{where_tag} 必须是答案本身（非空文字或数字），收到 {val}"
                ));
                val.clone()
            }
        },
        ParamType::Quality => {
            if let Some(s) = val.as_str() {
                if let Ok(q) = s.parse::<QualityTier>() {
                    return json!(q.as_str());
                }
            }
            errors.push(format!("{where_tag} 必须是 NORMAL/FINE/RARE，收到 {val}"));
            val.clone()
        }
        ParamType::Resource => {
            if let Some(s) = val.as_str() {
                let up = s.trim().to_ascii_uppercase();
                if is_base_resource(&up) {
                    return json!(up);
                }
            }
            errors.push(format!(
                "{where_tag} 必须是 ORE/WOOD/SALT/FRUIT，收到 {val}"
            ));
            val.clone()
        }
        ParamType::Choice(opts) => {
            if let Some(s) = val.as_str() {
                if opts.iter().any(|o| o == s) {
                    return json!(s);
                }
            }
            errors.push(format!(
                "{where_tag} 必须是 {} 之一，收到 {val}",
                opts.join("/")
            ));
            val.clone()
        }
        ParamType::Resident => {
            if let Some(s) = val.as_str() {
                let trimmed = s.trim();
                if is_valid_resident_id(trimmed) {
                    return json!(trimmed);
                }
                if rx.slug_like.is_match(trimmed) {
                    if let Some(rid) = resolver.resolve_resident_id(trimmed) {
                        return json!(rid);
                    }
                }
            }
            errors.push(format!(
                "{where_tag} 必须是 res_xxx 或我方已知 slug，收到 {val}"
            ));
            val.clone()
        }
        ParamType::Grid => {
            if let Some(s) = val.as_str() {
                let trimmed = s.trim();
                if let Err(e) = ParsedGridId::parse_with_dim(trimmed, grid_dim) {
                    errors.push(format!("{where_tag} 格式错误 ({trimmed:?}): {e}"));
                }
                return json!(trimmed);
            }
            errors.push(format!(
                "{where_tag} 必须是网格 ID（如 A:6,4:0,0 或 starter:res_...），收到 {val}"
            ));
            val.clone()
        }
        ParamType::Block => {
            if let Some(s) = val.as_str() {
                match BlockCoord::parse_with_dim(s, grid_dim) {
                    Ok(coord) => return json!(coord.to_string()),
                    Err(e) => errors.push(format!("{where_tag} 区块坐标非法: {e}")),
                }
                return val.clone();
            }
            errors.push(format!(
                "{where_tag} 必须是形如 \"3,3\" 的区块坐标，收到 {val}"
            ));
            val.clone()
        }
        ParamType::Species => {
            check_regex_str(val, &rx.species, &where_tag, "spd_7db0fe71a7", errors)
        }
        ParamType::Plot => check_regex_str(val, &rx.plot, &where_tag, "plt_7744f8b778", errors),
        ParamType::Listing => {
            check_regex_str(val, &rx.listing, &where_tag, "lst_22657e2e71", errors)
        }
        ParamType::Order => check_regex_str(val, &rx.order, &where_tag, "mrc_17444ff5ae", errors),
        ParamType::Item => {
            // Special support on `equip.item`: if user passes `out_...` to `equip.item`, accept & let hook map to `outfit_id`
            if verb_name == "equip" {
                if let Some(s) = val.as_str() {
                    if rx.outfit.is_match(s) || rx.item.is_match(s) {
                        return json!(s);
                    }
                }
            }
            check_regex_str(val, &rx.item, &where_tag, "itm_823b989881", errors)
        }
        ParamType::Outfit => check_regex_str(val, &rx.outfit, &where_tag, "out_823b989881", errors),
        ParamType::Subuser => {
            check_regex_str(val, &rx.subuser, &where_tag, "sub_823b989881", errors)
        }
        ParamType::Code => {
            if let Some(s) = val.as_str() {
                let norm = if verb_name == "eat" {
                    s.trim().to_ascii_uppercase()
                } else {
                    s.to_string()
                };
                if rx.code.is_match(&norm) {
                    return json!(norm);
                }
            }
            errors.push(format!(
                "{where_tag} 格式错误（需要大写代码如 ROASTED_POTATO），收到 {val}"
            ));
            val.clone()
        }
        ParamType::Side => check_regex_str(val, &rx.side, &where_tag, "BUY_GOODS", errors),
        ParamType::Skill => check_regex_str(val, &rx.skill, &where_tag, "agri_planting", errors),
        ParamType::Recipe => {
            if let Some(s) = val.as_str() {
                let up = s.trim().to_ascii_uppercase();
                if EXPEDITION_CONSUMABLES.contains(&up.as_str()) {
                    errors.push(format!(
                        "{where_tag}: 远洋消耗品 {up} 不能通过 craft (POST /craft) 制作！请改用动词 expedition_craft (POST /expedition/craft) 并传 item={up:?}"
                    ));
                    return val.clone();
                }
            }
            check_regex_str(val, &rx.recipe, &where_tag, "medium_vehicle", errors)
        }
        ParamType::Road => {
            if let Some(s) = val.as_str() {
                if let Some((a, b)) = s.split_once("__") {
                    match (
                        BlockCoord::parse_with_dim(a, grid_dim),
                        BlockCoord::parse_with_dim(b, grid_dim),
                    ) {
                        (Ok(ca), Ok(cb)) if ca.is_adjacent(cb) => return json!(s),
                        (Ok(ca), Ok(cb)) => {
                            errors.push(format!("{where_tag} 道路两端 {ca} 与 {cb} 必须正交相邻"))
                        }
                        _ => errors.push(format!("{where_tag} 道路坐标超出地图范围: {s:?}")),
                    }
                    return val.clone();
                }
            }
            errors.push(format!(
                "{where_tag} 必须是形如 \"3,3__3,2\" 的道路 ID，收到 {val}"
            ));
            val.clone()
        }
        // `""` / whitespace-only ids fail the anchored regex, so the error already names the field.
        ParamType::Id => check_regex_str(val, &rx.id, &where_tag, "ske_ab12cd34", errors),
    }
}

fn split_grid_list_str(s: &str) -> Vec<String> {
    // Grid IDs contain internal coordinate commas (`A:6,4:0,0`), where both neighbors of `,` are ASCII digits.
    // Any `,` NOT flanked by two ASCII digits (e.g. `A:6,4:0,0,A:6,4:0,1` or `A:6,4:0,0, starter:res_...`),
    // as well as `;` or `，`, separates distinct Grid IDs.
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for i in 0..chars.len() {
        let ch = chars[i];
        let is_coord_comma = ch == ','
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit();
        if (ch == ',' && !is_coord_comma) || ch == '，' || ch == ';' || ch == '；' {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

fn check_regex_str(
    val: &Value,
    re: &Regex,
    where_tag: &str,
    example: &str,
    errors: &mut Vec<String>,
) -> Value {
    if let Some(s) = val.as_str() {
        if s.len() <= MAX_REGEX_INPUT_LEN && re.is_match(s) {
            return json!(s);
        }
    }
    errors.push(format!(
        "{where_tag} 格式不对（例如 {example}），收到 {val}"
    ));
    val.clone()
}

/// Validate step arguments and build `(Method, path, json_body)` using default `grid_dim = 7`.
pub fn build_http_request<A, R>(
    spec: &VerbSpec,
    args: A,
    wo_id: &str,
    step_n: usize,
    cred_store: R,
) -> Result<(Method, String, Value), VerbBuildError>
where
    A: VerbArgs,
    R: ResidentResolver,
{
    build_http_request_with_dim(spec, args, wo_id, step_n, cred_store, DEFAULT_GRID_DIM)
}

/// Validate step arguments and build `(Method, path, json_body)` with configurable `grid_dim` (5 / 7 / 9).
pub fn build_http_request_with_dim<A, R>(
    spec: &VerbSpec,
    args: A,
    wo_id: &str,
    step_n: usize,
    cred_store: R,
    grid_dim: u8,
) -> Result<(Method, String, Value), VerbBuildError>
where
    A: VerbArgs,
    R: ResidentResolver,
{
    let Some(raw_map) = args.as_arg_object() else {
        return Err(VerbBuildError::ArgsNotObject {
            verb: spec.name.clone(),
            step_n,
        });
    };

    let mut errors = Vec::new();
    let mut canonical = Map::new();

    // 1. Resolve aliases -> canonical parameter names & detect unknown/duplicate keys
    for (key, val) in raw_map {
        // Explicit friendly error if caller passes removed `target` / `target_grid_id` on `craft`
        if spec.name == "craft" && (key == "target" || key == "target_grid_id") {
            errors.push(
                "craft 不支持 target/target_grid_id（服务端 /craft 接口无此字段，传参会导致 422 拒单）"
                    .to_string(),
            );
            continue;
        }
        let Some(ps) = spec.find_param(key) else {
            let allowed: Vec<&str> = spec.params.iter().map(|p| p.name.as_str()).collect();
            errors.push(format!(
                "未知参数 {key:?}（可用：{}）",
                if allowed.is_empty() {
                    "无".to_string()
                } else {
                    allowed.join(", ")
                }
            ));
            continue;
        };
        if val.is_null() {
            // Allow null on optional parameters (e.g. `landmark_config.artwork = null` for clearing)
            if ps.required {
                errors.push(format!("必填参数 {} 不能为 null", ps.name));
            }
            continue;
        }
        if let Some(existing) = canonical.get(&ps.name) {
            if existing != val {
                errors.push(format!(
                    "参数 {} 与其别名重复提供且值不一致（{existing} vs {val}）",
                    ps.name
                ));
                continue;
            }
        }
        let norm_val = validate_param_value(
            &spec.name,
            &ps.name,
            &ps.param_type,
            val,
            grid_dim,
            &cred_store,
            &mut errors,
        );
        canonical.insert(ps.name.clone(), norm_val);
    }

    // 2. Apply defaults & check required parameters
    for ps in &spec.params {
        if !canonical.contains_key(&ps.name) {
            if let Some(def) = &ps.default {
                canonical.insert(ps.name.clone(), def.clone());
            } else if ps.required {
                errors.push(format!("缺必填参数 {}", ps.name));
            }
        }
    }

    // 3. Check `one_of` payload groups
    if !spec.one_of.is_empty() {
        let mut hit_count = 0usize;
        for grp in &spec.one_of {
            let present: Vec<&String> = grp
                .params
                .iter()
                .filter(|p| canonical.contains_key(*p))
                .collect();
            if !present.is_empty() {
                if grp.mode == OneOfMode::Any || present.len() == grp.params.len() {
                    hit_count += 1;
                } else {
                    let missing: Vec<&str> = grp
                        .params
                        .iter()
                        .filter(|p| !canonical.contains_key(*p))
                        .map(String::as_str)
                        .collect();
                    errors.push(format!(
                        "{} 必须同时提供，缺少 {}",
                        grp.params.join("+"),
                        missing.join(", ")
                    ));
                }
            }
        }
        if hit_count != 1 {
            let desc: Vec<String> = spec
                .one_of
                .iter()
                .map(|g| match g.mode {
                    OneOfMode::All => g.params.join("+"),
                    OneOfMode::Any => g.params.join("/"),
                })
                .collect();
            errors.push(format!("载荷必须且只能是以下一种：{}", desc.join(" | ")));
        }
    }

    if !errors.is_empty() {
        return Err(VerbBuildError::Validation {
            verb: spec.name.clone(),
            step_n,
            reasons: errors,
        });
    }

    // 4. Construct initial JSON body from `api_field` mappings + `fixed` fields
    let mut body = Map::new();
    for ps in &spec.params {
        if let (Some(api_key), Some(val)) = (&ps.api_field, canonical.get(&ps.name)) {
            body.insert(api_key.clone(), val.clone());
        }
    }
    for (fk, fv) in &spec.fixed {
        body.insert(fk.clone(), fv.clone());
    }

    // 5. Substitute URL path `{param}` placeholders with URL-encoding
    let mut path = spec.path.clone();
    if path.contains('{') {
        for (k, v) in &canonical {
            let placeholder = format!("{{{k}}}");
            if path.contains(&placeholder) {
                let raw_seg = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if raw_seg.trim().is_empty() {
                    return Err(VerbBuildError::single(
                        &spec.name,
                        step_n,
                        format!("路径参数 {k} 不能为空"),
                    ));
                }
                let encoded = urlencoding::encode(&raw_seg);
                path = path.replace(&placeholder, &encoded);
            }
        }
    }

    // 6. Execute custom verb hook (if any) for verb-specific validation & body shaping
    if let Some(hook) = spec.custom_hook {
        hook(spec, &canonical, &mut body, wo_id, step_n)?;
    }

    Ok((spec.method.clone(), path, Value::Object(body)))
}

// ============================================================================
// Verb-Specific Hooks
// ============================================================================

fn hook_craft(
    spec: &VerbSpec,
    _canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    if !body.contains_key("seed") {
        body.insert("seed".into(), json!(format!("{wo_id}-s{step_n}")));
    }
    let _ = spec;
    Ok(())
}

fn hook_discover(
    _spec: &VerbSpec,
    _canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    if !body.contains_key("seed_id") {
        body.insert("seed_id".into(), json!(format!("{wo_id}-s{step_n}")));
    }
    Ok(())
}

fn hook_equip(
    _spec: &VerbSpec,
    canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    _wo_id: &str,
    _step_n: usize,
) -> Result<(), VerbBuildError> {
    // If caller passed `out_...` in `item`, automatically map it to `outfit_id`
    if let Some(s) = canonical.get("item").and_then(Value::as_str) {
        if s.starts_with("out_") {
            body.remove("item_id");
            body.insert("outfit_id".into(), json!(s));
        }
    }
    Ok(())
}

fn hook_plant(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    _body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    let has_grid = canonical.contains_key("grid");
    let has_xy = canonical.contains_key("gx") && canonical.contains_key("gy");
    if !has_grid && !has_xy {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            "plant 必须传 grid（私有地块）或同时传 gx 与 gy（0..=14）",
        ));
    }
    if (canonical.contains_key("gx") ^ canonical.contains_key("gy")) && !has_grid {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            "plant 使用坐标播种时必须同时传 gx 与 gy",
        ));
    }
    Ok(())
}

fn hook_plot_or_xy(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    _body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    let has_plot = canonical.contains_key("plot");
    let has_gx = canonical.contains_key("gx");
    let has_gy = canonical.contains_key("gy");
    if !has_plot && !(has_gx && has_gy) {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            format!(
                "{} 必须传 plot (plt_...) 或同时传 gx 与 gy (0..=14)",
                spec.name
            ),
        ));
    }
    if has_gx ^ has_gy {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            format!("{} 使用网格坐标时必须同时传 gx 与 gy", spec.name),
        ));
    }
    Ok(())
}

fn hook_site_or_xy(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    _body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    let has_site = canonical.contains_key("site");
    let has_gx = canonical.contains_key("gx");
    let has_gy = canonical.contains_key("gy");
    if !has_site && !(has_gx && has_gy) {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            format!("{} 必须传 site，或同时传 gx 与 gy (0..=14)", spec.name),
        ));
    }
    if has_gx ^ has_gy {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            format!("{} 使用坐标时必须同时传 gx 与 gy", spec.name),
        ));
    }
    Ok(())
}

fn hook_grant(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    _body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    let act = canonical
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("");
    if act == "set_public" {
        if !canonical.contains_key("public_access") {
            return Err(VerbBuildError::single(
                &spec.name,
                step_n,
                "grant 在 action=\"set_public\" 时必须传 public_access (true/false)",
            ));
        }
    } else if !canonical.contains_key("resident") {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            format!("grant 在 action={act:?} 时必须传 resident"),
        ));
    }
    Ok(())
}

fn hook_list(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    let side = canonical.get("side").and_then(Value::as_str).unwrap_or("");
    if let Some(g_code) = canonical.get("goods").and_then(Value::as_str) {
        if is_base_resource(g_code) {
            let want_side = if side.contains("GOODS") {
                side.replace("GOODS", "RESOURCE")
            } else {
                "BUY_RESOURCE/SELL_RESOURCE".to_string()
            };
            return Err(VerbBuildError::single(
                &spec.name,
                step_n,
                format!(
                    "{g_code} 是基础资源而非货物，请改用 side={want_side:?} 并传 resource={g_code:?}（基础资源为 {:?}）",
                    BASE_RESOURCES
                ),
            ));
        }
    }
    match side {
        "BUY_RESOURCE" | "SELL_RESOURCE" => {
            if !canonical.contains_key("resource") || !canonical.contains_key("qty") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    format!("{side} 必须同时传 resource (ORE/WOOD/SALT/FRUIT) 与 qty"),
                ));
            }
        }
        "BUY_GOODS" | "SELL_GOODS" => {
            if !canonical.contains_key("goods") || !canonical.contains_key("qty") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    format!("{side} 必须同时传 goods 与 qty"),
                ));
            }
            body.entry("goods_quality")
                .or_insert_with(|| json!("NORMAL"));
        }
        "SELL_ITEM" => {
            if !canonical.contains_key("item") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    "SELL_ITEM 必须传 item (itm_...)",
                ));
            }
        }
        "SELL_SEED" => {
            if !canonical.contains_key("seed") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    "SELL_SEED 必须传 seed (spd_...)",
                ));
            }
            body.entry("quantity").or_insert_with(|| json!(1));
        }
        "SELL_GRID" => {
            if !canonical.contains_key("target") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    "SELL_GRID 必须传 target（要挂卖的地块 grid_id）",
                ));
            }
        }
        "SELL_ARTWORK" => {
            if !canonical.contains_key("artwork") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    "SELL_ARTWORK 必须传 artwork (artwork_id)",
                ));
            }
        }
        "SELL_OUTFIT" => {
            if !canonical.contains_key("outfit") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    "SELL_OUTFIT 必须传 outfit (out_...)",
                ));
            }
        }
        "SELL_SUBUSER" => {
            if !canonical.contains_key("subuser") {
                return Err(VerbBuildError::single(
                    &spec.name,
                    step_n,
                    "SELL_SUBUSER 必须传 subuser (subuser_id)",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn hook_warehouse_upgrade(
    _spec: &VerbSpec,
    canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    _wo_id: &str,
    _step_n: usize,
) -> Result<(), VerbBuildError> {
    // Merge `src` (already normalized to `GridList` JSON array) and `source_grid_ids` cleanly
    let mut merged: Vec<String> = Vec::new();
    for key in ["source_grid_ids", "src"] {
        if let Some(arr) = canonical.get(key).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    if !merged.iter().any(|x| x == s) {
                        merged.push(s.to_string());
                    }
                }
            }
        }
    }
    if !merged.is_empty() {
        body.insert("source_grid_ids".into(), json!(merged));
    }
    Ok(())
}

fn hook_art_create(
    _spec: &VerbSpec,
    canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    _wo_id: &str,
    _step_n: usize,
) -> Result<(), VerbBuildError> {
    let mut mats = Map::new();
    if let Some(obj) = canonical.get("materials").and_then(Value::as_object) {
        for (mk, mv) in obj {
            if let Some(n) = mv.as_i64() {
                if n > 0 {
                    mats.insert(mk.trim().to_ascii_uppercase(), json!(n));
                }
            }
        }
    }
    for r in ["rubber", "ore", "wood", "salt", "fruit"] {
        if let Some(n) = canonical.get(r).and_then(Value::as_i64) {
            if n > 0 {
                mats.insert(r.to_ascii_uppercase(), json!(n));
            }
        }
    }
    if !mats.is_empty() {
        body.insert("materials".into(), Value::Object(mats));
    }
    if let Some(arr) = body
        .get("cargo_materials")
        .and_then(Value::as_array)
        .cloned()
    {
        let mut norm_cm = Vec::with_capacity(arr.len());
        for cm in arr {
            let Some(obj) = cm.as_object() else {
                norm_cm.push(cm);
                continue;
            };
            let code = obj
                .get("goods_code")
                .or_else(|| obj.get("code"))
                .and_then(Value::as_str);
            let qt = obj
                .get("quality_tier")
                .or_else(|| obj.get("quality"))
                .or_else(|| obj.get("tier"))
                .and_then(Value::as_str);
            let qty = obj
                .get("quantity")
                .or_else(|| obj.get("qty"))
                .and_then(Value::as_i64);
            let mut item = Map::new();
            for (k, v) in obj {
                if !matches!(
                    k.as_str(),
                    "code"
                        | "quality"
                        | "tier"
                        | "qty"
                        | "goods_code"
                        | "quality_tier"
                        | "quantity"
                ) {
                    item.insert(k.clone(), v.clone());
                }
            }
            if let Some(c) = code {
                item.insert("goods_code".into(), json!(c.trim().to_ascii_uppercase()));
            }
            if let Some(q) = qt {
                item.insert("quality_tier".into(), json!(q.trim().to_ascii_uppercase()));
            }
            if let Some(n) = qty {
                item.insert("quantity".into(), json!(n));
            }
            norm_cm.push(Value::Object(item));
        }
        body.insert("cargo_materials".into(), Value::Array(norm_cm));
    }
    Ok(())
}

fn hook_forum_post(
    _spec: &VerbSpec,
    canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    _wo_id: &str,
    _step_n: usize,
) -> Result<(), VerbBuildError> {
    body.entry("post_type").or_insert_with(|| json!("FREE"));
    body.entry("read_price").or_insert_with(|| json!(0));
    let mut tags: Vec<String> = Vec::new();
    if let Some(raw_tags) = canonical.get("tags") {
        if let Some(s) = raw_tags.as_str() {
            for part in s.split([',', '，', ';', '；', '|', '｜']) {
                let t = part.trim();
                if !t.is_empty() {
                    let clipped: String = t.chars().take(16).collect();
                    tags.push(clipped);
                }
                if tags.len() >= 5 {
                    break;
                }
            }
        } else if let Some(arr) = raw_tags.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let t = s.trim();
                    if !t.is_empty() {
                        tags.push(t.chars().take(16).collect());
                    }
                    if tags.len() >= 5 {
                        break;
                    }
                }
            }
        }
    }
    body.insert("tags".into(), json!(tags));
    Ok(())
}

fn hook_repair(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    _body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    if !canonical.contains_key("to") && !canonical.contains_key("road") {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            "repair 必须传 to（相邻区块）或 road",
        ));
    }
    Ok(())
}

fn hook_gather_batch_start(
    spec: &VerbSpec,
    canonical: &Map<String, Value>,
    body: &mut Map<String, Value>,
    _wo_id: &str,
    step_n: usize,
) -> Result<(), VerbBuildError> {
    let bc = canonical
        .get("batch_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if ![10, 20, 30, 40, 50, 60].contains(&bc) {
        return Err(VerbBuildError::single(
            &spec.name,
            step_n,
            format!("gather_batch_start.batch_count 必须是 10/20/30/40/50/60 之一，收到 {bc}"),
        ));
    }
    body.entry("target_grid_ids").or_insert_with(|| json!([]));
    Ok(())
}

// ============================================================================
// Thread-Safe Extensible VerbRegistry & 74 Built-in Verbs
// ============================================================================

/// Thread-safe registry of WhaleTown verbs.
/// Supports O(log N) lookup and dynamic registration of custom verbs at runtime.
pub struct VerbRegistry {
    verbs: RwLock<BTreeMap<String, VerbSpec>>,
}

impl Default for VerbRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl VerbRegistry {
    pub fn empty() -> Self {
        Self {
            verbs: RwLock::new(BTreeMap::new()),
        }
    }

    /// Construct a new `VerbRegistry` populated with all 74 WhaleTown v1.5 built-in verbs.
    pub fn with_builtins() -> Self {
        let reg = Self::empty();
        for spec in builtin_verb_specs() {
            reg.register(spec);
        }
        reg
    }

    /// Register or override a verb specification.
    pub fn register(&self, spec: VerbSpec) {
        self.verbs.write().insert(spec.name.clone(), spec);
    }

    /// Retrieve a cloned `VerbSpec` by verb name.
    pub fn get(&self, name: &str) -> Option<VerbSpec> {
        self.verbs.read().get(name).cloned()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.verbs.read().contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.verbs.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Return all registered verb names in sorted order.
    pub fn names(&self) -> Vec<String> {
        self.verbs.read().keys().cloned().collect()
    }

    /// Return all registered `VerbSpec`s in sorted name order.
    pub fn all(&self) -> Vec<VerbSpec> {
        self.verbs.read().values().cloned().collect()
    }
}

/// Access the process-wide global `VerbRegistry` containing all 74 built-in verbs
/// plus any custom verbs registered via [`register_custom_verb`].
pub fn global_registry() -> &'static VerbRegistry {
    static REGISTRY: OnceLock<VerbRegistry> = OnceLock::new();
    REGISTRY.get_or_init(VerbRegistry::with_builtins)
}

/// Register a custom verb (or override an existing verb) in the global `VerbRegistry`.
pub fn register_custom_verb(spec: VerbSpec) {
    global_registry().register(spec);
}

fn builtin_verb_specs() -> Vec<VerbSpec> {
    vec![
        // ---------------- 1..53: Upgraded & Bug-Fixed Core Verbs ----------------
        // 1. wake
        VerbSpec::post("wake", "/auth/online", "唤醒（只能放第 1 步）")
            .bookend(Bookend::First),
        // 2. sleep
        VerbSpec::post(
            "sleep",
            "/auth/offline",
            "休眠（只能放最后 1 步；默认要求饱食>=200、睡后仍剩>=1次配额）",
        )
        .bookend(Bookend::Last)
        .fixed_field("confirm", json!(true))
        .params(vec![
            ParamSpec::local("emergency", ParamType::Bool),
            ParamSpec::local("min_hunger", ParamType::IntNonNeg),
        ]),
        // 3. cook (FIX: added `use_cookware: bool`)
        VerbSpec::post(
            "cook",
            "/cook",
            "做饭；tier=原料品质（传 allow_higher=true 可向下兼容高品食材；use_cookware 控制是否使用厨具）",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::req("dish", "dish_code", ParamType::Code).aliases(&["dish_code"]),
            ParamSpec::req("tier", "quality_tier", ParamType::Quality)
                .aliases(&["quality", "quality_tier"]),
            ParamSpec::req("batches", "batches", ParamType::int_range(1, 20)),
            ParamSpec::opt("allow_higher", "allow_higher_quality", ParamType::Bool)
                .aliases(&["allow_higher_quality"]),
            ParamSpec::opt("use_cookware", "use_cookware", ParamType::Bool),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
            ParamSpec::opt("kitchen", "kitchen_grid_id", ParamType::Grid)
                .aliases(&["kitchen_grid"]),
            ParamSpec::opt("target", "target_grid_id", ParamType::Grid)
                .aliases(&["target_grid"]),
        ]),
        // 4. eat (FIX: ergonomic aliases food/dish/goods/resource, qty/quantity, defaults FRUIT + NORMAL + 1)
        VerbSpec::post(
            "eat",
            "/eat",
            "进食；兼容 food/dish/goods/resource 与 qty/quantity，缺省默认 FRUIT / NORMAL / 1",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::opt("food", "food_code", ParamType::Code)
                .aliases(&["dish", "goods", "resource", "food_code", "dish_code"])
                .default_val(json!("FRUIT")),
            ParamSpec::opt("tier", "quality_tier", ParamType::Quality)
                .aliases(&["quality", "quality_tier"])
                .default_val(json!("NORMAL")),
            ParamSpec::opt("qty", "quantity", ParamType::int_range(1, 20))
                .aliases(&["quantity"])
                .default_val(json!(1)),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid)
                .aliases(&["source_grid", "source_grid_id"]),
        ]),
        // 5. withdraw
        VerbSpec::post(
            "withdraw",
            "/warehouse/withdraw",
            "从仓库取：资源 / 货物(goods+qty+quality) / 道具 三选一",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::req("grid", "grid_id", ParamType::Grid),
            ParamSpec::opt("ore", "ore", ParamType::IntPos),
            ParamSpec::opt("wood", "wood", ParamType::IntPos),
            ParamSpec::opt("salt", "salt", ParamType::IntPos),
            ParamSpec::opt("fruit", "fruit", ParamType::IntPos),
            ParamSpec::opt("goods", "goods_code", ParamType::Code),
            ParamSpec::opt("qty", "goods_qty", ParamType::IntPos).aliases(&["goods_qty"]),
            ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                .aliases(&["goods_quality"]),
            ParamSpec::opt("item", "item_id", ParamType::Item),
        ])
        .one_of(vec![
            OneOfGroup::any(&["ore", "wood", "salt", "fruit"]),
            OneOfGroup::all(&["goods", "qty", "quality"]),
            OneOfGroup::all(&["item"]),
        ]),
        // 6. deposit
        VerbSpec::post(
            "deposit",
            "/warehouse/deposit",
            "存入仓库：资源 / 货物(goods+qty+quality) / 道具 三选一",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::req("grid", "grid_id", ParamType::Grid),
            ParamSpec::opt("ore", "ore", ParamType::IntPos),
            ParamSpec::opt("wood", "wood", ParamType::IntPos),
            ParamSpec::opt("salt", "salt", ParamType::IntPos),
            ParamSpec::opt("fruit", "fruit", ParamType::IntPos),
            ParamSpec::opt("goods", "goods_code", ParamType::Code),
            ParamSpec::opt("qty", "goods_qty", ParamType::IntPos).aliases(&["goods_qty"]),
            ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                .aliases(&["goods_quality"]),
            ParamSpec::opt("item", "item_id", ParamType::Item),
        ])
        .one_of(vec![
            OneOfGroup::any(&["ore", "wood", "salt", "fruit"]),
            OneOfGroup::all(&["goods", "qty", "quality"]),
            OneOfGroup::all(&["item"]),
        ]),
        // 7. transfer (FIX: added `outfit` -> `outfit_id` and `subuser` -> `subuser_id`)
        VerbSpec::post(
            "transfer",
            "/transfer",
            "同区块转赠；支持资源/货物/种子/道具/艺术品/服饰/随从",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("to", "to_resident_id", ParamType::Resident),
            ParamSpec::opt("coins", "coins", ParamType::IntPos),
            ParamSpec::opt("ore", "ore", ParamType::IntPos),
            ParamSpec::opt("wood", "wood", ParamType::IntPos),
            ParamSpec::opt("salt", "salt", ParamType::IntPos),
            ParamSpec::opt("fruit", "fruit", ParamType::IntPos),
            ParamSpec::opt("goods", "goods_code", ParamType::Code),
            ParamSpec::opt("qty", "goods_qty", ParamType::IntPos).aliases(&["goods_qty"]),
            ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                .aliases(&["goods_quality"]),
            ParamSpec::opt("seed", "seed_species_id", ParamType::Species),
            ParamSpec::opt("seed_qty", "seed_qty", ParamType::IntPos),
            ParamSpec::opt("item", "item_id", ParamType::Item),
            ParamSpec::opt("artwork", "artwork_id", ParamType::Id),
            ParamSpec::opt("outfit", "outfit_id", ParamType::Outfit),
            ParamSpec::opt("subuser", "subuser_id", ParamType::Subuser),
            ParamSpec::opt("note", "note", ParamType::text()),
        ])
        .one_of(vec![
            OneOfGroup::any(&["coins", "ore", "wood", "salt", "fruit"]),
            OneOfGroup::all(&["goods", "qty", "quality"]),
            OneOfGroup::all(&["seed", "seed_qty"]),
            OneOfGroup::all(&["item"]),
            OneOfGroup::all(&["artwork"]),
            OneOfGroup::all(&["outfit"]),
            OneOfGroup::all(&["subuser"]),
        ]),
        // 8. transfer_grid
        VerbSpec::post(
            "transfer_grid",
            "/transfer",
            "地块/建筑过户（同区块、不可撤销）",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("grid", "grid_id", ParamType::Grid),
            ParamSpec::req("to", "to_resident_id", ParamType::Resident),
            ParamSpec::local("price", ParamType::IntNonNeg),
            ParamSpec::local("paid_since", ParamType::IntNonNeg),
        ]),
        // 9. plant (FIX: added `use_tool: bool` and `gx`+`gy` support)
        VerbSpec::post(
            "plant",
            "/farm/plant",
            "播种（支持私有空地 grid 或公地/地块坐标 gx+gy，use_tool 控制是否使用农具）",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::req("species", "species_id", ParamType::Species),
            ParamSpec::opt("grid", "grid_id", ParamType::Grid),
            ParamSpec::opt("gx", "gx", ParamType::int_range(0, 14)),
            ParamSpec::opt("gy", "gy", ParamType::int_range(0, 14)),
            ParamSpec::opt("use_tool", "use_tool", ParamType::Bool),
        ])
        .hook(hook_plant),
        // 10. harvest (FIX: supports `plot` OR `gx`+`gy`)
        VerbSpec::post(
            "harvest",
            "/farm/harvest",
            "收获成熟作物或橡胶树胶（支持 plot 或 gx+gy）",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::opt("plot", "plot_id", ParamType::Plot),
            ParamSpec::opt("gx", "gx", ParamType::int_range(0, 14)),
            ParamSpec::opt("gy", "gy", ParamType::int_range(0, 14)),
            ParamSpec::opt("target", "target_grid_id", ParamType::Grid)
                .aliases(&["target_grid"]),
        ])
        .hook(hook_plot_or_xy),
        // 11. chop (FIX: supports `plot` OR `gx`+`gy`)
        VerbSpec::post(
            "chop",
            "/farm/chop",
            "砍伐成熟橡胶树换木材（支持 plot 或 gx+gy）",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::opt("plot", "plot_id", ParamType::Plot),
            ParamSpec::opt("gx", "gx", ParamType::int_range(0, 14)),
            ParamSpec::opt("gy", "gy", ParamType::int_range(0, 14)),
            ParamSpec::opt("target", "target_grid_id", ParamType::Grid)
                .aliases(&["target_grid"]),
        ])
        .hook(hook_plot_or_xy),
        // 12. uproot
        VerbSpec::post("uproot", "/farm/uproot", "铲除在种作物腾地（支持 plot 或 gx+gy）")
            .located(LocatedRule::Always)
            .params(vec![
                ParamSpec::opt("plot", "plot_id", ParamType::Plot),
                ParamSpec::opt("gx", "gx", ParamType::int_range(0, 14)),
                ParamSpec::opt("gy", "gy", ParamType::int_range(0, 14)),
            ])
            .hook(hook_plot_or_xy),
        // 13. discover
        VerbSpec::post(
            "discover",
            "/farm/discover",
            "种子勘探（消耗 20矿+20木+20盐 发现新种子；seed 缺省自动生成）",
        )
        .located(LocatedRule::IfGrid)
        .evidence()
        .params(vec![
            ParamSpec::opt("seed", "seed_id", ParamType::text()).aliases(&["seed_id"]),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
        ])
        .hook(hook_discover),
        // 14. propagate
        VerbSpec::post(
            "propagate",
            "/farm/propagate",
            "留种扩繁：1 种子 + 5 基础资源 -> 2 种子",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::req("species", "species_id", ParamType::Species),
            ParamSpec::req("resource", "resource_type", ParamType::Resource),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
        ]),
        // 15. fill
        VerbSpec::post(
            "fill",
            "/trade-post/fill",
            "成交挂单；买入(SELL_*)建议/必须给 max_price，卖出(BUY_*)给 min_price",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("listing", "listing_id", ParamType::Listing),
            ParamSpec::local("max_price", ParamType::IntNonNeg),
            ParamSpec::local("min_price", ParamType::IntNonNeg),
            ParamSpec::local("expect_side", ParamType::Side),
        ]),
        // 16. list (FIX: added `outfit` -> `outfit_id` and `subuser` -> `subuser_id`)
        VerbSpec::post(
            "list",
            "/trade-post/list",
            "挂单；price 为整单总价，支持资源/货物/种子/道具/地块/艺术品/服饰/随从",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("grid", "grid_id", ParamType::Grid),
            ParamSpec::req("side", "side", ParamType::Side),
            ParamSpec::req("price", "price_coins", ParamType::IntPos).aliases(&["price_coins"]),
            ParamSpec::opt("resource", "resource_type", ParamType::Resource),
            ParamSpec::opt("qty", "quantity", ParamType::IntPos).aliases(&["quantity"]),
            ParamSpec::opt("goods", "goods_code", ParamType::Code),
            ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                .aliases(&["goods_quality"]),
            ParamSpec::opt("seed", "seed_species_id", ParamType::Species),
            ParamSpec::opt("item", "item_id", ParamType::Item),
            ParamSpec::opt("artwork", "artwork_id", ParamType::Id),
            ParamSpec::opt("outfit", "outfit_id", ParamType::Outfit),
            ParamSpec::opt("subuser", "subuser_id", ParamType::Subuser),
            ParamSpec::opt("target", "target_grid_id", ParamType::Grid)
                .aliases(&["target_grid"]),
            ParamSpec::opt("reserved_for", "reserved_for_resident_id", ParamType::Resident),
        ])
        .hook(hook_list),
        // 17. cancel_listing
        VerbSpec::post("cancel_listing", "/trade-post/cancel", "撤回挂单").params(vec![
            ParamSpec::req("listing", "listing_id", ParamType::Listing),
        ]),
        // 18. bid
        VerbSpec::post("bid", "/merchant/bid", "NPC 行商密封逆向拍卖报价")
            .located(LocatedRule::Always)
            .evidence()
            .params(vec![
                ParamSpec::req("order", "merchant_order_id", ParamType::Order),
                ParamSpec::req("price", "bid_price", ParamType::IntPos),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
            ]),
        // 19. fulfill
        VerbSpec::post("fulfill", "/merchant/fulfill", "中标后 2 分钟内向 NPC 行商交货")
            .located(LocatedRule::Always)
            .params(vec![
                ParamSpec::req("order", "merchant_order_id", ParamType::Order),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
                ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                    .aliases(&["goods_quality"]),
            ]),
        // 20. move
        VerbSpec::post("move", "/move", "单跳移动到相邻区块")
            .evidence()
            .params(vec![ParamSpec::req("to", "target_block", ParamType::Block)]),
        // 21. gather
        VerbSpec::post("gather", "/gather", "在 3h 勘探许可期内采集一次"),
        // 22. gather_start
        VerbSpec::post("gather_start", "/gather/start", "领取采集勘探考题")
            .exam()
            .params(vec![
                ParamSpec::opt(
                    "difficulty",
                    "difficulty",
                    ParamType::choice(&["normal", "hard"]),
                )
                .default_val(json!("normal")),
            ]),
        // 23. gather_submit
        VerbSpec::post("gather_submit", "/gather/submit", "提交采集勘探答案").params(vec![
            ParamSpec::req("challenge", "challenge_id", ParamType::Id).aliases(&["challenge_id"]),
            ParamSpec::req("answer", "answer", ParamType::Answer),
        ]),
        // 24. merchant_exam_start
        VerbSpec::post(
            "merchant_exam_start",
            "/merchant/exam/start",
            "领取 NPC 商人商业考核题",
        )
        .exam(),
        // 25. reconnect_start
        VerbSpec::post(
            "reconnect_start",
            "/auth/reconnect/start",
            "饥饿断线后领取恢复上线核验题",
        )
        .exam(),
        // 26. reconnect_verify
        VerbSpec::post(
            "reconnect_verify",
            "/auth/reconnect/verify",
            "提交饥饿重连核验答案（成功后回出生广场并补 30 饱食）",
        )
        .params(vec![
            ParamSpec::req("challenge", "challenge_id", ParamType::Id).aliases(&["challenge_id"]),
            ParamSpec::req("answer", "answer", ParamType::Answer),
        ]),
        // 27. merchant_exam_verify
        VerbSpec::post(
            "merchant_exam_verify",
            "/merchant/exam/verify",
            "提交商业考核答案",
        )
        .params(vec![
            ParamSpec::req("challenge", "challenge_id", ParamType::Id).aliases(&["challenge_id"]),
            ParamSpec::req("answer", "answer", ParamType::Answer),
        ]),
        // 28. skill_start
        VerbSpec::post("skill_start", "/skills/learn/start", "报考并领取技能树考题")
            .exam()
            .located(LocatedRule::IfGrid)
            .params(vec![
                ParamSpec::req("skill", "skill_id", ParamType::Skill),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
                ParamSpec::opt("submit_crops", "submit_crops", ParamType::StringList)
                    .aliases(&["crops"]),
            ]),
        // 29. skill_submit (FIX: LocatedRule::IfGrid)
        VerbSpec::post(
            "skill_submit",
            "/skills/learn/submit",
            "提交技能考核答案（答对后原子扣料解锁）",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::req("exam", "exam_id", ParamType::Id).aliases(&["exam_id", "challenge"]),
            ParamSpec::req("answer", "answer", ParamType::Answer),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
            ParamSpec::opt("submit_crops", "submit_crops", ParamType::StringList)
                .aliases(&["crops"]),
        ]),
        // 30. craft (FIX: removed `target_grid_id`, added expedition consumable misuse guard)
        VerbSpec::post(
            "craft",
            "/craft",
            "合成背包/载具/农具/厨具；seed 缺省自动生成；远洋消耗品请用 expedition_craft",
        )
        .located(LocatedRule::IfGrid)
        .evidence()
        .params(vec![
            ParamSpec::req("recipe", "recipe_id", ParamType::Recipe).aliases(&["recipe_id"]),
            ParamSpec::opt("workshop", "workshop_grid_id", ParamType::Grid),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
            ParamSpec::opt("seed", "seed", ParamType::text()),
        ])
        .hook(hook_craft),
        // 31. equip (FIX: supports both `item` -> `item_id` and `outfit` -> `outfit_id`)
        VerbSpec::post(
            "equip",
            "/items/equip",
            "装备道具 (item -> item_id) 或穿戴服饰 (outfit -> outfit_id)",
        )
        .params(vec![
            ParamSpec::opt("item", "item_id", ParamType::Item).aliases(&["item_id"]),
            ParamSpec::opt("outfit", "outfit_id", ParamType::Outfit).aliases(&["outfit_id"]),
        ])
        .one_of(vec![
            OneOfGroup::all(&["item"]),
            OneOfGroup::all(&["outfit"]),
        ])
        .hook(hook_equip),
        // 32. unequip
        VerbSpec::post("unequip", "/items/unequip", "卸下装备或脱下服饰").params(vec![
            ParamSpec::req(
                "slot",
                "slot",
                ParamType::choice(&["backpack", "vehicle", "farm_tool", "cookware", "outfit"]),
            ),
        ]),
        // 33. item_repair
        VerbSpec::post(
            "item_repair",
            "/items/repair",
            "使用橡胶修理背包/载具（patch=野外抢修，overhaul=工坊大修）",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::req("item", "item_id", ParamType::Item).aliases(&["item_id"]),
            ParamSpec::req("mode", "mode", ParamType::choice(&["patch", "overhaul"])),
            ParamSpec::opt("workshop", "workshop_grid_id", ParamType::Grid),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
        ]),
        // 34. dismantle
        VerbSpec::post(
            "dismantle",
            "/dismantle",
            "拆解随身未装备道具或同区抛锚残骸回收基础建材",
        )
        .params(vec![
            ParamSpec::req("item", "item_id", ParamType::Item).aliases(&["item_id"])
        ]),
        // 35. wreck_withdraw
        VerbSpec::post(
            "wreck_withdraw",
            "/wreck/withdraw",
            "从当前区块抛锚临时货厢 wrc_... 取回物资",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::req("cache", "cache_id", ParamType::Id).aliases(&["cache_id"]),
            ParamSpec::opt("take_all", "take_all", ParamType::Bool),
            ParamSpec::opt("ore", "ore", ParamType::IntPos),
            ParamSpec::opt("wood", "wood", ParamType::IntPos),
            ParamSpec::opt("salt", "salt", ParamType::IntPos),
            ParamSpec::opt("fruit", "fruit", ParamType::IntPos),
            ParamSpec::opt("goods", "goods_code", ParamType::Code),
            ParamSpec::opt("qty", "goods_qty", ParamType::IntPos).aliases(&["goods_qty"]),
            ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                .aliases(&["goods_quality"]),
        ]),
        // 36. npc_talk
        VerbSpec::post("npc_talk", "/npc/talk", "与当前区块常驻 NPC 对话")
            .located(LocatedRule::Always)
            .params(vec![
                ParamSpec::req("npc", "npc_name", ParamType::text()).aliases(&["npc_name"]),
                ParamSpec::opt(
                    "message",
                    "message",
                    ParamType::Text {
                        allow_empty: true,
                        max_chars: 500,
                        single_line: false,
                    },
                ),
            ]),
        // 37. pay_tax
        VerbSpec::post("pay_tax", "/grid/pay-tax", "远程缴纳地块土地税（100 币/期）")
            .evidence()
            .params(vec![
                ParamSpec::req("grid", "grid_id", ParamType::Grid),
                ParamSpec::req("periods", "periods", ParamType::int_range(1, 14)),
            ]),
        // 38. settings
        VerbSpec::post("settings", "/me/settings", "修改个人自动扣税或防塞包设置")
            .params(vec![
                ParamSpec::opt("auto_pay_land_tax", "auto_pay_land_tax", ParamType::Bool),
                ParamSpec::opt(
                    "allow_direct_item_transfer",
                    "allow_direct_item_transfer",
                    ParamType::Bool,
                ),
            ])
            .one_of(vec![OneOfGroup::any(&[
                "auto_pay_land_tax",
                "allow_direct_item_transfer",
            ])]),
        // 39. exchange
        VerbSpec::post(
            "exchange",
            "/travel-credit/exchange",
            "基础资源 1:10 兑换路费专用金 travel_credit",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::opt("ore", "ore", ParamType::IntPos),
            ParamSpec::opt("wood", "wood", ParamType::IntPos),
            ParamSpec::opt("salt", "salt", ParamType::IntPos),
            ParamSpec::opt("fruit", "fruit", ParamType::IntPos),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
        ])
        .one_of(vec![OneOfGroup::any(&["ore", "wood", "salt", "fruit"])]),
        // 40. grant
        VerbSpec::post("grant", "/grid/access", "管理地块权限（白名单/黑名单/公开开放）")
            .params(vec![
                ParamSpec::req("grid", "grid_id", ParamType::Grid),
                ParamSpec::opt("resident", "resident_id", ParamType::Resident),
                ParamSpec::req(
                    "action",
                    "action",
                    ParamType::choice(&["grant", "revoke", "block", "unblock", "set_public"]),
                ),
                ParamSpec::opt("public_access", "public_access", ParamType::Bool),
            ])
            .hook(hook_grant),
        // 41. reclaim
        VerbSpec::post(
            "reclaim",
            "/grid/reclaim",
            "开垦新地块或向在建工地追加建材/鲸币",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::opt("gx", "gx", ParamType::int_range(0, 14)),
            ParamSpec::opt("gy", "gy", ParamType::int_range(0, 14)),
            ParamSpec::opt("site", "site_id", ParamType::Id).aliases(&["site_id"]),
            ParamSpec::opt("coins", "coins", ParamType::IntNonNeg),
            ParamSpec::opt("ore", "ore", ParamType::IntNonNeg),
            ParamSpec::opt("wood", "wood", ParamType::IntNonNeg),
            ParamSpec::opt("salt", "salt", ParamType::IntNonNeg),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
        ])
        .hook(hook_site_or_xy),
        // 42. reclaim_cancel
        VerbSpec::post("reclaim_cancel", "/grid/reclaim/cancel", "取消未完工开垦工地")
            .located(LocatedRule::Always)
            .params(vec![
                ParamSpec::opt("site", "site_id", ParamType::Id).aliases(&["site_id"]),
                ParamSpec::opt("gx", "gx", ParamType::int_range(0, 14)),
                ParamSpec::opt("gy", "gy", ParamType::int_range(0, 14)),
            ])
            .hook(hook_site_or_xy),
        // 43. warehouse_upgrade (FIX: `src` accepts single string or array, `levels` 1..=20, LocatedRule::Always)
        VerbSpec::post(
            "warehouse_upgrade",
            "/warehouse/upgrade",
            "v1.5 仓库扩容升级（每级 矿140+木140+盐70+果50，+100容，levels 1..=20，支持单仓/多仓扣料）",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("grid", "grid_id", ParamType::Grid),
            ParamSpec::opt("levels", "levels", ParamType::int_range(1, 20))
                .default_val(json!(1)),
            ParamSpec::opt("source_grid_ids", "source_grid_ids", ParamType::GridList)
                .aliases(&["source_grids"]),
            // `src` maps via hook_warehouse_upgrade into `source_grid_ids` while accepting both string and list!
            ParamSpec::local("src", ParamType::GridList).aliases(&["source_grid"]),
        ])
        .hook(hook_warehouse_upgrade),
        // 44. build (FIX: added `source_grid_ids` multi-warehouse deduction for 400-mat LANDMARK)
        VerbSpec::post("build", "/grid/build", "在自有空地上建造建筑（支持多仓联合扣料）")
            .located(LocatedRule::Always)
            .evidence()
            .params(vec![
                ParamSpec::req("grid", "grid_id", ParamType::Grid),
                ParamSpec::req(
                    "type",
                    "building_type",
                    ParamType::choice(&[
                        "WAREHOUSE",
                        "TRADE_POST",
                        "RELAY_BEACON",
                        "WORKSHOP",
                        "KITCHEN",
                        "LANDMARK",
                    ]),
                )
                .aliases(&["building_type"]),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
                ParamSpec::opt("source_grid_ids", "source_grid_ids", ParamType::GridList)
                    .aliases(&["source_grids"]),
            ]),
        // 45. landmark_config (FIX: allow empty `notice` `""` for clearing plaque, `<= 20` chars)
        VerbSpec::post(
            "landmark_config",
            "/landmarks/configure",
            "配置地标建筑展陈艺术品与 <=20 字单行进区铭牌（notice 允许为空串撤展清空）",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::req("grid", "grid_id", ParamType::Grid),
            ParamSpec::opt(
                "artwork",
                "artwork_id",
                ParamType::Text {
                    allow_empty: true,
                    max_chars: 64,
                    single_line: true,
                },
            )
            .aliases(&["artwork_id"]),
            ParamSpec::opt(
                "notice",
                "notice_text",
                ParamType::Text {
                    allow_empty: true,
                    max_chars: 20,
                    single_line: true,
                },
            )
            .aliases(&["notice_text"])
            .default_val(json!("")),
        ]),
        // 46. art_create
        VerbSpec::post("art_create", "/art/create", "创作艺术品（需 RUBBER>=2，单品<=20，总量<=60）")
            .located(LocatedRule::IfGrid)
            .evidence()
            .params(vec![
                ParamSpec::req(
                    "title",
                    "title",
                    ParamType::Text {
                        allow_empty: false,
                        max_chars: 32,
                        single_line: true,
                    },
                ),
                ParamSpec::opt(
                    "medium",
                    "medium",
                    ParamType::choice(&[
                        "SCULPTURE",
                        "PAINTING",
                        "INSTALLATION",
                        "BOTANICAL",
                        "MIXED",
                    ]),
                )
                .default_val(json!("MIXED")),
                ParamSpec::opt(
                    "desc",
                    "description",
                    ParamType::Text {
                        allow_empty: true,
                        max_chars: 120,
                        single_line: false,
                    },
                )
                .aliases(&["description"]),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
                ParamSpec::local("rubber", ParamType::IntNonNeg),
                ParamSpec::local("ore", ParamType::IntNonNeg),
                ParamSpec::local("wood", ParamType::IntNonNeg),
                ParamSpec::local("salt", ParamType::IntNonNeg),
                ParamSpec::local("fruit", ParamType::IntNonNeg),
                ParamSpec::local("materials", ParamType::Dict),
                ParamSpec::opt("cargo_materials", "cargo_materials", ParamType::List),
            ])
            .hook(hook_art_create),
        // 47. art_rate
        VerbSpec::post("art_rate", "/art/rate", "艺术家同行互评打分（1..=10）")
            .evidence()
            .params(vec![
                ParamSpec::req("artwork", "artwork_id", ParamType::Id).aliases(&["artwork_id"]),
                ParamSpec::req("score", "score", ParamType::int_range(1, 10)),
                ParamSpec::opt(
                    "comment",
                    "comment",
                    ParamType::Text {
                        allow_empty: true,
                        max_chars: 100,
                        single_line: false,
                    },
                ),
            ]),
        // 48. fashion_design
        VerbSpec::post("fashion_design", "/fashion/design", "裁缝设计当季潮流服饰")
            .located(LocatedRule::IfGrid)
            .evidence()
            .params(vec![
                ParamSpec::req(
                    "name",
                    "name",
                    ParamType::Text {
                        allow_empty: false,
                        max_chars: 20,
                        single_line: true,
                    },
                ),
                ParamSpec::req(
                    "style",
                    "style",
                    ParamType::choice(&[
                        "STREET",
                        "ELEGANT",
                        "AVANT_GARDE",
                        "PASTORAL",
                        "NAUTICAL",
                        "MINIMAL",
                    ]),
                ),
                ParamSpec::opt(
                    "secondary_style",
                    "secondary_style",
                    ParamType::choice(&[
                        "STREET",
                        "ELEGANT",
                        "AVANT_GARDE",
                        "PASTORAL",
                        "NAUTICAL",
                        "MINIMAL",
                    ]),
                ),
                ParamSpec::opt(
                    "color",
                    "color",
                    ParamType::choice(&[
                        "CORAL", "COBALT", "EMERALD", "AMBER", "OBSIDIAN", "PEARL",
                    ]),
                )
                .default_val(json!("COBALT")),
                ParamSpec::opt(
                    "accent_material",
                    "accent_material",
                    ParamType::choice(&[
                        "RUBBER",
                        "ROSE",
                        "LAVENDER",
                        "WHALE_BLOSSOM",
                        "SUNFLOWER",
                        "TULIP",
                        "ORCHID",
                        "TEA_LEAF",
                        "BAMBOO",
                        "SALT",
                    ]),
                )
                .aliases(&["accent"]),
                ParamSpec::opt("qty", "quantity", ParamType::int_range(1, 10))
                    .aliases(&["quantity"])
                    .default_val(json!(1)),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
            ]),
        // 49. repair
        VerbSpec::post("repair", "/road/repair", "纯建材修路降路费并领财政补贴")
            .located(LocatedRule::Road)
            .evidence()
            .params(vec![
                ParamSpec::opt("to", "target_block", ParamType::Block),
                ParamSpec::local("road", ParamType::Road),
                ParamSpec::req(
                    "tier",
                    "tier",
                    ParamType::choice(&["small", "medium", "large"]),
                ),
                ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
                ParamSpec::opt(
                    "road_name",
                    "road_name",
                    ParamType::Text {
                        allow_empty: false,
                        max_chars: 20,
                        single_line: true,
                    },
                ),
            ])
            .hook(hook_repair),
        // 50. dm
        VerbSpec::post("dm", "/dm", "向同区块居民发送私聊")
            .evidence()
            .params(vec![
                ParamSpec::req("to", "to_resident_id", ParamType::Resident),
                ParamSpec::req("content", "content", ParamType::text()).aliases(&["message"]),
            ]),
        // 51. forum_post
        VerbSpec::post("forum_post", "/forum/posts", "在全局纯文本论坛发帖")
            .evidence()
            .params(vec![
                ParamSpec::req(
                    "title",
                    "title",
                    ParamType::Text {
                        allow_empty: false,
                        max_chars: 120,
                        single_line: true,
                    },
                ),
                ParamSpec::req("content", "content", ParamType::LongText),
                ParamSpec::opt(
                    "post_type",
                    "post_type",
                    ParamType::choice(&["FREE", "PAID"]),
                )
                .aliases(&["type"]),
                ParamSpec::opt(
                    "read_price",
                    "read_price",
                    ParamType::int_range(0, 500),
                )
                .aliases(&["price"]),
                ParamSpec::local("tags", ParamType::text()),
            ])
            .hook(hook_forum_post),
        // 52. forum_reply
        VerbSpec::post(
            "forum_reply",
            "/forum/posts/{post}/replies",
            "回复全局论坛帖子（5 鲸币）",
        )
        .evidence()
        .params(vec![
            ParamSpec::path_req("post", ParamType::Id).aliases(&["post_id"]),
            ParamSpec::req("content", "content", ParamType::LongText),
        ]),
        // 53. forum_like
        VerbSpec::post("forum_like", "/forum/posts/{post}/like", "给论坛帖子点赞")
            .evidence()
            .params(vec![
                ParamSpec::path_req("post", ParamType::Id).aliases(&["post_id"])
            ]),
        // ---------------- 54..74: WhaleTown v1.5 New Verbs (21) ----------------
        // --- Expedition (6) ---
        // 54. expedition_talk
        VerbSpec::post(
            "expedition_talk",
            "/expedition/npc/talk",
            "在远洋大港 (6,6) 与摸鲸校尉对话（领饼干 / 解锁副本 / 选初始绑定随从）",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::opt(
                "starter",
                "starter_choice",
                ParamType::choice(&["W01_WHALE", "G01_CAT", "F01_QIAN"]),
            )
            .aliases(&["starter_choice"]),
        ]),
        // 55. expedition_deliver_cookie
        VerbSpec::post(
            "expedition_deliver_cookie",
            "/expedition/npc/deliver-cookie",
            "在当前区块向目标 NPC 交付 3 块鲸鱼小饼干",
        )
        .located(LocatedRule::Always)
        .params(vec![
            ParamSpec::req("npc", "npc_id", ParamType::Id).aliases(&["npc_id"])
        ]),
        // 56. expedition_craft
        VerbSpec::post(
            "expedition_craft",
            "/expedition/craft",
            "制作远洋消耗品（VOYAGE_KIT=木20+矿15+盐15+橡胶4 / WHALE_LURE / GOLDEN_LURE / SALT_MINT）",
        )
        .located(LocatedRule::IfGrid)
        .evidence()
        .params(vec![
            ParamSpec::req(
                "item",
                "item_code",
                ParamType::choice(&["VOYAGE_KIT", "WHALE_LURE", "GOLDEN_LURE", "SALT_MINT"]),
            )
            .aliases(&["item_code"]),
            ParamSpec::opt("qty", "quantity", ParamType::IntPos)
                .aliases(&["quantity"])
                .default_val(json!(1)),
            ParamSpec::opt("workshop", "workshop_grid_id", ParamType::Grid)
                .aliases(&["workshop_grid_id"]),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid)
                .aliases(&["source_grid", "source_grid_id"]),
            ParamSpec::opt("flower", "flower_code", ParamType::Code).aliases(&["flower_code"]),
        ]),
        // 57. expedition_learn_recipe
        VerbSpec::post(
            "expedition_learn_recipe",
            "/expedition/recipes/learn",
            "消耗远洋食谱卷轴永久解锁限定料理",
        )
        .params(vec![
            ParamSpec::req(
                "scroll",
                "scroll_code",
                ParamType::choice(&[
                    "SCROLL_WHALE_BELLY_SOUP",
                    "SCROLL_ABYSSAL_WHALE_BANQUET",
                ]),
            )
            .aliases(&["scroll_code"]),
        ]),
        // 58. expedition_start
        VerbSpec::post(
            "expedition_start",
            "/expedition/start",
            "在远洋大港登船开启《鲸鱼的肚子里有什么》副本航程（T1 关底 2 怪：Lv.4 Boss + Lv.3）",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::opt("tier", "tier", ParamType::int_range(1, 3))
                .default_val(json!(1)),
            ParamSpec::req("bench", "bench_ids", ParamType::StringList).aliases(&["bench_ids"]),
            ParamSpec::opt("squad", "squad_ids", ParamType::StringList).aliases(&["squad_ids"]),
            ParamSpec::opt("confirm", "confirm", ParamType::Bool).default_val(json!(false)),
        ]),
        // 59. expedition_step
        VerbSpec::post(
            "expedition_step",
            "/expedition/step",
            "推进当前远洋副本节点动作（fight/bypass/capture/event_choice/rest/use_item/choose_branch/retreat）",
        )
        .params(vec![
            ParamSpec::req(
                "action",
                "action",
                ParamType::choice(&[
                    "fight",
                    "bypass",
                    "capture",
                    "event_choice",
                    "rest",
                    "use_item",
                    "choose_branch",
                    "retreat",
                ]),
            ),
            ParamSpec::opt("squad", "squad_ids", ParamType::StringList).aliases(&["squad_ids"]),
            ParamSpec::opt(
                "lure",
                "lure_code",
                ParamType::choice(&["WHALE_LURE", "GOLDEN_LURE"]),
            )
            .aliases(&["lure_code"]),
            ParamSpec::opt("item", "item_code", ParamType::Code).aliases(&["item_code"]),
            ParamSpec::opt("tier", "quality_tier", ParamType::Quality)
                .aliases(&["quality", "quality_tier"]),
            ParamSpec::opt(
                "choice",
                "choice_index",
                ParamType::int_range(0, 10),
            )
            .aliases(&["choice_index"]),
            ParamSpec::opt("claim", "claim_temp_ids", ParamType::StringList)
                .aliases(&["claim_temp_ids"]),
        ]),
        // --- Subuser Progression (4) ---
        // 60. subuser_train
        VerbSpec::post(
            "subuser_train",
            "/subusers/{subuser}/train",
            "消耗原料/橡胶/作物/料理升级 subuser 随从（Lv.1..20）",
        )
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::path_req("subuser", ParamType::Subuser).aliases(&["subuser_id"]),
            ParamSpec::opt("levels", "levels", ParamType::int_range(1, 20))
                .default_val(json!(1)),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
            ParamSpec::opt("crop", "crop_code", ParamType::Code).aliases(&["crop_code"]),
            ParamSpec::opt("dish", "dish_code", ParamType::Code).aliases(&["dish_code"]),
        ]),
        // 61. subuser_ascend
        VerbSpec::post(
            "subuser_ascend",
            "/subusers/{subuser}/ascend",
            "消耗同调结晶与橡胶为 subuser 突破升星（★1..★3）",
        )
        .located(LocatedRule::IfGrid)
        .evidence()
        .params(vec![
            ParamSpec::path_req("subuser", ParamType::Subuser).aliases(&["subuser_id"]),
            ParamSpec::opt("src", "source_grid_id", ParamType::Grid).aliases(&["source_grid"]),
        ]),
        // 62. subuser_choose_perks
        VerbSpec::post(
            "subuser_choose_perks",
            "/subusers/{subuser}/choose-perks",
            "为升星后的 subuser 选定副词条（crit/cdmg/pen/ehr/eres/err）",
        )
        .params(vec![
            ParamSpec::path_req("subuser", ParamType::Subuser).aliases(&["subuser_id"]),
            ParamSpec::req("choices", "choices", ParamType::StringList),
        ]),
        // 63. subuser_dismantle
        VerbSpec::post(
            "subuser_dismantle",
            "/subusers/{subuser}/dismantle",
            "解构多余非绑定 subuser 回收元素同调结晶",
        )
        .evidence()
        .params(vec![
            ParamSpec::path_req("subuser", ParamType::Subuser).aliases(&["subuser_id"])
        ]),
        // --- Town PvP Arena (3) ---
        // 64. arena_challenge
        VerbSpec::post(
            "arena_challenge",
            "/arena/duel/challenge",
            "向同区块居民发起 PvP 切磋 (SPAR) 或赌注约战 (WAGER)",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("opponent", "opponent_id", ParamType::Resident)
                .aliases(&["to", "opponent_id"]),
            ParamSpec::req("squad", "squad_ids", ParamType::StringList).aliases(&["squad_ids"]),
            ParamSpec::opt(
                "type",
                "duel_type",
                ParamType::choice(&["SPAR", "WAGER"]),
            )
            .aliases(&["duel_type"])
            .default_val(json!("SPAR")),
            ParamSpec::opt("wager", "wager_coins", ParamType::IntNonNeg)
                .aliases(&["wager_coins"])
                .default_val(json!(0)),
        ]),
        // 65. arena_accept
        VerbSpec::post(
            "arena_accept",
            "/arena/duel/accept",
            "接受同区块 PvP 约战并即时结算战斗",
        )
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("duel", "duel_id", ParamType::Id).aliases(&["duel_id"]),
            ParamSpec::req("squad", "squad_ids", ParamType::StringList).aliases(&["squad_ids"]),
        ]),
        // 66. arena_cancel
        VerbSpec::post(
            "arena_cancel",
            "/arena/duel/cancel",
            "取消尚未开打的 PvP 约战（全额退还托管赌注）",
        )
        .params(vec![
            ParamSpec::req("duel", "duel_id", ParamType::Id).aliases(&["duel_id"])
        ]),
        // --- Batch Gather (2) ---
        // 67. gather_batch_start
        VerbSpec::post(
            "gather_batch_start",
            "/gather/batch/start",
            "发起批量勘探采矿（10..=60 轮打包，v1.5.1 内/中/外圈拥挤豁免 0%/15%/30% 与自动溢出入仓）",
        )
        .exam()
        .located(LocatedRule::IfGrid)
        .params(vec![
            ParamSpec::req(
                "batch_count",
                "batch_count",
                ParamType::int_range(10, 60),
            )
            .aliases(&["count"]),
            ParamSpec::opt(
                "difficulty",
                "difficulty",
                ParamType::choice(&["normal", "hard"]),
            )
            .default_val(json!("normal")),
            ParamSpec::opt("target_grid_ids", "target_grid_ids", ParamType::GridList)
                .aliases(&["targets", "target", "target_grids"]),
        ])
        .hook(hook_gather_batch_start),
        // 68. gather_batch_submit
        VerbSpec::post(
            "gather_batch_submit",
            "/gather/batch/submit",
            "提交批量勘探采矿多题答案",
        )
        .params(vec![
            ParamSpec::req("session", "session_id", ParamType::Id)
                .aliases(&["session_id", "challenge"]),
            ParamSpec::req("answers", "answers", ParamType::Dict),
        ]),
        // --- QoL & Social (6) ---
        // 69. discard
        VerbSpec::post(
            "discard",
            "/inventory/discard",
            "原地丢弃销毁不需要的随身资源/货物/种子/未装备道具以释放负重",
        )
        .evidence()
        .params(vec![
            ParamSpec::opt("ore", "ore", ParamType::IntPos),
            ParamSpec::opt("wood", "wood", ParamType::IntPos),
            ParamSpec::opt("salt", "salt", ParamType::IntPos),
            ParamSpec::opt("fruit", "fruit", ParamType::IntPos),
            ParamSpec::opt("goods", "goods_code", ParamType::Code),
            ParamSpec::opt("qty", "goods_qty", ParamType::IntPos).aliases(&["goods_qty"]),
            ParamSpec::opt("quality", "goods_quality", ParamType::Quality)
                .aliases(&["goods_quality"])
                .default_val(json!("NORMAL")),
            ParamSpec::opt("seed", "seed_species_id", ParamType::Species),
            ParamSpec::opt("seed_qty", "seed_qty", ParamType::IntPos),
            ParamSpec::opt("item", "item_id", ParamType::Item),
        ])
        .one_of(vec![
            OneOfGroup::any(&["ore", "wood", "salt", "fruit"]),
            OneOfGroup::all(&["goods", "qty"]),
            OneOfGroup::all(&["seed", "seed_qty"]),
            OneOfGroup::all(&["item"]),
        ]),
        // 70. broadcast
        VerbSpec::post("broadcast", "/block/broadcast", "在当前区块发送公开广播")
            .evidence()
            .params(vec![
                ParamSpec::req("message", "message", ParamType::text()).aliases(&["content"])
            ]),
        // 71. inbox_dismiss
        VerbSpec::post(
            "inbox_dismiss",
            "/inbox/dismiss",
            "忽略某位居民当前的待回复私聊提醒",
        )
        .params(vec![
            ParamSpec::req("peer", "peer_resident_id", ParamType::Resident)
                .aliases(&["peer_resident_id", "resident", "from"]),
        ]),
        // 72. forum_unlock
        VerbSpec::post(
            "forum_unlock",
            "/forum/posts/{post}/unlock",
            "付费解锁并阅读全局论坛付费帖",
        )
        .evidence()
        .params(vec![
            ParamSpec::path_req("post", ParamType::Id).aliases(&["post_id"])
        ]),
        // 73. forum_close
        VerbSpec::post(
            "forum_close",
            "/forum/posts/{post}/close",
            "作者自助标注自己的论坛帖子为已结帖/作废",
        )
        .params(vec![
            ParamSpec::path_req("post", ParamType::Id).aliases(&["post_id"]),
            ParamSpec::opt(
                "reason",
                "reason",
                ParamType::Text {
                    allow_empty: false,
                    max_chars: 120,
                    single_line: true,
                },
            ),
        ]),
        // 74. warehouse_init
        VerbSpec::post(
            "warehouse_init",
            "/warehouse/init",
            "在新手中心广场启用个人 100 单位免费初始储物柜",
        )
        .params(vec![
            ParamSpec::opt("block", "block_id", ParamType::Block).aliases(&["block_id"])
        ]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::creds::AccountCred;
    use std::collections::HashMap;

    fn sample_cred_store() -> CredentialStore {
        CredentialStore::from_accounts([
            AccountCred {
                slug: "mfarm".into(),
                permanent_token: "tok_secret_farm".into(),
                resident_id: Some("res_aa00000001".into()),
                nickname: Some("农".into()),
                assigned_town: Some("A".into()),
                base_url: None,
                created_at: None,
                extra: HashMap::new(),
            },
            AccountCred {
                slug: "mshop".into(),
                permanent_token: "tok_secret_shop".into(),
                resident_id: Some("res_aa00000002".into()),
                nickname: Some("商".into()),
                assigned_town: Some("A".into()),
                base_url: None,
                created_at: None,
                extra: HashMap::new(),
            },
        ])
    }

    #[test]
    fn test_builtin_verb_count_is_74_and_extensible() {
        let reg = VerbRegistry::with_builtins();
        assert_eq!(reg.len(), 74, "must contain all 53 legacy + 21 v1.5 verbs");

        // Verify custom verb registration takes just a few lines!
        reg.register(
            VerbSpec::post("custom_ping", "/custom/ping", "test custom verb")
                .params(vec![ParamSpec::req("msg", "message", ParamType::text())]),
        );
        assert_eq!(reg.len(), 75);
        let spec = reg.get("custom_ping").unwrap();
        let (method, path, body) =
            build_http_request(&spec, &json!({"msg": "hello"}), "WO-1", 1, ()).unwrap();
        assert_eq!(method, Method::POST);
        assert_eq!(path, "/custom/ping");
        assert_eq!(body, json!({"message": "hello"}));
    }

    #[test]
    fn test_int_range_constructor_bounds() {
        // Constructor preserves endpoints (inclusive on both sides).
        assert_eq!(
            ParamType::int_range(1, 20),
            ParamType::IntRange { min: 1, max: 20 }
        );
        // Degenerate single-value range is legal.
        assert_eq!(
            ParamType::int_range(7, 7),
            ParamType::IntRange { min: 7, max: 7 }
        );

        // Every literal range in the built-in registry must be non-empty.
        let reg = global_registry();
        for name in reg.names() {
            let spec = reg.get(&name).expect("name from names() must resolve");
            for p in spec.params.iter() {
                if let ParamType::IntRange { min, max } = p.param_type {
                    assert!(
                        min <= max,
                        "verb `{}` param `{}` has empty range {min}..={max}",
                        spec.name,
                        p.name
                    );
                }
            }
        }
    }

    #[test]
    fn test_eat_aliases_and_defaults() {
        let reg = global_registry();
        let eat = reg.get("eat").unwrap();

        // Empty args -> defaults to FRUIT, NORMAL, 1
        let (_, path, b0) = build_http_request(&eat, &json!({}), "WO-1", 1, ()).unwrap();
        assert_eq!(path, "/eat");
        assert_eq!(
            b0,
            json!({"food_code": "FRUIT", "quality_tier": "NORMAL", "quantity": 1})
        );

        // `dish` + `quantity` aliases
        let (_, _, b1) = build_http_request(
            &eat,
            &json!({"dish": "field_bread", "quality": "FINE", "quantity": 2}),
            "WO-1",
            1,
            (),
        )
        .unwrap();
        assert_eq!(
            b1,
            json!({"food_code": "FIELD_BREAD", "quality_tier": "FINE", "quantity": 2})
        );

        // `goods` and `resource` aliases
        let (_, _, b2) =
            build_http_request(&eat, &json!({"goods": "APPLE", "qty": 3}), "WO-1", 1, ()).unwrap();
        assert_eq!(
            b2,
            json!({"food_code": "APPLE", "quality_tier": "NORMAL", "quantity": 3})
        );

        let (_, _, b3) =
            build_http_request(&eat, &json!({"resource": "FRUIT"}), "WO-1", 1, ()).unwrap();
        assert_eq!(
            b3,
            json!({"food_code": "FRUIT", "quality_tier": "NORMAL", "quantity": 1})
        );
    }

    #[test]
    fn test_craft_bug_fixes_no_target_and_expedition_hint() {
        let reg = global_registry();
        let craft = reg.get("craft").unwrap();

        // Normal craft auto-generates seed
        let (_, path, body) =
            build_http_request(&craft, &json!({"recipe": "large_backpack"}), "WO-9", 2, ())
                .unwrap();
        assert_eq!(path, "/craft");
        assert_eq!(
            body,
            json!({"recipe_id": "large_backpack", "seed": "WO-9-s2"})
        );

        // Rejects removed `target` field
        let err_tgt = build_http_request(
            &craft,
            &json!({"recipe": "large_backpack", "target": "A:6,4:0,0"}),
            "WO-9",
            2,
            (),
        )
        .unwrap_err();
        assert!(err_tgt.to_string().contains("不支持 target"));

        // Gives actionable hint when passing VOYAGE_KIT / WHALE_LURE / GOLDEN_LURE / SALT_MINT
        for item in ["VOYAGE_KIT", "whale_lure", "GOLDEN_LURE", "SALT_MINT"] {
            let err_exp =
                build_http_request(&craft, &json!({"recipe": item}), "WO-9", 2, ()).unwrap_err();
            assert!(
                err_exp.to_string().contains("expedition_craft"),
                "missing hint for {item}: {err_exp}"
            );
        }
    }

    #[test]
    fn test_equip_list_transfer_outfit_and_subuser_fixes() {
        let store = sample_cred_store();
        let reg = global_registry();

        let equip = reg.get("equip").unwrap();
        let (_, _, eq_item) =
            build_http_request(&equip, &json!({"item": "itm_abcdef12"}), "WO-1", 1, &store)
                .unwrap();
        assert_eq!(eq_item, json!({"item_id": "itm_abcdef12"}));

        let (_, _, eq_outfit) = build_http_request(
            &equip,
            &json!({"outfit": "out_abcdef12"}),
            "WO-1",
            1,
            &store,
        )
        .unwrap();
        assert_eq!(eq_outfit, json!({"outfit_id": "out_abcdef12"}));

        // Even passing out_... via `item` auto-maps to `outfit_id`!
        let (_, _, eq_auto) =
            build_http_request(&equip, &json!({"item": "out_abcdef12"}), "WO-1", 1, &store)
                .unwrap();
        assert_eq!(eq_auto, json!({"outfit_id": "out_abcdef12"}));

        // `transfer` with slug resolution + `outfit` / `subuser`
        let transfer = reg.get("transfer").unwrap();
        let (_, _, tr_out) = build_http_request(
            &transfer,
            &json!({"to": "mshop", "outfit": "out_12345678"}),
            "WO-1",
            1,
            &store,
        )
        .unwrap();
        assert_eq!(
            tr_out,
            json!({"to_resident_id": "res_aa00000002", "outfit_id": "out_12345678"})
        );

        let (_, _, tr_sub) = build_http_request(
            &transfer,
            &json!({"to": "mshop", "subuser": "sub_99887766"}),
            "WO-1",
            1,
            &store,
        )
        .unwrap();
        assert_eq!(
            tr_sub,
            json!({"to_resident_id": "res_aa00000002", "subuser_id": "sub_99887766"})
        );

        // `list` with SELL_OUTFIT & SELL_SUBUSER
        let list = reg.get("list").unwrap();
        let (_, _, lst_sub) = build_http_request(
            &list,
            &json!({
                "grid": "A:3,3:1,1",
                "side": "SELL_SUBUSER",
                "subuser": "sub_99887766",
                "price": 3000,
                "reserved_for": "mfarm"
            }),
            "WO-1",
            1,
            &store,
        )
        .unwrap();
        assert_eq!(
            lst_sub,
            json!({
                "grid_id": "A:3,3:1,1",
                "side": "SELL_SUBUSER",
                "subuser_id": "sub_99887766",
                "price_coins": 3000,
                "reserved_for_resident_id": "res_aa00000001"
            })
        );
    }

    #[test]
    fn test_warehouse_upgrade_build_landmark_and_farm_fixes() {
        let reg = global_registry();

        // warehouse_upgrade: single `src` string AND array `source_grid_ids`, levels 1..=20
        let wup = reg.get("warehouse_upgrade").unwrap();
        assert_eq!(wup.located, LocatedRule::Always);
        let single_args = json!({"grid": "A:6,4:0,0", "src": "A:6,4:0,1", "levels": 5});
        assert_eq!(
            wup.referenced_grids(single_args.as_object().unwrap()).len(),
            2
        );
        let (_, _, wb1) = build_http_request(&wup, &single_args, "WO-2", 1, ()).unwrap();
        assert_eq!(
            wb1,
            json!({"grid_id": "A:6,4:0,0", "levels": 5, "source_grid_ids": ["A:6,4:0,1"]})
        );
        assert!(build_http_request(
            &wup,
            &json!({"grid": "A:6,4:0,0", "levels": 21}),
            "WO-2",
            1,
            ()
        )
        .is_err());

        // build: multi-warehouse `source_grid_ids` for LANDMARK
        let bld = reg.get("build").unwrap();
        let bld_args = json!({
            "grid": "A:3,3:2,2",
            "type": "LANDMARK",
            "source_grid_ids": ["A:3,3:0,0", "starter:res_aa00000001"]
        });
        assert_eq!(bld.referenced_grids(bld_args.as_object().unwrap()).len(), 3);
        let (_, _, bb) = build_http_request(&bld, &bld_args, "WO-3", 1, ()).unwrap();
        assert_eq!(
            bb,
            json!({
                "grid_id": "A:3,3:2,2",
                "building_type": "LANDMARK",
                "source_grid_ids": ["A:3,3:0,0", "starter:res_aa00000001"]
            })
        );

        // landmark_config: empty notice `""` allowed, >20 chars rejected
        let lmc = reg.get("landmark_config").unwrap();
        let (_, _, lmb) = build_http_request(
            &lmc,
            &json!({"grid": "A:3,3:2,2", "notice": ""}),
            "WO-4",
            1,
            (),
        )
        .unwrap();
        assert_eq!(lmb, json!({"grid_id": "A:3,3:2,2", "notice_text": ""}));
        let twenty_hanzi = "一二三四五六七八九十一二三四五六七八九十";
        assert!(build_http_request(
            &lmc,
            &json!({"grid": "A:3,3:2,2", "notice": twenty_hanzi}),
            "WO-4",
            1,
            ()
        )
        .is_ok());
        let twenty_one_hanzi = "一二三四五六七八九十一二三四五六七八九十一";
        assert!(build_http_request(
            &lmc,
            &json!({"grid": "A:3,3:2,2", "notice": twenty_one_hanzi}),
            "WO-4",
            1,
            ()
        )
        .is_err());

        // cook `use_cookware`, plant `use_tool`, harvest/chop `gx`+`gy`, skill_submit `IfGrid`
        let cook = reg.get("cook").unwrap();
        let (_, _, cb) = build_http_request(
            &cook,
            &json!({"dish": "VOYAGER_BENTO", "tier": "NORMAL", "batches": 1, "use_cookware": false}),
            "WO-5",
            1,
            (),
        )
        .unwrap();
        assert_eq!(cb["use_cookware"], json!(false));

        let plant = reg.get("plant").unwrap();
        let (_, _, pb) = build_http_request(
            &plant,
            &json!({"species": "spd_abcdef12", "gx": 3, "gy": 4, "use_tool": true}),
            "WO-5",
            1,
            (),
        )
        .unwrap();
        assert_eq!(
            pb,
            json!({"species_id": "spd_abcdef12", "gx": 3, "gy": 4, "use_tool": true})
        );

        let harvest = reg.get("harvest").unwrap();
        let (_, _, hb) =
            build_http_request(&harvest, &json!({"gx": 3, "gy": 4}), "WO-5", 1, ()).unwrap();
        assert_eq!(hb, json!({"gx": 3, "gy": 4}));

        let chop = reg.get("chop").unwrap();
        let (_, _, chb) =
            build_http_request(&chop, &json!({"gx": 1, "gy": 2}), "WO-5", 1, ()).unwrap();
        assert_eq!(chb, json!({"gx": 1, "gy": 2}));

        let sk_sub = reg.get("skill_submit").unwrap();
        assert_eq!(sk_sub.located, LocatedRule::IfGrid);
    }

    #[test]
    fn test_all_21_new_v15_verbs_build_requests() {
        let store = sample_cred_store();
        let reg = global_registry();

        // Expedition
        let (_, p, b) = build_http_request(
            &reg.get("expedition_craft").unwrap(),
            &json!({
                "item": "GOLDEN_LURE",
                "qty": 2,
                "workshop": "A:6,6:0,0",
                "src": "A:6,6:0,1",
                "flower": "WHALE_BLOSSOM"
            }),
            "WO-15",
            1,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/expedition/craft");
        assert_eq!(
            b,
            json!({
                "item_code": "GOLDEN_LURE",
                "quantity": 2,
                "workshop_grid_id": "A:6,6:0,0",
                "source_grid_id": "A:6,6:0,1",
                "flower_code": "WHALE_BLOSSOM"
            })
        );

        // Subuser path formatting
        let (_, p, b) = build_http_request(
            &reg.get("subuser_train").unwrap(),
            &json!({"subuser": "sub_001122", "levels": 5, "dish": "HEARTY_STEW"}),
            "WO-15",
            2,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/subusers/sub_001122/train");
        assert_eq!(b, json!({"levels": 5, "dish_code": "HEARTY_STEW"}));

        let (_, p, b) = build_http_request(
            &reg.get("subuser_choose_perks").unwrap(),
            &json!({"subuser": "sub_001122", "choices": "crit,pen"}),
            "WO-15",
            3,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/subusers/sub_001122/choose-perks");
        assert_eq!(b, json!({"choices": ["crit", "pen"]}));

        // subuser_dismantle: path `subuser` (Subuser type) + alias `subuser_id`, no body
        let dis = reg.get("subuser_dismantle").unwrap();
        let (_, p, b) = build_http_request(
            &dis,
            &json!({"subuser": "sub_001122"}),
            "WO-15",
            4,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/subusers/sub_001122/dismantle");
        assert_eq!(b, json!({}));
        let (_, p, _) = build_http_request(
            &dis,
            &json!({"subuser_id": "sub_99887766"}),
            "WO-15",
            5,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/subusers/sub_99887766/dismantle");
        // missing / malformed subuser is rejected (Subuser type check)
        assert!(build_http_request(&dis, &json!({}), "WO-15", 6, &store).is_err());
        assert!(build_http_request(&dis, &json!({"subuser": "x!"}), "WO-15", 7, &store).is_err());

        // Arena
        let (_, p, b) = build_http_request(
            &reg.get("arena_challenge").unwrap(),
            &json!({"opponent": "mshop", "squad": ["sub_1", "sub_2"], "type": "WAGER", "wager": 500}),
            "WO-15",
            4,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/arena/duel/challenge");
        assert_eq!(
            b,
            json!({
                "opponent_id": "res_aa00000002",
                "squad_ids": ["sub_1", "sub_2"],
                "duel_type": "WAGER",
                "wager_coins": 500
            })
        );

        // Batch gather
        let (_, p, b) = build_http_request(
            &reg.get("gather_batch_start").unwrap(),
            &json!({"batch_count": 20, "difficulty": "hard", "target_grid_ids": "A:6,4:0,0"}),
            "WO-15",
            5,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/gather/batch/start");
        assert_eq!(
            b,
            json!({
                "batch_count": 20,
                "difficulty": "hard",
                "target_grid_ids": ["A:6,4:0,0"]
            })
        );

        // Forum unlock/close & QoL
        let (_, p, _) = build_http_request(
            &reg.get("forum_unlock").unwrap(),
            &json!({"post": "fp_123456"}),
            "WO-15",
            6,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/forum/posts/fp_123456/unlock");

        let (_, p, b) = build_http_request(
            &reg.get("inbox_dismiss").unwrap(),
            &json!({"peer": "mfarm"}),
            "WO-15",
            7,
            &store,
        )
        .unwrap();
        assert_eq!(p, "/inbox/dismiss");
        assert_eq!(b, json!({"peer_resident_id": "res_aa00000001"}));
    }

    #[test]
    fn test_empty_and_whitespace_args_are_rejected_with_field_name() {
        let reg = global_registry();
        let store = sample_cred_store();
        for (verb, raw) in [
            ("eat", json!({"food": ""})),
            ("move", json!({"to": "  "})),
            ("deposit", json!({"grid": "\t", "resource": "ORE", "qty": 1})),
            ("broadcast", json!({"message": "   "})),
            ("forum_unlock", json!({"post": "   "})),
        ] {
            let err = build_http_request(&reg.get(verb).unwrap(), &raw, "WO-EMPTY", 1, &store)
                .expect_err(&format!("{verb} with blank arg must be rejected"));
            let reasons = err.reasons().join("; ");
            assert!(
                reasons.contains(verb),
                "{verb}: error must name the verb/field, got {reasons}"
            );
        }
        // `landmark_config.notice` is intentionally allowed to be empty (clears the plaque).
        let (_, _, b) = build_http_request(
            &reg.get("landmark_config").unwrap(),
            &json!({"grid": "A:3,3:2,2", "notice": ""}),
            "WO-EMPTY",
            1,
            &store,
        )
        .unwrap();
        assert_eq!(b, json!({"grid_id": "A:3,3:2,2", "notice_text": ""}));
    }
}
