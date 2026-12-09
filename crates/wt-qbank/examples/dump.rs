use std::fs;
fn main() {
    let dir = std::path::Path::new("state/exams");
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let raw = fs::read_to_string(&p).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let prompt = v.get("prompt").and_then(|x| x.as_str()).unwrap();
        match wt_qbank::solve_with_kind(prompt) {
            Some((a, k)) => println!("OK   {:?} -> {:?} [{}]", p.file_name().unwrap(), a, k),
            None => println!("MISS {:?}\n---\n{}\n---", p.file_name().unwrap(), prompt),
        }
    }
}
