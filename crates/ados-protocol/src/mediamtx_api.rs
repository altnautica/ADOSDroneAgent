//! The credential on mediamtx's control API, and the one client that sends it.
//!
//! The control API can add paths whose hooks run shell commands, so reaching it
//! must take more than a loopback connection: a web page open in a browser on
//! the same machine has one of those. The process that starts mediamtx mints a
//! random password for that start, renders it into `mediamtx.yml` and publishes
//! it at [`key_path`], both readable by the service account alone. Every reader
//! loads the key per request, so a restarted mediamtx needs no coordination.

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::Value;

/// The only mediamtx user allowed the `api`, `metrics` and `pprof` actions.
pub const API_USER: &str = "ados";

/// File name of the published key under the run directory.
pub const API_KEY_FILE: &str = "mediamtx-api.key";

/// Random bytes in a key.
const KEY_BYTES: usize = 32;

/// Where the running mediamtx's key is published.
pub fn key_path() -> PathBuf {
    crate::paths::run_dir().join(API_KEY_FILE)
}

/// The control-API password of one mediamtx start.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// A key holding `secret` as given.
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// A fresh random key.
    pub fn generate() -> std::io::Result<Self> {
        let mut raw = [0u8; KEY_BYTES];
        getrandom::fill(&mut raw).map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(Self(hex::encode(raw)))
    }

    /// The published key, `None` when the file is absent, unreadable or empty.
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let secret = text.trim();
        (!secret.is_empty()).then(|| Self::new(secret))
    }

    /// Publish the key at `path`, readable by its owner alone.
    pub fn store(&self, path: &Path) -> std::io::Result<()> {
        crate::sidecar::write_atomic(path, self.0.as_bytes(), 0o600)
    }

    /// The password itself, for the rendered `mediamtx.yml`.
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// The `Authorization` header value for [`API_USER`] with this key.
    pub fn authorization(&self) -> String {
        format!(
            "Basic {}",
            STANDARD.encode(format!("{API_USER}:{}", self.0))
        )
    }
}

/// Never prints the password.
impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

/// `GET path` on the control API at `127.0.0.1:<port>` with `key`. `None` when
/// the API is unreachable, answers anything but 200, or sends no JSON.
pub async fn get_json(port: u16, path: &str, key: &ApiKey) -> Option<Value> {
    let authorization = key.authorization();
    match crate::loopback_http::get_status(port, path, Some(&authorization)).await? {
        (200, body) => serde_json::from_slice(&body).ok(),
        _ => None,
    }
}

/// `POST path` on the control API at `127.0.0.1:<port>` with `key`. Whether it
/// answered 200.
pub async fn post(port: u16, path: &str, key: &ApiKey) -> bool {
    let authorization = key.authorization();
    matches!(
        crate::loopback_http::post_status(port, path, Some(&authorization)).await,
        Some((200, _))
    )
}

/// Why the control API did not make a change. It names no more than the status:
/// the reply's own text can quote what was sent, and a path's source holds a
/// password.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChangeError {
    #[error("the media server's control API did not answer")]
    NoAnswer,
    #[error("the media server's control API answered {0}")]
    Refused(u16),
}

/// `POST body` to `path` on the control API at `127.0.0.1:<port>` with `key`.
pub async fn post_json(
    port: u16,
    path: &str,
    key: &ApiKey,
    body: &Value,
) -> Result<(), ChangeError> {
    change(port, "POST", path, key, Some(body)).await
}

/// [`post_json`] for a PATCH.
pub async fn patch_json(
    port: u16,
    path: &str,
    key: &ApiKey,
    body: &Value,
) -> Result<(), ChangeError> {
    change(port, "PATCH", path, key, Some(body)).await
}

/// `DELETE path` on the control API at `127.0.0.1:<port>` with `key`.
pub async fn delete(port: u16, path: &str, key: &ApiKey) -> Result<(), ChangeError> {
    change(port, "DELETE", path, key, None).await
}

async fn change(
    port: u16,
    method: &str,
    path: &str,
    key: &ApiKey,
    body: Option<&Value>,
) -> Result<(), ChangeError> {
    let authorization = key.authorization();
    let body = body.map(|value| value.to_string().into_bytes());
    let answer =
        crate::loopback_http::loopback(port, method, path, Some(&authorization), body.as_deref());
    match answer.await {
        Some((200, _)) => Ok(()),
        Some((status, _)) => Err(ChangeError::Refused(status)),
        None => Err(ChangeError::NoAnswer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_stored_key_reads_back_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run").join(API_KEY_FILE);
        assert_eq!(ApiKey::load(&path), None);

        let key = ApiKey::generate().unwrap();
        key.store(&path).unwrap();
        assert_eq!(ApiKey::load(&path), Some(key));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        std::fs::write(&path, "\n").unwrap();
        assert_eq!(ApiKey::load(&path), None, "an empty file is no key");
    }

    #[test]
    fn keys_are_unpredictable_and_never_printed() {
        let (a, b) = (ApiKey::generate().unwrap(), ApiKey::generate().unwrap());
        assert_ne!(a, b);
        assert_eq!(a.secret().len(), KEY_BYTES * 2);
        assert!(!format!("{a:?}").contains(a.secret()));
    }

    /// A server that answers 200 only to the expected credential, as mediamtx
    /// does.
    #[tokio::test]
    async fn the_client_sends_basic_auth_and_a_refusal_is_none() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                // base64("ados:s3cret")
                let good = String::from_utf8_lossy(&req)
                    .contains("\r\nAuthorization: Basic YWRvczpzM2NyZXQ=\r\n");
                let reply: &[u8] = if good {
                    b"HTTP/1.1 200 OK\r\n\r\n{\"items\":[]}"
                } else {
                    b"HTTP/1.1 401 Unauthorized\r\n\r\n{\"status\":\"error\"}"
                };
                let _ = sock.write_all(reply).await;
            }
        });

        let good = get_json(port, "/v3/paths/list", &ApiKey::new("s3cret")).await;
        assert_eq!(good, Some(serde_json::json!({"items": []})));
        let bad = get_json(port, "/v3/paths/list", &ApiKey::new("stale")).await;
        assert_eq!(bad, None);
    }
}
