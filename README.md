# Pliwing

[![CI](https://github.com/leo91000/pliwing/actions/workflows/ci.yml/badge.svg)](https://github.com/leo91000/pliwing/actions/workflows/ci.yml)

An SMTP-only [MCP](https://modelcontextprotocol.io) server written in Rust.
One tool, one configured sender. Run it locally over stdio or host it on a private
network with stateless Streamable HTTP. No IMAP connection or mailbox storage.

## Preview a message

Call `send_email` with these arguments to build a MIME message locally.

```json
{
  "to": "ada@example.org",
  "subject": "Thursday's demo",
  "body": "Hi Ada,\n\nThe demo starts at **14:00 UTC**.",
  "attachments": [
    {"filename": "hello.txt", "content_base64": "SGVsbG8=", "content_type": "text/plain"}
  ]
}
```

The result contains `status: "preview"`, the sender, recipients, subject, body,
attachment names and a message ID. Previews never contact the relay.
After approval, repeat the call with `"confirm_send": true` to submit a new message.
Each call generates a fresh ID. The server does not store or bind previews to later sends.

**The flag is controlled by the caller.** Require human approval in your MCP client
when appropriate. Anyone with the bearer token can submit mail. To narrow delivery,
set `SMTP_ALLOWED_RECIPIENTS` to an exact comma-separated list. It covers To, CC and BCC.

| Result | Meaning |
| --- | --- |
| `submitted` | SMTP accepted the message. Final delivery can still fail. |
| `unconfirmed` | The submission failed or timed out. Check the relay before retrying. |
| `invalid` or `rate_limited` | No message was sent. Check the arguments or wait. |

Use bare email addresses separated by commas in `to`, `cc` and `bcc`. Pliwing sends
both plain text and rendered Markdown. Raw HTML is escaped and embedded Markdown
images are omitted from the HTML part. No copy is written to a Sent folder.

## Local setup

Build with the pinned Rust toolchain using `cargo build --release --locked`.
Set these variables in the process environment or through your secret manager.

```sh
export SMTP_HOST=smtp.example.org
export SMTP_FROM=sender@example.org
export SMTP_USER=sender@example.org
export SMTP_PASSWORD_FILE=/path/to/smtp-password
./target/release/pliwing verify
```

The `verify` command opens an authenticated TLS connection and performs a connection
check without submitting mail. Set your MCP client's command to the absolute path
of the binary and pass the same variables. Stdio is the binary default.

| Setting | Default or requirement |
| --- | --- |
| `SMTP_TLS` | `implicit` (465) or mandatory `starttls` (587) |
| `SMTP_PORT` | Optional override for the selected TLS mode |
| `SMTP_PASSWORD_FILE` | Password file, or supply `SMTP_PASSWORD` directly |
| `SMTP_ALLOWED_RECIPIENTS` | Optional. Omit for unrestricted recipients |
| `MCP_BIND` | HTTP only, defaults to `127.0.0.1:8080` |
| `MCP_ALLOWED_HOSTS` | Extra comma-separated HTTP hostnames beyond loopback |
| `MCP_TOKEN_SHA256_FILE` | Required for HTTP, or set `MCP_TOKEN_SHA256` to the hex digest |

## Run with Docker

The [CI workflow](https://github.com/leo91000/pliwing/actions/workflows/ci.yml)
builds a non-root Linux amd64 image from scratch. Each successful main build
publishes `ghcr.io/leo91000/pliwing:sha-<full commit>` and `latest`.
The included Compose example builds from source and binds only to localhost.

1. Export `SMTP_HOST`, `SMTP_FROM`, `SMTP_USER` and optionally `SMTP_TLS`.
2. Create a private `secrets/` directory and put the SMTP password in
   `secrets/smtp_password`. Generate a random 32-byte token, for example with
   `openssl rand -hex 32`, and save the token in your client secret manager.
3. Put the SHA-256 hex digest of the token, without a trailing newline in the
   hash input, in `secrets/token_sha256`. Both files must be readable by
   container UID 65532. Keep the parent directory private.
4. Run `docker compose up -d --build` and `docker compose exec pliwing /pliwing verify`.
5. Connect to `http://127.0.0.1:8080/mcp` with `Authorization: Bearer <token>`.

The image starts in HTTP mode. Use `GET /healthz` for liveness. Keep the HTTP
listener private and terminate HTTPS at a trusted proxy for remote access.
Add the hostname used by the client to `MCP_ALLOWED_HOSTS`. Browser origins are
rejected. The HTTP transport is designed for server-side clients.

## Limits and checks

- 50 recipients per message, 256 KiB of body text and 10 base64 attachments
  totaling up to 5 MiB decoded. HTTP requests are capped at 8 MiB.
- 60 submission attempts per rolling minute per process. No automatic retries.
- Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
  and `cargo test --locked`. Tests use a local SMTP sink and synthetic addresses.
