use std::{env, fs, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use lettre::{
    Address, AsyncSmtpTransport, Tokio1Executor, message::Mailbox,
    transport::smtp::authentication::Credentials,
};

pub type Smtp = AsyncSmtpTransport<Tokio1Executor>;

pub struct Mailer {
    pub smtp: Smtp,
    pub from: Mailbox,
    pub allowed: Vec<Address>,
}

fn required(key: &str) -> Result<String> {
    let v = env::var(key).with_context(|| format!("Missing {key}"))?;
    ensure!(!v.trim().is_empty(), "{key} is empty");
    Ok(v)
}

fn secret(key: &str) -> Result<String> {
    let file = format!("{key}_FILE");
    let Some(path) = env::var_os(&file) else {
        return required(key);
    };
    ensure!(
        env::var_os(key).is_none(),
        "Provide only one of {key} and {file}"
    );
    let content = fs::read_to_string(path).with_context(|| format!("Cannot read {file}"))?;
    let value = content.trim_end_matches(['\r', '\n']);
    ensure!(!value.is_empty(), "{file} is empty");
    Ok(value.to_owned())
}

pub fn token_digest() -> Result<[u8; 32]> {
    let hex = secret("MCP_TOKEN_SHA256")?;
    ensure!(
        hex.is_ascii() && hex.len() == 64,
        "Expected SHA-256 token digest in hex"
    );
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).context("Invalid SHA-256 digest")?;
    }
    Ok(digest)
}

pub fn load() -> Result<Mailer> {
    let host = required("SMTP_HOST")?;
    let from = required("SMTP_FROM")?
        .parse()
        .context("Invalid SMTP_FROM")?;
    let credentials = Credentials::new(required("SMTP_USER")?, secret("SMTP_PASSWORD")?);
    let mut builder = match env::var("SMTP_TLS").as_deref() {
        Ok("implicit") | Err(env::VarError::NotPresent) => Smtp::relay(&host)?,
        Ok("starttls") => Smtp::starttls_relay(&host)?,
        _ => bail!("SMTP_TLS must be implicit or starttls"),
    };
    if env::var_os("SMTP_PORT").is_some() {
        builder = builder.port(required("SMTP_PORT")?.parse()?);
    }
    let allowed = if env::var_os("SMTP_ALLOWED_RECIPIENTS").is_some() {
        required("SMTP_ALLOWED_RECIPIENTS")?
            .split(',')
            .map(|s| s.trim().parse())
            .collect::<Result<Vec<Address>, _>>()
            .context("Invalid recipient allowlist")?
    } else {
        Vec::new()
    };
    let smtp = builder
        .credentials(credentials)
        .timeout(Some(Duration::from_secs(15)))
        .build();
    Ok(Mailer {
        smtp,
        from,
        allowed,
    })
}

pub fn inbox() -> Result<Option<crate::inbox::Inbox>> {
    if env::var_os("IMAP_HOST").is_none() {
        return Ok(None);
    }
    Ok(Some(crate::inbox::Inbox {
        host: required("IMAP_HOST")?,
        port: env::var("IMAP_PORT")
            .unwrap_or_else(|_| "993".into())
            .parse()?,
        user: required("IMAP_USER")?,
        password: secret("IMAP_PASSWORD")?,
    }))
}
