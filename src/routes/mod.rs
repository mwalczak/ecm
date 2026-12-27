mod assignments;
mod attempts;
mod auth;
mod categories;
mod events;
mod exercises;
mod flashcards;
mod groups;
mod info;
mod learning;
mod links;
mod me;
mod students;
mod teachers;
mod vocabulary;

use axum::{
    Router,
    http::{StatusCode, header},
    response::{Html, IntoResponse},
    routing::get,
};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;
use utoipa::{
    IntoParams, Modify, OpenApi, ToSchema,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
    openapi::{Content, Ref, RefOr, ResponseBuilder},
};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use crate::AppState;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "ECM API",
        description = "Practise English with exercises made for each student, by their teacher and by AI agents.\n\n\
A **teacher** builds a tree of categories (Grammar › Conditionals, Vocabulary, Listening…), each described per CEFR \
level, writes exercises (or has AI agents write them), and assigns them to **students**. Students submit attempts: multiple-choice and \
gap-fill answers are graded at once; open answers wait for the teacher. Every answer is kept, so the history of a \
student's mistakes can shape the next lesson.\n\n\
Authenticate every `/v1` request with `Authorization: Bearer <key>`. Teachers and students both have keys and can \
create more, e.g. one per AI agent. People get their first key by e-mail when the teacher adds them, or by signing \
in with Google in the web app (`POST /v1/auth/google`), which also lets new students join. An agent with a teacher's key prepares, assigns and reviews exercises for any student; \
with a student's key, it helps that student do and check their own work. Each key can make `RATE_LIMIT_PER_MINUTE` \
requests a minute (600 by default); beyond that the API answers 429 with `Retry-After`.\n\n\
Agents: with a teacher's key read `/skills/ecm-teacher/SKILL.md`, with a student's key `/skills/ecm-student/SKILL.md`.",
    ),
    modifiers(&BearerAuth),
    security(("api_key" = [])),
    tags(
        (name = "auth", description = "Signing in with Google, for web apps. No key needed"),
        (name = "info", description = "Where the API lives. No key needed"),
        (name = "me", description = "The caller and their keys"),
        (name = "students", description = "Students and their profiles. Students see and edit only themselves"),
        (name = "teachers", description = "Teachers, and making a student a teacher (or back). Teachers only"),
        (name = "groups", description = "Groups of students. Sharing with a group reaches its members who are not paused. Teachers only"),
        (name = "links", description = "Web pages teachers share with each other, by section. Teachers only"),
        (name = "learning", description = "A student's progress and mistakes, and the context an agent needs to prepare the next lesson"),
        (name = "categories", description = "The teacher's tree of what there is to learn, described per CEFR level"),
        (name = "exercises", description = "Sets of questions in a category, at a level. Students see their own and the ones assigned to them, without answers until they submit"),
        (name = "assignments", description = "Exercises given to students"),
        (name = "vocabulary", description = "Each student's list of words to remember, practised with spaced repetition"),
        (name = "flashcards", description = "Flash cards shared by everyone, by topic and level, and the trainings each person puts together from them. Teachers add the cards"),
        (name = "attempts", description = "Students' answers, graded automatically or by the teacher"),
        (name = "events", description = "The action log: who did what, when, and what changed. Teachers only"),
    )
)]
struct ApiDoc;

struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi.components.get_or_insert_default().add_security_scheme(
            "api_key",
            SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
        );
    }
}

fn api_router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(info::info))
        .routes(routes!(auth::config))
        .routes(routes!(auth::google))
        .routes(routes!(me::me, me::update_me))
        .routes(routes!(me::list_keys, me::create_key))
        .routes(routes!(me::agent_key, me::reset_agent_key))
        .routes(routes!(me::revoke_key))
        .routes(routes!(students::list, students::create))
        .routes(routes!(students::get, students::update, students::delete))
        .routes(routes!(students::list_keys, students::create_key))
        .routes(routes!(teachers::list))
        .routes(routes!(teachers::set_role))
        .routes(routes!(groups::list, groups::create))
        .routes(routes!(groups::get, groups::update, groups::delete))
        .routes(routes!(groups::add))
        .routes(routes!(groups::update_member, groups::remove))
        .routes(routes!(links::list, links::create))
        .routes(routes!(links::update, links::delete))
        .routes(routes!(links::mark_read, links::mark_unread))
        .routes(routes!(learning::context))
        .routes(routes!(learning::progress))
        .routes(routes!(learning::mistakes))
        .routes(routes!(categories::list, categories::create))
        .routes(routes!(categories::get, categories::update, categories::delete))
        .routes(routes!(exercises::list, exercises::create))
        .routes(routes!(exercises::get, exercises::update, exercises::delete))
        .routes(routes!(assignments::assign))
        .routes(routes!(assignments::list))
        .routes(routes!(assignments::get, assignments::update, assignments::delete))
        .routes(routes!(attempts::submit))
        .routes(routes!(attempts::list))
        .routes(routes!(attempts::get, attempts::review))
        .routes(routes!(attempts::retry))
        .routes(routes!(vocabulary::list, vocabulary::add))
        .routes(routes!(vocabulary::update, vocabulary::delete))
        .routes(routes!(vocabulary::review))
        .routes(routes!(vocabulary::create_exercise))
        .routes(routes!(flashcards::list, flashcards::add))
        .routes(routes!(flashcards::topics))
        .routes(routes!(flashcards::draw))
        .routes(routes!(flashcards::trainings, flashcards::save_training))
        .routes(routes!(flashcards::delete_training))
        .routes(routes!(flashcards::update, flashcards::delete))
        .routes(routes!(flashcards::review))
        .routes(routes!(events::list))
}

/// The OpenAPI document, with `public_url` as its server when given.
pub fn openapi(public_url: Option<&str>) -> utoipa::openapi::OpenApi {
    let (_, mut doc) = api_router().split_for_parts();
    doc.servers = Some(vec![utoipa::openapi::Server::new(public_url.unwrap_or("/"))]);
    // Every operation needs a key, except those declared with `security(())`. Responses declared without a description
    // get the standard one for their status.
    let unauthorized = ResponseBuilder::new()
        .description("Missing or invalid API key")
        .content("application/json", Content::new(Some(Ref::from_schema_name("ErrorBody"))))
        .build();
    let rate_limited = ResponseBuilder::new()
        .description("Too many requests for this key (`RATE_LIMIT_PER_MINUTE`); retry after `Retry-After` seconds")
        .content("application/json", Content::new(Some(Ref::from_schema_name("ErrorBody"))))
        .build();
    for item in doc.paths.paths.values_mut() {
        let operations = [&mut item.get, &mut item.post, &mut item.put, &mut item.patch, &mut item.delete];
        for operation in operations.into_iter().flatten() {
            let public = operation.security.as_ref().is_some_and(|s| s.iter().all(|r| r == &Default::default()));
            if !public {
                operation.responses.responses.entry("401".to_owned()).or_insert_with(|| unauthorized.clone().into());
                operation.responses.responses.entry("429".to_owned()).or_insert_with(|| rate_limited.clone().into());
            }
            for (status, response) in operation.responses.responses.iter_mut() {
                if let RefOr::T(response) = response
                    && response.description.is_empty()
                {
                    let reason = status.parse().ok().and_then(|s| StatusCode::from_u16(s).ok());
                    response.description = reason.and_then(|s| s.canonical_reason()).unwrap_or("").to_owned();
                }
            }
        }
    }
    doc
}

pub fn app(state: AppState) -> Router {
    let doc = openapi(state.public_url.as_deref()).to_json().expect("OpenAPI document serializes");
    let guides = AGENT_GUIDES.map(|(name, text)| (guide_path(name), fill_url(text, state.public_url.as_deref())));
    let (router, _) = api_router().split_for_parts();
    let router = guides.into_iter().fold(router, |router, (path, text)| {
        router
            .route(&path, get(move || async move { ([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], text) }))
    });
    router
        .route("/healthz", get(|| async { "ok" }))
        .route("/openapi.json", get(move || async move { ([(header::CONTENT_TYPE, "application/json")], doc) }))
        .route("/", get(|| async { axum::response::Redirect::to("/docs") }))
        .route("/docs", get(docs))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// The guides AI agents follow, served at `/skills/<name>/SKILL.md` with this server's URL filled in: one for a
/// teacher's key (prepare, assign, review), one for a student's (do the work, check it, readings, vocabulary), and an
/// index at the original address that says which to read.
pub const AGENT_GUIDES: [(&str, &str); 3] = [
    ("ecm-lesson-prep", include_str!("../../.claude/skills/ecm-lesson-prep/SKILL.md")),
    ("ecm-teacher", include_str!("../../.claude/skills/ecm-teacher/SKILL.md")),
    ("ecm-student", include_str!("../../.claude/skills/ecm-student/SKILL.md")),
];

pub fn guide_path(name: &str) -> String {
    format!("/skills/{name}/SKILL.md")
}

/// A guide with `<ECM_URL>` replaced by the API's public URL when it is known.
fn fill_url(guide: &str, public_url: Option<&str>) -> String {
    match public_url {
        Some(url) => guide.replace("<ECM_URL>", url),
        None => guide.to_owned(),
    }
}

async fn docs() -> impl IntoResponse {
    Html(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>ECM API</title></head>
<body><redoc spec-url="/openapi.json"></redoc>
<script src="https://cdn.jsdelivr.net/npm/redoc@2.5.0/bundles/redoc.standalone.js"></script></body></html>"#,
    )
}

/// A page of results. `next_offset` is set when there may be more.
#[derive(Serialize, ToSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_offset: Option<i64>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Paging {
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

impl Paging {
    /// The limit to apply and the offset. Queries fetch `limit + 1` rows to know whether there is a next page.
    pub fn resolve(&self) -> (i64, i64) {
        (self.limit.unwrap_or(50).clamp(1, 200), self.offset.unwrap_or(0).max(0))
    }
}

impl<T> Page<T> {
    /// Builds a page from up to `limit + 1` rows.
    pub fn from_rows(mut items: Vec<T>, limit: i64, offset: i64) -> Self {
        let more = items.len() as i64 > limit;
        items.truncate(limit as usize);
        Self { next_offset: more.then_some(offset + limit), items }
    }
}

/// A user mentioned in another record.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct UserRef {
    pub id: Uuid,
    pub name: Option<String>,
}

impl UserRef {
    pub fn from_parts(id: Option<Uuid>, name: Option<String>) -> Option<Self> {
        id.map(|id| Self { id, name })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn agent_guides_fill_in_the_url_when_known() {
        for (name, guide) in super::AGENT_GUIDES {
            assert!(guide.starts_with(&format!("---\nname: {name}\n")), "{name}: front matter names the skill");
            assert!(super::fill_url(guide, None).contains("<ECM_URL>"));
            assert!(!super::fill_url(guide, Some("https://x.test")).contains("<ECM_URL>"));
        }
    }
}
