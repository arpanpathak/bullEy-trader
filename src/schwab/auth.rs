use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;
use url::Url;

const AUTHORIZE_URL: &str = "https://api.schwabapi.com/v1/oauth/authorize";
const TOKEN_URL: &str = "https://api.schwabapi.com/v1/oauth/token";
const REFRESH_MARGIN_SECS: i64 = 90;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("missing environment variable {0}")]
    MissingEnv(&'static str),
    #[error("invalid redirect URL: {0}")]
    InvalidRedirectUrl(String),
    #[error("missing `code` query parameter in redirect URL")]
    MissingAuthCode,
    #[error("token request failed ({status}): {body}")]
    TokenRequestFailed { status: u16, body: String },
    #[error("no cached Schwab token at {0}; run `bullEy auth` first")]
    NoCachedToken(PathBuf),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct SchwabCredentials {
    pub app_key: String,
    pub app_secret: String,
    pub callback_url: String,
}

impl SchwabCredentials {
    /// Reads credentials from standard environment variables (no config files).
    pub fn from_env() -> Result<Self, AuthError> {
        let app_key =
            std::env::var("SCHWAB_APP_KEY").map_err(|_| AuthError::MissingEnv("SCHWAB_APP_KEY"))?;
        let app_secret = std::env::var("SCHWAB_APP_SECRET")
            .map_err(|_| AuthError::MissingEnv("SCHWAB_APP_SECRET"))?;
        let callback_url = std::env::var("SCHWAB_CALLBACK_URL")
            .unwrap_or_else(|_| "https://127.0.0.1".to_string());
        Ok(Self {
            app_key,
            app_secret,
            callback_url,
        })
    }

    pub fn authorize_url(&self) -> Result<Url, AuthError> {
        Url::parse_with_params(
            AUTHORIZE_URL,
            &[
                ("client_id", self.app_key.as_str()),
                ("redirect_uri", self.callback_url.as_str()),
            ],
        )
        .map_err(|e| AuthError::InvalidRedirectUrl(e.to_string()))
    }

    fn basic_header(&self) -> String {
        let raw = format!("{}:{}", self.app_key, self.app_secret);
        format!("Basic {}", STANDARD.encode(raw))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenBundle {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: DateTime<Utc>,
    pub refresh_expires_at: DateTime<Utc>,
}

impl TokenBundle {
    pub fn is_access_fresh(&self) -> bool {
        Utc::now() + Duration::seconds(REFRESH_MARGIN_SECS) < self.expires_at
    }
}

#[derive(Debug, Deserialize)]
struct RawTokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

/// Manages Schwab OAuth2 tokens with automatic refresh & 0600 file persistence.
pub struct SchwabAuth {
    creds: SchwabCredentials,
    http: reqwest::Client,
    token_path: PathBuf,
    cached: Mutex<Option<TokenBundle>>,
}

impl SchwabAuth {
    pub fn new(creds: SchwabCredentials, http: reqwest::Client) -> Self {
        Self {
            creds,
            http,
            token_path: default_token_path(),
            cached: Mutex::new(None),
        }
    }

    pub fn authorize_url(&self) -> Result<Url, AuthError> {
        self.creds.authorize_url()
    }

    pub fn token_path(&self) -> &PathBuf {
        &self.token_path
    }

    /// Extracts the decoded `code` query parameter from the browser redirect URL.
    pub fn extract_code(redirect_url: &str) -> Result<String, AuthError> {
        let parsed = Url::parse(redirect_url.trim())
            .map_err(|e| AuthError::InvalidRedirectUrl(e.to_string()))?;
        parsed
            .query_pairs()
            .find_map(|(k, v)| (k == "code").then(|| v.into_owned()))
            .ok_or(AuthError::MissingAuthCode)
    }

    /// Exchanges an authorization code for access + refresh tokens and persists them.
    pub async fn exchange_code(&self, code: &str) -> Result<TokenBundle, AuthError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", self.creds.callback_url.as_str()),
        ];
        let bundle = self.request_token(&form, None).await?;
        self.save_token(&bundle).await?;
        *self.cached.lock().await = Some(bundle.clone());
        Ok(bundle)
    }

    /// Returns a fresh bearer access token, refreshing automatically when near expiry.
    pub async fn access_token(&self) -> Result<String, AuthError> {
        let mut guard = self.cached.lock().await;
        let current = match guard.clone() {
            Some(tok) => tok,
            None => self.load_token().await?,
        };
        if current.is_access_fresh() {
            *guard = Some(current.clone());
            return Ok(current.access_token);
        }
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", current.refresh_token.as_str()),
        ];
        let refreshed = self
            .request_token(&form, Some(current.refresh_token.clone()))
            .await?;
        self.save_token(&refreshed).await?;
        let token = refreshed.access_token.clone();
        *guard = Some(refreshed);
        Ok(token)
    }

    async fn request_token(
        &self,
        form: &[(&str, &str)],
        fallback_refresh: Option<String>,
    ) -> Result<TokenBundle, AuthError> {
        let resp = self
            .http
            .post(TOKEN_URL)
            .header(reqwest::header::AUTHORIZATION, self.creds.basic_header())
            .form(form)
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(AuthError::TokenRequestFailed {
                status: status.as_u16(),
                body,
            });
        }
        let raw: RawTokenResponse = serde_json::from_str(&body)?;
        let now = Utc::now();
        let refresh_token = raw
            .refresh_token
            .or(fallback_refresh)
            .unwrap_or_default();
        Ok(TokenBundle {
            access_token: raw.access_token,
            refresh_token,
            expires_at: now + Duration::seconds(raw.expires_in),
            // Schwab refresh tokens expire after 7 days.
            refresh_expires_at: now + Duration::days(7),
        })
    }

    async fn load_token(&self) -> Result<TokenBundle, AuthError> {
        if !self.token_path.exists() {
            return Err(AuthError::NoCachedToken(self.token_path.clone()));
        }
        let bytes = tokio::fs::read(&self.token_path).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn save_token(&self, bundle: &TokenBundle) -> Result<(), AuthError> {
        if let Some(parent) = self.token_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let data = serde_json::to_vec_pretty(bundle)?;
        tokio::fs::write(&self.token_path, data).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            tokio::fs::set_permissions(&self.token_path, perms).await?;
        }
        Ok(())
    }
}

pub fn default_token_path() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bullEy-trader").join("schwab-token.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_percent_decoded_auth_code() -> Result<(), AuthError> {
        let url = "https://127.0.0.1/?code=C0.b2F1dGgy%40&session=abc";
        assert_eq!(SchwabAuth::extract_code(url)?, "C0.b2F1dGgy@");
        Ok(())
    }
}
