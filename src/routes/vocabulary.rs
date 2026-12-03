//! Each student's list of words to remember, trained with spaced repetition.
use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{Page, Paging, UserRef, students};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::non_blank,
};

/// Days until the next review after remembering a word at each stage (1 to 5).
const INTERVALS: [u64; 5] = [1, 3, 7, 14, 30];

/// A word on a student's list.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct VocabularyWord {
    pub id: Uuid,
    pub student_id: Uuid,
    #[schema(example = "reluctant")]
    pub word: String,
    pub meaning: Option<String>,
    /// A sentence using the word, e.g. from the reading it came from.
    pub example: Option<String>,
    /// The exercise (reading) the word came from.
    pub exercise_id: Option<Uuid>,
    pub exercise_title: Option<String>,
    /// How well the student knows it: 0 (new or just forgotten) to 5 (well known).
    pub stage: i16,
    /// When to practise it next; due when today or earlier.
    pub due_on: NaiveDate,
    /// Times practised, and times forgotten.
    pub reviews: i32,
    pub lapses: i32,
    pub last_reviewed_at: Option<DateTime<Utc>>,
    #[sqlx(skip)]
    pub added_by: Option<UserRef>,
    #[serde(skip)]
    added_by_id: Option<Uuid>,
    #[serde(skip)]
    added_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl VocabularyWord {
    fn finish(mut self) -> Self {
        self.added_by = UserRef::from_parts(self.added_by_id, self.added_by_name.take());
        self
    }
}

const SELECT: &str =
    "SELECT v.id, v.student_id, v.word, v.meaning, v.example, v.exercise_id, e.title AS exercise_title,
        v.stage, v.due_on, v.reviews, v.lapses, v.last_reviewed_at, v.added_by AS added_by_id,
        u.name AS added_by_name, v.created_at, v.updated_at
    FROM vocabulary v LEFT JOIN exercises e ON e.id = v.exercise_id LEFT JOIN users u ON u.id = v.added_by";

/// The words to train first: forgotten and new ones, then the most often forgotten, then those due soonest.
pub async fn hardest(db: &sqlx::PgPool, student_id: Uuid, limit: i64) -> ApiResult<Vec<VocabularyWord>> {
    let rows: Vec<VocabularyWord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE v.student_id = $1 ORDER BY v.stage, v.lapses DESC, v.due_on, v.created_at DESC LIMIT $2"
    )))
    .bind(student_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(VocabularyWord::finish).collect())
}

/// A word the caller may change: students their own, teachers anyone's.
async fn load(state: &AppState, principal: &Principal, id: Uuid) -> ApiResult<VocabularyWord> {
    let word: VocabularyWord = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE v.id = $1")))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .filter(|w: &VocabularyWord| principal.is_teacher() || w.student_id == principal.id)
        .ok_or_else(|| ApiError::not_found("word"))?;
    Ok(word.finish())
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListVocabulary {
    /// Only words due for practice today, the least known first.
    pub due: Option<bool>,
    /// Part of the word or its meaning.
    pub q: Option<String>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// List a student's vocabulary.
///
/// Newest first, or with `due=true` the words to practise today, least known first.
#[utoipa::path(
    get, operation_id = "listVocabulary", path = "/v1/students/{id}/vocabulary", tag = "vocabulary",
    params(("id" = String, Path, description = "Student id, or `me`"), ListVocabulary),
    responses((status = 200, body = Page<VocabularyWord>), (status = 404, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Query(query): Query<ListVocabulary>,
) -> ApiResult<Json<Page<VocabularyWord>>> {
    let student = students::load(&state, &principal, &id).await?;
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(SELECT);
    qb.push(" WHERE v.student_id = ").push_bind(student.id);
    if let Some(q) = non_blank(query.q) {
        let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        qb.push(" AND (v.word ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR v.meaning ILIKE ")
            .push_bind(pattern)
            .push(")");
    }
    if query.due == Some(true) {
        qb.push(" AND v.due_on <= current_date ORDER BY v.stage, v.due_on, v.lapses DESC, v.id");
    } else {
        qb.push(" ORDER BY v.created_at DESC, v.id DESC");
    }
    qb.push(" LIMIT ").push_bind(limit + 1).push(" OFFSET ").push_bind(offset);
    let rows: Vec<VocabularyWord> = qb.build_query_as().fetch_all(&state.db).await?;
    Ok(Json(Page::from_rows(rows.into_iter().map(VocabularyWord::finish).collect(), limit, offset)))
}

#[derive(Deserialize, ToSchema)]
pub struct AddWord {
    #[schema(example = "reluctant")]
    pub word: String,
    /// A short explanation in simple English, or a translation.
    pub meaning: Option<String>,
    /// A sentence using the word.
    pub example: Option<String>,
    /// The exercise (reading) the word came from.
    pub exercise_id: Option<Uuid>,
}

fn check_word(word: String) -> ApiResult<String> {
    let word = non_blank(Some(word)).ok_or_else(|| ApiError::bad_request("word is required"))?;
    if word.chars().count() > 100 {
        return Err(ApiError::bad_request("a word or phrase has 100 characters at most"));
    }
    Ok(word)
}

/// Add a word to a student's vocabulary.
///
/// Students add to their own list; teachers to any student's. New words are due for practice at once. A word already
/// on the list (ignoring case) is a 409.
#[utoipa::path(
    post, operation_id = "addVocabulary", path = "/v1/students/{id}/vocabulary", tag = "vocabulary",
    params(("id" = String, Path, description = "Student id, or `me`")), request_body = AddWord,
    responses((status = 201, body = VocabularyWord), (status = 400, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody, description = "Already on the list"))
)]
pub async fn add(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<AddWord>,
) -> ApiResult<(StatusCode, Json<VocabularyWord>)> {
    let student = students::load(&state, &principal, &id).await?;
    let word = check_word(body.word)?;
    if let Some(exercise_id) = body.exercise_id {
        super::exercises::load_row(&state, &principal, &exercise_id.to_string()).await?;
    }
    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "INSERT INTO vocabulary (id, student_id, word, meaning, example, exercise_id, added_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(student.id)
    .bind(&word)
    .bind(non_blank(body.meaning))
    .bind(non_blank(body.example))
    .bind(body.exercise_id)
    .bind(principal.id)
    .execute(&mut *tx)
    .await
    .map_err(|e| match ApiError::from(e) {
        ApiError::Conflict(_) => ApiError::conflict(format!("“{word}” is already on the list")),
        other => other,
    })?;
    Event::new("vocabulary.added", "vocabulary", id)
        .changes(serde_json::json!({ "student_id": student.id, "word": word, "exercise_id": body.exercise_id }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load(&state, &principal, id).await?)))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateWord {
    pub word: Option<String>,
    /// An empty string clears it.
    pub meaning: Option<String>,
    /// An empty string clears it.
    pub example: Option<String>,
}

/// Update a word.
#[utoipa::path(
    patch, operation_id = "updateVocabulary", path = "/v1/vocabulary/{id}", tag = "vocabulary",
    params(("id" = Uuid, Path)), request_body = UpdateWord,
    responses((status = 200, body = VocabularyWord), (status = 400, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateWord>,
) -> ApiResult<Json<VocabularyWord>> {
    let current = load(&state, &principal, id).await?;
    let word = body.word.map(check_word).transpose()?.unwrap_or_else(|| current.word.clone());
    let text = |new: Option<String>, old: &Option<String>| new.map_or_else(|| old.clone(), |v| non_blank(Some(v)));
    let meaning = text(body.meaning, &current.meaning);
    let example = text(body.example, &current.example);
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE vocabulary SET word = $2, meaning = $3, example = $4, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(&word)
        .bind(&meaning)
        .bind(&example)
        .execute(&mut *tx)
        .await
        .map_err(|e| match ApiError::from(e) {
            ApiError::Conflict(_) => ApiError::conflict(format!("“{word}” is already on the list")),
            other => other,
        })?;
    let diff = Diff::default().field("word", &current.word, &word).field("meaning", &current.meaning, &meaning).field(
        "example",
        &current.example,
        &example,
    );
    if !diff.is_empty() {
        Event::new("vocabulary.updated", "vocabulary", id)
            .changes(diff.into_value())
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, &principal, id).await?))
}

/// Remove a word.
#[utoipa::path(
    delete, operation_id = "deleteVocabulary", path = "/v1/vocabulary/{id}", tag = "vocabulary",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let word = load(&state, &principal, id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM vocabulary WHERE id = $1").bind(id).execute(&mut *tx).await?;
    Event::new("vocabulary.removed", "vocabulary", id)
        .changes(serde_json::json!({ "student_id": word.student_id, "word": word.word }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct Review {
    /// Whether the student remembered the word.
    pub remembered: bool,
}

/// The stage and next review date after a review.
fn schedule(stage: i16, remembered: bool, today: NaiveDate) -> (i16, NaiveDate) {
    if !remembered {
        return (0, today + Days::new(1));
    }
    let stage = (stage + 1).min(5);
    (stage, today + Days::new(INTERVALS[(stage - 1) as usize]))
}

/// Record a practice of a word.
///
/// Remembered: the word moves up a stage and comes back after 1, 3, 7, 14, then 30 days. Forgotten: back to stage 0,
/// due again tomorrow.
#[utoipa::path(
    post, operation_id = "reviewVocabulary", path = "/v1/vocabulary/{id}/reviews", tag = "vocabulary",
    params(("id" = Uuid, Path)), request_body = Review,
    responses((status = 200, body = VocabularyWord), (status = 404, body = ErrorBody))
)]
pub async fn review(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<Review>,
) -> ApiResult<Json<VocabularyWord>> {
    let word = load(&state, &principal, id).await?;
    let (stage, due_on) = schedule(word.stage, body.remembered, Utc::now().date_naive());
    sqlx::query(
        "UPDATE vocabulary SET stage = $2, due_on = $3, reviews = reviews + 1, lapses = lapses + $4,
                last_reviewed_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(stage)
    .bind(due_on)
    .bind(i32::from(!body.remembered))
    .execute(&state.db)
    .await?;
    Ok(Json(load(&state, &principal, id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaced_repetition() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(schedule(0, true, today), (1, NaiveDate::from_ymd_opt(2026, 12, 4).unwrap()));
        assert_eq!(schedule(2, true, today), (3, NaiveDate::from_ymd_opt(2026, 12, 10).unwrap()));
        assert_eq!(schedule(5, true, today), (5, NaiveDate::from_ymd_opt(2027, 1, 2).unwrap()));
        assert_eq!(schedule(4, false, today), (0, NaiveDate::from_ymd_opt(2026, 12, 4).unwrap()));
    }
}
