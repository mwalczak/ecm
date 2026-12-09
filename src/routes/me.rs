use axum::{extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{self, ApiKey, NewApiKey, Principal},
    error::{ApiError, ApiResult, ErrorBody},
    events::Event,
    extract::{Json, Path},
    models::{Level, Role, non_blank},
};

/// The caller. Students also get their profile.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Me {
    pub id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub role: Role,
    /// The language of the web app's interface: `en` or `pl`.
    pub ui_language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goals: Option<String>,
}

/// Who am I.
#[utoipa::path(get, operation_id = "getMe", path = "/v1/me", tag = "me", responses((status = 200, body = Me)))]
pub async fn me(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<Me>> {
    Ok(Json(load_me(&state.db, principal.id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateMe {
    /// Your name, as others see it. An empty string clears it.
    pub name: Option<String>,
    /// The language of the web app's interface: `en` or `pl`.
    pub ui_language: Option<String>,
}

/// The languages the web app's interface is in.
pub const UI_LANGUAGES: [&str; 2] = ["en", "pl"];

/// Update me.
///
/// Sets your name, shown to teachers and students instead of your e-mail, and the language of the web app.
#[utoipa::path(
    patch, operation_id = "updateMe", path = "/v1/me", tag = "me", request_body = UpdateMe,
    responses((status = 200, body = Me), (status = 400, body = ErrorBody))
)]
pub async fn update_me(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<UpdateMe>,
) -> ApiResult<Json<Me>> {
    if let Some(lang) = &body.ui_language
        && !UI_LANGUAGES.contains(&lang.as_str())
    {
        return Err(ApiError::bad_request(format!("ui_language must be one of: {}", UI_LANGUAGES.join(", "))));
    }
    let before = load_me(&state.db, principal.id).await?;
    let name = body.name.map(|n| non_blank(Some(n))).unwrap_or_else(|| before.name.clone());
    let ui_language = body.ui_language.unwrap_or_else(|| before.ui_language.clone());
    let mut changes = serde_json::Map::new();
    if name != before.name {
        changes.insert("name".into(), serde_json::json!({ "from": before.name, "to": name }));
    }
    if ui_language != before.ui_language {
        changes.insert("ui_language".into(), serde_json::json!({ "from": before.ui_language, "to": ui_language }));
    }
    if !changes.is_empty() {
        let mut tx = state.db.begin().await?;
        sqlx::query("UPDATE users SET name = $2, ui_language = $3, updated_at = now() WHERE id = $1")
            .bind(principal.id)
            .bind(&name)
            .bind(&ui_language)
            .execute(&mut *tx)
            .await?;
        Event::new("user.updated", "user", principal.id)
            .changes(serde_json::Value::Object(changes))
            .record(&mut *tx, (&principal).into())
            .await?;
        tx.commit().await?;
    }
    Ok(Json(load_me(&state.db, principal.id).await?))
}

pub async fn load_me(db: impl sqlx::PgExecutor<'_>, id: Uuid) -> sqlx::Result<Me> {
    sqlx::query_as("SELECT id, email, name, role, ui_language, level, native_language, goals FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
}

/// List my keys.
///
/// The caller's keys, including revoked ones.
#[utoipa::path(get, operation_id = "listMyKeys", path = "/v1/me/keys", tag = "me", responses((status = 200, body = Vec<ApiKey>)))]
pub async fn list_keys(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<Vec<ApiKey>>> {
    Ok(Json(auth::list_keys(&state.db, principal.id).await?))
}

#[derive(Deserialize, ToSchema, Default)]
pub struct CreateKey {
    /// What the key is for, e.g. "claude agent".
    pub name: Option<String>,
}

/// Create a key for myself.
///
/// For example one per AI agent, or to rotate a key before revoking the old one.
#[utoipa::path(post, operation_id = "createMyKey", path = "/v1/me/keys", tag = "me", request_body = CreateKey, responses((status = 201, body = NewApiKey)))]
pub async fn create_key(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<CreateKey>,
) -> ApiResult<(StatusCode, Json<NewApiKey>)> {
    let key = auth::create_key(
        &mut *state.db.acquire().await?,
        principal.id,
        non_blank(body.name).as_deref(),
        (&principal).into(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(key)))
}

#[derive(Serialize, ToSchema)]
pub struct AgentKey {
    /// The key to give AI agents. `null` if it can't be shown any more (the server's secret changed): reset it.
    pub key: Option<String>,
    #[serde(flatten)]
    pub info: ApiKey,
}

/// Get my agent key.
///
/// Each person has one key for their AI agents, which the app can show again (it is stored encrypted). Made the
/// first time it is asked for.
#[utoipa::path(get, operation_id = "getMyAgentKey", path = "/v1/me/agent-key", tag = "me", responses((status = 200, body = AgentKey)))]
pub async fn agent_key(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<AgentKey>> {
    let mut tx = state.db.begin().await?;
    // One at a time per person, so two first requests don't make two keys.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1::text))").bind(principal.id).execute(&mut *tx).await?;
    let current: Option<(ApiKey, Vec<u8>)> = sqlx::query_as::<_, AgentKeyRow>(
        "SELECT id, name, prefix, created_at, last_used_at, revoked_at, expires_at, sealed FROM api_keys
         WHERE user_id = $1 AND sealed IS NOT NULL AND revoked_at IS NULL ORDER BY created_at DESC LIMIT 1",
    )
    .bind(principal.id)
    .fetch_optional(&mut *tx)
    .await?
    .map(|r| r.split());
    let key = match current {
        Some((info, sealed)) => AgentKey { key: state.sealer.open(&sealed), info },
        None => new_agent_key(&state, &mut tx, &principal).await?,
    };
    tx.commit().await?;
    Ok(Json(key))
}

#[derive(sqlx::FromRow)]
struct AgentKeyRow {
    #[sqlx(flatten)]
    info: ApiKey,
    sealed: Vec<u8>,
}

impl AgentKeyRow {
    fn split(self) -> (ApiKey, Vec<u8>) {
        (self.info, self.sealed)
    }
}

async fn new_agent_key(state: &AppState, db: &mut sqlx::PgConnection, principal: &Principal) -> ApiResult<AgentKey> {
    let new = auth::create_key(db, principal.id, Some("agent key"), principal.into()).await?;
    sqlx::query("UPDATE api_keys SET sealed = $2 WHERE id = $1")
        .bind(new.info.id)
        .bind(state.sealer.seal(&new.key))
        .execute(&mut *db)
        .await?;
    Ok(AgentKey { key: Some(new.key), info: new.info })
}

/// Reset my agent key.
///
/// Revokes every key of the caller that doesn't expire (the agent key, the one from the welcome e-mail, any made
/// with `POST /v1/me/keys`) and makes a new agent key. Web sign-ins keep working. Use it when the key may have leaked
/// or to cut off an agent.
#[utoipa::path(post, operation_id = "resetMyAgentKey", path = "/v1/me/agent-key", tag = "me", responses((status = 201, body = AgentKey)))]
pub async fn reset_agent_key(
    State(state): State<AppState>,
    principal: Principal,
) -> ApiResult<(StatusCode, Json<AgentKey>)> {
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1::text))").bind(principal.id).execute(&mut *tx).await?;
    let revoked: Vec<(Uuid, String)> = sqlx::query_as(
        "UPDATE api_keys SET revoked_at = now()
         WHERE user_id = $1 AND revoked_at IS NULL AND expires_at IS NULL
         RETURNING id, prefix",
    )
    .bind(principal.id)
    .fetch_all(&mut *tx)
    .await?;
    for (id, prefix) in revoked {
        Event::new("key.revoked", "key", id)
            .changes(serde_json::json!({ "prefix": prefix, "user_id": principal.id, "reason": "agent key reset" }))
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    let key = new_agent_key(&state, &mut tx, &principal).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(key)))
}

/// Revoke a key.
///
/// Users can revoke their own keys; teachers any key.
#[utoipa::path(
    delete, operation_id = "revokeKey", path = "/v1/keys/{id}", tag = "me",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn revoke_key(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let mut tx = state.db.begin().await?;
    // `was_active` tells a fresh revocation from repeating one, which is not logged again.
    let revoked: Option<(String, Uuid, bool)> = sqlx::query_as(
        "UPDATE api_keys k SET revoked_at = coalesce(k.revoked_at, now())
         FROM (SELECT id, revoked_at IS NULL AS was_active FROM api_keys WHERE id = $1) old
         WHERE k.id = old.id AND ($2 OR k.user_id = $3)
         RETURNING k.prefix, k.user_id, old.was_active",
    )
    .bind(id)
    .bind(principal.is_teacher())
    .bind(principal.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((prefix, owner, was_active)) = revoked else {
        return Err(ApiError::not_found("key"));
    };
    if was_active {
        Event::new("key.revoked", "key", id)
            .changes(serde_json::json!({ "prefix": prefix, "user_id": owner }))
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
