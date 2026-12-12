//! Auth-failure coverage for `MockServer` endpoints that previously had none:
//! `GET /notices` (`h_notices`) and `GET /block/info` (`h_block_info`) must answer
//! `401` with an error body and no business fields when the Bearer token is missing or unknown.

use mingyue_core::{MockServer, MockWorld};
use serde_json::Value;

async fn get(server: &MockServer, path: &str, bearer: Option<&str>) -> (u16, Value) {
    let mut req = reqwest::Client::new().get(format!("{}{path}", server.base_url));
    if let Some(tok) = bearer {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await.expect("mock server request failed");
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn notices_and_block_info_reject_missing_or_invalid_token() {
    let world = MockWorld::new(1.0);
    let server = MockServer::start(world).await.expect("mock server start");

    for path in ["/notices", "/block/info"] {
        for bearer in [None, Some("wt_bogus_token")] {
            let (status, body) = get(&server, path, bearer).await;
            assert_eq!(
                status, 401,
                "{path} with bearer={bearer:?} must be rejected, body={body}"
            );
            assert_eq!(body.get("ok"), Some(&Value::Bool(false)), "body={body}");
            assert!(body.get("error_code").is_some(), "body={body}");
        }
    }

    // `/notices` must not leak the notices field on the auth-failure path.
    let (_, body) = get(&server, "/notices", None).await;
    assert!(
        body.get("notices").is_none(),
        "401 body must not contain notices: {body}"
    );
}
