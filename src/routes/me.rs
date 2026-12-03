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
}

/// Update me.
///
/// Sets your name, shown to teachers and students instead of your e-mail.
#[utoipa::path(patch, operation_id = "updateMe", path = "/v1/me", tag = "me", request_body = UpdateMe, responses((status = 200, body = Me)))]
pub async fn update_me(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<UpdateMe>,
) -> ApiResult<Json<Me>> {
    if let Some(name) = body.name {
        let name = non_blank(Some(name));
        let mut tx = state.db.begin().await?;
        sqlx::query("UPDATE users SET name = $2, updated_at = now() WHERE id = $1")
            .bind(principal.id)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
        if name != principal.name {
            Event::new("user.updated", "user", principal.id)
                .changes(serde_json::json!({ "name": { "from": principal.name, "to": name } }))
                .record(&mut *tx, (&principal).into())
                .await?;
        }
        tx.commit().await?;
    }
    Ok(Json(load_me(&state.db, principal.id).await?))
}

pub async fn load_me(db: impl sqlx::PgExecutor<'_>, id: Uuid) -> sqlx::Result<Me> {
    sqlx::query_as("SELECT id, email, name, role, level, native_language, goals FROM users WHERE id = $1")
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
