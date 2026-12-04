use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;

use crate::{AppState, extract::Json};

/// Where this API lives, for clients that tell people (or their AI agents) how to reach it.
#[derive(Serialize, ToSchema)]
pub struct Info {
    /// The API's public base URL (`PUBLIC_URL`), e.g. `https://api.connectenglishmethod.com`; `null` when not configured.
    pub api_url: Option<String>,
    /// Human-readable API documentation.
    pub docs_url: Option<String>,
    /// The OpenAPI document, e.g. for a custom GPT's actions.
    pub openapi_url: Option<String>,
    /// The index of the AI agents' guides: it tells an agent which of the two below to follow.
    pub agent_guide_url: Option<String>,
    /// The guide for an agent with a teacher's key: analyse students, write and assign exercises, grade.
    pub teacher_guide_url: Option<String>,
    /// The guide for an agent with a student's key: do assigned exercises and readings, check them, vocabulary.
    pub student_guide_url: Option<String>,
    /// Whether new students get a welcome e-mail with their key when a teacher adds them. When off, they sign in
    /// with Google.
    pub welcome_emails: bool,
}

/// Where the API lives.
///
/// The API's public URLs: its base, docs, OpenAPI document and the guides for AI agents. No key needed.
#[utoipa::path(
    get, operation_id = "getInfo", path = "/v1/info", tag = "info", security(()),
    responses((status = 200, body = Info))
)]
pub async fn info(State(state): State<AppState>) -> Json<Info> {
    let url = |path: &str| state.public_url.as_ref().map(|base| format!("{base}{path}"));
    Json(Info {
        api_url: url(""),
        docs_url: url("/docs"),
        openapi_url: url("/openapi.json"),
        agent_guide_url: url(&super::guide_path("ecm-lesson-prep")),
        teacher_guide_url: url(&super::guide_path("ecm-teacher")),
        student_guide_url: url(&super::guide_path("ecm-student")),
        welcome_emails: state.welcome_emails,
    })
}
