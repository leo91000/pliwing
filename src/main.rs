mod config;
mod mail;
mod web;

use anyhow::{Result, bail, ensure};
use lettre::AsyncTransport;
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use serde_json::json;
use std::{
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::timeout;

use config::Mailer;
use mail::Email;

struct State {
    mailer: Mailer,
    submissions: Mutex<Vec<Instant>>,
}

#[derive(Clone)]
struct Pliwing(Arc<State>);

impl Pliwing {
    fn new(mailer: Mailer) -> Self {
        Self(Arc::new(State {
            mailer,
            submissions: Mutex::default(),
        }))
    }

    fn reserve_submission(&self) -> bool {
        let mut recent = self
            .0
            .submissions
            .lock()
            .expect("submission counter poisoned");
        recent.retain(|t| t.elapsed() < Duration::from_secs(60));
        if recent.len() >= 60 {
            return false;
        }
        recent.push(Instant::now());
        true
    }
}

#[tool_router]
impl Pliwing {
    /// Compose an email from the configured sender. Defaults to a local preview.
    /// Only set confirm_send=true after explicit user authorization. This submits immediately.
    /// Never retry automatically when submission is uncertain.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = false,
        open_world_hint = true
    ))]
    async fn send_email(
        &self,
        Parameters(input): Parameters<Email>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let submit = input.confirm_send;
        let mailer = &self.0.mailer;
        let prepared = match input.compose(&mailer.from, &mailer.allowed) {
            Ok(msg) => msg,
            Err(error) => {
                return Ok(CallToolResult::structured_error(
                    json!({"status":"invalid","reason":error.to_string()}),
                ));
            }
        };
        let mut output = prepared.summary;
        if !submit {
            return Ok(CallToolResult::structured(output));
        }
        if !self.reserve_submission() {
            return Ok(CallToolResult::structured_error(
                json!({"status":"rate_limited","submitted":false}),
            ));
        }

        let sent = timeout(Duration::from_secs(35), mailer.smtp.send(prepared.message)).await;
        if !matches!(sent, Ok(Ok(_))) {
            return Ok(CallToolResult::structured_error(
                json!({"status":"unconfirmed","message_id":output["message_id"],
                "reason":"Check delivery before retrying. SMTP submission could not be confirmed."}),
            ));
        }
        output["status"] = json!("submitted");
        Ok(CallToolResult::structured(output))
    }
}

#[tool_handler]
impl ServerHandler for Pliwing {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Preview first. Obtain explicit authorization before sending. No inbox access.",
            )
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    match env::args().nth(1).as_deref() {
        Some("healthcheck") => web::healthcheck().await?,
        Some("verify") => {
            let client = config::load()?;
            ensure!(
                matches!(
                    timeout(Duration::from_secs(25), client.smtp.test_connection()).await,
                    Ok(Ok(true))
                ),
                "SMTP connection or authentication failed"
            );
            println!("SMTP connection and authentication OK. No message submitted.");
        }
        Some("http") => web::serve(Pliwing::new(config::load()?)).await?,
        Some("stdio") | None => {
            Pliwing::new(config::load()?)
                .serve(rmcp::transport::stdio())
                .await?
                .waiting()
                .await?;
        }
        Some("--version") => println!("pliwing {}", env!("CARGO_PKG_VERSION")),
        Some("--help" | "-h") => {
            println!("pliwing [stdio | http | verify | healthcheck | --version]")
        }
        _ => bail!("Unknown command. Run pliwing --help"),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
