use std::collections::HashMap;

use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgExecutor;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::{Level, double_option, non_blank},
};

/// A group of students, such as a class or a course. Sharing an exercise or a link with a group shares it with its
/// active members at that moment.
#[derive(Serialize, ToSchema)]
pub struct Group {
    pub id: Uuid,
    #[schema(example = "Tuesday B2")]
    pub name: String,
    pub description: Option<String>,
    /// The group's level, if it has one.
    pub level: Option<Level>,
    pub members: Vec<Member>,
    /// Members who get what is shared with the group now (not paused).
    pub active: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct Member {
    pub id: Uuid,
    pub name: Option<String>,
    pub email: String,
    pub level: Option<Level>,
    /// Paused now: on holiday or a break. Nothing shared with the group reaches them.
    pub paused: bool,
    /// When set, the pause ends after this day.
    pub paused_until: Option<NaiveDate>,
    pub added_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct GroupRow {
    id: Uuid,
    name: String,
    description: Option<String>,
    level: Option<Level>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// A member is paused while `paused` is set and `paused_until`, if any, has not passed.
const PAUSED: &str = "(m.paused AND (m.paused_until IS NULL OR m.paused_until >= current_date))";

#[derive(sqlx::FromRow)]
struct MemberRow {
    group_id: Uuid,
    id: Uuid,
    name: Option<String>,
    email: String,
    level: Option<Level>,
    paused: bool,
    paused_until: Option<NaiveDate>,
    added_at: DateTime<Utc>,
}

async fn members(db: impl PgExecutor<'_>, groups: &[Uuid]) -> sqlx::Result<HashMap<Uuid, Vec<Member>>> {
    let rows: Vec<MemberRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT m.group_id, u.id, u.name, u.email, u.level, {PAUSED} AS paused, m.paused_until, m.added_at
         FROM group_members m JOIN users u ON u.id = m.student_id
         WHERE m.group_id = ANY($1) ORDER BY lower(coalesce(u.name, u.email))"
    )))
    .bind(groups)
    .fetch_all(db)
    .await?;
    let mut out: HashMap<Uuid, Vec<Member>> = HashMap::new();
    for r in rows {
        out.entry(r.group_id).or_default().push(Member {
            id: r.id,
            name: r.name,
            email: r.email,
            level: r.level,
            paused: r.paused,
            // Once a pause is over, its end date no longer matters.
            paused_until: r.paused_until.filter(|_| r.paused),
            added_at: r.added_at,
        });
    }
    Ok(out)
}

async fn with_members(state: &AppState, rows: Vec<GroupRow>) -> ApiResult<Vec<Group>> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut all = members(&state.db, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let members = all.remove(&r.id).unwrap_or_default();
            Group {
                active: members.iter().filter(|m| !m.paused).count() as i64,
                members,
                id: r.id,
                name: r.name,
                description: r.description,
                level: r.level,
                created_at: r.created_at,
                updated_at: r.updated_at,
            }
        })
        .collect())
}

const SELECT: &str = "SELECT g.id, g.name, g.description, g.level, g.created_at, g.updated_at FROM groups g";

async fn load(state: &AppState, id: Uuid) -> ApiResult<Group> {
    let row: GroupRow = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE g.id = $1")))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("group"))?;
    Ok(with_members(state, vec![row]).await?.remove(0))
}

/// The students that sharing with these groups reaches now: their members who are not paused.
pub async fn active_members(db: &mut sqlx::PgConnection, groups: &[Uuid]) -> ApiResult<Vec<Uuid>> {
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let found: i64 =
        sqlx::query_scalar("SELECT count(*) FROM groups WHERE id = ANY($1)").bind(groups).fetch_one(&mut *db).await?;
    let mut unique = groups.to_vec();
    unique.sort();
    unique.dedup();
    if found != unique.len() as i64 {
        return Err(ApiError::bad_request("group_ids contains a group that doesn't exist"));
    }
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT m.student_id FROM group_members m WHERE m.group_id = ANY($1) AND NOT {PAUSED}"
    )))
    .bind(groups)
    .fetch_all(&mut *db)
    .await?)
}

/// Students, without repeats, in a stable order.
pub fn merge(mut students: Vec<Uuid>, more: Vec<Uuid>) -> Vec<Uuid> {
    students.extend(more);
    students.sort();
    students.dedup();
    students
}

async fn add_members(
    db: &mut sqlx::PgConnection,
    principal: &Principal,
    group: Uuid,
    students: &[Uuid],
) -> ApiResult<()> {
    let found: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id = ANY($1) AND role = 'student'")
        .bind(students)
        .fetch_one(&mut *db)
        .await?;
    let mut unique = students.to_vec();
    unique.sort();
    unique.dedup();
    if found != unique.len() as i64 {
        return Err(ApiError::bad_request("student_ids must all be students"));
    }
    let added: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO group_members (group_id, student_id) SELECT $1, unnest($2::uuid[])
         ON CONFLICT DO NOTHING RETURNING student_id",
    )
    .bind(group)
    .bind(&unique)
    .fetch_all(&mut *db)
    .await?;
    for student in added {
        Event::new("group.member_added", "group", group).student(student).record(&mut *db, principal.into()).await?;
    }
    Ok(())
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListGroups {
    /// Only the groups this student is in.
    pub student: Option<Uuid>,
}

/// List groups.
///
/// With their members. Teachers only.
#[utoipa::path(
    get, operation_id = "listGroups", path = "/v1/groups", tag = "groups", params(ListGroups),
    responses((status = 200, body = Vec<Group>), (status = 403, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListGroups>,
) -> ApiResult<Json<Vec<Group>>> {
    principal.require_teacher()?;
    let rows: Vec<GroupRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE $1::uuid IS NULL OR EXISTS (SELECT 1 FROM group_members m WHERE m.group_id = g.id AND m.student_id = $1)
         ORDER BY lower(g.name)"
    )))
    .bind(query.student)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(with_members(&state, rows).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct CreateGroup {
    #[schema(example = "Tuesday B2")]
    pub name: String,
    pub description: Option<String>,
    pub level: Option<Level>,
    /// Students to add now.
    #[serde(default)]
    pub student_ids: Vec<Uuid>,
}

/// Create a group.
#[utoipa::path(
    post, operation_id = "createGroup", path = "/v1/groups", tag = "groups", request_body = CreateGroup,
    responses((status = 201, body = Group), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody),
              (status = 409, body = ErrorBody, description = "Name taken"))
)]
pub async fn create(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<CreateGroup>,
) -> ApiResult<(StatusCode, Json<Group>)> {
    principal.require_teacher()?;
    let name = non_blank(Some(body.name)).ok_or_else(|| ApiError::bad_request("name is required"))?;
    let description = non_blank(body.description);
    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    sqlx::query("INSERT INTO groups (id, name, description, level) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(&name)
        .bind(&description)
        .bind(body.level)
        .execute(&mut *tx)
        .await
        .map_err(|e| match ApiError::from(e) {
            ApiError::Conflict(_) => ApiError::conflict(format!("a group called {name:?} already exists")),
            other => other,
        })?;
    Event::new("group.created", "group", id)
        .changes(serde_json::json!({ "name": name, "description": description, "level": body.level }))
        .record(&mut *tx, (&principal).into())
        .await?;
    add_members(&mut tx, &principal, id, &body.student_ids).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load(&state, id).await?)))
}

/// Get a group.
#[utoipa::path(
    get, operation_id = "getGroup", path = "/v1/groups/{id}", tag = "groups", params(("id" = Uuid, Path)),
    responses((status = 200, body = Group), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn get(State(state): State<AppState>, principal: Principal, Path(id): Path<Uuid>) -> ApiResult<Json<Group>> {
    principal.require_teacher()?;
    Ok(Json(load(&state, id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateGroup {
    pub name: Option<String>,
    /// An empty string clears it.
    pub description: Option<String>,
    /// `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<Level>)]
    pub level: Option<Option<Level>>,
}

/// Update a group.
#[utoipa::path(
    patch, operation_id = "updateGroup", path = "/v1/groups/{id}", tag = "groups", params(("id" = Uuid, Path)),
    request_body = UpdateGroup,
    responses((status = 200, body = Group), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody),
              (status = 409, body = ErrorBody, description = "Name taken"))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateGroup>,
) -> ApiResult<Json<Group>> {
    principal.require_teacher()?;
    let current = load(&state, id).await?;
    let name = match body.name {
        Some(n) => non_blank(Some(n)).ok_or_else(|| ApiError::bad_request("name cannot be blank"))?,
        None => current.name.clone(),
    };
    let description = body.description.map_or_else(|| current.description.clone(), |d| non_blank(Some(d)));
    let level = body.level.unwrap_or(current.level);
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE groups SET name = $2, description = $3, level = $4, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(&name)
        .bind(&description)
        .bind(level)
        .execute(&mut *tx)
        .await
        .map_err(|e| match ApiError::from(e) {
            ApiError::Conflict(_) => ApiError::conflict(format!("a group called {name:?} already exists")),
            other => other,
        })?;
    let diff = Diff::default()
        .field("name", &current.name, &name)
        .field("description", &current.description, &description)
        .field("level", &current.level, &level);
    if !diff.is_empty() {
        Event::new("group.updated", "group", id)
            .changes(diff.into_value())
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, id).await?))
}

/// Delete a group.
///
/// Its students keep everything that was shared with them through it.
#[utoipa::path(
    delete, operation_id = "deleteGroup", path = "/v1/groups/{id}", tag = "groups", params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    principal.require_teacher()?;
    let group = load(&state, id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM groups WHERE id = $1").bind(id).execute(&mut *tx).await?;
    Event::new("group.deleted", "group", id)
        .changes(serde_json::json!({ "name": group.name, "members": group.members.len() }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct AddMembers {
    pub student_ids: Vec<Uuid>,
}

/// Add students to a group.
///
/// Students already in it stay as they are. They don't get what was shared with the group before they joined.
#[utoipa::path(
    post, operation_id = "addGroupMembers", path = "/v1/groups/{id}/members", tag = "groups",
    params(("id" = Uuid, Path)), request_body = AddMembers,
    responses((status = 200, body = Group), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody),
              (status = 404, body = ErrorBody))
)]
pub async fn add(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<AddMembers>,
) -> ApiResult<Json<Group>> {
    principal.require_teacher()?;
    load(&state, id).await?;
    let mut tx = state.db.begin().await?;
    add_members(&mut tx, &principal, id, &body.student_ids).await?;
    tx.commit().await?;
    Ok(Json(load(&state, id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateMember {
    /// Pause (on holiday, on a break) or resume.
    pub paused: bool,
    /// With `paused`: the last day of the pause; the student is active again after it. `null`: until resumed.
    pub paused_until: Option<NaiveDate>,
}

/// Pause or resume a member.
///
/// A paused member stays in the group but gets nothing shared with it until the pause ends.
#[utoipa::path(
    patch, operation_id = "updateGroupMember", path = "/v1/groups/{id}/members/{student_id}", tag = "groups",
    params(("id" = Uuid, Path), ("student_id" = Uuid, Path)), request_body = UpdateMember,
    responses((status = 200, body = Group), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody),
              (status = 404, body = ErrorBody))
)]
pub async fn update_member(
    State(state): State<AppState>,
    principal: Principal,
    Path((id, student)): Path<(Uuid, Uuid)>,
    Json(body): Json<UpdateMember>,
) -> ApiResult<Json<Group>> {
    principal.require_teacher()?;
    let until = body.paused_until.filter(|_| body.paused);
    if until.is_some_and(|d| d < Utc::now().date_naive()) {
        return Err(ApiError::bad_request("paused_until is in the past"));
    }
    let mut tx = state.db.begin().await?;
    let updated =
        sqlx::query("UPDATE group_members SET paused = $3, paused_until = $4 WHERE group_id = $1 AND student_id = $2")
            .bind(id)
            .bind(student)
            .bind(body.paused)
            .bind(until)
            .execute(&mut *tx)
            .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::not_found("member"));
    }
    Event::new(if body.paused { "group.member_paused" } else { "group.member_resumed" }, "group", id)
        .student(student)
        .changes(serde_json::json!({ "paused_until": until }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(Json(load(&state, id).await?))
}

/// Remove a student from a group.
///
/// They keep everything that was shared with them through it.
#[utoipa::path(
    delete, operation_id = "removeGroupMember", path = "/v1/groups/{id}/members/{student_id}", tag = "groups",
    params(("id" = Uuid, Path), ("student_id" = Uuid, Path)),
    responses((status = 200, body = Group), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn remove(
    State(state): State<AppState>,
    principal: Principal,
    Path((id, student)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Group>> {
    principal.require_teacher()?;
    let mut tx = state.db.begin().await?;
    let removed = sqlx::query("DELETE FROM group_members WHERE group_id = $1 AND student_id = $2")
        .bind(id)
        .bind(student)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(ApiError::not_found("member"));
    }
    Event::new("group.member_removed", "group", id).student(student).record(&mut *tx, (&principal).into()).await?;
    tx.commit().await?;
    Ok(Json(load(&state, id).await?))
}
