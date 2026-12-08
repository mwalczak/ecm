use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder, types::Json as Jsonb};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{
    Page, Paging, UserRef, assignments,
    categories::{CategoryRef, Tree},
};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    items::{self, Item, ItemInput},
    models::{Level, double_option, is_slug, language_code, non_blank},
};

#[derive(Serialize, ToSchema)]
pub struct Exercise {
    pub id: Uuid,
    /// Optional stable name, e.g. `cleft-c1`.
    pub slug: Option<String>,
    pub category: CategoryRef,
    /// The level, or the lower end of the range `level`–`level_max`.
    pub level: Level,
    pub level_max: Option<Level>,
    pub title: String,
    pub description: Option<String>,
    /// A reading text or listening transcript the items refer to.
    pub passage: Option<String>,
    /// Audio or video, e.g. for listening.
    pub media_url: Option<String>,
    /// Words in the `passage` worth learning at this level, with their meaning. Apps highlight them, and students can
    /// add them to their vocabulary list.
    pub key_words: Vec<KeyWord>,
    /// Words for the gaps: apps show them as chips students drag or tap into gap-fill answers instead of typing.
    /// Shown to students before they answer, so it may hold extra words that fit no gap.
    pub word_bank: Vec<String>,
    /// The language the items' `l1_note`s are written for, e.g. `pl`.
    pub l1: Option<String>,
    pub items: Vec<Item>,
    /// True when answers, explanations and L1 notes are left out: for students, until they submit an attempt.
    pub answers_hidden: bool,
    /// In the library: every student can see and do it. Students' own exercises and vocabulary quizzes are private.
    pub shared: bool,
    /// For students: it is assigned to them or they made it (otherwise they found it in the library).
    pub mine: bool,
    /// Why the exercise was made, e.g. which mistakes it targets. Only for teachers and the author.
    pub rationale: Option<String>,
    pub author: Option<UserRef>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
pub struct ExerciseRow {
    pub id: Uuid,
    pub slug: Option<String>,
    pub category_id: Uuid,
    pub level: Level,
    pub level_max: Option<Level>,
    pub title: String,
    pub description: Option<String>,
    pub passage: Option<String>,
    pub media_url: Option<String>,
    pub key_words: Jsonb<Vec<KeyWord>>,
    pub word_bank: Jsonb<Vec<String>>,
    pub l1: Option<String>,
    pub items: Jsonb<Vec<Item>>,
    pub rationale: Option<String>,
    pub author_id: Option<Uuid>,
    pub author_name: Option<String>,
    /// Whether the caller may see the answers.
    pub revealed: bool,
    pub shared: bool,
    pub mine: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ExerciseRow {
    pub fn into_api(self, tree: &Tree) -> Exercise {
        let items = match self.revealed {
            true => self.items.0,
            false => self.items.0.iter().map(Item::redacted).collect(),
        };
        Exercise {
            id: self.id,
            slug: self.slug,
            category: tree.reference(self.category_id),
            level: self.level,
            level_max: self.level_max,
            title: self.title,
            description: self.description,
            passage: self.passage,
            media_url: self.media_url,
            key_words: self.key_words.0,
            word_bank: self.word_bank.0,
            l1: self.l1,
            items,
            answers_hidden: !self.revealed,
            shared: self.shared,
            mine: self.mine,
            rationale: self.rationale,
            author: UserRef::from_parts(self.author_id, self.author_name),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Exercises the caller can see: teachers all of them; students the shared ones, the ones they made and the ones
/// assigned to them. Answers are revealed to teachers, to the author, and to students who have submitted an attempt.
fn select(principal: &Principal) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new(
        "SELECT e.id, e.slug, e.category_id, e.level, e.level_max, e.title, e.description, e.passage, e.media_url,
                e.key_words, e.word_bank, e.l1, e.items, e.author_id, u.name AS author_name, e.created_at, e.updated_at,
                e.shared, CASE WHEN ",
    );
    qb.push_bind(principal.is_teacher())
        .push(" OR coalesce(e.author_id = ")
        .push_bind(principal.id)
        .push(", false) THEN e.rationale END AS rationale, (coalesce(e.author_id = ")
        .push_bind(principal.id)
        .push(", false) OR EXISTS (SELECT 1 FROM assignments a WHERE a.exercise_id = e.id AND a.student_id = ")
        .push_bind(principal.id)
        .push(")) AS mine, (");
    qb.push_bind(principal.is_teacher())
        .push(" OR coalesce(e.author_id = ")
        .push_bind(principal.id)
        .push(", false) OR EXISTS (SELECT 1 FROM attempts t WHERE t.exercise_id = e.id AND t.student_id = ")
        .push_bind(principal.id)
        .push(")) AS revealed FROM exercises e LEFT JOIN users u ON u.id = e.author_id WHERE (e.shared OR ")
        .push_bind(principal.is_teacher())
        .push(" OR coalesce(e.author_id = ")
        .push_bind(principal.id)
        .push(", false) OR EXISTS (SELECT 1 FROM assignments a WHERE a.exercise_id = e.id AND a.student_id = ")
        .push_bind(principal.id)
        .push("))");
    qb
}

/// Loads an exercise the caller can see, by id or slug.
pub async fn load_row(state: &AppState, principal: &Principal, id_or_slug: &str) -> ApiResult<ExerciseRow> {
    let mut qb = select(principal);
    match Uuid::parse_str(id_or_slug.trim()) {
        Ok(id) => qb.push(" AND e.id = ").push_bind(id),
        Err(_) => qb.push(" AND e.slug = ").push_bind(id_or_slug.trim().to_lowercase()),
    };
    qb.build_query_as().fetch_optional(&state.db).await?.ok_or_else(|| ApiError::not_found("exercise"))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListExercises {
    /// Category id or slug; includes its subcategories.
    pub category: Option<String>,
    /// Exercises for this level (including ranges that cover it).
    pub level: Option<Level>,
    /// Author id, or `me`.
    pub author: Option<String>,
    /// Exercises assigned to this student (teachers).
    pub student: Option<Uuid>,
    /// `true`: only the caller's own and assigned ones; `false`: only the library ones that aren't.
    pub mine: Option<bool>,
    /// Only shared (library) exercises, or only private ones.
    pub shared: Option<bool>,
    /// Part of the title.
    pub q: Option<String>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// List exercises.
///
/// Newest first. Teachers see all exercises; students the library (shared exercises), the ones they made and the
/// ones assigned to them.
#[utoipa::path(
    get, operation_id = "listExercises", path = "/v1/exercises", tag = "exercises", params(ListExercises),
    responses((status = 200, body = Page<Exercise>), (status = 404, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListExercises>,
) -> ApiResult<Json<Page<Exercise>>> {
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let tree = Tree::load(&state.db).await?;
    let mut qb = select(&principal);
    if let Some(category) = &query.category {
        qb.push(" AND e.category_id = ANY(").push_bind(tree.subtree(tree.resolve(category)?.id)).push(")");
    }
    if let Some(level) = query.level {
        qb.push(" AND e.level <= ").push_bind(level).push(" AND coalesce(e.level_max, e.level) >= ").push_bind(level);
    }
    if let Some(author) = query.author.as_deref() {
        let author = match author {
            "me" => principal.id,
            id => Uuid::parse_str(id).map_err(|_| ApiError::bad_request("author is a user id or `me`"))?,
        };
        qb.push(" AND e.author_id = ").push_bind(author);
    }
    if let Some(student) = query.student {
        qb.push(" AND EXISTS (SELECT 1 FROM assignments s WHERE s.exercise_id = e.id AND s.student_id = ")
            .push_bind(student)
            .push(")");
    }
    if let Some(mine) = query.mine {
        qb.push(" AND (coalesce(e.author_id = ")
            .push_bind(principal.id)
            .push(", false) OR EXISTS (SELECT 1 FROM assignments m WHERE m.exercise_id = e.id AND m.student_id = ")
            .push_bind(principal.id)
            .push(")) = ")
            .push_bind(mine);
    }
    if let Some(shared) = query.shared {
        qb.push(" AND e.shared = ").push_bind(shared);
    }
    if let Some(q) = non_blank(query.q) {
        let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        qb.push(" AND e.title ILIKE ").push_bind(pattern);
    }
    qb.push(" ORDER BY e.created_at DESC, e.id DESC LIMIT ").push_bind(limit + 1).push(" OFFSET ").push_bind(offset);
    let rows: Vec<ExerciseRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let exercises = rows.into_iter().map(|r| r.into_api(&tree)).collect();
    Ok(Json(Page::from_rows(exercises, limit, offset)))
}

#[derive(Deserialize, ToSchema)]
pub struct CreateExercise {
    /// Category id or slug.
    #[schema(example = "conditionals")]
    pub category: String,
    /// Optional stable name, e.g. `third-conditional-c1`.
    pub slug: Option<String>,
    pub level: Level,
    /// For a range, e.g. `level` C1 and `level_max` C2.
    pub level_max: Option<Level>,
    #[schema(example = "Third conditional: regrets")]
    pub title: String,
    pub description: Option<String>,
    pub passage: Option<String>,
    pub media_url: Option<String>,
    /// Words in the passage worth learning at this level (up to 50), e.g. `[{"word": "reluctant", "meaning": "not
    /// wanting to do something"}]`. Use the form found in the passage, so apps can highlight it.
    #[serde(default)]
    pub key_words: Vec<KeyWord>,
    /// Words students drag or tap into the gaps instead of typing (up to 40): usually the gap-fill answers, plus a
    /// few that fit no gap so the last one isn't a giveaway. Students see them before answering.
    #[serde(default)]
    pub word_bank: Vec<String>,
    /// The language of the items' `l1_note`s, e.g. `pl`.
    pub l1: Option<String>,
    pub items: Vec<ItemInput>,
    /// Why this exercise, e.g. "missed 4 of 6 third-conditional items last week".
    pub rationale: Option<String>,
    /// Teachers: student ids to assign it to right away. A student's own exercise is always assigned to them.
    #[serde(default)]
    pub assign_to: Vec<Uuid>,
    /// Teachers: groups whose members (not paused) get it right away.
    #[serde(default)]
    pub assign_to_groups: Vec<Uuid>,
    /// For the assignments made with `assign_to`.
    pub due_on: Option<NaiveDate>,
    /// For the assignments made with `assign_to`, e.g. "before Thursday's lesson".
    pub note: Option<String>,
    /// Teachers: put it in the library, where every student can find and do it (default `true`). Students'
    /// exercises are always private.
    pub shared: Option<bool>,
}

/// The validated fields of an exercise.
pub struct Fields {
    pub category_id: Uuid,
    pub slug: Option<String>,
    pub level: Level,
    pub level_max: Option<Level>,
    pub title: String,
    pub description: Option<String>,
    pub passage: Option<String>,
    pub media_url: Option<String>,
    pub key_words: Vec<KeyWord>,
    pub word_bank: Vec<String>,
    pub l1: Option<String>,
    pub items: Vec<Item>,
    pub rationale: Option<String>,
}

/// Trims the word bank and drops empty and repeated words (same case: "May" and "may" can both be needed).
pub fn check_word_bank(words: Vec<String>) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for word in words.into_iter().filter_map(|w| non_blank(Some(w))) {
        if word.chars().count() > 60 {
            return Err(ApiError::bad_request(format!("word bank: too long (60 characters at most): {word}")));
        }
        if !out.contains(&word) {
            out.push(word);
        }
    }
    if out.len() > 40 {
        return Err(ApiError::bad_request("at most 40 words in the word bank"));
    }
    Ok(out)
}

/// A word worth learning in a reading, and what it means.
#[derive(Serialize, Deserialize, ToSchema, Clone, Debug, PartialEq)]
pub struct KeyWord {
    /// As it appears in the passage, e.g. `reluctant` or `look forward to`.
    pub word: String,
    /// A short explanation in simple English (or a translation).
    pub meaning: Option<String>,
}

/// Trims key words, drops empty and repeated ones (ignoring case) and checks the sizes.
pub fn check_key_words(words: Vec<KeyWord>) -> ApiResult<Vec<KeyWord>> {
    let mut out: Vec<KeyWord> = Vec::new();
    for w in words {
        let Some(word) = non_blank(Some(w.word)) else { continue };
        if word.chars().count() > 60 {
            return Err(ApiError::bad_request(format!("key word too long (60 characters at most): {word}")));
        }
        if out.iter().any(|o| o.word.to_lowercase() == word.to_lowercase()) {
            continue;
        }
        out.push(KeyWord { word, meaning: non_blank(w.meaning) });
    }
    if out.len() > 50 {
        return Err(ApiError::bad_request("at most 50 key words"));
    }
    Ok(out)
}

pub fn check_slug(slug: Option<String>) -> ApiResult<Option<String>> {
    let slug = non_blank(slug).map(|s| s.to_lowercase());
    if slug.as_deref().is_some_and(|s| !is_slug(s) || Uuid::parse_str(s).is_ok()) {
        return Err(ApiError::bad_request(
            "invalid slug: lowercase letters and digits in dash-separated words, e.g. `cleft-c1`",
        ));
    }
    Ok(slug)
}

impl Fields {
    pub fn check(&self) -> ApiResult<()> {
        if self.level_max.is_some_and(|max| max < self.level) {
            return Err(ApiError::bad_request("level_max must not be below level"));
        }
        if self.media_url.as_deref().is_some_and(|u| !(u.starts_with("https://") || u.starts_with("http://"))) {
            return Err(ApiError::bad_request("media_url must be an http(s) URL"));
        }
        Ok(())
    }

    /// Inserts or updates the exercise and logs it.
    pub async fn save(
        &self,
        db: &mut sqlx::PgConnection,
        id: Uuid,
        author_id: Option<Uuid>,
        principal: &Principal,
    ) -> ApiResult<()> {
        sqlx::query(
            "INSERT INTO exercises (id, category_id, slug, level, level_max, title, description, passage, media_url, l1,
                                    items, rationale, author_id, key_words, word_bank)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(id)
        .bind(self.category_id)
        .bind(&self.slug)
        .bind(self.level)
        .bind(self.level_max)
        .bind(&self.title)
        .bind(&self.description)
        .bind(&self.passage)
        .bind(&self.media_url)
        .bind(&self.l1)
        .bind(Jsonb(&self.items))
        .bind(&self.rationale)
        .bind(author_id)
        .bind(Jsonb(&self.key_words))
        .bind(Jsonb(&self.word_bank))
        .execute(&mut *db)
        .await
        .map_err(|e| match ApiError::from(e) {
            ApiError::Conflict(_) => ApiError::conflict(format!("an exercise with slug {:?} already exists", self.slug)),
            other => other,
        })?;
        Event::new("exercise.created", "exercise", id)
            .changes(serde_json::json!({
                "category_id": self.category_id, "slug": self.slug, "level": self.level, "level_max": self.level_max,
                "title": self.title, "items": self.items.len(), "key_words": self.key_words.len(),
            }))
            .record(&mut *db, principal.into())
            .await?;
        Ok(())
    }
}

/// Create an exercise.
///
/// Teachers create exercises for anyone and can assign them at once with `assign_to`. Students (or their agents)
/// create exercises for themselves: those are assigned to them and visible only to them and the teacher. Teachers'
/// exercises go to the library for every student unless `shared` is `false`.
#[utoipa::path(
    post, operation_id = "createExercise", path = "/v1/exercises", tag = "exercises", request_body = CreateExercise,
    responses((status = 201, body = Exercise), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 409, body = ErrorBody, description = "Slug taken"))
)]
pub async fn create(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<CreateExercise>,
) -> ApiResult<(StatusCode, Json<Exercise>)> {
    Ok((StatusCode::CREATED, Json(insert_exercise(&state, &principal, body).await?)))
}

/// Creates an exercise and its assignments, as `POST /v1/exercises` does.
pub async fn insert_exercise(state: &AppState, principal: &Principal, body: CreateExercise) -> ApiResult<Exercise> {
    let students = match principal.is_teacher() {
        true => body.assign_to.clone(),
        false if body.assign_to.iter().all(|&s| s == principal.id) && body.assign_to_groups.is_empty() => {
            vec![principal.id]
        }
        false => return Err(ApiError::forbidden("students can only assign exercises to themselves")),
    };
    let tree = Tree::load(&state.db).await?;
    let fields = Fields {
        category_id: tree.resolve(&body.category)?.id,
        slug: check_slug(body.slug)?,
        level: body.level,
        level_max: body.level_max.filter(|&max| max != body.level),
        title: non_blank(Some(body.title)).ok_or_else(|| ApiError::bad_request("title is required"))?,
        description: non_blank(body.description),
        passage: non_blank(body.passage),
        media_url: non_blank(body.media_url),
        key_words: check_key_words(body.key_words)?,
        word_bank: check_word_bank(body.word_bank)?,
        l1: language_code(body.l1).map_err(ApiError::bad_request)?,
        items: items::validate(body.items).map_err(ApiError::bad_request)?,
        rationale: non_blank(body.rationale),
    };
    fields.check()?;
    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    fields.save(&mut tx, id, Some(principal.id), principal).await?;
    if !principal.is_teacher() || body.shared == Some(false) {
        sqlx::query("UPDATE exercises SET shared = false WHERE id = $1").bind(id).execute(&mut *tx).await?;
    }
    let from_groups = super::groups::active_members(&mut tx, &body.assign_to_groups).await?;
    let students = super::groups::merge(students, from_groups);
    assignments::insert(&mut tx, principal, id, &students, body.due_on, non_blank(body.note)).await?;
    tx.commit().await?;
    Ok(load_row(state, principal, &id.to_string()).await?.into_api(&tree))
}

/// Get an exercise.
///
/// Students get it without answers, explanations and L1 notes until they have submitted an attempt.
#[utoipa::path(
    get, operation_id = "getExercise", path = "/v1/exercises/{id}", tag = "exercises",
    params(("id" = String, Path, description = "Exercise id or slug")),
    responses((status = 200, body = Exercise), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<Json<Exercise>> {
    let tree = Tree::load(&state.db).await?;
    Ok(Json(load_row(&state, &principal, &id).await?.into_api(&tree)))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateExercise {
    /// Category id or slug.
    pub category: Option<String>,
    /// `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>)]
    pub slug: Option<Option<String>>,
    pub level: Option<Level>,
    /// `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<Level>)]
    pub level_max: Option<Option<Level>>,
    pub title: Option<String>,
    /// An empty string clears it (as for the other texts).
    pub description: Option<String>,
    pub passage: Option<String>,
    pub media_url: Option<String>,
    /// Replaces all key words; `[]` removes them.
    pub key_words: Option<Vec<KeyWord>>,
    /// Replaces the word bank; `[]` removes it.
    pub word_bank: Option<Vec<String>>,
    /// Teachers: put it in the library for every student, or take it out.
    pub shared: Option<bool>,
    pub l1: Option<String>,
    /// Replaces all items. Past attempts keep a copy of the items they answered.
    pub items: Option<Vec<ItemInput>>,
    pub rationale: Option<String>,
}

fn can_edit(principal: &Principal, row: &ExerciseRow) -> ApiResult<()> {
    match principal.is_teacher() || row.author_id == Some(principal.id) {
        true => Ok(()),
        false => Err(ApiError::forbidden("students can change only the exercises they made")),
    }
}

/// Update an exercise.
///
/// Teachers can change any exercise; students the ones they made.
#[utoipa::path(
    patch, operation_id = "updateExercise", path = "/v1/exercises/{id}", tag = "exercises",
    params(("id" = String, Path, description = "Exercise id or slug")), request_body = UpdateExercise,
    responses((status = 200, body = Exercise), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<UpdateExercise>,
) -> ApiResult<Json<Exercise>> {
    let current = load_row(&state, &principal, &id).await?;
    can_edit(&principal, &current)?;
    let tree = Tree::load(&state.db).await?;
    let text = |new: Option<String>, old: &Option<String>| new.map_or_else(|| old.clone(), |v| non_blank(Some(v)));
    let level = body.level.unwrap_or(current.level);
    let fields = Fields {
        category_id: body.category.map(|c| tree.resolve(&c).map(|r| r.id)).transpose()?.unwrap_or(current.category_id),
        slug: match body.slug {
            Some(s) => check_slug(s)?,
            None => current.slug.clone(),
        },
        level,
        level_max: body.level_max.unwrap_or(current.level_max).filter(|&max| max != level),
        title: match body.title {
            Some(t) => non_blank(Some(t)).ok_or_else(|| ApiError::bad_request("title cannot be blank"))?,
            None => current.title.clone(),
        },
        description: text(body.description, &current.description),
        passage: text(body.passage, &current.passage),
        media_url: text(body.media_url, &current.media_url),
        key_words: match body.key_words {
            Some(words) => check_key_words(words)?,
            None => current.key_words.0.clone(),
        },
        word_bank: match body.word_bank {
            Some(words) => check_word_bank(words)?,
            None => current.word_bank.0.clone(),
        },
        l1: match body.l1 {
            Some(l) => language_code(Some(l)).map_err(ApiError::bad_request)?,
            None => current.l1.clone(),
        },
        items: match body.items {
            Some(items) => items::validate(items).map_err(ApiError::bad_request)?,
            None => current.items.0.clone(),
        },
        rationale: text(body.rationale, &current.rationale),
    };
    fields.check()?;
    if body.shared.is_some() && !principal.is_teacher() {
        return Err(ApiError::forbidden("only teachers put exercises in the library"));
    }
    let shared = body.shared.unwrap_or(current.shared);
    let mut tx = state.db.begin().await?;
    update_fields(&mut tx, current.id, &fields).await?;
    sqlx::query("UPDATE exercises SET shared = $2 WHERE id = $1")
        .bind(current.id)
        .bind(shared)
        .execute(&mut *tx)
        .await?;
    let diff = Diff::default()
        .field("shared", &current.shared, &shared)
        .field("category_id", &current.category_id, &fields.category_id)
        .field("slug", &current.slug, &fields.slug)
        .field("level", &current.level, &fields.level)
        .field("level_max", &current.level_max, &fields.level_max)
        .field("title", &current.title, &fields.title)
        .changed("description", &current.description, &fields.description)
        .changed("passage", &current.passage, &fields.passage)
        .field("media_url", &current.media_url, &fields.media_url)
        .changed("key_words", &current.key_words.0, &fields.key_words)
        .changed("word_bank", &current.word_bank.0, &fields.word_bank)
        .field("l1", &current.l1, &fields.l1)
        .changed("items", &current.items.0, &fields.items)
        .changed("rationale", &current.rationale, &fields.rationale);
    if !diff.is_empty() {
        Event::new("exercise.updated", "exercise", current.id)
            .changes(diff.into_value())
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    Ok(Json(load_row(&state, &principal, &current.id.to_string()).await?.into_api(&tree)))
}

pub async fn update_fields(db: &mut sqlx::PgConnection, id: Uuid, fields: &Fields) -> ApiResult<()> {
    sqlx::query(
        "UPDATE exercises SET category_id = $2, slug = $3, level = $4, level_max = $5, title = $6, description = $7,
           passage = $8, media_url = $9, l1 = $10, items = $11, rationale = $12, key_words = $13, word_bank = $14,
           updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(fields.category_id)
    .bind(&fields.slug)
    .bind(fields.level)
    .bind(fields.level_max)
    .bind(&fields.title)
    .bind(&fields.description)
    .bind(&fields.passage)
    .bind(&fields.media_url)
    .bind(&fields.l1)
    .bind(Jsonb(&fields.items))
    .bind(&fields.rationale)
    .bind(Jsonb(&fields.key_words))
    .bind(Jsonb(&fields.word_bank))
    .execute(db)
    .await
    .map_err(|e| match ApiError::from(e) {
        ApiError::Conflict(_) => ApiError::conflict(format!("an exercise with slug {:?} already exists", fields.slug)),
        other => other,
    })?;
    Ok(())
}

/// Delete an exercise.
///
/// Only one nobody has attempted yet, since attempts are the students' history. Its assignments go with it.
#[utoipa::path(
    delete, operation_id = "deleteExercise", path = "/v1/exercises/{id}", tag = "exercises",
    params(("id" = String, Path, description = "Exercise id or slug")),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody, description = "Has attempts"))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let exercise = load_row(&state, &principal, &id).await?;
    can_edit(&principal, &exercise)?;
    let attempted: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM attempts WHERE exercise_id = $1)")
        .bind(exercise.id)
        .fetch_one(&state.db)
        .await?;
    if attempted {
        return Err(ApiError::conflict("students have attempted this exercise; it stays as part of their history"));
    }
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM assignments WHERE exercise_id = $1").bind(exercise.id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM exercises WHERE id = $1").bind(exercise.id).execute(&mut *tx).await?;
    Event::new("exercise.deleted", "exercise", exercise.id)
        .changes(serde_json::json!({ "slug": exercise.slug, "title": exercise.title }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
