use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tower::ServiceExt as _;

const TOKEN: &str = "test-token-for-an-isolated-router-only";

fn server(port: u16) -> Pliwing {
    Pliwing::new(Mailer {
        smtp: config::Smtp::builder_dangerous("127.0.0.1")
            .port(port)
            .build(),
        from: "sender@example.org".parse().unwrap(),
        allowed: vec![],
    })
}

fn sample() -> Value {
    json!({"to":"one@example.org","subject":"Hello","body":"Hi **world**"})
}

fn message(value: Value) -> Email {
    serde_json::from_value(value).unwrap()
}

fn router(app: Pliwing) -> Router {
    web::router(
        app,
        Sha256::digest(TOKEN).into(),
        vec!["localhost".to_string()],
    )
}

async fn rpc(router: &Router, method: &str, params: Value) -> Value {
    let request = Request::post("/mcp")
        .header("Host", "localhost")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
        ))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert!(status.is_success(), "{status} {bytes:?}");
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body.get("error").is_none(), "{body}");
    body["result"].clone()
}

#[tokio::test]
async fn http_auth_and_host_policy() {
    let app = router(server(1));
    for (host, token, status) in [
        ("localhost", "", 401),
        ("localhost", "invalid-bearer-00000000000000000000000", 401),
        ("wrong.invalid", TOKEN, 403),
    ] {
        let request = Request::post("/mcp")
            .header("Host", host)
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(request).await.unwrap().status(), status);
    }
    let health = Request::get("/healthz").body(Body::empty()).unwrap();
    assert_eq!(app.oneshot(health).await.unwrap().status(), 200);
}

#[tokio::test]
async fn discover_and_preview_without_smtp() {
    let app = router(server(1));
    let init=rpc(&app,"initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}})).await;
    assert_eq!(init["serverInfo"]["name"], "pliwing");
    let list = rpc(&app, "tools/list", json!({})).await;
    assert_eq!(list["tools"].as_array().unwrap().len(), 1);
    assert_eq!(list["tools"][0]["name"], "send_email");
    let result = rpc(
        &app,
        "tools/call",
        json!({"name":"send_email","arguments":sample()}),
    )
    .await;
    assert_eq!(result["structuredContent"]["status"], "preview", "{result}");
    assert_eq!(result["structuredContent"]["from"], "sender@example.org");
}

#[test]
fn sender_and_recipient_policy() {
    let app = server(1);
    let from = &app.0.mailer.from;
    let mut input = sample();
    input["from"] = json!("other@example.org");
    assert!(serde_json::from_value::<Email>(input).is_err());
    let allowed = ["one@example.org".parse().unwrap()];
    assert!(message(sample()).compose(from, &allowed).is_ok());
    for key in ["to", "cc", "bcc"] {
        let mut input = sample();
        input[key] = json!("one@example.org, two@example.org");
        assert!(message(input).compose(from, &allowed).is_err());
    }
}

#[test]
fn invalid_inputs_never_compose() {
    let app = server(1);
    for (key, value) in [
        ("subject", json!("")),
        ("body", json!("   ")),
        ("to", json!("invalid")),
        (
            "attachments",
            json!([{"filename":"example.txt","content_base64":"!"}]),
        ),
        (
            "attachments",
            json!([{"filename":"../a","content_base64":"YQ=="}]),
        ),
    ] {
        let mut input = sample();
        input[key] = value;
        assert!(message(input).compose(&app.0.mailer.from, &[]).is_err());
    }
}

#[test]
fn rate_limit_shared_across_calls() {
    let app = server(1);
    for _ in 0..60 {
        assert!(app.clone().reserve_submission());
    }
    assert!(!app.reserve_submission());
}

// A loopback-only SMTP sink. Never reads the operator's environment.
async fn capture(listener: TcpListener) -> String {
    let (stream, _) = listener.accept().await.unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    write.write_all(b"220 loopback ready\r\n").await.unwrap();
    let mut transcript = String::new();
    let mut data = false;
    while let Some(line) = lines.next_line().await.unwrap() {
        transcript.push_str(&line);
        transcript.push('\n');
        if data && line != "." {
            continue;
        }
        let reply = if line == "DATA" {
            data = true;
            "354 continue"
        } else if line == "QUIT" {
            "221 bye"
        } else {
            data = false;
            "250 OK"
        };
        write
            .write_all(format!("{reply}\r\n").as_bytes())
            .await
            .unwrap();
        if line == "QUIT" {
            break;
        }
    }
    transcript
}

#[tokio::test]
async fn authorized_http_submission_reaches_loopback_smtp() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app = router(server(listener.local_addr().unwrap().port()));
    let sink = tokio::spawn(capture(listener));
    let mut input = sample();
    input["confirm_send"] = json!(true);
    input["cc"] = json!("copy@example.org");
    input["bcc"] = json!("hidden@example.org");
    input["attachments"] =
        json!([{"filename":"a.txt","content_base64":"SGVsbG8=","content_type":"text/plain"}]);
    let response = rpc(
        &app,
        "tools/call",
        json!({"name":"send_email","arguments":input}),
    )
    .await;
    let result = &response["structuredContent"];
    assert_eq!(result["status"], "submitted", "{response}");
    let log = timeout(Duration::from_secs(3), sink)
        .await
        .unwrap()
        .unwrap();
    for recipient in ["one", "copy", "hidden"] {
        assert!(log.contains(&format!("RCPT TO:<{recipient}@example.org>")));
    }
    let mime = log.split_once("DATA\n").unwrap().1;
    assert!(!mime.contains("hidden@example.org"));
    for expected in [
        result["message_id"].as_str().unwrap(),
        "text/plain",
        "text/html",
        "<strong>world</strong>",
        "a.txt",
        "SGVsbG8=",
    ] {
        assert!(mime.contains(expected), "missing {expected} in {mime}");
    }
}

#[tokio::test]
async fn smtp_failure_never_claims_submission() {
    let app = router(server(1));
    let mut input = sample();
    input["confirm_send"] = json!(true);
    let response = rpc(
        &app,
        "tools/call",
        json!({"name":"send_email","arguments": input}),
    )
    .await;
    assert_eq!(response["isError"], true);
    assert_eq!(response["structuredContent"]["status"], "unconfirmed");
}

#[test]
fn attachment_size_is_bounded() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut input = sample();
    input["attachments"] =
        json!([{"filename":"big.bin","content_base64":STANDARD.encode(vec![1;5*1024*1024+1])}]);
    assert!(
        message(input)
            .compose(&server(1).0.mailer.from, &[])
            .is_err()
    );
}
