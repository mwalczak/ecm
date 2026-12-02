use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{
    Page, Paging, UserRef,
    categories::{CategoryRef, Tree},
    exercises,
};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::{AssignmentStatus, Level, double_option, non_blank},
};

/// An exercise mentioned in another record.
#[derive(Serialize, ToSchema)]
pub struct ExerciseRef {
    pub id: Uuid,
    pub slug: Option<String>,
    pub title: String,
    pub level: Level,
    pub level_max: Option<Level>,
    pub category: CategoryRef,
}

#[derive(Serialize, ToSchema)]
pub struct Assignment {
    pub id: Uuid,
    pub exercise: ExerciseRef,
    pub student: UserRef,
    pub assigned_by: Option<UserRef>,
    pub note: Option<String>,
    pub due_on: Option<NaiveDate>,
    pub status: AssignmentStatus,
    /// How many times the student has submitted it.
    pub attempts: i64,
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct AssignmentRow {
    id: Uuid,
    exercise_id: Uuid,
    exercise_slug: Option<String>,
    exercise_title: String,
    level: Level,
    level_max: Option<Level>,
    category_id: Uuid,
    student_id: Uuid,
    student_name: Option<String>,
    assigned_by: Option<Uuid>,
    assigned_by_name: Option<String>,
    note: Option<String>,
    due_on: Option<NaiveDate>,
    status: AssignmentStatus,
    attempts: i64,
    last_attempt_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl AssignmentRow {
    fn into_api(self, tree: &Tree) -> Assignment {
        Assignment {
            id: self.id,
            exercise: ExerciseRef {
                id: self.exercise_id,
                slug: self.exercise_slug,
                title: self.exercise_title,
                level: self.level,
                level_max: self.level_max,
                category: tree.reference(self.category_id),
            },
            student: UserRef { id: self.student_id, name: self.student_name },
            assigned_by: UserRef::from_parts(self.assigned_by, self.assigned_by_name),
            note: self.note,
            due_on: self.due_on,
            status: self.status,
            attempts: self.attempts,
            last_attempt_at: self.last_attempt_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Assignments the caller can see: teachers all, students their own.
fn select(principal: &Principal) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new(
        "SELECT s.id, s.exercise_id, e.slug AS exercise_slug, e.title AS exercise_title, e.level, e.level_max,
                e.category_id, s.student_id, st.name AS student_name, s.assigned_by, ab.name AS assigned_by_name,
                s.note, s.due_on, s.status,
                (SELECT count(*) FROM attempts t WHERE t.assignment_id = s.id) AS attempts,
                (SELECT max(t.created_at) FROM attempts t WHERE t.assignment_id = s.id) AS last_attempt_at,
                s.created_at, s.updated_at
         FROM assignments s JOIN exercises e ON e.id = s.exercise_id JOIN users st ON st.id = s.student_id
         LEFT JOIN users ab ON ab.id = s.assigned_by WHERE (",
    );
    qb.push_bind(principal.is_teacher()).push(" OR s.student_id = ").push_bind(principal.id).push(")");
    qb
}

pub async fn load(state: &AppState, principal: &Principal, id: Uuid, tree: &Tree) -> ApiResult<Assignment> {
    let mut qb = select(principal);
    qb.push(" AND s.id = ").push_bind(id);
    let row: AssignmentRow =
        qb.build_query_as().fetch_optional(&state.db).await?.ok_or_else(|| ApiError::not_found("assignment"))?;
    Ok(row.into_api(tree))
}

/// The open assignments of a student (not completed), soonest due first.
pub async fn open_for(
    state: &AppState,
    principal: &Principal,
    student_id: Uuid,
    tree: &Tree,
) -> ApiResult<Vec<Assignment>> {
    let mut qb = select(principal);
    qb.push(" AND s.student_id = ")
        .push_bind(student_id)
        .push(" AND s.status <> 'completed' ORDER BY s.due_on NULLS LAST, s.created_at");
    let rows: Vec<AssignmentRow> = qb.build_query_as().fetch_all(&state.db).await?;
    Ok(rows.into_iter().map(|r| r.into_api(tree)).collect())
}

/// Assigns an exercise to students, skipping those who have it already. Returns the assignment ids, one per student.
pub async fn insert(
    db: &mut PgConnection,
    principal: &Principal,
    exercise_id: Uuid,
    students: &[Uuid],
    due_on: Option<NaiveDate>,
    note: Option<String>,
) -> ApiResult<Vec<Uuid>> {
    let mut ids = Vec::with_capacity(students.len());
    for &student in students {
        let is_student: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND role = 'student')")
                .bind(student)
                .fetch_one(&mut *db)
                .await?;
        if !is_student {
            return Err(ApiError::bad_request(format!("{student} is not a student")));
        }
        let created: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO assignments (id, exercise_id, student_id, assigned_by, note, due_on)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (exercise_id, student_id) DO NOTHING RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(exercise_id)
        .bind(student)
        .bind(principal.id)
        .bind(&note)
        .bind(due_on)
        .fetch_optional(&mut *db)
        .await?;
        let id = match created {
            Some(id) => {
                Event::new("assignment.created", "assignment", id)
                    .student(student)
                    .changes(serde_json::json!({ "exercise_id": exercise_id, "due_on": due_on, "note": note }))
                    .record(&mut *db, principal.into())
                    .await?;
                id
            }
            None => {
                sqlx::query_scalar("SELECT id FROM assignments WHERE exercise_id = $1 AND student_id = $2")
                    .bind(exercise_id)
                    .bind(student)
                    .fetch_one(&mut *db)
                    .await?
            }
        };
        ids.push(id);
    }
    Ok(ids)
}

/// Sets an assignment's status from its latest attempt.
pub async fn refresh_status(db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE assignments s SET status = CASE
           WHEN latest.id IS NULL THEN 'assigned'::assignment_status
           WHEN EXISTS (SELECT 1 FROM attempt_answers aa WHERE aa.attempt_id = latest.id AND aa.correct IS NULL)
             THEN 'submitted'::assignment_status
           ELSE 'completed'::assignment_status END,
           updated_at = now()
         FROM (SELECT (SELECT t.id FROM attempts t WHERE t.assignment_id = $1 ORDER BY t.created_at DESC, t.id DESC
                       LIMIT 1) AS id) latest
         WHERE s.id = $1",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Deserialize, ToSchema)]
pub struct Assign {
    #[serde(default)]
    pub student_ids: Vec<Uuid>,
    /// Groups whose members get it too: those not paused right now.
    #[serde(default)]
    pub group_ids: Vec<Uuid>,
    pub due_on: Option<NaiveDate>,
    /// e.g. "before Thursday's lesson".
    pub note: Option<String>,
}

/// Assign an exercise to students or groups.
///
/// A group's members who are not paused right now each get their own assignment; students who join later don't.
/// Students who already have it keep their assignment (and its due date and note). Returns one assignment per
/// student.
#[utoipa::path(
    post, operation_id = "assignExercise", path = "/v1/exercises/{id}/assignments", tag = "assignments",
    params(("id" = String, Path, description = "Exercise id or slug")), request_body = Assign,
    responses((status = 201, body = Vec<Assignment>), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn assign(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<Assign>,
) -> ApiResult<(StatusCode, Json<Vec<Assignment>>)> {
    principal.require_teacher()?;
    if body.student_ids.is_empty() && body.group_ids.is_empty() {
        return Err(ApiError::bad_request("choose students (student_ids) or groups (group_ids)"));
    }
    let exercise = exercises::load_row(&state, &principal, &id).await?;
    let mut tx = state.db.begin().await?;
    let from_groups = super::groups::active_members(&mut tx, &body.group_ids).await?;
    let students = super::groups::merge(body.student_ids, from_groups);
    if students.is_empty() {
        return Err(ApiError::bad_request("everyone in these groups is paused; nobody to assign it to"));
    }
    let ids = insert(&mut tx, &principal, exercise.id, &students, body.due_on, non_blank(body.note)).await?;
    tx.commit().await?;
    let tree = Tree::load(&state.db).await?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(load(&state, &principal, id, &tree).await?);
    }
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAssignments {
    /// A student's id, or `me`. Students always get only their own.
    pub student: Option<String>,
    /// `assigned`, `submitted`, `completed`, or `open` (not completed).
    pub status: Option<String>,
    /// Exercise id.
    pub exercise: Option<Uuid>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// List assignments.
///
/// Open ones (assigned or submitted) first, soonest due first; then completed ones, newest first.
#[utoipa::path(
    get, operation_id = "listAssignments", path = "/v1/assignments", tag = "assignments", params(ListAssignments),
    responses((status = 200, body = Page<Assignment>), (status = 400, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListAssignments>,
) -> ApiResult<Json<Page<Assignment>>> {
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let mut qb = select(&principal);
    if let Some(student) = query.student.as_deref() {
        let id = super::students::student_id(&principal, student)?;
        qb.push(" AND s.student_id = ").push_bind(id);
    }
    match query.status.as_deref() {
        None => {}
        Some("open") => {
            qb.push(" AND s.status <> 'completed'");
        }
        Some(status) => {
            let status: AssignmentStatus = serde_json::from_value(serde_json::Value::String(status.to_owned()))
                .map_err(|_| ApiError::bad_request("status is assigned, submitted, completed or open"))?;
            qb.push(" AND s.status = ").push_bind(status);
        }
    }
    if let Some(exercise) = query.exercise {
        qb.push(" AND s.exercise_id = ").push_bind(exercise);
    }
    qb.push(
        " ORDER BY s.status = 'completed', CASE WHEN s.status <> 'completed' THEN s.due_on END NULLS LAST,
          s.updated_at DESC, s.id DESC LIMIT ",
    )
    .push_bind(limit + 1)
    .push(" OFFSET ")
    .push_bind(offset);
    let rows: Vec<AssignmentRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let tree = Tree::load(&state.db).await?;
    let items = rows.into_iter().map(|r| r.into_api(&tree)).collect();
    Ok(Json(Page::from_rows(items, limit, offset)))
}

/// Get an assignment.
#[utoipa::path(
    get, operation_id = "getAssignment", path = "/v1/assignments/{id}", tag = "assignments", params(("id" = Uuid, Path)),
    responses((status = 200, body = Assignment), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Assignment>> {
    let tree = Tree::load(&state.db).await?;
    Ok(Json(load(&state, &principal, id, &tree).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateAssignment {
    /// `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<NaiveDate>)]
    pub due_on: Option<Option<NaiveDate>>,
    /// An empty string clears it.
    pub note: Option<String>,
}

/// Update an assignment.
#[utoipa::path(
    patch, operation_id = "updateAssignment", path = "/v1/assignments/{id}", tag = "assignments", params(("id" = Uuid, Path)),
    request_body = UpdateAssignment,
    responses((status = 200, body = Assignment), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateAssignment>,
) -> ApiResult<Json<Assignment>> {
    principal.require_teacher()?;
    let tree = Tree::load(&state.db).await?;
    let current = load(&state, &principal, id, &tree).await?;
    let due_on = body.due_on.unwrap_or(current.due_on);
    let note = body.note.map_or_else(|| current.note.clone(), |n| non_blank(Some(n)));
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE assignments SET due_on = $2, note = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(due_on)
        .bind(&note)
        .execute(&mut *tx)
        .await?;
    let diff = Diff::default().field("due_on", &current.due_on, &due_on).field("note", &current.note, &note);
    if !diff.is_empty() {
        Event::new("assignment.updated", "assignment", id)
            .student(current.student.id)
            .changes(diff.into_value())
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, &principal, id, &tree).await?))
}

/// Withdraw an assignment.
///
/// Only one the student has not attempted yet.
#[utoipa::path(
    delete, operation_id = "deleteAssignment", path = "/v1/assignments/{id}", tag = "assignments", params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody, description = "Attempted"))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    principal.require_teacher()?;
    let tree = Tree::load(&state.db).await?;
    let assignment = load(&state, &principal, id, &tree).await?;
    if assignment.attempts > 0 {
        return Err(ApiError::conflict("the student has attempted it; it stays as part of their history"));
    }
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM assignments WHERE id = $1").bind(id).execute(&mut *tx).await?;
    Event::new("assignment.deleted", "assignment", id)
        .student(assignment.student.id)
        .changes(serde_json::json!({ "exercise_id": assignment.exercise.id }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
