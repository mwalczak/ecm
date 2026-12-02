//! Importing quizzes written elsewhere (e.g. by an AI assistant for a lesson) in the quiz-file format.
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{
    categories::{self, Tree},
    exercises::{self, Fields},
};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::Event,
    extract::{Json, Query},
    items::{self, ItemInput, OptionInput},
    models::{ItemType, Level, language_code, non_blank, slugify},
};

/// A quiz file: `{"schemaVersion": "1.0", "language": "en", "learnerL1": "pl", "quizzes": […]}`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuizFile {
    /// `1.x`.
    pub schema_version: Option<String>,
    /// The language taught; only `en` is supported.
    pub language: Option<String>,
    /// The learners' first language, which `l1Note`s are written for.
    pub learner_l1: Option<String>,
    pub quizzes: Vec<Quiz>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Quiz {
    /// Becomes the exercise's slug; importing again updates that exercise.
    #[schema(example = "cleft-c1")]
    pub id: String,
    pub title: String,
    /// The category's slug, e.g. `cleft-sentences`; a missing category is created.
    #[schema(example = "cleft-sentences")]
    pub topic: String,
    /// A level or a range, e.g. `C1` or `C1-C2`.
    #[schema(example = "C1")]
    pub level: String,
    pub description: Option<String>,
    pub passage: Option<String>,
    pub media_url: Option<String>,
    pub questions: Vec<Question>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: Option<String>,
    /// `multiple_choice`, `gap_fill` or `open`.
    #[serde(rename = "type")]
    pub question_type: String,
    pub skill: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    pub correct_option_id: Option<String>,
    /// `gap_fill`: accepted answers; `open`: sample answers.
    #[serde(default)]
    pub answers: Vec<String>,
    pub hint: Option<String>,
    pub explanation: Option<String>,
    pub l1_note: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct QuestionOption {
    pub id: Option<String>,
    pub text: String,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ImportQuery {
    /// Category id or slug under which missing topic categories are created, e.g. `grammar`. Default: at the root.
    pub parent: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportResult {
    /// Slugs of the exercises created.
    pub created: Vec<String>,
    /// Slugs of the exercises updated (they existed already).
    pub updated: Vec<String>,
    /// Slugs of the categories created for topics.
    pub categories_created: Vec<String>,
}

fn item_type(s: &str) -> Option<ItemType> {
    match s.trim().to_lowercase().replace([' ', '-'], "_").as_str() {
        "multiple_choice" | "choice" => Some(ItemType::MultipleChoice),
        "gap_fill" | "fill_in" | "fill_in_the_blank" | "fill_in_the_gap" => Some(ItemType::GapFill),
        "open" | "open_ended" | "free_text" => Some(ItemType::Open),
        _ => None,
    }
}

/// "cleft-sentences" → "Cleft sentences".
fn topic_name(slug: &str) -> String {
    let words = slug.replace('-', " ");
    let mut chars = words.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Import quizzes.
///
/// Takes a quiz file (camelCase, as lesson tools and AI assistants write them) and creates an exercise per quiz,
/// in the category named by its `topic`. Quizzes whose `id` matches an exercise's slug update that exercise, so
/// a file can be imported again after changes. All or nothing: one invalid quiz imports none.
#[utoipa::path(
    post, operation_id = "importExercises", path = "/v1/exercises/import", tag = "exercises",
    params(ImportQuery), request_body = QuizFile,
    responses((status = 200, body = ImportResult), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody))
)]
pub async fn import(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ImportQuery>,
    Json(file): Json<QuizFile>,
) -> ApiResult<Json<ImportResult>> {
    principal.require_teacher()?;
    if file.schema_version.as_deref().is_some_and(|v| v.split('.').next() != Some("1")) {
        return Err(ApiError::bad_request("unsupported schemaVersion; this server reads version 1 quiz files"));
    }
    if file.language.as_deref().is_some_and(|l| !l.trim().eq_ignore_ascii_case("en")) {
        return Err(ApiError::bad_request("only English (`language`: `en`) quizzes can be imported"));
    }
    let l1 = language_code(file.learner_l1).map_err(ApiError::bad_request)?;
    let tree = Tree::load(&state.db).await?;
    let parent_id = query.parent.as_deref().map(|p| tree.resolve(p).map(|r| r.id)).transpose()?;
    let mut result = ImportResult { created: vec![], updated: vec![], categories_created: vec![] };
    let mut new_categories: Vec<(String, Uuid)> = Vec::new();
    let mut tx = state.db.begin().await?;
    for quiz in file.quizzes {
        let at = format!("quiz {:?}", quiz.id);
        let slug = exercises::check_slug(Some(slugify(&quiz.id)))
            .map_err(|_| ApiError::bad_request(format!("{at}: invalid id")))?;
        let (level, level_max) = Level::parse_range(&quiz.level)
            .ok_or_else(|| ApiError::bad_request(format!("{at}: invalid level {:?}", quiz.level)))?;
        let topic = slugify(&quiz.topic);
        if topic.is_empty() {
            return Err(ApiError::bad_request(format!("{at}: topic is required")));
        }
        let category_id = match tree.resolve(&topic) {
            Ok(row) => row.id,
            Err(_) => {
                match new_categories.iter().find(|(s, _)| *s == topic) {
                    Some((_, id)) => *id,
                    None => {
                        let id = Uuid::now_v7();
                        let name = topic_name(&topic);
                        categories::insert(&mut tx, id, parent_id, &topic, &name, None, &Default::default(), 0).await?;
                        Event::new("category.created", "category", id)
                        .changes(serde_json::json!({ "parent_id": parent_id, "slug": topic, "name": name, "via": "import" }))
                        .record(&mut *tx, (&principal).into())
                        .await?;
                        new_categories.push((topic.clone(), id));
                        result.categories_created.push(topic.clone());
                        id
                    }
                }
            }
        };
        let mut inputs = Vec::with_capacity(quiz.questions.len());
        for q in quiz.questions {
            let item_type = item_type(&q.question_type).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "{at}: unknown question type {:?}; use multiple_choice, gap_fill or open",
                    q.question_type
                ))
            })?;
            inputs.push(ItemInput {
                id: q.id,
                item_type,
                skill: q.skill,
                prompt: q.prompt,
                options: q.options.into_iter().map(|o| OptionInput { id: o.id, text: o.text }).collect(),
                correct_option_id: q.correct_option_id,
                answers: q.answers,
                hint: q.hint,
                explanation: q.explanation,
                l1_note: q.l1_note,
            });
        }
        let fields = Fields {
            category_id,
            slug: slug.clone(),
            level,
            level_max,
            title: non_blank(Some(quiz.title))
                .ok_or_else(|| ApiError::bad_request(format!("{at}: title is required")))?,
            description: non_blank(quiz.description),
            passage: non_blank(quiz.passage),
            media_url: non_blank(quiz.media_url),
            l1: l1.clone(),
            items: items::validate(inputs).map_err(|e| ApiError::bad_request(format!("{at}: {e}")))?,
            rationale: None,
        };
        fields.check().map_err(|e| match e {
            ApiError::BadRequest(m) => ApiError::bad_request(format!("{at}: {m}")),
            other => other,
        })?;
        let slug = slug.expect("quizzes have ids");
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM exercises WHERE slug = $1").bind(&slug).fetch_optional(&mut *tx).await?;
        match existing {
            Some(id) => {
                exercises::update_fields(&mut tx, id, &fields).await?;
                Event::new("exercise.updated", "exercise", id)
                    .changes(serde_json::json!({ "via": "import", "items": fields.items.len() }))
                    .record(&mut *tx, (&principal).into())
                    .await?;
                result.updated.push(slug);
            }
            None => {
                fields.save(&mut tx, Uuid::now_v7(), Some(principal.id), &principal).await?;
                result.created.push(slug);
            }
        }
    }
    tx.commit().await?;
    Ok(Json(result))
}
