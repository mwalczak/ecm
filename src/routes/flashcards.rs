//! Flash cards shared by everyone, and the trainings each person puts together from them.
use std::collections::HashSet;

use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder, types::Json as Jsonb};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{Page, Paging, vocabulary::schedule};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::{Level, double_option, non_blank},
};

/// The most cards added in one call.
const MAX_IMPORT: usize = 1000;
/// The most cards in one training.
const MAX_TRAINING: i64 = 100;
/// The most trainings a person can save.
const MAX_SAVED: i64 = 50;

/// A flash card, with how well the caller knows it.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Flashcard {
    pub id: Uuid,
    #[schema(example = "Travel")]
    pub topic: String,
    pub level: Option<Level>,
    /// The English side.
    #[schema(example = "boarding pass")]
    pub front: String,
    /// The other side: a translation or an explanation.
    #[schema(example = "karta pokładowa")]
    pub back: String,
    /// An English sentence using it.
    pub example: Option<String>,
    /// How well the caller knows it: 0 (just forgotten) to 5 (well known); `null` if never practised.
    pub stage: Option<i16>,
    /// When the caller should practise it next; `null` if never practised.
    pub due_on: Option<NaiveDate>,
    /// Times the caller practised it, and times they forgot it.
    pub reviews: i32,
    pub lapses: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Cards `c` with the caller's progress `p`; continues with the caller's id and `WHERE true`.
fn select(columns: &str, user: Uuid) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new("SELECT ");
    qb.push(columns)
        .push(" FROM flashcards c LEFT JOIN flashcard_progress p ON p.card_id = c.id AND p.user_id = ")
        .push_bind(user)
        .push(" WHERE true");
    qb
}

const CARD: &str = "c.id, c.topic, c.level, c.front, c.back, c.example, p.stage, p.due_on,
    coalesce(p.reviews, 0) AS reviews, coalesce(p.lapses, 0) AS lapses, c.created_at, c.updated_at";

const NEW: &str = "p.card_id IS NULL";
const DUE: &str = "p.due_on <= current_date";
const HARD: &str = "(p.lapses > 0 AND p.stage < 3)";

async fn load(state: &AppState, principal: &Principal, id: Uuid) -> ApiResult<Flashcard> {
    let mut qb = select(CARD, principal.id);
    qb.push(" AND c.id = ").push_bind(id);
    qb.build_query_as().fetch_optional(&state.db).await?.ok_or_else(|| ApiError::not_found("flash card"))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListFlashcards {
    /// Only this topic (ignoring case).
    pub topic: Option<String>,
    pub level: Option<Level>,
    /// Part of either side.
    pub q: Option<String>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// List flash cards.
///
/// By topic, then alphabetically, with how well the caller knows each.
#[utoipa::path(
    get, operation_id = "listFlashcards", path = "/v1/flashcards", tag = "flashcards", params(ListFlashcards),
    responses((status = 200, body = Page<Flashcard>))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListFlashcards>,
) -> ApiResult<Json<Page<Flashcard>>> {
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let mut qb = select(CARD, principal.id);
    if let Some(topic) = non_blank(query.topic) {
        qb.push(" AND lower(c.topic) = lower(").push_bind(topic).push(")");
    }
    if let Some(level) = query.level {
        qb.push(" AND c.level = ").push_bind(level);
    }
    if let Some(q) = non_blank(query.q) {
        let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        qb.push(" AND (c.front ILIKE ").push_bind(pattern.clone());
        qb.push(" OR c.back ILIKE ").push_bind(pattern).push(")");
    }
    qb.push(" ORDER BY lower(c.topic), lower(c.front), c.id LIMIT ").push_bind(limit + 1);
    qb.push(" OFFSET ").push_bind(offset);
    Ok(Json(Page::from_rows(qb.build_query_as().fetch_all(&state.db).await?, limit, offset)))
}

/// How many cards a topic has at one level, and how many of them the caller has yet to learn.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct FlashcardTopic {
    pub topic: String,
    pub level: Option<Level>,
    pub cards: i64,
    /// Never practised by the caller.
    pub new: i64,
    /// Practised before and due again today or earlier.
    pub due: i64,
    /// Forgotten at least once and not yet well known.
    pub hard: i64,
}

/// List the topics of flash cards.
///
/// One entry per topic and level, so the counts of any choice of topics and levels can be added up.
#[utoipa::path(
    get, operation_id = "listFlashcardTopics", path = "/v1/flashcards/topics", tag = "flashcards",
    responses((status = 200, body = [FlashcardTopic]))
)]
pub async fn topics(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<Vec<FlashcardTopic>>> {
    let mut qb = select(
        &format!(
            "min(c.topic) AS topic, c.level, count(*) AS cards, count(*) FILTER (WHERE {NEW}) AS new,
             count(*) FILTER (WHERE {DUE}) AS due, count(*) FILTER (WHERE {HARD}) AS hard"
        ),
        principal.id,
    );
    qb.push(" GROUP BY lower(c.topic), c.level ORDER BY lower(c.topic), c.level");
    let mut topics: Vec<FlashcardTopic> = qb.build_query_as().fetch_all(&state.db).await?;
    // One spelling per topic, when its levels were added with different capitals.
    for i in 1..topics.len() {
        if topics[i].topic.to_lowercase() == topics[i - 1].topic.to_lowercase() {
            topics[i].topic = topics[i - 1].topic.clone();
        }
    }
    Ok(Json(topics))
}

#[derive(Deserialize, ToSchema)]
pub struct FlashcardInput {
    /// At most 60 characters.
    #[schema(example = "Travel")]
    pub topic: String,
    pub level: Option<Level>,
    /// The English side, at most 300 characters.
    #[schema(example = "boarding pass")]
    pub front: String,
    /// The other side, at most 300 characters. Separate equally good answers with `;` or `/`: when typing, either
    /// is accepted.
    #[schema(example = "karta pokładowa")]
    pub back: String,
    /// An English sentence using it, at most 500 characters.
    pub example: Option<String>,
}

fn text(what: &str, value: String, max: usize) -> ApiResult<String> {
    let value = non_blank(Some(value)).ok_or_else(|| ApiError::bad_request(format!("{what} is required")))?;
    if value.chars().count() > max {
        return Err(ApiError::bad_request(format!("{what} has {max} characters at most")));
    }
    Ok(value)
}

fn example_text(value: Option<String>) -> ApiResult<Option<String>> {
    non_blank(value).map(|v| text("example", v, 500)).transpose()
}

#[derive(Deserialize, ToSchema)]
pub struct AddFlashcards {
    /// 1 to 1000 cards.
    pub cards: Vec<FlashcardInput>,
}

#[derive(Serialize, ToSchema)]
pub struct AddedFlashcards {
    pub created: usize,
    /// Cards that were already there (same topic and front) and now have the new content.
    pub updated: usize,
}

/// Add flash cards.
///
/// Teachers only. A card with the same topic and front (ignoring case) is updated instead, keeping everyone's
/// progress, so the same list can be sent again. All cards are added, or none if one is invalid.
#[utoipa::path(
    post, operation_id = "addFlashcards", path = "/v1/flashcards", tag = "flashcards", request_body = AddFlashcards,
    responses((status = 200, body = AddedFlashcards), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody))
)]
pub async fn add(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<AddFlashcards>,
) -> ApiResult<Json<AddedFlashcards>> {
    principal.require_teacher()?;
    if !(1..=MAX_IMPORT).contains(&body.cards.len()) {
        return Err(ApiError::bad_request(format!("send 1 to {MAX_IMPORT} cards at a time")));
    }
    let mut topics = HashSet::new();
    let (mut created, mut updated) = (0, 0);
    let mut tx = state.db.begin().await?;
    for (i, card) in body.cards.into_iter().enumerate() {
        let numbered = |e| match e {
            ApiError::BadRequest(m) => ApiError::BadRequest(format!("card {}: {m}", i + 1)),
            other => other,
        };
        let topic = text("topic", card.topic, 60).map_err(numbered)?;
        let inserted: bool = sqlx::query_scalar(
            "INSERT INTO flashcards (id, topic, level, front, back, example, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (lower(topic), lower(front)) DO UPDATE
                SET level = excluded.level, front = excluded.front, back = excluded.back, example = excluded.example,
                    updated_at = now()
             RETURNING xmax = 0",
        )
        .bind(Uuid::now_v7())
        .bind(&topic)
        .bind(card.level)
        .bind(text("front", card.front, 300).map_err(numbered)?)
        .bind(text("back", card.back, 300).map_err(numbered)?)
        .bind(example_text(card.example).map_err(numbered)?)
        .bind(principal.id)
        .fetch_one(&mut *tx)
        .await?;
        if inserted {
            created += 1
        } else {
            updated += 1
        }
        topics.insert(topic);
    }
    let mut topics: Vec<String> = topics.into_iter().collect();
    topics.sort();
    // One entry for the whole list; it has no single card to point to.
    Event::new("flashcards.added", "flashcards", Uuid::now_v7())
        .changes(serde_json::json!({ "created": created, "updated": updated, "topics": topics }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(Json(AddedFlashcards { created, updated }))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateFlashcard {
    pub topic: Option<String>,
    /// `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<Level>)]
    pub level: Option<Option<Level>>,
    pub front: Option<String>,
    pub back: Option<String>,
    /// An empty string clears it.
    pub example: Option<String>,
}

/// Update a flash card.
///
/// Teachers only. Everyone's progress on it is kept.
#[utoipa::path(
    patch, operation_id = "updateFlashcard", path = "/v1/flashcards/{id}", tag = "flashcards",
    params(("id" = Uuid, Path)), request_body = UpdateFlashcard,
    responses((status = 200, body = Flashcard), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody, description = "The topic already has a card with this front"))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateFlashcard>,
) -> ApiResult<Json<Flashcard>> {
    principal.require_teacher()?;
    let old = load(&state, &principal, id).await?;
    let topic = body.topic.map(|v| text("topic", v, 60)).transpose()?.unwrap_or_else(|| old.topic.clone());
    let level = body.level.unwrap_or(old.level);
    let front = body.front.map(|v| text("front", v, 300)).transpose()?.unwrap_or_else(|| old.front.clone());
    let back = body.back.map(|v| text("back", v, 300)).transpose()?.unwrap_or_else(|| old.back.clone());
    let example = match body.example {
        Some(v) => example_text(Some(v))?,
        None => old.example.clone(),
    };
    let diff = Diff::default()
        .field("topic", &old.topic, &topic)
        .field("level", &old.level, &level)
        .field("front", &old.front, &front)
        .field("back", &old.back, &back)
        .field("example", &old.example, &example);
    if diff.is_empty() {
        return Ok(Json(old));
    }
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE flashcards SET topic = $2, level = $3, front = $4, back = $5, example = $6, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(&topic)
    .bind(level)
    .bind(&front)
    .bind(&back)
    .bind(&example)
    .execute(&mut *tx)
    .await
    .map_err(|e| match ApiError::from(e) {
        ApiError::Conflict(_) => ApiError::conflict(format!("“{topic}” already has a card “{front}”")),
        other => other,
    })?;
    Event::new("flashcard.updated", "flashcard", id)
        .changes(diff.into_value())
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(Json(load(&state, &principal, id).await?))
}

/// Delete a flash card.
///
/// Teachers only. Everyone's progress on it goes too.
#[utoipa::path(
    delete, operation_id = "deleteFlashcard", path = "/v1/flashcards/{id}", tag = "flashcards",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    principal.require_teacher()?;
    let card = load(&state, &principal, id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM flashcards WHERE id = $1").bind(id).execute(&mut *tx).await?;
    Event::new("flashcard.deleted", "flashcard", id)
        .changes(serde_json::json!({ "topic": card.topic, "front": card.front, "back": card.back }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct FlashcardReview {
    /// Whether the caller knew the card.
    pub remembered: bool,
}

/// Record practising a flash card.
///
/// Counts for the caller only. Remembered: the card moves up a stage and is due again after 1, 3, 7, 14, then 30
/// days. Forgotten: back to stage 0, due again tomorrow.
#[utoipa::path(
    post, operation_id = "reviewFlashcard", path = "/v1/flashcards/{id}/reviews", tag = "flashcards",
    params(("id" = Uuid, Path)), request_body = FlashcardReview,
    responses((status = 200, body = Flashcard), (status = 404, body = ErrorBody))
)]
pub async fn review(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<FlashcardReview>,
) -> ApiResult<Json<Flashcard>> {
    let card = load(&state, &principal, id).await?;
    let (stage, due_on) = schedule(card.stage.unwrap_or(0), body.remembered, Utc::now().date_naive());
    sqlx::query(
        "INSERT INTO flashcard_progress (user_id, card_id, stage, due_on, lapses) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (user_id, card_id) DO UPDATE
            SET stage = excluded.stage, due_on = excluded.due_on, reviews = flashcard_progress.reviews + 1,
                lapses = flashcard_progress.lapses + excluded.lapses, last_reviewed_at = now()",
    )
    .bind(principal.id)
    .bind(id)
    .bind(stage)
    .bind(due_on)
    .bind(i32::from(!body.remembered))
    .execute(&state.db)
    .await?;
    Ok(Json(load(&state, &principal, id).await?))
}

/// Which cards of the chosen topics and levels to practise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardChoice {
    #[default]
    All,
    /// Never practised.
    New,
    /// Practised before and due again today or earlier.
    Due,
    /// Forgotten at least once and not yet well known.
    Hard,
}

/// Which side is the question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// English first.
    #[default]
    Front,
    /// The translation first.
    Back,
    /// Either, at random.
    Mixed,
}

/// How to answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrainingMode {
    /// Turn the card over and say whether you knew it.
    #[default]
    Flip,
    /// Choose the other side out of four.
    Choose,
    /// Type the other side.
    Type,
}

/// What a training is made of.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct TrainingSettings {
    /// Topics to take cards from; empty for all.
    #[serde(default)]
    pub topics: Vec<String>,
    /// Levels to take cards from; empty for all, including cards without a level.
    #[serde(default)]
    pub levels: Vec<Level>,
    #[serde(default)]
    pub cards: CardChoice,
    /// How many cards at most, 1 to 100.
    #[serde(default = "default_count")]
    pub count: i64,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default)]
    pub mode: TrainingMode,
}

fn default_count() -> i64 {
    20
}

impl TrainingSettings {
    fn check(&self) -> ApiResult<()> {
        if !(1..=MAX_TRAINING).contains(&self.count) {
            return Err(ApiError::bad_request(format!("count must be 1 to {MAX_TRAINING}")));
        }
        if self.topics.len() > 200 || self.levels.len() > Level::ALL.len() {
            return Err(ApiError::bad_request("too many topics or levels"));
        }
        Ok(())
    }

    /// Cards in the chosen topics and levels.
    fn select(&self, user: Uuid) -> QueryBuilder<Postgres> {
        let mut qb = select(CARD, user);
        if !self.topics.is_empty() {
            let topics: Vec<String> = self.topics.iter().map(|t| t.trim().to_owned()).collect();
            qb.push(" AND lower(c.topic) IN (SELECT lower(t) FROM unnest(").push_bind(topics).push("::text[]) t)");
        }
        if !self.levels.is_empty() {
            // Compared as text: arrays of the enum would need its array type declared.
            let levels: Vec<String> = self.levels.iter().map(|l| format!("{l:?}")).collect();
            qb.push(" AND c.level::text = ANY(").push_bind(levels).push(")");
        }
        qb
    }
}

/// The cards for one training, in random order.
#[derive(Serialize, ToSchema)]
pub struct Draw {
    /// Empty when no card fits the settings.
    pub cards: Vec<Flashcard>,
    /// Up to 30 other cards from the same topics and levels: wrong options for `choose`.
    pub others: Vec<Flashcard>,
}

/// Draw the cards for a training.
///
/// Picks up to `count` cards that fit the settings, at random. Nothing is recorded until the cards are reviewed with
/// `POST /v1/flashcards/{id}/reviews`.
#[utoipa::path(
    post, operation_id = "drawFlashcards", path = "/v1/flashcards/draw", tag = "flashcards",
    request_body = TrainingSettings,
    responses((status = 200, body = Draw), (status = 400, body = ErrorBody))
)]
pub async fn draw(
    State(state): State<AppState>,
    principal: Principal,
    Json(settings): Json<TrainingSettings>,
) -> ApiResult<Json<Draw>> {
    settings.check()?;
    let mut qb = settings.select(principal.id);
    match settings.cards {
        CardChoice::All => {}
        CardChoice::New => _ = qb.push(" AND ").push(NEW),
        CardChoice::Due => _ = qb.push(" AND ").push(DUE),
        CardChoice::Hard => _ = qb.push(" AND ").push(HARD),
    }
    qb.push(" ORDER BY random() LIMIT ").push_bind(settings.count);
    let cards: Vec<Flashcard> = qb.build_query_as().fetch_all(&state.db).await?;
    let others = if settings.mode == TrainingMode::Choose && !cards.is_empty() {
        let drawn: Vec<Uuid> = cards.iter().map(|c| c.id).collect();
        let mut qb = settings.select(principal.id);
        qb.push(" AND NOT (c.id = ANY(").push_bind(drawn).push(")) ORDER BY random() LIMIT 30");
        qb.build_query_as().fetch_all(&state.db).await?
    } else {
        Vec::new()
    };
    Ok(Json(Draw { cards, others }))
}

/// A training the caller saved.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Training {
    pub id: Uuid,
    #[schema(example = "Travel, 10 minutes")]
    pub name: String,
    #[schema(value_type = TrainingSettings)]
    pub settings: Jsonb<TrainingSettings>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// List your saved trainings, by name.
#[utoipa::path(
    get, operation_id = "listTrainings", path = "/v1/flashcards/trainings", tag = "flashcards",
    responses((status = 200, body = [Training]))
)]
pub async fn trainings(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<Vec<Training>>> {
    let rows = sqlx::query_as(
        "SELECT id, name, settings, created_at, updated_at FROM flashcard_trainings
         WHERE user_id = $1 ORDER BY lower(name)",
    )
    .bind(principal.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize, ToSchema)]
pub struct SaveTraining {
    /// At most 60 characters.
    pub name: String,
    pub settings: TrainingSettings,
}

/// Save a training.
///
/// For the caller only. Saving under a name already used (ignoring case) replaces that training.
#[utoipa::path(
    post, operation_id = "saveTraining", path = "/v1/flashcards/trainings", tag = "flashcards",
    request_body = SaveTraining,
    responses((status = 200, body = Training), (status = 400, body = ErrorBody))
)]
pub async fn save_training(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<SaveTraining>,
) -> ApiResult<Json<Training>> {
    let name = text("name", body.name, 60)?;
    body.settings.check()?;
    let others: i64 =
        sqlx::query_scalar("SELECT count(*) FROM flashcard_trainings WHERE user_id = $1 AND lower(name) <> lower($2)")
            .bind(principal.id)
            .bind(&name)
            .fetch_one(&state.db)
            .await?;
    if others >= MAX_SAVED {
        return Err(ApiError::bad_request(format!("you can save {MAX_SAVED} trainings at most; delete one first")));
    }
    let training = sqlx::query_as(
        "INSERT INTO flashcard_trainings (id, user_id, name, settings) VALUES ($1, $2, $3, $4)
         ON CONFLICT (user_id, lower(name)) DO UPDATE
            SET name = excluded.name, settings = excluded.settings, updated_at = now()
         RETURNING id, name, settings, created_at, updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(principal.id)
    .bind(name)
    .bind(Jsonb(body.settings))
    .fetch_one(&state.db)
    .await?;
    Ok(Json(training))
}

/// Delete one of your saved trainings.
#[utoipa::path(
    delete, operation_id = "deleteTraining", path = "/v1/flashcards/trainings/{id}", tag = "flashcards",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn delete_training(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let deleted = sqlx::query("DELETE FROM flashcard_trainings WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(principal.id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError::not_found("training"));
    }
    Ok(StatusCode::NO_CONTENT)
}
