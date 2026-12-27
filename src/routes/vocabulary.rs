//! Each student's list of words to remember, trained with spaced repetition.
use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{
    Page, Paging, UserRef,
    exercises::{CreateExercise, Exercise, insert_exercise},
    students,
};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    items::{ItemInput, OptionInput},
    models::{ItemType, Level, non_blank},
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
pub(super) fn schedule(stage: i16, remembered: bool, today: NaiveDate) -> (i16, NaiveDate) {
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

/// Item ids in vocabulary exercises: `v-<word id>`, so answers can count as practice of the word.
const ITEM_PREFIX: &str = "v-";

#[derive(Deserialize, ToSchema)]
pub struct CreateVocabularyExercise {
    /// How many words, 1 to 30 (default 10). The least practised words are chosen, at random among equals.
    pub count: Option<i64>,
    pub due_on: Option<NaiveDate>,
    pub note: Option<String>,
}

/// Make an exercise from a student's vocabulary.
///
/// Takes the `count` words practised the fewest times so far (ties at random) and makes one question per word: the
/// word's example sentence with a gap, choosing the word for its meaning, or writing a sentence with it. The exercise
/// is assigned to the student, in the `vocabulary` category at their level. Answering it counts as practising the
/// words, as flash cards do: right moves a word up, wrong sends it back to tomorrow.
#[utoipa::path(
    post, operation_id = "createVocabularyExercise", path = "/v1/students/{id}/vocabulary/exercises",
    tag = "vocabulary", params(("id" = String, Path, description = "Student id, or `me`")),
    request_body = CreateVocabularyExercise,
    responses((status = 201, body = Exercise), (status = 400, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn create_exercise(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<CreateVocabularyExercise>,
) -> ApiResult<(StatusCode, Json<Exercise>)> {
    let student = students::load(&state, &principal, &id).await?;
    let count = body.count.unwrap_or(10);
    if !(1..=30).contains(&count) {
        return Err(ApiError::bad_request("count must be 1 to 30"));
    }
    let all: Vec<VocabularyWord> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE v.student_id = $1 ORDER BY v.reviews, random()")))
            .bind(student.id)
            .fetch_all(&state.db)
            .await?;
    if all.is_empty() {
        return Err(ApiError::bad_request("the vocabulary list is empty: add some words first"));
    }
    let chosen = &all[..all.len().min(count as usize)];
    let others: Vec<&str> = all.iter().map(|w| w.word.as_str()).collect();
    let mut pick = |n: usize| (rand::random::<u64>() % n as u64) as usize;
    let items: Vec<ItemInput> = chosen.iter().map(|w| question(w, &others, &mut pick)).collect();
    let word_bank = bank(&items, &others, &mut pick);
    let most = chosen.iter().map(|w| w.reviews).max().unwrap_or(0);
    let exercise = CreateExercise {
        category: "vocabulary".to_owned(),
        slug: None,
        level: student.level.unwrap_or(Level::B1),
        level_max: None,
        title: format!("My words: {} to practise", chosen.len()),
        description: Some("Words from your vocabulary list that you have practised least.".to_owned()),
        passage: None,
        media_url: None,
        key_words: Vec::new(),
        word_bank,
        shared: Some(false),
        l1: None,
        items,
        rationale: Some(format!(
            "Made from the vocabulary list: the {} least practised words (practised at most {most} times so far).",
            chosen.len()
        )),
        assign_to: vec![student.id],
        assign_to_groups: Vec::new(),
        due_on: body.due_on,
        note: body.note,
    };
    Ok((StatusCode::CREATED, Json(insert_exercise(&state, &principal, exercise).await?)))
}

/// One question about a word: its example with a gap, choosing it by its meaning among the student's other words, or
/// (with neither) using it in a sentence. `pick(n)` returns a random index below `n`.
fn question(w: &VocabularyWord, words: &[&str], pick: &mut dyn FnMut(usize) -> usize) -> ItemInput {
    let explanation = Some(match &w.meaning {
        Some(m) => format!("“{}”: {m}", w.word),
        None => format!("“{}”", w.word),
    });
    let item = |item_type, prompt: String| ItemInput {
        id: Some(format!("{ITEM_PREFIX}{}", w.id)),
        item_type,
        skill: Some("vocabulary".to_owned()),
        prompt,
        options: Vec::new(),
        correct_option_id: None,
        answers: Vec::new(),
        hint: None,
        explanation: explanation.clone(),
        l1_note: None,
    };
    if let Some((gapped, found)) = w.example.as_deref().and_then(|e| gap(e, &w.word)) {
        // Graded ignoring case, so the word as written in the sentence is enough.
        let answers = vec![found];
        let hint = w.meaning.clone().or_else(|| first_letter(&w.word));
        return ItemInput { answers, hint, ..item(ItemType::GapFill, format!("Complete the sentence: {gapped}")) };
    }
    if let Some(meaning) = &w.meaning {
        let lower = w.word.to_lowercase();
        let mut pool: Vec<&str> = words.iter().copied().filter(|o| o.to_lowercase() != lower).collect();
        let mut options = vec![w.word.clone()];
        while options.len() < 4 && !pool.is_empty() {
            options.push(pool.swap_remove(pick(pool.len())).to_owned());
        }
        if options.len() == 1 {
            return ItemInput {
                answers: vec![w.word.clone()],
                hint: first_letter(&w.word),
                ..item(ItemType::GapFill, format!("Write the word or phrase that means “{meaning}”."))
            };
        }
        let correct = pick(options.len());
        options.swap(0, correct);
        let correct_option_id = Some(((b'a' + correct as u8) as char).to_string());
        return ItemInput {
            options: options.into_iter().map(|text| OptionInput { id: None, text }).collect(),
            correct_option_id,
            ..item(ItemType::MultipleChoice, format!("Which means “{meaning}”?"))
        };
    }
    ItemInput {
        answers: vec![format!("(A sentence using “{}”.)", w.word)],
        ..item(ItemType::Open, format!("Write a sentence with “{}”.", w.word))
    }
}

/// The words for the gaps, plus up to three of the student's other words so the last gap isn't a giveaway, shuffled.
fn bank(items: &[ItemInput], words: &[&str], pick: &mut dyn FnMut(usize) -> usize) -> Vec<String> {
    let mut bank: Vec<String> = items
        .iter()
        .filter(|i| matches!(i.item_type, ItemType::GapFill))
        .filter_map(|i| i.answers.first().cloned())
        .collect();
    if bank.is_empty() {
        return bank;
    }
    let mut extra: Vec<&str> =
        words.iter().copied().filter(|w| !bank.iter().any(|b| b.to_lowercase() == w.to_lowercase())).collect();
    for _ in 0..3 {
        if extra.is_empty() {
            break;
        }
        bank.push(extra.swap_remove(pick(extra.len())).to_owned());
    }
    for i in (1..bank.len()).rev() {
        bank.swap(i, pick(i + 1));
    }
    bank
}

fn first_letter(word: &str) -> Option<String> {
    let first = word.chars().next()?;
    Some(format!("It starts with “{first}” ({} letters).", word.chars().filter(|c| c.is_alphabetic()).count()))
}

/// The sentence with the word (whole word, ignoring case) replaced by a gap, and the word as written there.
fn gap(sentence: &str, word: &str) -> Option<(String, String)> {
    let target = word.trim().to_lowercase();
    let len = word.trim().len();
    if target.is_empty() {
        return None;
    }
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
    for (i, _) in sentence.char_indices() {
        let Some(candidate) = sentence.get(i..i + len) else { continue };
        if candidate.to_lowercase() == target
            && !is_word(sentence[..i].chars().next_back())
            && !is_word(sentence[i + len..].chars().next())
        {
            return Some((format!("{}___{}", &sentence[..i], &sentence[i + len..]), candidate.to_owned()));
        }
    }
    None
}

/// Counts the answers to a vocabulary exercise as practice of its words (a student's own words only).
pub async fn record_answers(
    db: &mut sqlx::PgConnection,
    student_id: Uuid,
    answers: &[(String, bool)],
) -> ApiResult<()> {
    let today = Utc::now().date_naive();
    for (item_id, remembered) in answers {
        let Some(id) = item_id.strip_prefix(ITEM_PREFIX).and_then(|id| Uuid::parse_str(id).ok()) else { continue };
        let stage: Option<i16> = sqlx::query_scalar("SELECT stage FROM vocabulary WHERE id = $1 AND student_id = $2")
            .bind(id)
            .bind(student_id)
            .fetch_optional(&mut *db)
            .await?;
        let Some(stage) = stage else { continue };
        let (stage, due_on) = schedule(stage, *remembered, today);
        sqlx::query(
            "UPDATE vocabulary SET stage = $2, due_on = $3, reviews = reviews + 1, lapses = lapses + $4,
                    last_reviewed_at = now()
             WHERE id = $1",
        )
        .bind(id)
        .bind(stage)
        .bind(due_on)
        .bind(i32::from(!remembered))
        .execute(&mut *db)
        .await?;
    }
    Ok(())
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

    #[test]
    fn gaps_take_the_whole_word() {
        let s = "Parts of it are Solemn, but solemnly so.";
        assert_eq!(gap(s, "solemn"), Some(("Parts of it are ___, but solemnly so.".into(), "Solemn".into())));
        assert_eq!(gap("Hold your ground.", "hold your ground"), Some(("___.".into(), "Hold your ground".into())));
        assert_eq!(gap("Ungrounded.", "ground"), None);
    }
}
