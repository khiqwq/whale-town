//! Deterministic + LLM fallback Exam Solver (`exams.rs`) backed by `wt-qbank`.

use crate::llm::LlmClient;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy)]
pub struct ExamFlow {
    pub start_verb: &'static str,
    pub submit_verb: &'static str,
    pub id_key: &'static str,
    pub label_cn: &'static str,
}

pub fn exam_flow(kind: &str) -> Option<ExamFlow> {
    match kind {
        "gather" => Some(ExamFlow {
            start_verb: "gather_start",
            submit_verb: "gather_submit",
            id_key: "challenge",
            label_cn: "采集许可",
        }),
        "merchant" => Some(ExamFlow {
            start_verb: "merchant_exam_start",
            submit_verb: "merchant_exam_verify",
            id_key: "challenge",
            label_cn: "商业考核",
        }),
        "skill" => Some(ExamFlow {
            start_verb: "skill_start",
            submit_verb: "skill_submit",
            id_key: "exam",
            label_cn: "技能考试",
        }),
        "revive" => Some(ExamFlow {
            start_verb: "reconnect_start",
            submit_verb: "reconnect_verify",
            id_key: "challenge",
            label_cn: "饿晕复活",
        }),
        _ => None,
    }
}

pub fn normalize_exam_kind(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "permit" | "gather_permit" => "gather".to_string(),
        "commercial" | "trade" => "merchant".to_string(),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct ExtractedQuestion {
    pub id: Option<String>,
    pub prompt: String,
}

pub fn question_of(resp: Option<&Value>) -> ExtractedQuestion {
    let Some(obj) = resp.and_then(Value::as_object) else {
        return ExtractedQuestion {
            id: None,
            prompt: String::new(),
        };
    };
    let id = obj
        .get("challenge_id")
        .or_else(|| obj.get("exam_id"))
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let prompt_val = obj
        .get("prompt")
        .or_else(|| obj.get("question"))
        .or_else(|| obj.get("questions"))
        .or_else(|| obj.get("challenge"));

    let prompt = match prompt_val {
        Some(Value::String(s)) => s.clone(),
        Some(v @ (Value::Array(_) | Value::Object(_))) => {
            serde_json::to_string(v).unwrap_or_default()
        }
        _ => String::new(),
    };
    ExtractedQuestion { id, prompt }
}

fn ans_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:答案|答)[:：]\s*").expect("valid prefix regex"))
}

/// Deterministic local solve via `wt_qbank::solve`.
pub fn local_answer(prompt: &str) -> Option<String> {
    wt_qbank::solve(prompt)
}

/// LLM fallback solve with `wt_qbank::annotate_hanzi_counts` pre-annotation.
pub async fn llm_answer(llm: Option<&LlmClient>, prompt: &str, kind: &str) -> Option<String> {
    let client = llm.filter(|c| c.is_configured())?;
    if prompt.trim().is_empty() {
        return None;
    }
    let annotated = wt_qbank::annotate_hanzi_counts(prompt);
    let kind_cn = exam_flow(kind).map(|f| f.label_cn).unwrap_or(kind);
    let msgs = vec![
        json!({
            "role": "system",
            "content": "你在做《鲸鲸小镇》的答题关卡。仔细读题（注意汉字计数、正反语义、单位、向下取整），若题目行尾附有[精确统计]，请以该精确汉字数为准。只输出最终答案本身：一个数字、一个词或题目要求的格式，不要解释、不要标点包裹。"
        }),
        json!({
            "role": "user",
            "content": format!("题型：{kind_cn}\n题目：{annotated}")
        }),
    ];
    let (msg, _) = client
        .chat(&msgs, &[], None, Some(crate::llm::EFFORT_NONE), Some("考务台"))
        .await
        .ok()?;
    let raw = msg.get("content").and_then(Value::as_str)?.trim();
    let stripped = ans_prefix_re().replace(raw, "");
    let cleaned = stripped.trim().trim_matches('。').trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct SolvedExam {
    pub answer: Option<String>,
    pub by: Option<&'static str>,
}

pub async fn solve_exam_prompt(prompt: &str, kind: &str, llm: Option<&LlmClient>) -> SolvedExam {
    if let Some(ans) = local_answer(prompt) {
        return SolvedExam {
            answer: Some(ans),
            by: Some("题库"),
        };
    }
    if let Some(ans) = llm_answer(llm, prompt, kind).await {
        return SolvedExam {
            answer: Some(ans),
            by: Some("大模型"),
        };
    }
    SolvedExam {
        answer: None,
        by: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wt_protocol::verbs::global_registry;

    const KINDS: [&str; 4] = ["gather", "merchant", "skill", "revive"];

    /// Regression: `context::run_exam` submits `{id_key: question_of(resp).id}`; the
    /// protocol must resolve that key on `submit_verb` and emit a non-empty api field.
    #[test]
    fn exam_flow_id_key_round_trips_to_protocol() {
        let reg = global_registry();
        // Response shapes the game (and `mock_game::h_exam_start`) return.
        let resp = json!({
            "ok": true,
            "challenge_id": "chl_abc123",
            "exam_id": "exm_abc123",
            "question": "1+1=?",
        });
        let q = question_of(Some(&resp));
        assert_eq!(q.id.as_deref(), Some("chl_abc123"));
        assert!(!q.prompt.is_empty());
        let cid = q.id.clone().expect("id");

        for kind in KINDS {
            let flow = exam_flow(kind).unwrap_or_else(|| panic!("exam_flow({kind}) is None"));
            assert!(reg.get(flow.start_verb).is_some(), "{kind}: unknown start verb");
            let spec = reg
                .get(flow.submit_verb)
                .unwrap_or_else(|| panic!("{kind}: unknown submit verb {}", flow.submit_verb));

            // Exactly what `context::run_exam` builds before calling `submit_exam_wo`.
            let mut sub_args = serde_json::Map::new();
            sub_args.insert(flow.id_key.to_string(), Value::String(cid.clone()));
            sub_args.insert("answer".to_string(), Value::String("2".to_string()));

            // Every key must resolve to a param (no "未知参数"), incl. the extracted id.
            for key in sub_args.keys() {
                assert!(
                    spec.find_param(key).is_some(),
                    "{kind}: {} rejects submit key {key:?}",
                    flow.submit_verb
                );
            }
            let ps = spec
                .find_param(flow.id_key)
                .unwrap_or_else(|| panic!("{kind}: no param for id_key {:?}", flow.id_key));
            assert!(ps.required, "{kind}: id param must be required");
            // The extracted id must be accepted under the response's own key name too,
            // so start-response ids can be re-submitted verbatim.
            let resp_key = "challenge_id";
            assert_eq!(
                spec.find_param(resp_key).map(|p| p.name.as_str()),
                Some(ps.name.as_str()),
                "{kind}: {resp_key} resolves to a different param than {:?}",
                flow.id_key
            );
            let api_key = ps
                .api_field
                .as_deref()
                .unwrap_or_else(|| panic!("{kind}: id param has no api_field"));
            assert!(
                api_key.ends_with("_id"),
                "{kind}: api field {api_key:?} should be *_id"
            );
        }
    }
}
