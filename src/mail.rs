use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use lettre::{
    Address, Message,
    message::{
        Attachment, Body, Mailbox, MultiPart,
        header::{ContentTransferEncoding, ContentType},
    },
};
use pulldown_cmark::{Event, Parser, Tag, TagEnd, html};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Email {
    /// Comma-separated bare email addresses.
    to: String,
    /// Comma-separated copy recipients.
    cc: Option<String>,
    /// Comma-separated blind copy recipients.
    bcc: Option<String>,
    subject: String,
    /// Plain text or Markdown. Raw HTML is escaped.
    body: String,
    /// Up to 10 files, 5 MiB combined after decoding.
    #[serde(default)]
    attachments: Vec<File>,
    /// False or omitted composes locally. Only use true with explicit user authorization.
    #[serde(default)]
    pub confirm_send: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct File {
    filename: String,
    content_base64: String,
    content_type: Option<String>,
}

pub struct Prepared {
    pub message: Message,
    pub summary: Value,
}

fn render(body: &str) -> String {
    let events = Parser::new(body).filter_map(|event| match event {
        Event::Html(t) | Event::InlineHtml(t) => Some(Event::Text(t)),
        Event::Start(Tag::Image { .. }) | Event::End(TagEnd::Image) => None,
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let allowed = ["https://", "http://", "mailto:"]
                .iter()
                .any(|p| dest_url.starts_with(p));
            Some(Event::Start(Tag::Link {
                link_type,
                title,
                id,
                dest_url: if allowed { dest_url } else { "#".into() },
            }))
        }
        other => Some(other),
    });
    let mut output = String::new();
    html::push_html(&mut output, events);
    output
}

fn valid_header(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 998 && !value.chars().any(char::is_control)
}

impl Email {
    pub fn compose(self, from: &Mailbox, allowed: &[Address]) -> Result<Prepared> {
        ensure!(valid_header(&self.subject), "Invalid subject");
        ensure!(
            !self.body.trim().is_empty() && self.body.len() <= 256 * 1024,
            "Expected 1 byte to 256 KiB of text"
        );
        ensure!(self.attachments.len() <= 10, "Too many attachments");
        let id = format!("<{}@{}>", Uuid::new_v4(), from.email.domain());
        let mut builder = Message::builder()
            .from(from.clone())
            .subject(&self.subject)
            .message_id(Some(id.clone()));
        let mut count = 0;
        for (field, list) in [
            ("to", Some(&self.to)),
            ("cc", self.cc.as_ref()),
            ("bcc", self.bcc.as_ref()),
        ] {
            let Some(list) = list else { continue };
            ensure!(valid_header(list), "Invalid recipient header");
            for raw in list.split(',') {
                count += 1;
                ensure!(count <= 50, "Maximum 50 recipients");
                let address: Address = raw
                    .trim()
                    .parse()
                    .context("Expected a bare email address")?;
                ensure!(
                    allowed.is_empty() || allowed.contains(&address),
                    "Recipient outside allowlist"
                );
                let mailbox = Mailbox::new(None, address);
                builder = match field {
                    "to" => builder.to(mailbox),
                    "cc" => builder.cc(mailbox),
                    _ => builder.bcc(mailbox),
                };
            }
        }

        let alternative = MultiPart::alternative_plain_html(self.body.clone(), render(&self.body));
        let mut parts = MultiPart::mixed().multipart(alternative);
        let mut files = Vec::new();
        let mut total = 0;
        for file in self.attachments {
            ensure!(
                valid_header(&file.filename)
                    && !file.filename.contains(['/', '\\'])
                    && file.filename.len() <= 255,
                "Invalid filename"
            );
            let kind = file
                .content_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            ensure!(valid_header(kind), "Invalid content type");
            let mime = ContentType::parse(kind).context("Invalid MIME type")?;
            let data = STANDARD
                .decode(file.content_base64)
                .context("Invalid base64 attachment")?;
            total += data.len();
            ensure!(total <= 5 * 1024 * 1024, "Attachments exceed 5 MiB");
            files.push(file.filename.clone());
            let encoded = Body::new_with_encoding(data, ContentTransferEncoding::Base64)
                .map_err(|_| anyhow::anyhow!("Attachment encoding failed"))?;
            parts = parts.singlepart(Attachment::new(file.filename).body(encoded, mime));
        }
        let message = builder
            .multipart(parts)
            .context("Could not build MIME message")?;
        let mut summary = json!({"from":from.email.to_string(), "message_id":id, "to":self.to,
            "cc":self.cc, "bcc":self.bcc, "subject":self.subject, "attachments":files});
        if !self.confirm_send {
            summary["status"] = json!("preview");
            summary["body"] = json!(self.body);
        }
        Ok(Prepared { message, summary })
    }
}
