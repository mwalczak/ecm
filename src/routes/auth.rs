use axum::extract::State;
use chrono::{TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::me::{Me, load_me};
use crate::{
    AppState,
    auth::{self, NewApiKey},
    error::{ApiError, ApiResult, ErrorBody},
    events::{Actor, Event},
    extract::Json,
    google::VerifyError,
    models::{Role, non_blank},
};

/// How long a web sign-in key works.
const SIGN_IN_KEY_DAYS: i64 = 30;

/// How clients can sign in.
#[derive(Serialize, ToSchema)]
pub struct AuthConfig {
    /// The OAuth client ID to give Google Identity Services, or `null` when sign-in with Google is off.
    pub google_client_id: Option<String>,
}

/// How to sign in.
///
/// Tells a web app whether to offer sign-in with Google, and with which OAuth client ID. No key needed.
#[utoipa::path(
    get, operation_id = "getAuthConfig", path = "/v1/auth/config", tag = "auth", security(()),
    responses((status = 200, body = AuthConfig))
)]
pub async fn config(State(state): State<AppState>) -> Json<AuthConfig> {
    Json(AuthConfig { google_client_id: state.google.as_ref().map(|g| g.client_id().to_owned()) })
}

#[derive(Deserialize, ToSchema)]
pub struct GoogleSignIn {
    /// The ID token (JWT) Google Identity Services returns as `credential`.
    pub id_token: String,
}

/// A signed-in user's new key and profile.
#[derive(Serialize, ToSchema)]
pub struct SignIn {
    /// A key named "web sign-in" that expires after 30 days. Send it as `Authorization: Bearer <key>`; to sign out,
    /// revoke it with `DELETE /v1/keys/{key.id}`.
    pub key: NewApiKey,
    /// The same as `GET /v1/me`.
    pub me: Me,
}

/// Sign in with Google.
///
/// Exchanges a Google ID token for an ECM key. No key needed. The token must be issued for this server's OAuth
/// client (see `GET /v1/auth/config`) to an account with a verified e-mail address.
///
/// Teachers and students sign in with the Google account of their e-mail address (letter case doesn't matter).
/// Someone ECM doesn't know yet joins as a new student, with the name from their Google account and no level, unless
/// the server has closed registration (`OPEN_REGISTRATION=false`): then the teacher must add them first.
///
/// Each sign-in creates a new key that works for 30 days.
#[utoipa::path(
    post, operation_id = "signInWithGoogle", path = "/v1/auth/google", tag = "auth", security(()),
    request_body = GoogleSignIn,
    responses(
        (status = 200, body = SignIn),
        (status = 401, body = ErrorBody, description = "Invalid, expired or unverified ID token"),
        (status = 403, body = ErrorBody, description = "Not a user, and registration is closed"),
        (status = 503, body = ErrorBody, description = "Sign-in with Google is not configured on this server"),
    )
)]
pub async fn google(State(state): State<AppState>, Json(body): Json<GoogleSignIn>) -> ApiResult<Json<SignIn>> {
    let google = state
        .google
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("sign-in with Google is not configured on this server".to_owned()))?;
    let user = google.verify(body.id_token.trim()).await.map_err(|e| match e {
        VerifyError::Invalid(m) => ApiError::InvalidCredential(m),
        VerifyError::Keys(e) => ApiError::Internal(e),
    })?;

    let mut tx = state.db.begin().await?;
    let existing: Option<Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = lower($1)")
        .bind(&user.email)
        .fetch_optional(&mut *tx)
        .await?;
    let id = match existing {
        Some(id) => {
            // Someone added without a name gets the one from their Google account.
            if let Some(name) = non_blank(user.name.clone()) {
                sqlx::query("UPDATE users SET name = $2, updated_at = now() WHERE id = $1 AND name IS NULL")
                    .bind(id)
                    .bind(name)
                    .execute(&mut *tx)
                    .await?;
            }
            id
        }
        None if !state.open_registration => {
            return Err(ApiError::forbidden(format!(
                "{} is not registered, and joining is closed; ask your teacher to add you",
                user.email
            )));
        }
        None => {
            let name = non_blank(user.name.clone());
            // Two sign-ins at once both get here; the second finds the first one's user.
            let created: Option<Uuid> = sqlx::query_scalar(
                "INSERT INTO users (id, email, name, role) VALUES ($1, $2, $3, 'student')
                 ON CONFLICT (lower(email)) DO NOTHING RETURNING id",
            )
            .bind(Uuid::now_v7())
            .bind(&user.email)
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await?;
            match created {
                Some(id) => {
                    Event::new("user.created", "user", id)
                        .student(id)
                        .changes(serde_json::json!({
                            "email": user.email, "name": name, "role": Role::Student, "via": "google",
                        }))
                        .record(&mut *tx, Actor::User(id))
                        .await?;
                    id
                }
                None => {
                    sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = lower($1)")
                        .bind(&user.email)
                        .fetch_one(&mut *tx)
                        .await?
                }
            }
        }
    };
    let expires_at = Utc::now() + TimeDelta::days(SIGN_IN_KEY_DAYS);
    let key = auth::create_expiring_key(&mut tx, id, Some("web sign-in"), Some(expires_at), Actor::User(id)).await?;
    let me = load_me(&mut *tx, id).await?;
    tx.commit().await?;
    Ok(Json(SignIn { key, me }))
}
