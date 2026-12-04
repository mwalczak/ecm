use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{Page, Paging, me::CreateKey};
use crate::{
    AppState,
    auth::{self, ApiKey, NewApiKey, Principal},
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    mail::welcome_mail,
    models::{Level, Role, double_option, language_code, non_blank},
};

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Student {
    pub id: Uuid,
    pub email: String,
    pub name: Option<String>,
    /// CEFR level, as the teacher assessed it; `null` until assessed.
    pub level: Option<Level>,
    /// First language (ISO 639-1, e.g. `pl`). Exercises can carry notes for its speakers.
    pub native_language: Option<String>,
    /// What the student wants English for, e.g. "job interviews in IT", "Cambridge C1 Advanced in June".
    pub goals: Option<String>,
    /// The teacher's notes about the student. Teachers only; never shown to the student.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const SELECT: &str = "SELECT id, email, name, level, native_language, goals, notes, created_at, updated_at
    FROM users WHERE role = 'student'";

/// The student a `{id}` path names: a UUID, or `me` for the calling student.
pub fn student_id(principal: &Principal, id: &str) -> ApiResult<Uuid> {
    let id = match id {
        "me" => principal.id,
        id => Uuid::parse_str(id).map_err(|_| ApiError::bad_request("a student id is a UUID or `me`"))?,
    };
    // Students reach only themselves; anyone else is "not found" to them.
    if !principal.is_teacher() && id != principal.id {
        return Err(ApiError::not_found("student"));
    }
    Ok(id)
}

/// Loads a student the caller may see: teachers see everyone, students themselves (without the teacher's notes).
pub async fn load(state: &AppState, principal: &Principal, id: &str) -> ApiResult<Student> {
    let id = student_id(principal, id)?;
    let mut student: Student = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} AND id = $1")))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("student"))?;
    if !principal.is_teacher() {
        student.notes = None;
    }
    Ok(student)
}

pub fn valid_email(email: &str) -> ApiResult<String> {
    let email = email.trim();
    email.parse::<lettre::Address>().map_err(|_| ApiError::bad_request(format!("invalid e-mail: {email}")))?;
    Ok(email.to_owned())
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListStudents {
    pub level: Option<Level>,
    /// Part of the name or e-mail.
    pub q: Option<String>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// List students.
#[utoipa::path(
    get, operation_id = "listStudents", path = "/v1/students", tag = "students", params(ListStudents),
    responses((status = 200, body = Page<Student>), (status = 403, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListStudents>,
) -> ApiResult<Json<Page<Student>>> {
    principal.require_teacher()?;
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let pattern =
        non_blank(query.q).map(|q| format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let students = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} AND ($1::cefr_level IS NULL OR level = $1)
           AND ($2::text IS NULL OR name ILIKE $2 OR email ILIKE $2)
         ORDER BY lower(coalesce(name, email)), id LIMIT $3 OFFSET $4"
    )))
    .bind(query.level)
    .bind(pattern)
    .bind(limit + 1)
    .bind(offset)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(Page::from_rows(students, limit, offset)))
}

#[derive(Deserialize, ToSchema)]
pub struct CreateStudent {
    pub email: String,
    pub name: Option<String>,
    pub level: Option<Level>,
    #[schema(example = "pl")]
    pub native_language: Option<String>,
    pub goals: Option<String>,
    pub notes: Option<String>,
    /// E-mail the student a key. Default `true`; never while welcome e-mails are off (`welcome_emails` in
    /// `GET /v1/info`): students then sign in with Google.
    pub send_key: Option<bool>,
}

/// Add a student.
///
/// The student is e-mailed a personal API key (unless `send_key` is false; then create one with
/// `POST /v1/students/{id}/keys` and hand it over).
#[utoipa::path(
    post, operation_id = "createStudent", path = "/v1/students", tag = "students", request_body = CreateStudent,
    responses((status = 201, body = Student), (status = 403, body = ErrorBody), (status = 409, body = ErrorBody, description = "E-mail taken"))
)]
pub async fn create(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<CreateStudent>,
) -> ApiResult<(StatusCode, Json<Student>)> {
    principal.require_teacher()?;
    let email = valid_email(&body.email)?;
    let native_language = language_code(body.native_language).map_err(ApiError::bad_request)?;
    let mut tx = state.db.begin().await?;
    let student: Student = sqlx::query_as(
        "INSERT INTO users (id, email, name, role, level, native_language, goals, notes)
         VALUES ($1, $2, $3, 'student', $4, $5, $6, $7)
         RETURNING id, email, name, level, native_language, goals, notes, created_at, updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(&email)
    .bind(non_blank(body.name))
    .bind(body.level)
    .bind(&native_language)
    .bind(non_blank(body.goals))
    .bind(non_blank(body.notes))
    .fetch_one(&mut *tx)
    .await?;
    Event::new("user.created", "user", student.id)
        .student(student.id)
        .changes(serde_json::json!({
            "email": student.email, "name": student.name, "role": Role::Student, "level": student.level,
            "native_language": student.native_language,
        }))
        .record(&mut *tx, (&principal).into())
        .await?;
    let key = match body.send_key.unwrap_or(true) && state.welcome_emails {
        true => Some(auth::create_key(&mut tx, student.id, Some("welcome e-mail"), (&principal).into()).await?),
        false => None,
    };
    tx.commit().await?;
    if let Some(key) = key {
        state.mailer.send(welcome_mail(
            state.public_url.as_deref(),
            &student.email,
            student.name.as_deref(),
            Role::Student,
            &key.key,
        ));
    }
    Ok((StatusCode::CREATED, Json(student)))
}

/// Get a student.
///
/// `{id}` may be `me` for the calling student.
#[utoipa::path(
    get, operation_id = "getStudent", path = "/v1/students/{id}", tag = "students",
    params(("id" = String, Path, description = "Student id, or `me`")),
    responses((status = 200, body = Student), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<Json<Student>> {
    Ok(Json(load(&state, &principal, &id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateStudent {
    /// An empty string clears it.
    pub name: Option<String>,
    /// Teachers only. `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<Level>)]
    pub level: Option<Option<Level>>,
    /// An empty string clears it.
    pub native_language: Option<String>,
    /// An empty string clears it.
    pub goals: Option<String>,
    /// Teachers only. An empty string clears it.
    pub notes: Option<String>,
}

/// Update a student.
///
/// Students can change their own name, native language and goals; the level and notes are the teacher's.
#[utoipa::path(
    patch, operation_id = "updateStudent", path = "/v1/students/{id}", tag = "students",
    params(("id" = String, Path, description = "Student id, or `me`")), request_body = UpdateStudent,
    responses((status = 200, body = Student), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<UpdateStudent>,
) -> ApiResult<Json<Student>> {
    let current = load(&state, &principal, &id).await?;
    if !principal.is_teacher() && (body.level.is_some() || body.notes.is_some()) {
        return Err(ApiError::forbidden("only the teacher sets a student's level and notes"));
    }
    let name = body.name.map_or_else(|| current.name.clone(), |n| non_blank(Some(n)));
    let level = body.level.unwrap_or(current.level);
    let native_language = match body.native_language {
        Some(l) => language_code(Some(l)).map_err(ApiError::bad_request)?,
        None => current.native_language.clone(),
    };
    let goals = body.goals.map_or_else(|| current.goals.clone(), |g| non_blank(Some(g)));
    let notes = body.notes.map_or_else(|| current.notes.clone(), |n| non_blank(Some(n)));
    let mut tx = state.db.begin().await?;
    let mut student: Student = sqlx::query_as(
        "UPDATE users SET name = $2, level = $3, native_language = $4, goals = $5,
           notes = CASE WHEN $7 THEN $6 ELSE notes END, updated_at = now()
         WHERE id = $1
         RETURNING id, email, name, level, native_language, goals, notes, created_at, updated_at",
    )
    .bind(current.id)
    .bind(&name)
    .bind(level)
    .bind(&native_language)
    .bind(&goals)
    .bind(&notes)
    .bind(principal.is_teacher())
    .fetch_one(&mut *tx)
    .await?;
    let diff = Diff::default()
        .field("name", &current.name, &name)
        .field("level", &current.level, &level)
        .field("native_language", &current.native_language, &native_language)
        .changed("goals", &current.goals, &goals)
        // Students never see or set notes, so for them both sides are empty.
        .changed("notes", &current.notes, &notes);
    if !diff.is_empty() {
        Event::new("user.updated", "user", current.id)
            .student(current.id)
            .changes(diff.into_value())
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    if !principal.is_teacher() {
        student.notes = None;
    }
    Ok(Json(student))
}

/// Remove a student.
///
/// Deletes the student with their keys, assignments and attempts. Exercises they made stay, without an author.
#[utoipa::path(
    delete, operation_id = "deleteStudent", path = "/v1/students/{id}", tag = "students", params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    principal.require_teacher()?;
    let student = load(&state, &principal, &id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM users WHERE id = $1").bind(student.id).execute(&mut *tx).await?;
    Event::new("user.deleted", "user", student.id)
        .student(student.id)
        .changes(serde_json::json!({ "email": student.email, "name": student.name, "role": Role::Student }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// List a student's keys.
#[utoipa::path(
    get, operation_id = "listStudentKeys", path = "/v1/students/{id}/keys", tag = "students", params(("id" = Uuid, Path)),
    responses((status = 200, body = Vec<ApiKey>), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn list_keys(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<ApiKey>>> {
    principal.require_teacher()?;
    let student = load(&state, &principal, &id).await?;
    Ok(Json(auth::list_keys(&state.db, student.id).await?))
}

/// Create a key for a student.
///
/// The key is returned, not e-mailed, for the teacher to hand over.
#[utoipa::path(
    post, operation_id = "createStudentKey", path = "/v1/students/{id}/keys", tag = "students", params(("id" = Uuid, Path)), request_body = CreateKey,
    responses((status = 201, body = NewApiKey), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn create_key(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<CreateKey>,
) -> ApiResult<(StatusCode, Json<NewApiKey>)> {
    principal.require_teacher()?;
    let student = load(&state, &principal, &id).await?;
    let key = auth::create_key(
        &mut *state.db.acquire().await?,
        student.id,
        non_blank(body.name).as_deref(),
        (&principal).into(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(key)))
}
