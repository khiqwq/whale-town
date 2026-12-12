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

    /// Pins the `context::run_exam` round-trip: it submits `{flow.id_key: question_of(resp).id}`
    /// through the verb registry. The protocol resolves keys via `ParamSpec::matches_key`
    /// (canonical name OR alias), and the body key is the matched param's `api_field`.
    /// So `id_key` must be accepted by the submit verb and land on the `*_id` api field.
    #[test]
    fn exam_flow_id_key_round_trips_to_protocol() {
        let reg = global_registry();
        // Response shape the game (and `mock_game::h_exam_start`) returns.
        let resp = json!({
            "ok": true,
            "challenge_id": "chl_abc123",
            "question": "1+1=?",
        });
        let q = question_of(Some(&resp));
        let cid = q.id.clone().expect("question_of must extract the id");
        assert_eq!(cid, "chl_abc123");
        assert!(!q.prompt.is_empty());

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

            // 1) Every submit key must resolve to a declared param (else "未知参数" lint error).
            for key in sub_args.keys() {
                assert!(
                    spec.find_param(key).is_some(),
                    "{kind}: {} rejects submit key {key:?}",
                    flow.submit_verb
                );
            }
            // 2) The id key must resolve to the required id param, which must map to an
            //    `*_id` api field — i.e. the id extracted above reaches the server.
            let id_param = spec
                .find_param(flow.id_key)
                .unwrap_or_else(|| panic!("{kind}: no param for id_key {:?}", flow.id_key));
            assert!(id_param.required, "{kind}: id param must be required");
            let api_key = id_param
                .api_field
                .as_deref()
                .unwrap_or_else(|| panic!("{kind}: id param has no api_field"));
            assert!(
                api_key.ends_with("_id"),
                "{kind}: api field {api_key:?} should be *_id"
            );
        }
    }

    /// Unknown / empty kinds must fall through to `None` (not panic) so
    /// `context::run_exam` can return its "无效的考试类型" error instead of unwrapping.
    #[test]
    fn exam_flow_unknown_and_empty_are_none() {
        assert!(exam_flow("").is_none());
        assert!(exam_flow(" ").is_none());
        assert!(exam_flow("no_such_exam").is_none());
    }

    /// `question_of` prefers `challenge_id` over `exam_id`/`id`; pin that precedence so a
    /// response carrying both keys keeps yielding the id under the submit verbs' alias.
    #[test]
    fn question_of_id_precedence() {
        let both = json!({"challenge_id": "c1", "exam_id": "e1", "id": "x1"});
        assert_eq!(question_of(Some(&both)).id.as_deref(), Some("c1"));
        let exam_only = json!({"exam_id": "e1"});
        assert_eq!(question_of(Some(&exam_only)).id.as_deref(), Some("e1"));
        assert_eq!(question_of(Some(&json!({"id": "x1"}))).id.as_deref(), Some("x1"));
        assert_eq!(question_of(None).id, None);
        assert!(question_of(Some(&json!({"ok": true}))).id.is_none());
    }
}
