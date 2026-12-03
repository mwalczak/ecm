use std::collections::HashMap;

use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{
    UserRef,
    categories::{CategoryRef, Tree},
};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::{Level, double_option, non_blank},
};

/// Who sees a link besides teachers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, ToSchema)]
#[sqlx(type_name = "link_audience", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    /// Only teachers.
    Teachers,
    /// Every student.
    AllStudents,
    /// Only the students in `students`.
    SelectedStudents,
}

/// A web page teachers shared: with each other, with every student, or with some students.
#[derive(Serialize, ToSchema)]
pub struct Link {
    pub id: Uuid,
    #[schema(example = "https://www.bbc.co.uk/learningenglish")]
    pub url: String,
    #[schema(example = "BBC Learning English")]
    pub title: String,
    /// What it is good for.
    pub description: Option<String>,
    /// Where it belongs in the category tree; `null` for general links.
    pub category: Option<CategoryRef>,
    /// The level it suits, or the lower end of `level`–`level_max`; `null` for all levels.
    pub level: Option<Level>,
    pub level_max: Option<Level>,
    pub audience: Audience,
    /// For `selected_students`: who sees it. Teachers only; students get an empty list.
    pub students: Vec<UserRef>,
    /// Students: when you marked it as read; `null` if you haven't.
    pub read_at: Option<DateTime<Utc>>,
    /// Teachers: the students who marked it as read.
    pub read_by: Vec<UserRef>,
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
    category_id: Option<Uuid>,
    level: Option<Level>,
    level_max: Option<Level>,
    audience: Audience,
    shared_by: Option<Uuid>,
    shared_by_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const SELECT: &str = "SELECT l.id, l.url, l.title, l.description, l.category_id, l.level, l.level_max, l.audience,
    l.shared_by, coalesce(u.name, u.email) AS shared_by_name, l.created_at, l.updated_at
    FROM links l LEFT JOIN users u ON u.id = l.shared_by";

/// Restricts to the links a student sees: shared with all students, or with them.
fn visible_to(qb: &mut QueryBuilder<Postgres>, student: Uuid) {
    qb.push(
        " AND (l.audience = 'all_students' OR (l.audience = 'selected_students' AND EXISTS (
            SELECT 1 FROM link_students ls WHERE ls.link_id = l.id AND ls.student_id = ",
    )
    .push_bind(student)
    .push(")))");
}

/// Builds links from rows, adding who each is shared with for teachers (students don't see each other).
async fn with_students(
    state: &AppState,
    principal: &Principal,
    rows: Vec<LinkRow>,
    tree: &Tree,
) -> ApiResult<Vec<Link>> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut by_link: HashMap<Uuid, Vec<UserRef>> = HashMap::new();
    let mut read_by: HashMap<Uuid, Vec<UserRef>> = HashMap::new();
    let mut read_at: HashMap<Uuid, DateTime<Utc>> = HashMap::new();
    if principal.is_teacher() {
        let reads: Vec<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
            "SELECT r.link_id, u.id, coalesce(u.name, u.email) FROM link_reads r JOIN users u ON u.id = r.student_id
             WHERE r.link_id = ANY($1) ORDER BY lower(coalesce(u.name, u.email))",
        )
        .bind(&ids)
        .fetch_all(&state.db)
        .await?;
        for (link, id, name) in reads {
            read_by.entry(link).or_default().push(UserRef { id, name });
        }
    } else {
        let reads: Vec<(Uuid, DateTime<Utc>)> =
            sqlx::query_as("SELECT link_id, read_at FROM link_reads WHERE link_id = ANY($1) AND student_id = $2")
                .bind(&ids)
                .bind(principal.id)
                .fetch_all(&state.db)
                .await?;
        read_at.extend(reads);
    }
    if principal.is_teacher() {
        let shared: Vec<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
            "SELECT ls.link_id, u.id, coalesce(u.name, u.email) FROM link_students ls
             JOIN users u ON u.id = ls.student_id
             WHERE ls.link_id = ANY($1) ORDER BY lower(coalesce(u.name, u.email))",
        )
        .bind(&ids)
        .fetch_all(&state.db)
        .await?;
        for (link, id, name) in shared {
            by_link.entry(link).or_default().push(UserRef { id, name });
        }
    }
    Ok(rows
        .into_iter()
        .map(|r| Link {
            students: by_link.remove(&r.id).unwrap_or_default(),
            read_at: read_at.remove(&r.id),
            read_by: read_by.remove(&r.id).unwrap_or_default(),
            id: r.id,
            url: r.url,
            title: r.title,
            description: r.description,
            category: r.category_id.map(|id| tree.reference(id)),
            level: r.level,
            level_max: r.level_max,
            audience: r.audience,
            shared_by: UserRef::from_parts(r.shared_by, r.shared_by_name),
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
        .collect())
}

async fn load(state: &AppState, principal: &Principal, id: Uuid, tree: &Tree) -> ApiResult<Link> {
    let mut qb = QueryBuilder::new(SELECT);
    qb.push(" WHERE l.id = ").push_bind(id);
    if !principal.is_teacher() {
        visible_to(&mut qb, principal.id);
    }
    let row: LinkRow =
        qb.build_query_as().fetch_optional(&state.db).await?.ok_or_else(|| ApiError::not_found("link"))?;
    Ok(with_students(state, principal, vec![row], tree).await?.remove(0))
}

/// A clear message when the page is already shared.
async fn already_shared(state: &AppState, url_key: &str, except: Option<Uuid>, tree: &Tree) -> ApiResult<()> {
    let existing: Option<LinkRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE l.url_key = $1 AND l.id IS DISTINCT FROM $2")))
            .bind(url_key)
            .bind(except)
            .fetch_optional(&state.db)
            .await?;
    match existing {
        Some(l) => Err(ApiError::conflict(format!(
            "already shared as {:?}{}{}",
            l.title,
            l.category_id.map(|c| format!(" in {}", tree.path(c))).unwrap_or_default(),
            l.shared_by_name.map(|n| format!(" by {n}")).unwrap_or_default()
        ))),
        None => Ok(()),
    }
}

/// A level range: `level_max` needs `level` and must not be below it; equal to it means a single level.
fn levels(level: Option<Level>, level_max: Option<Level>) -> ApiResult<(Option<Level>, Option<Level>)> {
    match (level, level_max) {
        (None, Some(_)) => Err(ApiError::bad_request("level_max needs level")),
        (Some(min), Some(max)) if max < min => Err(ApiError::bad_request("level_max must not be below level")),
        (Some(min), Some(max)) if max == min => Ok((Some(min), None)),
        other => Ok(other),
    }
}

/// The students of a `selected_students` link: at least one, all of them students. Other audiences have none.
async fn audience_students(state: &AppState, audience: Audience, mut ids: Vec<Uuid>) -> ApiResult<Vec<Uuid>> {
    if audience != Audience::SelectedStudents {
        return Ok(Vec::new());
    }
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err(ApiError::bad_request("choose at least one student, or share with all students"));
    }
    let students: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id = ANY($1) AND role = 'student'")
        .bind(&ids)
        .fetch_one(&state.db)
        .await?;
    if students != ids.len() as i64 {
        return Err(ApiError::bad_request("student_ids must all be students"));
    }
    Ok(ids)
}

/// Makes `students` exactly the students a link is shared with.
async fn set_students(db: &mut PgConnection, link: Uuid, students: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM link_students WHERE link_id = $1 AND NOT (student_id = ANY($2))")
        .bind(link)
        .bind(students)
        .execute(&mut *db)
        .await?;
    sqlx::query("INSERT INTO link_students (link_id, student_id) SELECT $1, unnest($2::uuid[]) ON CONFLICT DO NOTHING")
        .bind(link)
        .bind(students)
        .execute(&mut *db)
        .await?;
    Ok(())
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListLinks {
    /// Category id or slug; includes its subcategories.
    pub category: Option<String>,
    /// Links for this level: those whose range covers it, and links for all levels.
    pub level: Option<Level>,
    /// Teachers: only links with this audience.
    pub audience: Option<Audience>,
    /// Teachers: the links this student sees (shared with all students or with them).
    pub student: Option<Uuid>,
    /// Part of the title, description or address.
    pub q: Option<String>,
}

/// List links.
///
/// Teachers see every link, with whom it is shared; students see the links shared with all students or with them.
/// By category (general links last), newest first.
#[utoipa::path(
    get, operation_id = "listLinks", path = "/v1/links", tag = "links", params(ListLinks),
    responses((status = 200, body = Vec<Link>), (status = 404, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListLinks>,
) -> ApiResult<Json<Vec<Link>>> {
    let tree = Tree::load(&state.db).await?;
    let mut qb = QueryBuilder::new(SELECT);
    qb.push(" WHERE true");
    if principal.is_teacher() {
        if let Some(audience) = query.audience {
            qb.push(" AND l.audience = ").push_bind(audience);
        }
        if let Some(student) = query.student {
            visible_to(&mut qb, student);
        }
    } else {
        visible_to(&mut qb, principal.id);
    }
    if let Some(category) = &query.category {
        qb.push(" AND l.category_id = ANY(").push_bind(tree.subtree(tree.resolve(category)?.id)).push(")");
    }
    if let Some(level) = query.level {
        qb.push(" AND (l.level IS NULL OR (l.level <= ")
            .push_bind(level)
            .push(" AND coalesce(l.level_max, l.level) >= ")
            .push_bind(level)
            .push("))");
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
    qb.push(" ORDER BY l.created_at DESC, l.id DESC");
    let rows: Vec<LinkRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let mut links = with_students(&state, &principal, rows, &tree).await?;
    links.sort_by_key(|l| l.category.as_ref().map_or((1, String::new()), |c| (0, c.path.to_lowercase())));
    Ok(Json(links))
}

#[derive(Deserialize, ToSchema)]
pub struct CreateLink {
    pub url: String,
    pub title: String,
    pub description: Option<String>,
    /// Category id or slug; none for a general link.
    pub category: Option<String>,
    /// None for all levels.
    pub level: Option<Level>,
    pub level_max: Option<Level>,
    /// Default `teachers`.
    pub audience: Option<Audience>,
    /// For `selected_students`: who sees it.
    #[serde(default)]
    pub student_ids: Vec<Uuid>,
    /// For `selected_students`: groups whose members (not paused now) see it too.
    #[serde(default)]
    pub group_ids: Vec<Uuid>,
}

/// Share a link.
///
/// Teachers only. Each page can be shared once; sharing it again answers 409 and says who shared it.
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
    let tree = Tree::load(&state.db).await?;
    let (url, url_key) = normalize_url(&body.url)?;
    let title = non_blank(Some(body.title)).ok_or_else(|| ApiError::bad_request("title is required"))?;
    let description = non_blank(body.description);
    let category_id = non_blank(body.category).map(|c| tree.resolve(&c).map(|r| r.id)).transpose()?;
    let (level, level_max) = levels(body.level, body.level_max)?;
    let audience = body.audience.unwrap_or(Audience::Teachers);
    let from_groups = super::groups::active_members(&mut *state.db.acquire().await?, &body.group_ids).await?;
    let students = audience_students(&state, audience, super::groups::merge(body.student_ids, from_groups)).await?;
    already_shared(&state, &url_key, None, &tree).await?;
    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "INSERT INTO links (id, url, url_key, title, description, category_id, level, level_max, audience, shared_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(id)
    .bind(&url)
    .bind(&url_key)
    .bind(&title)
    .bind(&description)
    .bind(category_id)
    .bind(level)
    .bind(level_max)
    .bind(audience)
    .bind(principal.id)
    .execute(&mut *tx)
    .await?;
    set_students(&mut tx, id, &students).await?;
    Event::new("link.created", "link", id)
        .changes(serde_json::json!({
            "url": url, "title": title, "category_id": category_id, "level": level, "level_max": level_max,
            "audience": audience, "student_ids": students,
        }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load(&state, &principal, id, &tree).await?)))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateLink {
    pub url: Option<String>,
    pub title: Option<String>,
    /// An empty string clears it.
    pub description: Option<String>,
    /// Category id or slug; `null` makes it a general link.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>)]
    pub category: Option<Option<String>>,
    /// `null` for all levels.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<Level>)]
    pub level: Option<Option<Level>>,
    /// `null` for a single level.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<Level>)]
    pub level_max: Option<Option<Level>>,
    pub audience: Option<Audience>,
    /// For `selected_students`: replaces who sees it.
    pub student_ids: Option<Vec<Uuid>>,
    /// For `selected_students`: adds the members of these groups who are not paused now.
    #[serde(default)]
    pub group_ids: Vec<Uuid>,
}

/// Update a link.
///
/// Teachers only. Also changes who it is shared with.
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
    let tree = Tree::load(&state.db).await?;
    let current = load(&state, &principal, id, &tree).await?;
    let (url, url_key) = normalize_url(body.url.as_deref().unwrap_or(&current.url))?;
    already_shared(&state, &url_key, Some(id), &tree).await?;
    let title = match body.title {
        Some(t) => non_blank(Some(t)).ok_or_else(|| ApiError::bad_request("title cannot be blank"))?,
        None => current.title.clone(),
    };
    let description = body.description.map_or_else(|| current.description.clone(), |d| non_blank(Some(d)));
    let current_category = current.category.as_ref().map(|c| c.id);
    let category_id = match body.category {
        None => current_category,
        Some(c) => non_blank(c).map(|c| tree.resolve(&c).map(|r| r.id)).transpose()?,
    };
    let (level, level_max) = levels(body.level.unwrap_or(current.level), body.level_max.unwrap_or(current.level_max))?;
    let audience = body.audience.unwrap_or(current.audience);
    let mut current_students: Vec<Uuid> = current.students.iter().map(|s| s.id).collect();
    current_students.sort();
    let from_groups = super::groups::active_members(&mut *state.db.acquire().await?, &body.group_ids).await?;
    let chosen = super::groups::merge(body.student_ids.unwrap_or_else(|| current_students.clone()), from_groups);
    let students = audience_students(&state, audience, chosen).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE links SET url = $2, url_key = $3, title = $4, description = $5, category_id = $6, level = $7,
           level_max = $8, audience = $9, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(&url)
    .bind(&url_key)
    .bind(&title)
    .bind(&description)
    .bind(category_id)
    .bind(level)
    .bind(level_max)
    .bind(audience)
    .execute(&mut *tx)
    .await?;
    set_students(&mut tx, id, &students).await?;
    let diff = Diff::default()
        .field("url", &current.url, &url)
        .field("title", &current.title, &title)
        .field("description", &current.description, &description)
        .field("category_id", &current_category, &category_id)
        .field("level", &current.level, &level)
        .field("level_max", &current.level_max, &level_max)
        .field("audience", &current.audience, &audience)
        .field("student_ids", &current_students, &students);
    if !diff.is_empty() {
        Event::new("link.updated", "link", id).changes(diff.into_value()).record(&mut *tx, (&principal).into()).await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, &principal, id, &tree).await?))
}

/// Delete a link.
///
/// Teachers only.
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
    let tree = Tree::load(&state.db).await?;
    let link = load(&state, &principal, id, &tree).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM links WHERE id = $1").bind(id).execute(&mut *tx).await?;
    Event::new("link.deleted", "link", id)
        .changes(serde_json::json!({ "url": link.url, "title": link.title }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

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

/// Mark a link as read.
///
/// Students only, for links shared with them. Marking it again keeps the first time.
#[utoipa::path(
    put, operation_id = "markLinkRead", path = "/v1/links/{id}/read", tag = "links", params(("id" = Uuid, Path)),
    responses((status = 200, body = Link), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn mark_read(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Link>> {
    if principal.is_teacher() {
        return Err(ApiError::forbidden("students mark links as read"));
    }
    let tree = Tree::load(&state.db).await?;
    load(&state, &principal, id, &tree).await?;
    sqlx::query("INSERT INTO link_reads (link_id, student_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(principal.id)
        .execute(&state.db)
        .await?;
    Ok(Json(load(&state, &principal, id, &tree).await?))
}

/// Mark a link as unread.
#[utoipa::path(
    delete, operation_id = "markLinkUnread", path = "/v1/links/{id}/read", tag = "links", params(("id" = Uuid, Path)),
    responses((status = 200, body = Link), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn mark_unread(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Link>> {
    if principal.is_teacher() {
        return Err(ApiError::forbidden("students mark links as read"));
    }
    let tree = Tree::load(&state.db).await?;
    load(&state, &principal, id, &tree).await?;
    sqlx::query("DELETE FROM link_reads WHERE link_id = $1 AND student_id = $2")
        .bind(id)
        .bind(principal.id)
        .execute(&state.db)
        .await?;
    Ok(Json(load(&state, &principal, id, &tree).await?))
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
