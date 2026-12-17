//! HTTP Basic auth against one argon2 hash from the config.

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

/// The authenticated user, put into request extensions for handlers (restore log "who").
#[derive(Clone, Debug)]
pub struct AuthUser(pub String);

pub struct Auth {
    username: String,
    password_hash: String,
    /// Authorization header values already verified. argon2 is deliberately slow,
    /// and the browser resends the header on every request.
    verified: Mutex<HashSet<String>>,
}

impl Auth {
    pub fn new(username: String, password_hash: String) -> anyhow::Result<Self> {
        PasswordHash::new(&password_hash)
            .map_err(|e| anyhow::anyhow!("password_hash in config is not a valid PHC string: {e}"))?;
        Ok(Self { username, password_hash, verified: Mutex::new(HashSet::new()) })
    }

    /// Checks a raw `Authorization` header value. Blocking (argon2) on a cache miss.
    pub fn check(&self, header_value: &str) -> bool {
        if self.verified.lock().unwrap().contains(header_value) {
            return true;
        }
        let Some((user, pass)) = parse_basic(header_value) else { return false };
        if user != self.username {
            return false;
        }
        let Ok(hash) = PasswordHash::new(&self.password_hash) else { return false };
        if Argon2::default().verify_password(pass.as_bytes(), &hash).is_err() {
            return false;
        }
        let mut v = self.verified.lock().unwrap();
        if v.len() > 32 {
            v.clear();
        }
        v.insert(header_value.to_owned());
        true
    }
}

fn parse_basic(value: &str) -> Option<(String, String)> {
    let encoded = value.strip_prefix("Basic ").or_else(|| value.strip_prefix("basic "))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (u, p) = text.split_once(':')?;
    Some((u.to_owned(), p.to_owned()))
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hashing failed: {e}"))
}

pub async fn require_auth(
    State(auth): State<Arc<Auth>>,
    mut req: Request,
    next: Next,
) -> Response {
    let header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if let Some(h) = header {
        let a = auth.clone();
        let ok = tokio::task::spawn_blocking(move || a.check(&h)).await.unwrap_or(false);
        if ok {
            req.extensions_mut().insert(AuthUser(auth.username.clone()));
            return next.run(req).await;
        }
    }
    let mut resp = (StatusCode::UNAUTHORIZED, "Authentication required").into_response();
    resp.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Anamnesis\", charset=\"UTF-8\""),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basic(u: &str, p: &str) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")))
    }

    #[test]
    fn accepts_right_and_rejects_wrong() {
        let auth = Auth::new("pat".into(), hash_password("s3cret:with:colons").unwrap()).unwrap();
        assert!(auth.check(&basic("pat", "s3cret:with:colons")));
        assert!(auth.check(&basic("pat", "s3cret:with:colons"))); // cached path
        assert!(!auth.check(&basic("pat", "wrong")));
        assert!(!auth.check(&basic("other", "s3cret:with:colons")));
        assert!(!auth.check("Bearer xyz"));
        assert!(!auth.check("Basic !!!notbase64"));
    }

    #[test]
    fn bad_hash_rejected_at_startup() {
        assert!(Auth::new("pat".into(), "not-a-hash".into()).is_err());
    }
}
