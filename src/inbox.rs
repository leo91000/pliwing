use std::{fmt::Debug, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use async_imap::{
    Client,
    types::{Fetch, Flag},
};
use futures_util::TryStreamExt;
use mail_parser::MessageParser;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

pub struct Inbox {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Page {
    /// Number of recent messages to return, 1 to 25. Default 10.
    pub limit: Option<u32>,
    /// Number of newest messages to skip. Default 0.
    pub offset: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    /// Message UID returned by list_emails.
    pub uid: u32,
    /// Mailbox generation returned by list_emails.
    pub uid_validity: u32,
}

pub enum Query {
    List(Page),
    Read(Reference),
    Verify,
}

impl Inbox {
    pub async fn query(&self, query: Query) -> Result<Value> {
        timeout(Duration::from_secs(25), async {
            let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let tls = ClientConfig::builder_with_provider(
                tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
            )
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let name = ServerName::try_from(self.host.clone())?;
            let tcp = TcpStream::connect((self.host.as_str(), self.port)).await?;
            let stream = TlsConnector::from(Arc::new(tls)).connect(name, tcp).await?;
            self.run(stream, query).await
        })
        .await?
    }

    pub(crate) async fn run<S>(&self, stream: S, query: Query) -> Result<Value>
    where
        S: AsyncRead + AsyncWrite + Debug + Unpin + Send,
    {
        let mut client = Client::new(stream);
        client.read_response().await?.context("Missing greeting")?;
        let mut session = client
            .login(&self.user, &self.password)
            .await
            .map_err(|_| anyhow::anyhow!("IMAP authentication failed"))?;
        let mailbox = session.examine("INBOX").await?;
        let validity = mailbox.uid_validity.context("Missing UIDVALIDITY")?;
        let result = match query {
            Query::Verify => json!({"status":"ok"}),
            Query::List(page) => {
                let limit = page.limit.unwrap_or(10);
                ensure!((1..=25).contains(&limit), "Invalid page size");
                let offset = page.offset.unwrap_or_default();
                let end = mailbox.exists.saturating_sub(offset);
                let mut messages = vec![];
                if end > 0 {
                    let start = end.saturating_sub(limit) + 1;
                    let range = format!("{start}:{end}");
                    let mut rows = session
                        .fetch(range, "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER]<0.65536>)")
                        .await?;
                    while let Some(row) = rows.try_next().await? {
                        // A server can interleave unsolicited flag updates with FETCH data.
                        if let Some(raw) = row.header()
                            && row.uid.is_some()
                        {
                            messages.push(describe(&row, raw, validity, false)?);
                        }
                    }
                    messages.sort_by_key(|item| std::cmp::Reverse(item["uid"].as_u64()));
                }
                json!({"messages":messages,"total":mailbox.exists,"next_offset":(end>limit).then(||offset+limit)})
            }
            Query::Read(reference) => {
                ensure!(
                    reference.uid_validity == validity && reference.uid > 0,
                    "Invalid message reference"
                );
                let mut rows = session
                    .uid_fetch(
                        reference.uid.to_string(),
                        "(UID FLAGS RFC822.SIZE BODY.PEEK[]<0.8388608>)",
                    )
                    .await?;
                let mut message = None;
                while let Some(row) = rows.try_next().await? {
                    if row.uid == Some(reference.uid)
                        && let Some(raw) = row.body()
                    {
                        message = Some(describe(&row, raw, validity, true)?);
                    }
                }
                message.context("Message no longer available")?
            }
        };
        let _ = session.logout().await;
        Ok(result)
    }
}

fn describe(row: &Fetch, raw: &[u8], validity: u32, read: bool) -> Result<Value> {
    let parser = MessageParser::default();
    let msg = if read {
        parser.parse(raw)
    } else {
        parser.parse_headers(raw)
    }
    .context("Cannot parse email")?;
    let sender = msg.from().and_then(|list| list.first());
    let mut result = json!({
        "uid":row.uid,"uid_validity":validity,"size":row.size,
        "unread":!row.flags().any(|flag|flag==Flag::Seen),
        "from":sender.as_ref().and_then(|s|s.address()),
        "name":sender.as_ref().and_then(|s|s.name()),
        "subject":msg.subject().map(|s|s.chars().take(512).collect::<String>()),
        "date":msg.date().map(|d|d.to_rfc3339())
    });
    if read {
        let text = msg.body_text(0).unwrap_or_default();
        let body: String = text.chars().take(64000).collect();
        result["truncated"] =
            json!(text.len() > body.len() || row.size.is_some_and(|s| s as usize > raw.len()));
        result["body"] = json!(body);
    }
    Ok(result)
}
