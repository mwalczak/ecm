use std::collections::{HashMap, HashSet};

use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder, types::Json as Jsonb};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{Page, Paging, UserRef, assignments, exercises};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::Event,
    extract::{Json, Path, Query},
    models::{ItemType, non_blank},
};

#[derive(Clone, Copy, Default, Serialize, ToSchema)]
pub struct Score {
    pub correct: i64,
    pub wrong: i64,
    /// Open answers waiting for the teacher.
    pub pending: i64,
    pub total: i64,
}

/// One answer, with a copy of the item as it was when answered.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Answer {
    #[serde(skip)]
    pub attempt_id: Uuid,
    pub item_id: String,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub item_type: ItemType,
    pub skill: Option<String>,
    pub prompt: String,
    /// What the student answered; for multiple choice, the chosen option's text.
    pub given: String,
    /// `null` until the teacher grades it (open items).
    pub correct: Option<bool>,
    /// The right answer(s): the correct option, the accepted answers, or sample answers.
    #[schema(value_type = Vec<String>)]
    pub expected: Jsonb<Vec<String>>,
    pub explanation: Option<String>,
    pub l1_note: Option<String>,
    /// The teacher's comment on this answer.
    pub feedback: Option<String>,
    /// The student may rewrite this answer (`POST /v1/attempts/{id}/retries`): a written answer the teacher marked
    /// wrong. The new answer goes back to the teacher; this repeats until the teacher accepts it.
    pub can_retry: bool,
    /// Earlier answers to this question in this attempt, oldest first, with the teacher's feedback on each.
    #[schema(value_type = Vec<EarlierTry>)]
    pub earlier_tries: Jsonb<Vec<EarlierTry>>,
}

/// An answer the student later rewrote.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct EarlierTry {
    pub given: String,
    pub feedback: Option<String>,
    /// When it was replaced.
    pub at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct Attempt {
    pub id: Uuid,
    pub assignment_id: Uuid,
    pub exercise_id: Uuid,
    pub exercise_title: String,
    pub student: UserRef,
    pub score: Score,
    /// The teacher's comment on the whole attempt.
    pub feedback: Option<String>,
    pub created_at: DateTime<Utc>,
    /// When the last open answer was graded.
    pub reviewed_at: Option<DateTime<Utc>>,
    pub answers: Vec<Answer>,
}

#[derive(sqlx::FromRow)]
struct AttemptRow {
    id: Uuid,
    assignment_id: Uuid,
    exercise_id: Uuid,
    exercise_title: String,
    student_id: Uuid,
    student_name: Option<String>,
    feedback: Option<String>,
    created_at: DateTime<Utc>,
    reviewed_at: Option<DateTime<Utc>>,
}

fn select(principal: &Principal) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new(
        "SELECT t.id, t.assignment_id, t.exercise_id, e.title AS exercise_title, t.student_id, u.name AS student_name,
                t.feedback, t.created_at, t.reviewed_at
         FROM attempts t JOIN exercises e ON e.id = t.exercise_id JOIN users u ON u.id = t.student_id WHERE (",
    );
    qb.push_bind(principal.is_teacher()).push(" OR t.student_id = ").push_bind(principal.id).push(")");
    qb
}

/// Adds their answers to attempt rows.
async fn with_answers(state: &AppState, rows: Vec<AttemptRow>) -> ApiResult<Vec<Attempt>> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let answers: Vec<Answer> = sqlx::query_as(
        "SELECT attempt_id, item_id, type, skill, prompt, given, correct, expected, explanation, l1_note, feedback,
                (type = 'open' AND correct IS FALSE AND teacher_graded) AS can_retry, tries AS earlier_tries
         FROM attempt_answers WHERE attempt_id = ANY($1) ORDER BY attempt_id, position",
    )
    .bind(&ids)
    .fetch_all(&state.db)
    .await?;
    let mut by_attempt: HashMap<Uuid, Vec<Answer>> = HashMap::new();
    for answer in answers {
        by_attempt.entry(answer.attempt_id).or_default().push(answer);
    }
    Ok(rows
        .into_iter()
        .map(|r| {
            let answers = by_attempt.remove(&r.id).unwrap_or_default();
            let mut score = Score { total: answers.len() as i64, ..Score::default() };
            for a in &answers {
                match a.correct {
                    Some(true) => score.correct += 1,
                    Some(false) => score.wrong += 1,
                    None => score.pending += 1,
                }
            }
            Attempt {
                id: r.id,
                assignment_id: r.assignment_id,
                exercise_id: r.exercise_id,
                exercise_title: r.exercise_title,
                student: UserRef { id: r.student_id, name: r.student_name },
                score,
                feedback: r.feedback,
                created_at: r.created_at,
                reviewed_at: r.reviewed_at,
                answers,
            }
        })
        .collect())
}

async fn load(state: &AppState, principal: &Principal, id: Uuid) -> ApiResult<Attempt> {
    let mut qb = select(principal);
    qb.push(" AND t.id = ").push_bind(id);
    let row: AttemptRow =
        qb.build_query_as().fetch_optional(&state.db).await?.ok_or_else(|| ApiError::not_found("attempt"))?;
    Ok(with_answers(state, vec![row]).await?.remove(0))
}

#[derive(Deserialize, ToSchema)]
pub struct GivenAnswer {
    #[schema(example = "q1")]
    pub item_id: String,
    /// For multiple choice, the option id (or its text); otherwise the typed answer.
    #[schema(example = "c")]
    pub answer: String,
}

#[derive(Deserialize, ToSchema)]
pub struct SubmitAttempt {
    /// Items left out count as unanswered (wrong).
    pub answers: Vec<GivenAnswer>,
}

/// Submit an attempt.
///
/// The student answers an exercise assigned to them, or one from the library (it is then assigned to them). Multiple-choice and gap-fill answers are graded at once and the
/// result shows the right answers, explanations and L1 notes; open answers wait for the teacher. Students can try
/// again: every attempt is kept.
#[utoipa::path(
    post, operation_id = "submitAttempt", path = "/v1/exercises/{id}/attempts", tag = "attempts",
    params(("id" = String, Path, description = "Exercise id or slug")), request_body = SubmitAttempt,
    responses((status = 201, body = Attempt), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn submit(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<SubmitAttempt>,
) -> ApiResult<(StatusCode, Json<Attempt>)> {
    if principal.is_teacher() {
        return Err(ApiError::forbidden("students submit attempts; teachers review them"));
    }
    let exercise = exercises::load_row(&state, &principal, &id).await?;
    // An exercise from the library gets an assignment the first time, so it shows in the student's work and
    // progress like the teacher's ones.
    let mut assigned = state.db.begin().await?;
    let assignment_id =
        assignments::insert(&mut assigned, &principal, exercise.id, &[principal.id], None, None).await?.remove(0);
    assigned.commit().await?;
    let mut given: HashMap<&str, &str> = HashMap::new();
    for a in &body.answers {
        if !exercise.items.0.iter().any(|i| i.id == a.item_id) {
            return Err(ApiError::bad_request(format!("the exercise has no item {:?}", a.item_id)));
        }
        if given.insert(a.item_id.as_str(), a.answer.as_str()).is_some() {
            return Err(ApiError::bad_request(format!("item {:?} is answered twice", a.item_id)));
        }
    }

    let attempt_id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    sqlx::query("INSERT INTO attempts (id, assignment_id, student_id, exercise_id) VALUES ($1, $2, $3, $4)")
        .bind(attempt_id)
        .bind(assignment_id)
        .bind(principal.id)
        .bind(exercise.id)
        .execute(&mut *tx)
        .await?;
    let mut score = Score::default();
    let mut words: Vec<(String, bool)> = Vec::new();
    for (position, item) in exercise.items.0.iter().enumerate() {
        let answer = given.get(item.id.as_str()).copied().unwrap_or("");
        let (text, mut correct) = item.grade(answer);
        // An open item left blank needs no teacher.
        if correct.is_none() && text.is_empty() {
            correct = Some(false);
        }
        if let Some(right) = correct {
            words.push((item.id.clone(), right));
        }
        match correct {
            Some(true) => score.correct += 1,
            Some(false) => score.wrong += 1,
            None => score.pending += 1,
        }
        sqlx::query(
            "INSERT INTO attempt_answers (attempt_id, item_id, position, type, skill, prompt, given, expected,
                                          explanation, l1_note, correct)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(attempt_id)
        .bind(&item.id)
        .bind(position as i32)
        .bind(item.item_type)
        .bind(&item.skill)
        .bind(&item.prompt)
        .bind(&text)
        .bind(Jsonb(item.expected()))
        .bind(&item.explanation)
        .bind(&item.l1_note)
        .bind(correct)
        .execute(&mut *tx)
        .await?;
    }
    score.total = exercise.items.0.len() as i64;
    // Answers to a vocabulary exercise count as practice of those words.
    super::vocabulary::record_answers(&mut tx, principal.id, &words).await?;
    if score.pending == 0 {
        sqlx::query("UPDATE attempts SET reviewed_at = now() WHERE id = $1").bind(attempt_id).execute(&mut *tx).await?;
    }
    assignments::refresh_status(&mut tx, assignment_id).await?;
    Event::new("attempt.submitted", "attempt", attempt_id)
        .student(principal.id)
        .changes(serde_json::json!({
            "exercise_id": exercise.id, "assignment_id": assignment_id,
            "correct": score.correct, "wrong": score.wrong, "pending": score.pending, "total": score.total,
        }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load(&state, &principal, attempt_id).await?)))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAttempts {
    /// A student's id, or `me`. Students always get only their own.
    pub student: Option<String>,
    /// Exercise id.
    pub exercise: Option<Uuid>,
    pub assignment: Option<Uuid>,
    /// `true`: only attempts with open answers waiting for the teacher (the review queue).
    pub pending: Option<bool>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// List attempts.
///
/// Newest first, with their answers.
#[utoipa::path(
    get, operation_id = "listAttempts", path = "/v1/attempts", tag = "attempts", params(ListAttempts),
    responses((status = 200, body = Page<Attempt>), (status = 400, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListAttempts>,
) -> ApiResult<Json<Page<Attempt>>> {
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let mut qb = select(&principal);
    if let Some(student) = query.student.as_deref() {
        qb.push(" AND t.student_id = ").push_bind(super::students::student_id(&principal, student)?);
    }
    if let Some(exercise) = query.exercise {
        qb.push(" AND t.exercise_id = ").push_bind(exercise);
    }
    if let Some(assignment) = query.assignment {
        qb.push(" AND t.assignment_id = ").push_bind(assignment);
    }
    if let Some(pending) = query.pending {
        qb.push(" AND EXISTS (SELECT 1 FROM attempt_answers aa WHERE aa.attempt_id = t.id AND aa.correct IS NULL) = ")
            .push_bind(pending);
    }
    qb.push(" ORDER BY t.created_at DESC, t.id DESC LIMIT ").push_bind(limit + 1).push(" OFFSET ").push_bind(offset);
    let rows: Vec<AttemptRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let attempts = with_answers(&state, rows).await?;
    Ok(Json(Page::from_rows(attempts, limit, offset)))
}

/// Get an attempt.
#[utoipa::path(
    get, operation_id = "getAttempt", path = "/v1/attempts/{id}", tag = "attempts", params(("id" = Uuid, Path)),
    responses((status = 200, body = Attempt), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Attempt>> {
    Ok(Json(load(&state, &principal, id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct AnswerReview {
    pub item_id: String,
    /// Grades an open answer, or overrides an automatic grade (e.g. to accept another right answer).
    pub correct: Option<bool>,
    /// A comment on this answer; an empty string clears it.
    pub feedback: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct ReviewAttempt {
    #[serde(default)]
    pub answers: Vec<AnswerReview>,
    /// A comment on the whole attempt; an empty string clears it.
    pub feedback: Option<String>,
}

/// Review an attempt.
///
/// The teacher (or their agent) grades open answers, overrides automatic grades and leaves feedback. Once no answer
/// waits for grading, the attempt is reviewed and its assignment completed.
#[utoipa::path(
    patch, operation_id = "reviewAttempt", path = "/v1/attempts/{id}", tag = "attempts", params(("id" = Uuid, Path)),
    request_body = ReviewAttempt,
    responses((status = 200, body = Attempt), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn review(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<ReviewAttempt>,
) -> ApiResult<Json<Attempt>> {
    principal.require_teacher()?;
    let attempt = load(&state, &principal, id).await?;
    let mut seen = HashSet::new();
    for review in &body.answers {
        if !attempt.answers.iter().any(|a| a.item_id == review.item_id) {
            return Err(ApiError::bad_request(format!("the attempt has no answer to item {:?}", review.item_id)));
        }
        if !seen.insert(review.item_id.as_str()) {
            return Err(ApiError::bad_request(format!("item {:?} is reviewed twice", review.item_id)));
        }
    }
    let mut tx = state.db.begin().await?;
    let mut changes = serde_json::Map::new();
    for review in body.answers {
        let current = attempt.answers.iter().find(|a| a.item_id == review.item_id).expect("checked above");
        let correct = review.correct.or(current.correct);
        let feedback = review.feedback.map_or_else(|| current.feedback.clone(), |f| non_blank(Some(f)));
        sqlx::query(
            "UPDATE attempt_answers SET correct = $3, feedback = $4, teacher_graded = teacher_graded OR $5
             WHERE attempt_id = $1 AND item_id = $2",
        )
        .bind(id)
        .bind(&review.item_id)
        .bind(correct)
        .bind(&feedback)
        .bind(review.correct.is_some())
        .execute(&mut *tx)
        .await?;
        if correct != current.correct {
            changes
                .insert(review.item_id, serde_json::json!({ "correct": { "from": current.correct, "to": correct } }));
        }
    }
    let feedback = body.feedback.map_or_else(|| attempt.feedback.clone(), |f| non_blank(Some(f)));
    sqlx::query(
        "UPDATE attempts SET feedback = $2,
           reviewed_at = CASE WHEN EXISTS (SELECT 1 FROM attempt_answers WHERE attempt_id = $1 AND correct IS NULL)
                              THEN NULL ELSE coalesce(reviewed_at, now()) END
         WHERE id = $1",
    )
    .bind(id)
    .bind(&feedback)
    .execute(&mut *tx)
    .await?;
    assignments::refresh_status(&mut tx, attempt.assignment_id).await?;
    if !changes.is_empty() || feedback != attempt.feedback {
        Event::new("attempt.reviewed", "attempt", id)
            .student(attempt.student.id)
            .changes(serde_json::json!({ "answers": changes, "feedback_changed": feedback != attempt.feedback }))
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, &principal, id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct RetryAnswer {
    #[schema(example = "q3")]
    pub item_id: String,
    /// The new answer.
    pub answer: String,
}

/// Rewrite an answer.
///
/// A student rewrites a written answer their teacher marked wrong (`can_retry` on the answer). The earlier answer and
/// its feedback are kept in `earlier_tries`; the new one waits for the teacher, so the attempt is back in the review
/// queue. This can repeat until the teacher accepts the answer.
#[utoipa::path(
    post, operation_id = "retryAnswer", path = "/v1/attempts/{id}/retries", tag = "attempts",
    params(("id" = Uuid, Path)), request_body = RetryAnswer,
    responses((status = 200, body = Attempt), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn retry(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<RetryAnswer>,
) -> ApiResult<Json<Attempt>> {
    if principal.is_teacher() {
        return Err(ApiError::forbidden("students rewrite their answers; teachers review them"));
    }
    let attempt = load(&state, &principal, id).await?;
    let answer = attempt
        .answers
        .iter()
        .find(|a| a.item_id == body.item_id)
        .ok_or_else(|| ApiError::bad_request(format!("the attempt has no answer to item {:?}", body.item_id)))?;
    if !answer.can_retry {
        return Err(ApiError::bad_request("only a written answer your teacher marked wrong can be rewritten"));
    }
    let given = non_blank(Some(body.answer)).ok_or_else(|| ApiError::bad_request("answer is required"))?;
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE attempt_answers
         SET tries = tries || jsonb_build_array(jsonb_build_object('given', given, 'feedback', feedback, 'at', now())),
             given = $3, correct = NULL, feedback = NULL, teacher_graded = false
         WHERE attempt_id = $1 AND item_id = $2",
    )
    .bind(id)
    .bind(&body.item_id)
    .bind(&given)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE attempts SET reviewed_at = NULL WHERE id = $1").bind(id).execute(&mut *tx).await?;
    assignments::refresh_status(&mut tx, attempt.assignment_id).await?;
    Event::new("attempt.answer_retried", "attempt", id)
        .student(attempt.student.id)
        .changes(serde_json::json!({ "item_id": body.item_id, "given": { "from": answer.given, "to": given } }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(Json(load(&state, &principal, id).await?))
}
