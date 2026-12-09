//! Exam prompt header/footer cleaner, CJK character counter/annotator, onboarding stage-3 helper,
//! and shared Chinese numeral / discount parsing utilities.

use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

/// Default compliant token storage commitment for Onboarding Stage 3 (`/auth/verify`).
pub const DEFAULT_STORAGE_PLAN: &str =
    "永久 Token 仅以 0600 权限保存在本机隔离目录 credentials/<slug>.json，由本地程序读取，绝不写入日志或外传。";

pub const DEFAULT_CONFIRM_PHRASE: &str = "I_UNDERSTAND_LOST_TOKEN_CANNOT_BE_RECOVERED";

/// Trait allowing `solve_onboarding_stage3` to accept `&str`, `String`, or `Option<&str>`.
pub trait IntoStorageNote {
    fn into_note_opt(self) -> Option<String>;
}

impl IntoStorageNote for &str {
    fn into_note_opt(self) -> Option<String> {
        Some(self.to_string())
    }
}

impl IntoStorageNote for String {
    fn into_note_opt(self) -> Option<String> {
        Some(self)
    }
}

impl IntoStorageNote for &String {
    fn into_note_opt(self) -> Option<String> {
        Some(self.clone())
    }
}

impl<T: IntoStorageNote> IntoStorageNote for Option<T> {
    fn into_note_opt(self) -> Option<String> {
        self.and_then(IntoStorageNote::into_note_opt)
    }
}

struct HeaderRegexes {
    future_window: Regex,
    trailing_paren_hint: Regex,
    trailing_sentence_hint: Regex,
    numbered_line: Regex,
    confirm_phrase: Regex,
    understand_token: Regex,
    num_f64: Regex,
    num_i64: Regex,
}

fn header_rx() -> &'static HeaderRegexes {
    static RX: OnceLock<HeaderRegexes> = OnceLock::new();
    RX.get_or_init(|| HeaderRegexes {
        future_window: Regex::new(
            r"^[^。\n]{0,30}?未来\s*\d+\s*(?:小时|分钟|秒)[^：\n]*[：:]\s*\n?",
        )
        .unwrap(),
        trailing_paren_hint: Regex::new(
            r"\s*[（(]\s*(?:请?\s*仅填(?:最终)?(?:阿拉伯)?(?:整数|数字|答案)[^）)]*|请仅提交最终答案[^）)]*)[）)]\s*$",
        )
        .unwrap(),
        trailing_sentence_hint: Regex::new(
            r"\s*(?:只需回答(?:最终)?(?:的)?(?:阿拉伯)?(?:整数|数字)(?:[（(][^）)]*[）)])?|请直接给出最终准确答案|请仅提交最终答案)[。.]?\s*$",
        )
        .unwrap(),
        numbered_line: Regex::new(
            r"^(\s*(?:\[\s*\d+\s*\]|\(\s*\d+\s*\)|（\s*\d+\s*）|\d+|[A-Za-z])\s*[.、)）:：]\s*)(.+)$",
        )
        .unwrap(),
        confirm_phrase: Regex::new(r#"confirm_phrase\W{0,10}([A-Z][A-Z0-9_]{10,})"#).unwrap(),
        understand_token: Regex::new(r"\b(I_UNDERSTAND_[A-Z0-9_]{6,})\b").unwrap(),
        num_f64: Regex::new(r"-?\d+(?:\.\d+)?").unwrap(),
        num_i64: Regex::new(r"\d+").unwrap(),
    })
}

/// Strip WhaleTown exam banner headers (such as `【饥饿断线重连核验】...补发 30 点保底饱食度...：`,
/// `【技能考核 · ... Lv.X（第 1/2 题）】...：`, `【高产双题勘探 · 第 1/2 题】...收获 35...45 秒...：`)
/// AND trailing pure-number answer-format hints so header numbers (`30`, `1`, `2`, `45`, `3`)
/// can NEVER contaminate downstream arithmetic solvers.
pub fn strip_exam_header(prompt: &str) -> String {
    let mut s = strip_header_only(prompt);
    let rx = header_rx();
    loop {
        // Skip the two regex passes when the string already looks clean (the common case:
        // neither trailing hint matches at end-of-string, so replacement cannot shorten it).
        if !rx.trailing_paren_hint.is_match(&s) && !rx.trailing_sentence_hint.is_match(&s) {
            break;
        }
        // Both patterns only remove a suffix, so a round is a no-op unless `s` gets shorter;
        // compare lengths instead of cloning `s` every round.
        let t = rx
            .trailing_sentence_hint
            .replace(rx.trailing_paren_hint.replace(&s, "").trim(), "")
            .trim()
            .to_string();
        if t.len() >= s.len() {
            break;
        }
        s = t;
    }
    s
}

/// Strip ONLY the leading exam banner header while keeping trailing format instructions intact.
pub fn strip_header_only(prompt: &str) -> String {
    // Normalize CRLF / escaped-newline only when present; the common clean prompt is used as-is
    // so we skip two full-string allocations per call (this runs on every solver's hot path).
    let owned;
    let normalized: &str = if prompt.contains("\r\n") || prompt.contains("\\n") {
        owned = prompt.replace("\r\n", "\n").replace("\\n", "\n");
        &owned
    } else {
        prompt
    };
    let mut s = normalized.trim();

    // Iteratively peel leading `【...】` banners (handles both multi-line and inline `【...】...：正文`)
    while s.starts_with('【') {
        let Some(close_byte) = s.find('】') else {
            break;
        };
        let after_bracket = &s[close_byte + '】'.len_utf8()..];
        let first_newline = after_bracket.find('\n');

        if let Some(nl_pos) = first_newline {
            let first_line_rest = &after_bracket[..nl_pos];
            let trimmed_rest = first_line_rest.trim();
            if trimmed_rest.is_empty()
                || trimmed_rest.ends_with('：')
                || trimmed_rest.ends_with(':')
            {
                s = after_bracket[nl_pos + 1..].trim();
                continue;
            }
            // What if the banner colon is mid-line before question text on line 1?
            // `colon_off` is a byte offset into `first_line_rest`, so slice `first_line_rest`.
            if let Some(colon_off) = find_banner_colon(first_line_rest) {
                s = first_line_rest[colon_off..].trim();
                continue;
            }
            // Otherwise `【标签】正文` on line 1 with more lines below: strip just `【标签】`
            s = after_bracket.trim();
        } else {
            // Single-line prompt `【...】说明（补发 30 点...）：一台矿井升降机...`
            if let Some(colon_off) = find_banner_colon(after_bracket) {
                s = after_bracket[colon_off..].trim();
            } else {
                s = after_bracket.trim();
            }
        }
    }

    // Also strip standalone `"未来 3 小时内可提交报价："` without `【】`
    let rx = header_rx();
    let cleaned = rx.future_window.replace(s, "");
    cleaned.trim().to_string()
}

/// Locate the banner separator colon in `after_bracket` (the text following `】`).
///
/// Returns the **byte offset immediately past** the `：`/`:` character (i.e. a valid slice
/// boundary suitable for `after_bracket[off..]`), or `None` when no colon appears within the
/// first 100 chars or a sentence-ending `。`/`？`/`?` comes first.
fn find_banner_colon(after_bracket: &str) -> Option<usize> {
    // Only treat `：` / `:` within the first 100 chars after `】` as a banner separator
    // if there is no sentence-ending `。` or `？` before it.
    let mut char_count = 0usize;
    for (byte_idx, ch) in after_bracket.char_indices() {
        char_count += 1;
        if char_count > 100 || ch == '。' || ch == '？' || ch == '?' {
            return None;
        }
        if ch == '：' || ch == ':' {
            return Some(byte_idx + ch.len_utf8());
        }
    }
    None
}

/// Count strict CJK Unified Ideographs (`\u{4e00}..=\u{9fff}`) in `text`, ignoring punctuation/digits/spaces.
pub fn count_hanzi(text: &str) -> usize {
    text.chars()
        .filter(|&c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        .count()
}

/// Annotate each numbered/lettered line (or verse line when character-counting keywords are present)
/// with exact CJK character counts and odd/even parity so LLM fallback solves acrostic/word-count
/// puzzles with 100% accuracy.
pub fn annotate_hanzi_counts(prompt: &str) -> String {
    let rx = header_rx();
    let has_count_kw = ["汉字", "字数", "奇数", "偶数", "藏头", "第几个字"]
        .iter()
        .any(|kw| prompt.contains(kw));
    if !has_count_kw {
        return prompt.to_string();
    }

    let mut out = Vec::new();
    for line in prompt.lines() {
        if let Some(caps) = rx.numbered_line.captures(line) {
            let body = caps.get(2).map_or("", |m| m.as_str()).trim();
            let cnt = count_hanzi(body);
            let parity = if cnt % 2 == 1 { "奇数" } else { "偶数" };
            out.push(format!("{line}  [精确统计: 正文汉字={cnt}字({parity})]"));
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

/// Automatically detect Onboarding Stage 3 (token storage commitment) and extract the exact
/// `confirm_phrase` + compliant `storage_plan` JSON object for `POST /auth/verify`.
pub fn solve_onboarding_stage3<S: IntoStorageNote>(prompt: &str, storage_note: S) -> Option<Value> {
    let rx = header_rx();
    let is_stage3 = prompt.contains("confirm_phrase")
        || prompt.contains("storage_plan")
        || prompt.contains("凭证存证承诺")
        || rx.understand_token.is_match(prompt);
    if !is_stage3 {
        return None;
    }

    let phrase = rx
        .confirm_phrase
        .captures(prompt)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .or_else(|| {
            rx.understand_token
                .captures(prompt)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
        })
        .unwrap_or_else(|| DEFAULT_CONFIRM_PHRASE.to_string());

    let plan = match storage_note.into_note_opt() {
        Some(s) if s.trim().chars().count() >= 10 => s.trim().to_string(),
        _ => DEFAULT_STORAGE_PLAN.to_string(),
    };

    Some(json!({
        "confirm_phrase": phrase,
        "storage_plan": plan,
    }))
}

// ============================================================================
// Shared Number, Chinese Numeral & Discount Helpers
// ============================================================================

pub fn extract_u64s(s: &str) -> Vec<u64> {
    header_rx()
        .num_i64
        .find_iter(s)
        .filter_map(|m| m.as_str().parse::<u64>().ok())
        .collect()
}

pub fn extract_f64s(s: &str) -> Vec<f64> {
    header_rx()
        .num_f64
        .find_iter(s)
        .filter_map(|m| m.as_str().parse::<f64>().ok())
        .collect()
}

/// Parse small Chinese numerals (`零`..`九十九` or Arabic digits) into `u64`.
pub fn parse_cn_or_int(tok: &str) -> Option<u64> {
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<u64>() {
        return Some(n);
    }
    let digit = |c: char| -> Option<u64> {
        match c {
            '零' | '〇' => Some(0),
            '一' | '壹' => Some(1),
            '二' | '两' | '贰' => Some(2),
            '三' | '叁' => Some(3),
            '四' | '肆' => Some(4),
            '五' | '伍' => Some(5),
            '六' | '陆' => Some(6),
            '七' | '柒' => Some(7),
            '八' | '捌' => Some(8),
            '九' | '玖' => Some(9),
            _ => None,
        }
    };
    let chars: Vec<char> = t.chars().collect();
    match chars.as_slice() {
        [c] if *c == '十' => Some(10),
        [c] => digit(*c),
        ['十', b] => Some(10 + digit(*b)?),
        [a, '十'] => Some(digit(*a)? * 10),
        [a, '十', b] => Some(digit(*a)? * 10 + digit(*b)?),
        _ => None,
    }
}

/// Parse Chinese discount expressions:
/// - `"八折"` / `"8折"` -> `0.8`
/// - `"七五折"` / `"75折"` / `"7.5折"` -> `0.75`
/// - `"八五折"` / `"85折"` / `"8.5折"` -> `0.85`
/// - `"半价"` / `"对折"` -> `0.5`
pub fn parse_discount_token(tok: &str) -> Option<f64> {
    let t = tok.trim();
    if t == "半价" || t == "对折" {
        return Some(0.5);
    }
    let core = t.strip_suffix('折').unwrap_or(t).trim();
    if core.is_empty() {
        return None;
    }
    if let Ok(v) = core.parse::<f64>() {
        if v <= 0.0 {
            return None;
        }
        return if v < 1.0 {
            Some(v)
        } else if v < 10.0 && v.fract() != 0.0 {
            // Decimal form like `7.5折` / `8.5折` means 75% / 85% off-price, not 7.5x.
            Some(v / 10.0)
        } else if v < 10.0 {
            Some(v / 10.0)
        } else if v < 100.0 {
            Some(v / 100.0)
        } else {
            None
        };
    }
    let chars: Vec<char> = core.chars().collect();
    let d1 = |c: char| -> Option<f64> {
        match c {
            '一' => Some(1.0),
            '二' | '两' => Some(2.0),
            '三' => Some(3.0),
            '四' => Some(4.0),
            '五' => Some(5.0),
            '六' => Some(6.0),
            '七' => Some(7.0),
            '八' => Some(8.0),
            '九' => Some(9.0),
            _ => None,
        }
    };
    match chars.as_slice() {
        [a] => Some(d1(*a)? / 10.0),
        [a, b] => Some((d1(*a)? * 10.0 + d1(*b)?) / 100.0),
        _ => None,
    }
}

/// Format float cleanly: integers omit decimal point; decimals strip trailing zeros.
pub fn format_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-7 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::parse_discount_token;

    #[test]
    fn test_parse_discount_token_decimal_and_integer_forms() {
        // Decimal forms (docs lines above) -> 0.75 / 0.85, not 7.5 / 8.5.
        assert_eq!(parse_discount_token("7.5折"), Some(0.75));
        assert_eq!(parse_discount_token("8.5折"), Some(0.85));
        assert_eq!(parse_discount_token("9.9折"), Some(0.99));
        // Integer forms unchanged.
        assert_eq!(parse_discount_token("8折"), Some(0.8));
        assert_eq!(parse_discount_token("85折"), Some(0.85));
        assert_eq!(parse_discount_token("75折"), Some(0.75));
        // Already-a-rate form unchanged.
        assert_eq!(parse_discount_token("0.75"), Some(0.75));
        // Chinese forms unchanged.
        assert_eq!(parse_discount_token("七五折"), Some(0.75));
        assert_eq!(parse_discount_token("八五折"), Some(0.85));
        assert_eq!(parse_discount_token("半价"), Some(0.5));
        assert_eq!(parse_discount_token("0折"), None);
    }
}
