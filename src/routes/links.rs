use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::UserRef;
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::non_blank,
};

/// A web page a teacher shared with the other teachers.
#[derive(Serialize, ToSchema)]
pub struct Link {
    pub id: Uuid,
    #[schema(example = "https://www.bbc.co.uk/learningenglish")]
    pub url: String,
    #[schema(example = "BBC Learning English")]
    pub title: String,
    /// What it is good for.
    pub description: Option<String>,
    /// A group such as "Listening" or "Grammar websites".
    #[schema(example = "Listening")]
    pub section: String,
    pub shared_by: Option<UserRef>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct LinkRow {
    id: Uuid,
    url: String,
    title: String,
    description: Option<String>,
    section: String,
    shared_by: Option<Uuid>,
    shared_by_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<LinkRow> for Link {
    fn from(r: LinkRow) -> Self {
        Link {
            id: r.id,
            url: r.url,
            title: r.title,
            description: r.description,
            section: r.section,
            shared_by: UserRef::from_parts(r.shared_by, r.shared_by_name),
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

const SELECT: &str = "SELECT l.id, l.url, l.title, l.description, l.section, l.shared_by,
    coalesce(u.name, u.email) AS shared_by_name, l.created_at, l.updated_at
    FROM links l LEFT JOIN users u ON u.id = l.shared_by";

/// Checks an address and returns it with the key that finds duplicates: `https://Example.com/a/#x` and
/// `https://example.com/a` are the same page.
pub fn normalize_url(url: &str) -> ApiResult<(String, String)> {
    let url = url.trim();
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|scheme| url.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme)))
        .ok_or_else(|| ApiError::bad_request("the address must start with https:// or http://"))?;
    let rest = url[scheme.len()..].split('#').next().unwrap_or_default();
    // Only the host is case-insensitive; the path is kept as typed, without a final slash.
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host.is_empty() || !host.contains('.') || url.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(format!("{url:?} is not a web address")));
    }
    Ok((url.to_owned(), format!("{host}/{}", path.trim_end_matches('/'))))
}

async fn load(state: &AppState, id: Uuid) -> ApiResult<Link> {
    sqlx::query_as::<_, LinkRow>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE l.id = $1")))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .map(Link::from)
        .ok_or_else(|| ApiError::not_found("link"))
}

/// A clear message when the page is already shared.
async fn already_shared(state: &AppState, url_key: &str, except: Option<Uuid>) -> ApiResult<()> {
    let existing: Option<LinkRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE l.url_key = $1 AND l.id IS DISTINCT FROM $2")))
            .bind(url_key)
            .bind(except)
            .fetch_optional(&state.db)
            .await?;
    match existing {
        Some(l) => Err(ApiError::conflict(format!(
            "already shared as {:?} in {:?}{}",
            l.title,
            l.section,
            l.shared_by_name.map(|n| format!(" by {n}")).unwrap_or_default()
        ))),
        None => Ok(()),
    }
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListLinks {
    /// Only this section (case-insensitive).
    pub section: Option<String>,
    /// Part of the title, description or address.
    pub q: Option<String>,
}

/// List shared links.
///
/// Every link teachers have shared, by section, newest first within a section. Teachers only.
#[utoipa::path(
    get, operation_id = "listLinks", path = "/v1/links", tag = "links", params(ListLinks),
    responses((status = 200, body = Vec<Link>), (status = 403, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListLinks>,
) -> ApiResult<Json<Vec<Link>>> {
    principal.require_teacher()?;
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(SELECT);
    qb.push(" WHERE true");
    if let Some(section) = non_blank(query.section) {
        qb.push(" AND lower(l.section) = lower(").push_bind(section).push(")");
    }
    if let Some(q) = non_blank(query.q) {
        let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        qb.push(" AND (l.title ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR l.description ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR l.url ILIKE ")
            .push_bind(pattern)
            .push(")");
    }
    qb.push(" ORDER BY lower(l.section), l.created_at DESC, l.id DESC");
    let rows: Vec<LinkRow> = qb.build_query_as().fetch_all(&state.db).await?;
    Ok(Json(rows.into_iter().map(Link::from).collect()))
}

#[derive(Deserialize, ToSchema)]
pub struct CreateLink {
    pub url: String,
    pub title: String,
    pub description: Option<String>,
    pub section: String,
}

/// Share a link.
///
/// Each page can be shared once; sharing it again answers 409 and says who shared it.
#[utoipa::path(
    post, operation_id = "createLink", path = "/v1/links", tag = "links", request_body = CreateLink,
    responses((status = 201, body = Link), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody),
              (status = 409, body = ErrorBody, description = "Already shared"))
)]
pub async fn create(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<CreateLink>,
) -> ApiResult<(StatusCode, Json<Link>)> {
    principal.require_teacher()?;
    let (url, url_key) = normalize_url(&body.url)?;
    let title = non_blank(Some(body.title)).ok_or_else(|| ApiError::bad_request("title is required"))?;
    let section = non_blank(Some(body.section)).ok_or_else(|| ApiError::bad_request("section is required"))?;
    let description = non_blank(body.description);
    already_shared(&state, &url_key, None).await?;
    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "INSERT INTO links (id, url, url_key, title, description, section, shared_by) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(&url)
    .bind(&url_key)
    .bind(&title)
    .bind(&description)
    .bind(&section)
    .bind(principal.id)
    .execute(&mut *tx)
    .await?;
    Event::new("link.created", "link", id)
        .changes(serde_json::json!({ "url": url, "title": title, "section": section }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load(&state, id).await?)))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateLink {
    pub url: Option<String>,
    pub title: Option<String>,
    /// An empty string clears it.
    pub description: Option<String>,
    pub section: Option<String>,
}

/// Update a link.
#[utoipa::path(
    patch, operation_id = "updateLink", path = "/v1/links/{id}", tag = "links", params(("id" = Uuid, Path)),
    request_body = UpdateLink,
    responses((status = 200, body = Link), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody),
              (status = 404, body = ErrorBody), (status = 409, body = ErrorBody, description = "Already shared"))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateLink>,
) -> ApiResult<Json<Link>> {
    principal.require_teacher()?;
    let current = load(&state, id).await?;
    let (url, url_key) = normalize_url(body.url.as_deref().unwrap_or(&current.url))?;
    already_shared(&state, &url_key, Some(id)).await?;
    let title = match body.title {
        Some(t) => non_blank(Some(t)).ok_or_else(|| ApiError::bad_request("title cannot be blank"))?,
        None => current.title.clone(),
    };
    let section = match body.section {
        Some(s) => non_blank(Some(s)).ok_or_else(|| ApiError::bad_request("section cannot be blank"))?,
        None => current.section.clone(),
    };
    let description = body.description.map_or_else(|| current.description.clone(), |d| non_blank(Some(d)));
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE links SET url = $2, url_key = $3, title = $4, description = $5, section = $6, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(&url)
    .bind(&url_key)
    .bind(&title)
    .bind(&description)
    .bind(&section)
    .execute(&mut *tx)
    .await?;
    let diff = Diff::default()
        .field("url", &current.url, &url)
        .field("title", &current.title, &title)
        .field("description", &current.description, &description)
        .field("section", &current.section, &section);
    if !diff.is_empty() {
        Event::new("link.updated", "link", id).changes(diff.into_value()).record(&mut *tx, (&principal).into()).await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, id).await?))
}

/// Delete a link.
#[utoipa::path(
    delete, operation_id = "deleteLink", path = "/v1/links/{id}", tag = "links", params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    principal.require_teacher()?;
    let link = load(&state, id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM links WHERE id = $1").bind(id).execute(&mut *tx).await?;
    Event::new("link.deleted", "link", id)
        .changes(serde_json::json!({ "url": link.url, "title": link.title, "section": link.section }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    #[test]
    fn urls_compare_by_host_and_path() {
        let key = |u: &str| normalize_url(u).unwrap().1;
        assert_eq!(key("https://www.Example.com/Page/#top"), "example.com/Page");
        assert_eq!(key("http://example.com/Page"), key("https://example.com/Page/"));
        assert_ne!(key("https://example.com/page"), key("https://example.com/Page"), "paths are case-sensitive");
        assert_eq!(key("https://example.com"), "example.com/");
        assert_eq!(normalize_url(" https://a.org/x ").unwrap().0, "https://a.org/x");
        assert!(normalize_url("example.com").is_err());
        assert!(normalize_url("https://localhost").is_err());
        assert!(normalize_url("https://a.org/x y").is_err());
    }
}
