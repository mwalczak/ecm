use axum::extract::State;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path},
    models::Role,
};

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Teacher {
    pub id: Uuid,
    pub email: String,
    pub name: Option<String>,
    /// Made a teacher by the server's `TEACHER_EMAILS` setting; such teachers can't be made students in the app.
    #[sqlx(skip)]
    pub from_config: bool,
    pub created_at: DateTime<Utc>,
}

fn configured(state: &AppState, email: &str) -> bool {
    state.teacher_emails.iter().any(|e| e.eq_ignore_ascii_case(email))
}

/// List teachers.
#[utoipa::path(
    get, operation_id = "listTeachers", path = "/v1/teachers", tag = "teachers",
    responses((status = 200, body = Vec<Teacher>), (status = 403, body = ErrorBody))
)]
pub async fn list(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<Vec<Teacher>>> {
    principal.require_teacher()?;
    let mut teachers: Vec<Teacher> = sqlx::query_as(
        "SELECT id, email, name, created_at FROM users WHERE role = 'teacher' ORDER BY lower(coalesce(name, email)), id",
    )
    .fetch_all(&state.db)
    .await?;
    for t in &mut teachers {
        t.from_config = configured(&state, &t.email);
    }
    Ok(Json(teachers))
}

#[derive(Deserialize, ToSchema)]
pub struct SetRole {
    pub role: Role,
}

/// A user's account after a role change.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct UserRole {
    pub id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub role: Role,
}

/// Change a user's role.
///
/// Makes a student a teacher, or a teacher a student. A new teacher sees every student, category and exercise and can
/// change roles too. Their history as a student (assignments and answers) is kept. You can't change your own role,
/// and teachers set by the server's `TEACHER_EMAILS` can't be made students here.
#[utoipa::path(
    put, operation_id = "setUserRole", path = "/v1/users/{id}/role", tag = "teachers",
    params(("id" = Uuid, Path)), request_body = SetRole,
    responses(
        (status = 200, body = UserRole), (status = 400, body = ErrorBody, description = "Your own role"),
        (status = 403, body = ErrorBody), (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "Set by TEACHER_EMAILS")
    )
)]
pub async fn set_role(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<SetRole>,
) -> ApiResult<Json<UserRole>> {
    principal.require_teacher()?;
    if id == principal.id {
        return Err(ApiError::bad_request("you can't change your own role; ask another teacher"));
    }
    let current: UserRole = sqlx::query_as("SELECT id, email, name, role FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("user"))?;
    if current.role == body.role {
        return Ok(Json(current));
    }
    if body.role == Role::Student && configured(&state, &current.email) {
        return Err(ApiError::conflict(format!(
            "{} is a teacher by the server's TEACHER_EMAILS setting; remove them there first",
            current.email
        )));
    }
    let mut tx = state.db.begin().await?;
    let updated: UserRole =
        sqlx::query_as("UPDATE users SET role = $2, updated_at = now() WHERE id = $1 RETURNING id, email, name, role")
            .bind(id)
            .bind(body.role)
            .fetch_one(&mut *tx)
            .await?;
    Event::new("user.updated", "user", id)
        .student(id)
        .changes(Diff::default().field("role", &current.role, &updated.role).into_value())
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(Json(updated))
}
