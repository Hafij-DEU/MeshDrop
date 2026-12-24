//! Full Drive access: the person asks, the developer accepts or declines on the page of apps/user-counter.
//! The answer to an accepted device brings the keys of the Google project for full access. Signing in
//! and every file stay between this device and Google; no Google token goes to that server.

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::timeout;

use crate::counter::SERVER;
use crate::drive::{need, send, text};

fn server(a: &Value) -> Result<&str> {
    match text(a, "server") {
        Some(s) if s.starts_with("http://127.0.0.1:") => Ok(s), // the tests
        Some(_) => bail!("bad server address"),
        None => Ok(SERVER),
    }
}

async fn ask(method: &str, url: &str, headers: &[(&str, &str)], body: String) -> Result<(u16, Value)> {
    timeout(Duration::from_secs(20), async {
        let mut r = send(method, url, headers, Bytes::from(body)).await?;
        let t = r.text().await?;
        Ok((r.status, serde_json::from_slice(&t).unwrap_or(Value::Null)))
    })
    .await
    .context("network: the server for access requests does not answer")?
}

/// `{email, note?}`: `{token}`, the secret this device asks for the answer with.
pub(crate) async fn request(a: &Value) -> Result<Value> {
    let body = json!({ "email": need(a, "email")?.trim(), "note": text(a, "note").unwrap_or("").trim() }).to_string();
    let (status, r) = ask("POST", &format!("{}/v1/drive/request", server(a)?), &[("content-type", "application/json")], body).await?;
    match (status, r["token"].as_str()) {
        (201, Some(token)) => Ok(json!({ "token": token })),
        (400, _) => bail!("Type the email address of your Google account."),
        (429, _) => bail!("Too many requests are waiting. Try again tomorrow."),
        _ => bail!("The request could not be sent ({status}). Try again later."),
    }
}

/// `{token}`: `{state: waiting | accepted | declined | unknown, clientId?, clientSecret?}`.
pub(crate) async fn state(a: &Value) -> Result<Value> {
    let auth = format!("Bearer {}", need(a, "token")?);
    let (status, r) = ask("GET", &format!("{}/v1/drive/status", server(a)?), &[("authorization", &auth)], String::new()).await?;
    if status != 200 || !r["state"].is_string() {
        bail!("The answer could not be loaded ({status}). Try again later.");
    }
    Ok(r)
}
