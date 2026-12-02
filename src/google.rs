//! Sign-in with Google: verifying the ID tokens that Google Identity Services gives the web app.
//!
//! A token is accepted when it is signed (RS256) by one of Google's current keys, was issued by Google for this
//! app's OAuth client (`aud` = `GOOGLE_CLIENT_ID`), has not expired, and carries a verified e-mail address.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, errors::ErrorKind, jwk::JwkSet};
use serde::Deserialize;
use tokio::sync::Mutex;

const JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const ISSUERS: [&str; 2] = ["accounts.google.com", "https://accounts.google.com"];
/// How long Google's keys are kept when the response doesn't say (it normally says about 6 hours).
const DEFAULT_KEYS_TTL: Duration = Duration::from_secs(60 * 60);
/// A token signed with a key we don't know yet makes us fetch the keys again, at most this often.
const MIN_REFETCH: Duration = Duration::from_secs(60);

/// The claims of a verified ID token that ECM uses.
#[derive(Debug, Clone, Deserialize)]
pub struct GoogleUser {
    /// Google's stable id for the account.
    pub sub: String,
    pub email: String,
    #[serde(default)]
    pub email_verified: bool,
    pub name: Option<String>,
}

/// Why a token was refused. `Invalid` is the caller's fault (401); `Keys` means Google's keys could not be loaded.
#[derive(Debug)]
pub enum VerifyError {
    Invalid(String),
    Keys(anyhow::Error),
}

/// Verifies Google ID tokens for one OAuth client.
pub struct GoogleAuth {
    client_id: String,
    keys: Keys,
}

enum Keys {
    /// Google's published keys, fetched on demand and cached per the response's `Cache-Control`.
    Remote { http: reqwest::Client, cache: Mutex<Option<Cached>> },
    /// Fixed keys, for tests.
    Fixed(Arc<JwkSet>),
}

struct Cached {
    set: Arc<JwkSet>,
    fetched: Instant,
    expires: Instant,
}

impl GoogleAuth {
    /// Verifies against Google's published keys.
    pub fn new(client_id: String) -> anyhow::Result<Self> {
        // The same TLS stack as the database and e-mail: rustls with ring, no OpenSSL.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!("ecm/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("building the HTTP client")?;
        Ok(Self { client_id, keys: Keys::Remote { http, cache: Mutex::new(None) } })
    }

    /// Verifies against the given keys instead of Google's, for tests.
    pub fn with_keys(client_id: String, keys: JwkSet) -> Self {
        Self { client_id, keys: Keys::Fixed(Arc::new(keys)) }
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Checks the token's signature and claims and returns who it is for.
    pub async fn verify(&self, token: &str) -> Result<GoogleUser, VerifyError> {
        let invalid = |m: &str| VerifyError::Invalid(m.to_owned());
        let header = decode_header(token).map_err(|_| invalid("the ID token is not a JWT"))?;
        if header.alg != Algorithm::RS256 {
            return Err(invalid("the ID token is not signed with RS256"));
        }
        let kid = header.kid.ok_or_else(|| invalid("the ID token names no signing key"))?;
        let keys = self.keys(&kid).await?;
        let jwk = keys.find(&kid).ok_or_else(|| invalid("the ID token is signed with an unknown key"))?;
        let key = DecodingKey::from_jwk(jwk).map_err(|e| VerifyError::Keys(anyhow!("Google key {kid}: {e}")))?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&ISSUERS);
        validation.set_audience(&[&self.client_id]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let user = decode::<GoogleUser>(token, &key, &validation)
            .map_err(|e| {
                VerifyError::Invalid(
                    match e.kind() {
                        ErrorKind::ExpiredSignature => "the ID token has expired",
                        ErrorKind::InvalidAudience => "the ID token was issued for another app",
                        ErrorKind::InvalidIssuer => "the ID token was not issued by Google",
                        ErrorKind::InvalidSignature => "the ID token's signature is invalid",
                        _ => "invalid ID token",
                    }
                    .to_owned(),
                )
            })?
            .claims;
        if !user.email_verified {
            return Err(invalid("Google has not verified this e-mail address"));
        }
        Ok(user)
    }

    /// The key set to check a token signed with `kid` against.
    async fn keys(&self, kid: &str) -> Result<Arc<JwkSet>, VerifyError> {
        let (http, cache) = match &self.keys {
            Keys::Fixed(set) => return Ok(set.clone()),
            Keys::Remote { http, cache } => (http, cache),
        };
        let mut cache = cache.lock().await;
        let now = Instant::now();
        if let Some(c) = cache.as_ref() {
            // Google rotates keys and publishes new ones before using them, so an unknown key is either forged or new.
            let fresh = now < c.expires && (c.set.find(kid).is_some() || now - c.fetched < MIN_REFETCH);
            if fresh {
                return Ok(c.set.clone());
            }
        }
        let response = http
            .get(JWKS_URL)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| VerifyError::Keys(anyhow!("fetching Google's keys: {e}")))?;
        let ttl = response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .and_then(max_age)
            .unwrap_or(DEFAULT_KEYS_TTL);
        let set: JwkSet =
            response.json().await.map_err(|e| VerifyError::Keys(anyhow!("reading Google's keys: {e}")))?;
        let set = Arc::new(set);
        *cache = Some(Cached { set: set.clone(), fetched: now, expires: now + ttl });
        Ok(set)
    }
}

/// `max-age` from a `Cache-Control` header, e.g. `public, max-age=19621, must-revalidate`.
fn max_age(cache_control: &str) -> Option<Duration> {
    cache_control
        .split(',')
        .filter_map(|d| d.trim().strip_prefix("max-age="))
        .find_map(|s| s.trim().parse().ok())
        .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_max_age() {
        assert_eq!(max_age("public, max-age=19621, must-revalidate"), Some(Duration::from_secs(19621)));
        assert_eq!(max_age("no-cache"), None);
    }
}
