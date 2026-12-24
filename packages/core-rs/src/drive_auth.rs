//! Google Drive accounts: the sign-in page's address, tokens, and the list of signed-in accounts.
//! The app opens the page, takes the answer on its loopback address and saves the result; nothing is
//! kept here, and no token or code is ever written anywhere from here.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use bytes::Bytes;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Map, Value};
use std::time::Duration;
use tokio::time::timeout;

use crate::drive::{ask, base, enc, need, send, text};

/// What belongs to one account, in the settings of the active one and in the list.
const OF_ACCOUNT: [&str; 8] = ["accessToken", "refreshToken", "expiresAt", "fullAccess", "keyId", "keySecret", "quotaUsageBytes", "quotaLimitBytes"];

/// Everything on the Drive. Google shows a warning and counts the people who allow it until it has verified the app.
const FULL: &str = "https://www.googleapis.com/auth/drive";
/// Only the files MeshDrop put there: no warning and no limit.
const OWN_FILES: &str = "https://www.googleapis.com/auth/drive.file";

/// Google's token server, or the test server on this computer.
fn oauth(path: &str) -> String {
    let b = base().lock().unwrap();
    if b.starts_with("https:") {
        format!("https://oauth2.googleapis.com/{path}")
    } else {
        format!("{b}/{path}")
    }
}

fn form(fields: &[(&str, &str)]) -> Bytes {
    fields.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&").into()
}

async fn post(path: &str, body: Bytes) -> Result<(u16, Value)> {
    timeout(Duration::from_secs(30), async {
        let mut r = send("POST", &oauth(path), &[("content-type", "application/x-www-form-urlencoded")], body).await?;
        let t = r.text().await?;
        Ok((r.status, serde_json::from_slice(&t).unwrap_or(Value::Null)))
    })
    .await
    .map_err(|_| anyhow!("network: Google did not answer"))?
}

fn random(bytes: usize) -> Result<String> {
    let mut b = vec![0u8; bytes];
    SystemRandom::new().fill(&mut b).map_err(|_| anyhow!("no randomness"))?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

/// `{clientId, redirectUri, prompt, full, email}`: `{url, verifier, state}`. `full` asks for the whole Drive, `email` picks
/// the account. The answer must bring `state` back, and
/// the code in it is worth nothing without `verifier` (PKCE).
fn page(a: &Value) -> Result<Value> {
    let client = need(a, "clientId")?.trim();
    if client.is_empty() {
        bail!("Google OAuth Client ID is not configured.");
    }
    let (verifier, state) = (random(32)?, random(16)?);
    let challenge = URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()));
    let mut fields = vec![
        ("client_id", client),
        ("redirect_uri", need(a, "redirectUri")?),
        ("response_type", "code"),
        ("scope", if a["full"] == true { FULL } else { OWN_FILES }),
        ("access_type", "offline"),
        ("prompt", text(a, "prompt").unwrap_or("consent")),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ];
    if let Some(email) = text(a, "email") {
        fields.push(("login_hint", email));
    }
    let query = form(&fields);
    let url = format!("https://accounts.google.com/o/oauth2/v2/auth?{}", std::str::from_utf8(&query)?);
    Ok(json!({ "url": url, "verifier": verifier, "state": state }))
}

/// `{clientId, clientSecret, code, verifier, redirectUri}` after a sign-in, or `{clientId, clientSecret,
/// refreshToken}` for a new access token: `{accessToken, refreshToken, expiresIn, fullAccess}`; `fullAccess` is what the
/// person allowed, null when Google does not say.
async fn token(a: &Value) -> Result<Value> {
    let secret = text(a, "clientSecret").unwrap_or("").trim();
    let mut f = vec![("client_id", need(a, "clientId")?.trim())];
    if !secret.is_empty() {
        f.push(("client_secret", secret));
    }
    let what = if let Some(refresh) = text(a, "refreshToken") {
        f.extend([("grant_type", "refresh_token"), ("refresh_token", refresh)]);
        "Failed to refresh Google token"
    } else {
        f.extend([("grant_type", "authorization_code"), ("code", need(a, "code")?), ("code_verifier", need(a, "verifier")?), ("redirect_uri", need(a, "redirectUri")?)]);
        "Token exchange failed"
    };
    let (status, t) = post("token", form(&f)).await?;
    match t["access_token"].as_str().filter(|s| (200..300).contains(&status) && !s.is_empty()) {
        Some(access) => Ok(json!({ "accessToken": access, "refreshToken": t["refresh_token"], "expiresIn": t["expires_in"].as_u64().unwrap_or(3500), "fullAccess": t["scope"].as_str().map(|s| s.split(' ').any(|s| s == FULL)) })),
        None => match t["error_description"].as_str().filter(|d| !d.is_empty()) {
            Some(d) => bail!("{d}"),
            None => bail!("{what} ({status})"),
        },
    }
}

/// `{token}`: whose Drive it is and how full: `{email, usage, limit}` (limit 0: none).
async fn about(a: &Value) -> Result<Value> {
    let url = format!("{}/drive/v3/about?fields=user(emailAddress),storageQuota", base().lock().unwrap());
    let r = ask("GET", &url, need(a, "token")?, None, "Drive about failed").await?;
    let bytes = |k: &str| r["storageQuota"][k].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Ok(json!({ "email": r["user"]["emailAddress"], "usage": bytes("usage"), "limit": bytes("limit") }))
}

type Fields = Map<String, Value>;

fn list(config: &Fields) -> Vec<Value> {
    config.get("accounts").and_then(Value::as_array).cloned().unwrap_or_default()
}

fn copy(from: &Fields, to: &mut Fields) {
    for k in OF_ACCOUNT {
        match from.get(k) {
            Some(v) => to.insert(k.into(), v.clone()),
            None => to.remove(k),
        };
    }
}

fn email(v: &Value) -> Option<&str> {
    v["email"].as_str()
}

/// Puts the active account, as it is now, in the list.
fn keep(config: &mut Fields) {
    let Some(active) = config.get("accountEmail").and_then(Value::as_str).filter(|e| !e.is_empty()).map(String::from) else { return };
    let mut entry = Fields::new();
    entry.insert("email".into(), json!(active));
    copy(config, &mut entry);
    let mut all = list(config);
    match all.iter_mut().find(|a| email(a) == Some(&active)) {
        Some(a) => *a = Value::Object(entry),
        None => all.push(Value::Object(entry)),
    }
    config.insert("accounts".into(), Value::Array(all));
}

fn activate(config: &mut Fields, account: &Value) {
    config.insert("accountEmail".into(), account["email"].clone());
    copy(account.as_object().unwrap_or(&Fields::new()), config);
}

/// `{change: keep | switch | remove | signOut, config, email?}`: `{config, revoke}`; the tokens in
/// `revoke` are to be given back to Google (`driveRevoke`).
fn account(a: &Value) -> Result<Value> {
    let mut c = a["config"].as_object().context("missing config")?.clone();
    let which = text(a, "email").unwrap_or("");
    let token = |a: &Value| text(a, "refreshToken").or_else(|| text(a, "accessToken")).map(String::from);
    let mut revoke: Vec<String> = Vec::new();
    keep(&mut c);
    let all = list(&c);
    let found = all.iter().find(|a| email(a) == Some(which));
    match need(a, "change")? {
        "keep" => {}
        "switch" => activate(&mut c, found.with_context(|| format!("Account \"{which}\" not found."))?),
        "remove" => {
            revoke.extend(found.and_then(token));
            let left: Vec<Value> = all.iter().filter(|a| email(a) != Some(which)).cloned().collect();
            if c.get("accountEmail").and_then(Value::as_str) == Some(which) {
                if let Some(next) = left.first() {
                    activate(&mut c, next);
                } else {
                    c.remove("accountEmail");
                    copy(&Fields::new(), &mut c);
                    c.insert("quotaUsageBytes".into(), json!(0));
                    c.insert("quotaLimitBytes".into(), json!(0));
                }
            }
            c.insert("accounts".into(), Value::Array(left));
        }
        "signOut" => {
            revoke.extend(all.iter().filter_map(token));
            for k in ["accountEmail", "accessToken", "refreshToken", "expiresAt", "fullAccess", "keyId", "keySecret"] {
                c.remove(k);
            }
            c.insert("accounts".into(), json!([]));
        }
        other => bail!("bad account change {other:?}"),
    }
    Ok(json!({ "config": c, "revoke": revoke }))
}

/// The methods `driveSignIn`, `driveToken`, `driveAbout`, `driveRevoke` and `driveAccount`; none of
/// these: nothing.
pub async fn call(m: &str, a: &Value) -> Option<Result<Value>> {
    Some(match m {
        "driveSignIn" => page(a),
        "driveToken" => token(a).await,
        "driveAbout" => about(a).await,
        "driveAccount" => account(a),
        "driveRevoke" => match need(a, "token") {
            Ok(t) => post("revoke", form(&[("token", t)])).await.map(|(status, _)| json!(status == 200)),
            Err(e) => Err(e),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_switch_and_leave() {
        let go = |change: &str, email: &str, c: &Value| account(&json!({ "change": change, "email": email, "config": c })).unwrap();
        let c = json!({ "clientId": "x", "accountEmail": "a", "accessToken": "a1", "refreshToken": "a2", "expiresAt": 5, "accounts": [{ "email": "b", "accessToken": "b1", "fullAccess": false, "quotaUsageBytes": 7 }] });
        let on_b = go("switch", "b", &c)["config"].clone();
        assert_eq!((&on_b["accountEmail"], &on_b["accessToken"], on_b.get("refreshToken"), &on_b["quotaUsageBytes"]), (&json!("b"), &json!("b1"), None, &json!(7)));
        assert_eq!(on_b["fullAccess"], false);
        assert_eq!(go("switch", "a", &on_b)["config"].get("fullAccess"), None, "b's limit is not a's");
        // a kept its tokens, and comes back with them
        assert_eq!(go("switch", "a", &on_b)["config"]["refreshToken"], "a2");
        assert!(account(&json!({ "change": "switch", "email": "c", "config": c })).unwrap_err().to_string().contains("\"c\" not found"));
        let left = go("remove", "b", &on_b);
        assert_eq!((&left["revoke"], &left["config"]["accountEmail"], left["config"]["accounts"].as_array().unwrap().len()), (&json!(["b1"]), &json!("a"), 1));
        let none = go("remove", "a", &left["config"]);
        assert_eq!((&none["revoke"], none["config"].get("accessToken"), &none["config"]["clientId"]), (&json!(["a2"]), None, &json!("x")));
        let out = go("signOut", "", &on_b);
        assert_eq!((&out["revoke"], &out["config"]["accounts"], out["config"].get("accountEmail")), (&json!(["b1", "a2"]), &json!([]), None));
    }

    #[test]
    fn own_keys_stay_with_their_account() {
        let go = |change: &str, email: &str, c: &Value| account(&json!({ "change": change, "email": email, "config": c })).unwrap()["config"].clone();
        let c = json!({ "ownClientId": "own", "accountEmail": "a", "refreshToken": "a2", "keyId": "own", "keySecret": "s", "accounts": [{ "email": "b", "refreshToken": "b2" }] });
        let on_b = go("switch", "b", &c);
        assert_eq!((on_b.get("keyId"), on_b.get("keySecret"), &on_b["ownClientId"]), (None, None, &json!("own")));
        let on_a = go("switch", "a", &on_b);
        assert_eq!((&on_a["keyId"], &on_a["keySecret"]), (&json!("own"), &json!("s")));
        let out = go("signOut", "", &on_a);
        assert_eq!((out.get("keyId"), out.get("keySecret"), &out["ownClientId"]), (None, None, &json!("own")));
    }

    #[test]
    fn the_sign_in_page_is_tied_to_this_sign_in() {
        let a = json!({ "clientId": " id ", "redirectUri": "http://127.0.0.1:1/oauth/callback", "prompt": "consent select_account" });
        let (one, two) = (page(&a).unwrap(), page(&a).unwrap());
        assert_ne!((&one["state"], &one["verifier"]), (&two["state"], &two["verifier"]));
        let u = url::Url::parse(one["url"].as_str().unwrap()).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        let challenge = URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, one["verifier"].as_str().unwrap().as_bytes()));
        assert_eq!((q["client_id"].as_str(), q["prompt"].as_str(), q["code_challenge"].as_str()), ("id", "consent select_account", challenge.as_str()));
        // without a word only MeshDrop's own files, and the whole Drive when asked for, for the account it is about
        assert_eq!((q["scope"].as_str(), q.get("login_hint")), (OWN_FILES, None));
        let all = page(&json!({ "clientId": "id", "redirectUri": "http://127.0.0.1:1/", "full": true, "email": "a+b@x.org" })).unwrap();
        let more: std::collections::HashMap<_, _> = url::Url::parse(all["url"].as_str().unwrap()).unwrap().query_pairs().into_owned().collect();
        assert_eq!((more["scope"].as_str(), more["login_hint"].as_str()), (FULL, "a+b@x.org"));
        assert_eq!((q["state"].as_str(), q["redirect_uri"].as_str()), (one["state"].as_str().unwrap(), "http://127.0.0.1:1/oauth/callback"));
        assert!(page(&json!({ "clientId": " ", "redirectUri": "x" })).is_err());
    }
}
