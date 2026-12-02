//! API keys and the authenticated caller.
//!
//! Keys are random 24-byte tokens, `ecm_u_…`. Only their SHA-256 is stored. Every user, teacher or student, can
//! create keys for their own AI agents. Keys from signing in to the web app (with Google) expire; others don't.
use axum::{extract::FromRequestParts, http::request::Parts};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgExecutor};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, ApiResult},
    events::{Actor, Event},
    models::Role,
};

/// An API key as listed; the key itself is shown only once, when created.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct ApiKey {
    pub id: Uuid,
    pub name: Option<String>,
    /// The first characters of the key, to tell keys apart.
    pub prefix: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// When the key stops working; `null` for keys that don't expire. Web sign-in keys last 30 days.
    pub expires_at: Option<DateTime<Utc>>,
}

/// A newly created key. Store `key` now: it cannot be retrieved later.
#[derive(Serialize, ToSchema)]
pub struct NewApiKey {
    /// Send as `Authorization: Bearer <key>`.
    pub key: String,
    #[serde(flatten)]
    pub info: ApiKey,
}

pub fn hash_key(key: &str) -> Vec<u8> {
    Sha256::digest(key.as_bytes()).to_vec()
}

/// Creates a key that doesn't expire and logs it (never the key itself, only its prefix).
pub async fn create_key(
    db: &mut PgConnection,
    user_id: Uuid,
    name: Option<&str>,
    actor: Actor,
) -> sqlx::Result<NewApiKey> {
    create_expiring_key(db, user_id, name, None, actor).await
}

/// Creates a key, expiring at `expires_at` if given, and logs it.
pub async fn create_expiring_key(
    db: &mut PgConnection,
    user_id: Uuid,
    name: Option<&str>,
    expires_at: Option<DateTime<Utc>>,
    actor: Actor,
) -> sqlx::Result<NewApiKey> {
    let key = format!("ecm_u_{}", hex::encode(rand::random::<[u8; 24]>()));
    let info = sqlx::query_as::<_, ApiKey>(
        "INSERT INTO api_keys (id, user_id, name, prefix, hash, expires_at) VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, name, prefix, created_at, last_used_at, revoked_at, expires_at",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(name)
    .bind(&key[..12])
    .bind(hash_key(&key))
    .bind(expires_at)
    .fetch_one(&mut *db)
    .await?;
    Event::new("key.created", "key", info.id)
        .changes(serde_json::json!({
            "user_id": user_id, "prefix": info.prefix, "name": info.name, "expires_at": info.expires_at,
        }))
        .record(&mut *db, actor)
        .await?;
    Ok(NewApiKey { key, info })
}

pub async fn list_keys(db: impl PgExecutor<'_>, user_id: Uuid) -> sqlx::Result<Vec<ApiKey>> {
    sqlx::query_as(
        "SELECT id, name, prefix, created_at, last_used_at, revoked_at, expires_at FROM api_keys WHERE user_id = $1
         ORDER BY created_at",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
}

/// Who is calling: a teacher or a student, directly or through their agent.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Principal {
    pub id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub role: Role,
}

impl Principal {
    pub fn is_teacher(&self) -> bool {
        self.role == Role::Teacher
    }

    pub fn require_teacher(&self) -> ApiResult<()> {
        match self.role {
            Role::Teacher => Ok(()),
            Role::Student => Err(ApiError::forbidden("teachers only")),
        }
    }
}

#[derive(sqlx::FromRow)]
struct KeyLookup {
    key_id: Uuid,
    last_used_at: Option<DateTime<Utc>>,
    #[sqlx(flatten)]
    user: Principal,
}

impl FromRequestParts<AppState> for Principal {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let key = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .ok_or(ApiError::Unauthorized)?;
        let found = sqlx::query_as::<_, KeyLookup>(
            "SELECT k.id AS key_id, k.last_used_at, u.id, u.email, u.name, u.role
             FROM api_keys k JOIN users u ON u.id = k.user_id
             WHERE k.hash = $1 AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > now())",
        )
        .bind(hash_key(key))
        .fetch_optional(&state.db)
        .await?
        .ok_or(ApiError::Unauthorized)?;

        state.rate_limiter.check(found.key_id).map_err(ApiError::TooManyRequests)?;

        // Record use at most once a minute, without delaying the request.
        if found.last_used_at.is_none_or(|t| Utc::now() - t > chrono::TimeDelta::minutes(1)) {
            let db = state.db.clone();
            tokio::spawn(async move {
                let _ = sqlx::query("UPDATE api_keys SET last_used_at = now() WHERE id = $1")
                    .bind(found.key_id)
                    .execute(&db)
                    .await;
            });
        }
        Ok(found.user)
    }
}
