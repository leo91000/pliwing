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
    Pliwing::new(
        Mailer {
            smtp: config::Smtp::builder_dangerous("127.0.0.1")
                .port(port)
                .build(),
            from: "sender@example.org".parse().unwrap(),
            allowed: vec![],
        },
        None,
    )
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
    let from = &app.state.mailer.from;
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
        assert!(message(input).compose(&app.state.mailer.from, &[]).is_err());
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
            .compose(&server(1).state.mailer.from, &[])
            .is_err()
    );
}

fn inbox_fixture() -> Inbox {
    Inbox {
        host: "unused.invalid".into(),
        port: 993,
        user: "test".into(),
        password: "fixture".into(),
    }
}

#[tokio::test]
async fn inbox_tools_are_opt_in() {
    let mailer = Arc::try_unwrap(server(1).state).ok().unwrap().mailer;
    let app = router(Pliwing::new(mailer, Some(inbox_fixture())));
    let list = rpc(&app, "tools/list", json!({})).await;
    let tools = list["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    for name in ["list_emails", "read_email"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
}

// Assert the exact IMAP vocabulary and serve a synthetic multipart-free message.
async fn fake_inbox(query: Query) -> Result<Value> {
    let (client, server) = tokio::io::duplex(8192);
    let task = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server);
        writer.write_all(b"* OK test server\r\n").await.unwrap();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let (tag, command) = line.split_once(' ').unwrap();
            let response = match command {
                cmd if cmd.starts_with("LOGIN ") => format!("{tag} OK login\r\n"),
                "EXAMINE \"INBOX\"" | "EXAMINE INBOX" => format!(
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 25] valid\r\n{tag} OK [READ-ONLY] ready\r\n"
                ),
                "FETCH 1:1 (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER]<0.65536>)"
                | "UID FETCH 7 (UID FLAGS RFC822.SIZE BODY.PEEK[]<0.8388608>)" => {
                    let head = "From: Ada <ada@example.org>\r\nSubject: =?utf-8?Q?Caf=C3=A9?=\r\nContent-Type: text/html; charset=utf-8\r\n\r\n";
                    let full = format!("{head}<p>Hello <b>world</b></p>");
                    let (section, data) = if command.starts_with("UID") {
                        ("", full.as_str())
                    } else {
                        ("HEADER", head)
                    };
                    format!(
                        "* 1 FETCH (UID 7 FLAGS () RFC822.SIZE {} BODY[{section}]<0> {{{}}}\r\n{data})\r\n{tag} OK done\r\n",
                        full.len(),
                        data.len()
                    )
                }
                "LOGOUT" => format!("* BYE done\r\n{tag} OK logout\r\n"),
                _ => panic!("Unexpected IMAP command {command}"),
            };
            writer.write_all(response.as_bytes()).await.unwrap();
            if command == "LOGOUT" {
                break;
            }
        }
    });
    let result = timeout(Duration::from_secs(3), inbox_fixture().run(client, query)).await?;
    task.await?;
    result
}

#[tokio::test]
async fn examine_and_peek_only() {
    let list = fake_inbox(Query::List(Page {
        limit: None,
        offset: None,
    }))
    .await
    .unwrap();
    let first = &list["messages"][0];
    assert_eq!(first["subject"], "Café");
    assert_eq!(first["from"], "ada@example.org");
    assert_eq!(first["unread"], true);
    assert!(first.get("body").is_none());
    assert_eq!(first["uid_validity"], 25);
    let msg = fake_inbox(Query::Read(Reference {
        uid: 7,
        uid_validity: 25,
    }))
    .await
    .unwrap();
    assert!(
        msg["body"].as_str().unwrap().contains("Hello world"),
        "{msg}"
    );
    assert_eq!(msg["truncated"], false);
}

#[tokio::test]
async fn stale_uids_are_rejected() {
    let error = fake_inbox(Query::Read(Reference {
        uid: 7,
        uid_validity: 24,
    }))
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "Invalid message reference");
}
