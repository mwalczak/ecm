//! What a student has learnt and where they go wrong, for teachers and the agents preparing the next lesson.
use axum::extract::State;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder, types::Json as Jsonb};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{
    Page, Paging,
    assignments::{self, Assignment, ExerciseRef},
    attempts::Score,
    categories::{CategoryRef, Tree},
    students::{self, Student},
    vocabulary::{self, VocabularyWord},
};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiResult, ErrorBody},
    extract::{Json, Path, Query},
    models::{ItemType, Level, non_blank},
};

#[derive(Serialize, ToSchema)]
pub struct CategoryProgress {
    pub category: CategoryRef,
    pub attempts: i64,
    /// Answers given in this category's exercises.
    pub answered: i64,
    pub correct: i64,
    pub wrong: i64,
    /// Open answers waiting for the teacher.
    pub pending: i64,
    /// `correct / (correct + wrong)`, 0 to 1; `null` before anything is graded.
    pub accuracy: Option<f64>,
    pub last_practised_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct CategoryRow {
    category_id: Uuid,
    attempts: i64,
    answered: i64,
    correct: i64,
    wrong: i64,
    pending: i64,
    accuracy: Option<f64>,
    last_practised_at: DateTime<Utc>,
}

/// How the student does on one skill (the items' `skill`), across exercises.
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct SkillProgress {
    #[schema(example = "mixed-conditional")]
    pub skill: String,
    pub answered: i64,
    pub correct: i64,
    pub wrong: i64,
    pub accuracy: Option<f64>,
    pub last_practised_at: DateTime<Utc>,
    pub last_wrong_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct Progress {
    /// Every answer in the period.
    pub totals: Score,
    /// Categories practised, weakest (lowest accuracy) first.
    pub categories: Vec<CategoryProgress>,
    /// Skills practised, most mistakes first.
    pub skills: Vec<SkillProgress>,
}

/// A wrong answer, with the item as it was when answered.
#[derive(Serialize, ToSchema)]
pub struct Mistake {
    pub at: DateTime<Utc>,
    pub attempt_id: Uuid,
    pub exercise: ExerciseRef,
    pub item_id: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub skill: Option<String>,
    pub prompt: String,
    pub given: String,
    pub expected: Vec<String>,
    pub explanation: Option<String>,
    pub l1_note: Option<String>,
    /// The teacher's comment.
    pub feedback: Option<String>,
}

#[derive(sqlx::FromRow)]
struct MistakeRow {
    at: DateTime<Utc>,
    attempt_id: Uuid,
    exercise_id: Uuid,
    exercise_slug: Option<String>,
    exercise_title: String,
    level: Level,
    level_max: Option<Level>,
    category_id: Uuid,
    item_id: String,
    #[sqlx(rename = "type")]
    item_type: ItemType,
    skill: Option<String>,
    prompt: String,
    given: String,
    expected: Jsonb<Vec<String>>,
    explanation: Option<String>,
    l1_note: Option<String>,
    feedback: Option<String>,
}

impl MistakeRow {
    fn into_api(self, tree: &Tree) -> Mistake {
        Mistake {
            at: self.at,
            attempt_id: self.attempt_id,
            exercise: ExerciseRef {
                id: self.exercise_id,
                slug: self.exercise_slug,
                title: self.exercise_title,
                level: self.level,
                level_max: self.level_max,
                category: tree.reference(self.category_id),
            },
            item_id: self.item_id,
            item_type: self.item_type,
            skill: self.skill,
            prompt: self.prompt,
            given: self.given,
            expected: self.expected.0,
            explanation: self.explanation,
            l1_note: self.l1_note,
            feedback: self.feedback,
        }
    }
}

/// An attempt in short.
#[derive(Serialize, ToSchema)]
pub struct AttemptSummary {
    pub attempt_id: Uuid,
    pub at: DateTime<Utc>,
    pub exercise: ExerciseRef,
    pub score: Score,
}

#[derive(sqlx::FromRow)]
struct AttemptSummaryRow {
    attempt_id: Uuid,
    at: DateTime<Utc>,
    exercise_id: Uuid,
    exercise_slug: Option<String>,
    exercise_title: String,
    level: Level,
    level_max: Option<Level>,
    category_id: Uuid,
    correct: i64,
    wrong: i64,
    pending: i64,
    total: i64,
}

const ACCURACY: &str = "round(count(*) FILTER (WHERE aa.correct)::numeric
    / nullif(count(*) FILTER (WHERE aa.correct IS NOT NULL), 0), 2)::float8";

async fn load_progress(
    state: &AppState,
    student_id: Uuid,
    since: Option<DateTime<Utc>>,
    tree: &Tree,
) -> ApiResult<Progress> {
    let rows: Vec<CategoryRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT e.category_id, count(DISTINCT t.id) AS attempts, count(*) AS answered,
                count(*) FILTER (WHERE aa.correct) AS correct, count(*) FILTER (WHERE NOT aa.correct) AS wrong,
                count(*) FILTER (WHERE aa.correct IS NULL) AS pending, {ACCURACY} AS accuracy,
                max(t.created_at) AS last_practised_at
         FROM attempt_answers aa JOIN attempts t ON t.id = aa.attempt_id JOIN exercises e ON e.id = t.exercise_id
         WHERE t.student_id = $1 AND ($2::timestamptz IS NULL OR t.created_at >= $2)
         GROUP BY e.category_id ORDER BY accuracy NULLS LAST, answered DESC"
    )))
    .bind(student_id)
    .bind(since)
    .fetch_all(&state.db)
    .await?;
    let skills: Vec<SkillProgress> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT min(aa.skill) AS skill, count(*) AS answered,
                count(*) FILTER (WHERE aa.correct) AS correct, count(*) FILTER (WHERE NOT aa.correct) AS wrong,
                {ACCURACY} AS accuracy, max(t.created_at) AS last_practised_at,
                max(t.created_at) FILTER (WHERE NOT aa.correct) AS last_wrong_at
         FROM attempt_answers aa JOIN attempts t ON t.id = aa.attempt_id
         WHERE t.student_id = $1 AND ($2::timestamptz IS NULL OR t.created_at >= $2) AND aa.skill IS NOT NULL
         GROUP BY lower(aa.skill) ORDER BY wrong DESC, accuracy NULLS LAST, answered DESC LIMIT 100"
    )))
    .bind(student_id)
    .bind(since)
    .fetch_all(&state.db)
    .await?;
    let mut totals = Score::default();
    for r in &rows {
        totals.correct += r.correct;
        totals.wrong += r.wrong;
        totals.pending += r.pending;
        totals.total += r.answered;
    }
    let categories = rows
        .into_iter()
        .map(|r| CategoryProgress {
            category: tree.reference(r.category_id),
            attempts: r.attempts,
            answered: r.answered,
            correct: r.correct,
            wrong: r.wrong,
            pending: r.pending,
            accuracy: r.accuracy,
            last_practised_at: r.last_practised_at,
        })
        .collect();
    Ok(Progress { totals, categories, skills })
}

struct MistakeFilter {
    categories: Option<Vec<Uuid>>,
    skill: Option<String>,
    since: Option<DateTime<Utc>>,
}

async fn load_mistakes(
    state: &AppState,
    student_id: Uuid,
    filter: &MistakeFilter,
    limit: i64,
    offset: i64,
    tree: &Tree,
) -> ApiResult<Vec<Mistake>> {
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT t.created_at AS at, t.id AS attempt_id, e.id AS exercise_id, e.slug AS exercise_slug,
                e.title AS exercise_title, e.level, e.level_max, e.category_id, aa.item_id, aa.type, aa.skill,
                aa.prompt, aa.given, aa.expected, aa.explanation, aa.l1_note, aa.feedback
         FROM attempt_answers aa JOIN attempts t ON t.id = aa.attempt_id JOIN exercises e ON e.id = t.exercise_id
         WHERE aa.correct = false AND t.student_id = ",
    );
    qb.push_bind(student_id);
    if let Some(categories) = &filter.categories {
        qb.push(" AND e.category_id = ANY(").push_bind(categories.clone()).push(")");
    }
    if let Some(skill) = &filter.skill {
        qb.push(" AND lower(aa.skill) = lower(").push_bind(skill.clone()).push(")");
    }
    if let Some(since) = filter.since {
        qb.push(" AND t.created_at >= ").push_bind(since);
    }
    qb.push(" ORDER BY t.created_at DESC, aa.position LIMIT ").push_bind(limit).push(" OFFSET ").push_bind(offset);
    let rows: Vec<MistakeRow> = qb.build_query_as().fetch_all(&state.db).await?;
    Ok(rows.into_iter().map(|r| r.into_api(tree)).collect())
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProgressQuery {
    /// Only attempts from this time on.
    pub since: Option<DateTime<Utc>>,
}

/// A student's progress.
///
/// Totals, accuracy per category (weakest first) and per skill (most mistakes first).
#[utoipa::path(
    get, operation_id = "getStudentProgress", path = "/v1/students/{id}/progress", tag = "learning",
    params(("id" = String, Path, description = "Student id, or `me`"), ProgressQuery),
    responses((status = 200, body = Progress), (status = 404, body = ErrorBody))
)]
pub async fn progress(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Query(query): Query<ProgressQuery>,
) -> ApiResult<Json<Progress>> {
    let student = students::load(&state, &principal, &id).await?;
    let tree = Tree::load(&state.db).await?;
    Ok(Json(load_progress(&state, student.id, query.since, &tree).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MistakesQuery {
    /// Category id or slug; includes its subcategories.
    pub category: Option<String>,
    /// An item skill, e.g. `mixed-conditional` (case-insensitive).
    pub skill: Option<String>,
    pub since: Option<DateTime<Utc>>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// A student's mistakes.
///
/// Wrong answers, newest first, each with the question, the answer given, the right answer and the explanation.
#[utoipa::path(
    get, operation_id = "listStudentMistakes", path = "/v1/students/{id}/mistakes", tag = "learning",
    params(("id" = String, Path, description = "Student id, or `me`"), MistakesQuery),
    responses((status = 200, body = Page<Mistake>), (status = 404, body = ErrorBody))
)]
pub async fn mistakes(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Query(query): Query<MistakesQuery>,
) -> ApiResult<Json<Page<Mistake>>> {
    let student = students::load(&state, &principal, &id).await?;
    let tree = Tree::load(&state.db).await?;
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let filter = MistakeFilter {
        categories: query.category.as_deref().map(|c| tree.resolve(c).map(|r| tree.subtree(r.id))).transpose()?,
        skill: non_blank(query.skill),
        since: query.since,
    };
    let rows = load_mistakes(&state, student.id, &filter, limit + 1, offset, &tree).await?;
    Ok(Json(Page::from_rows(rows, limit, offset)))
}

/// Everything an agent needs to prepare a student's next lesson.
#[derive(Serialize, ToSchema)]
pub struct StudentContext {
    /// Profile: level, native language, goals (and the teacher's notes, for teachers).
    pub student: Student,
    pub progress: Progress,
    /// The latest wrong answers, newest first.
    pub recent_mistakes: Vec<Mistake>,
    /// Assigned or submitted, soonest due first: don't duplicate these.
    pub open_assignments: Vec<Assignment>,
    /// The latest attempts, newest first.
    pub recent_attempts: Vec<AttemptSummary>,
    /// Words on the student's vocabulary list, the least known first (new and forgotten ones, then the most often
    /// forgotten). Use them in exercises.
    pub vocabulary: Vec<VocabularyWord>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ContextQuery {
    /// How many recent mistakes to include: 0 to 200, default 30.
    pub mistakes: Option<i64>,
    /// How many recent attempts to include: 0 to 100, default 20.
    pub attempts: Option<i64>,
    /// Progress from this time on; default all time.
    pub since: Option<DateTime<Utc>>,
    /// How many vocabulary words to include: 0 to 200, default 50.
    pub vocabulary: Option<i64>,
}

/// A student's learning context.
///
/// The student's profile, progress per category and skill, recent mistakes, open assignments, recent attempts and
/// the vocabulary they are learning, in one call. Made for AI agents preparing the next lesson: with a teacher's key for any student, with a
/// student's key for `me`.
#[utoipa::path(
    get, operation_id = "getStudentContext", path = "/v1/students/{id}/context", tag = "learning",
    params(("id" = String, Path, description = "Student id, or `me`"), ContextQuery),
    responses((status = 200, body = StudentContext), (status = 404, body = ErrorBody))
)]
pub async fn context(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Query(query): Query<ContextQuery>,
) -> ApiResult<Json<StudentContext>> {
    let student = students::load(&state, &principal, &id).await?;
    let tree = Tree::load(&state.db).await?;
    let progress = load_progress(&state, student.id, query.since, &tree).await?;
    let no_filter = MistakeFilter { categories: None, skill: None, since: None };
    let recent_mistakes =
        load_mistakes(&state, student.id, &no_filter, query.mistakes.unwrap_or(30).clamp(0, 200), 0, &tree).await?;
    let open_assignments = assignments::open_for(&state, &principal, student.id, &tree).await?;
    let rows: Vec<AttemptSummaryRow> = sqlx::query_as(
        "SELECT t.id AS attempt_id, t.created_at AS at, e.id AS exercise_id, e.slug AS exercise_slug,
                e.title AS exercise_title, e.level, e.level_max, e.category_id,
                count(*) FILTER (WHERE aa.correct) AS correct, count(*) FILTER (WHERE NOT aa.correct) AS wrong,
                count(*) FILTER (WHERE aa.correct IS NULL) AS pending, count(*) AS total
         FROM attempts t JOIN exercises e ON e.id = t.exercise_id JOIN attempt_answers aa ON aa.attempt_id = t.id
         WHERE t.student_id = $1
         GROUP BY t.id, e.id ORDER BY t.created_at DESC, t.id DESC LIMIT $2",
    )
    .bind(student.id)
    .bind(query.attempts.unwrap_or(20).clamp(0, 100))
    .fetch_all(&state.db)
    .await?;
    let recent_attempts = rows
        .into_iter()
        .map(|r| AttemptSummary {
            attempt_id: r.attempt_id,
            at: r.at,
            exercise: ExerciseRef {
                id: r.exercise_id,
                slug: r.exercise_slug,
                title: r.exercise_title,
                level: r.level,
                level_max: r.level_max,
                category: tree.reference(r.category_id),
            },
            score: Score { correct: r.correct, wrong: r.wrong, pending: r.pending, total: r.total },
        })
        .collect();
    let vocabulary = vocabulary::hardest(&state.db, student.id, query.vocabulary.unwrap_or(50).clamp(0, 200)).await?;
    Ok(Json(StudentContext { student, progress, recent_mistakes, open_assignments, recent_attempts, vocabulary }))
}
