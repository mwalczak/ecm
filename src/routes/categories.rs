use std::collections::{BTreeMap, HashMap};

use axum::{extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json as Jsonb;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    AppState,
    auth::Principal,
    error::{ApiError, ApiResult, ErrorBody},
    events::{Diff, Event},
    extract::{Json, Path, Query},
    models::{Level, double_option, is_slug, non_blank, slugify},
};

/// A node of the category tree.
#[derive(Clone, Serialize, ToSchema)]
pub struct Category {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    /// Short, stable name, e.g. `conditionals`. Use it (or the id) wherever a category is named.
    #[schema(example = "conditionals")]
    pub slug: String,
    #[schema(example = "Conditionals")]
    pub name: String,
    pub description: Option<String>,
    /// What the category covers at each CEFR level.
    #[schema(value_type = BTreeMap<String, String>, example = json!({"B1": "First and second conditional", "C1": "Mixed conditionals, inversion (Had I known…)"}))]
    pub levels: BTreeMap<Level, String>,
    /// Order among siblings, ascending.
    pub position: i32,
    /// Names from the root, e.g. `Grammar › Conditionals`.
    pub path: String,
    /// Exercises directly in this category.
    pub exercises: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Subcategories, in tree listings.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(no_recursion)]
    pub children: Option<Vec<Category>>,
}

/// A category mentioned in another record.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct CategoryRef {
    pub id: Uuid,
    pub slug: String,
    /// e.g. `Grammar › Conditionals`.
    pub path: String,
}

#[derive(Clone, sqlx::FromRow)]
pub struct CategoryRow {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub levels: Jsonb<BTreeMap<Level, String>>,
    pub position: i32,
    pub exercises: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// The whole tree, loaded at once (it is small): paths, subtrees and lookups by id or slug.
pub struct Tree {
    rows: Vec<CategoryRow>,
    index: HashMap<Uuid, usize>,
}

impl Tree {
    pub async fn load(db: impl sqlx::PgExecutor<'_>) -> sqlx::Result<Self> {
        let rows: Vec<CategoryRow> = sqlx::query_as(
            "SELECT c.id, c.parent_id, c.slug, c.name, c.description, c.levels, c.position,
                    (SELECT count(*) FROM exercises e WHERE e.category_id = c.id) AS exercises,
                    c.created_at, c.updated_at
             FROM categories c ORDER BY c.position, lower(c.name), c.id",
        )
        .fetch_all(db)
        .await?;
        let index = rows.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
        Ok(Self { rows, index })
    }

    pub fn get(&self, id: Uuid) -> Option<&CategoryRow> {
        self.index.get(&id).map(|&i| &self.rows[i])
    }

    /// A category by id or slug.
    pub fn resolve(&self, id_or_slug: &str) -> ApiResult<&CategoryRow> {
        let s = id_or_slug.trim();
        let found = match Uuid::parse_str(s) {
            Ok(id) => self.get(id),
            Err(_) => self.rows.iter().find(|r| r.slug == s.to_lowercase()),
        };
        found.ok_or_else(|| ApiError::not_found(&format!("category {s:?}")))
    }

    /// `Grammar › Conditionals › Third conditional`.
    pub fn path(&self, id: Uuid) -> String {
        let mut names = Vec::new();
        let mut next = Some(id);
        // The depth bound guards against a cycle, which updates refuse anyway.
        while let Some(row) = next.and_then(|id| self.get(id)).filter(|_| names.len() < 50) {
            names.push(row.name.as_str());
            next = row.parent_id;
        }
        names.reverse();
        names.join(" › ")
    }

    pub fn reference(&self, id: Uuid) -> CategoryRef {
        CategoryRef { id, slug: self.get(id).map(|r| r.slug.clone()).unwrap_or_default(), path: self.path(id) }
    }

    /// The category and everything below it.
    pub fn subtree(&self, id: Uuid) -> Vec<Uuid> {
        let mut out = vec![id];
        let mut i = 0;
        while i < out.len() {
            let parent = out[i];
            out.extend(self.rows.iter().filter(|r| r.parent_id == Some(parent)).map(|r| r.id));
            i += 1;
        }
        out
    }

    fn to_api(&self, row: &CategoryRow, children: Option<Vec<Category>>) -> Category {
        Category {
            id: row.id,
            parent_id: row.parent_id,
            slug: row.slug.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            levels: row.levels.0.clone(),
            position: row.position,
            path: self.path(row.id),
            exercises: row.exercises,
            created_at: row.created_at,
            updated_at: row.updated_at,
            children,
        }
    }

    /// The category with its subcategories nested.
    fn nested(&self, row: &CategoryRow) -> Category {
        let children = self.rows.iter().filter(|r| r.parent_id == Some(row.id)).map(|r| self.nested(r)).collect();
        self.to_api(row, Some(children))
    }
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListCategories {
    /// `tree` (default): root categories with `children` nested. `flat`: every category, each with its `path`.
    pub format: Option<String>,
}

/// List categories.
///
/// The whole tree. Everyone can read it; agents use it to pick categories for new exercises.
#[utoipa::path(
    get, operation_id = "listCategories", path = "/v1/categories", tag = "categories", params(ListCategories),
    responses((status = 200, body = Vec<Category>))
)]
pub async fn list(
    State(state): State<AppState>,
    _principal: Principal,
    Query(query): Query<ListCategories>,
) -> ApiResult<Json<Vec<Category>>> {
    let tree = Tree::load(&state.db).await?;
    Ok(Json(match query.format.as_deref() {
        None | Some("tree") => tree.rows.iter().filter(|r| r.parent_id.is_none()).map(|r| tree.nested(r)).collect(),
        Some("flat") => tree.rows.iter().map(|r| tree.to_api(r, None)).collect(),
        Some(other) => return Err(ApiError::bad_request(format!("format is `tree` or `flat`, not {other:?}"))),
    }))
}

fn level_map(levels: BTreeMap<String, String>) -> ApiResult<BTreeMap<Level, String>> {
    let mut out = BTreeMap::new();
    for (level, text) in levels {
        let parsed = Level::parse(&level).ok_or_else(|| {
            ApiError::bad_request(format!("unknown level {level:?}; levels are A1, A2, B1, B2, C1, C2"))
        })?;
        if let Some(text) = non_blank(Some(text)) {
            out.insert(parsed, text);
        }
    }
    Ok(out)
}

fn valid_slug(slug: Option<String>, name: &str) -> ApiResult<String> {
    let slug = non_blank(slug).map(|s| s.to_lowercase()).unwrap_or_else(|| slugify(name));
    if !is_slug(&slug) {
        return Err(ApiError::bad_request(format!(
            "invalid slug {slug:?}: lowercase letters and digits in dash-separated words, e.g. `third-conditional`"
        )));
    }
    Ok(slug)
}

#[derive(Deserialize, ToSchema)]
pub struct CreateCategory {
    /// The parent's id or slug; none for a root category.
    pub parent: Option<String>,
    #[schema(example = "Third conditional")]
    pub name: String,
    /// Default: made from the name.
    pub slug: Option<String>,
    pub description: Option<String>,
    #[schema(value_type = BTreeMap<String, String>, example = json!({"B2": "Form and use", "C1": "Mixed with second conditional"}))]
    #[serde(default)]
    pub levels: BTreeMap<String, String>,
    pub position: Option<i32>,
}

/// Create a category.
#[utoipa::path(
    post, operation_id = "createCategory", path = "/v1/categories", tag = "categories", request_body = CreateCategory,
    responses((status = 201, body = Category), (status = 403, body = ErrorBody), (status = 409, body = ErrorBody, description = "Slug taken"))
)]
pub async fn create(
    State(state): State<AppState>,
    principal: Principal,
    Json(body): Json<CreateCategory>,
) -> ApiResult<(StatusCode, Json<Category>)> {
    principal.require_teacher()?;
    let tree = Tree::load(&state.db).await?;
    let parent_id = body.parent.as_deref().map(|p| tree.resolve(p).map(|r| r.id)).transpose()?;
    let name = non_blank(Some(body.name)).ok_or_else(|| ApiError::bad_request("name is required"))?;
    let slug = valid_slug(body.slug, &name)?;
    let levels = level_map(body.levels)?;
    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    insert(&mut tx, id, parent_id, &slug, &name, non_blank(body.description), &levels, body.position.unwrap_or(0))
        .await?;
    Event::new("category.created", "category", id)
        .changes(serde_json::json!({ "parent_id": parent_id, "slug": slug, "name": name, "levels": levels }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    let tree = Tree::load(&state.db).await?;
    Ok((StatusCode::CREATED, Json(tree.nested(tree.get(id).expect("just created")))))
}

#[allow(clippy::too_many_arguments)]
pub async fn insert(
    db: &mut sqlx::PgConnection,
    id: Uuid,
    parent_id: Option<Uuid>,
    slug: &str,
    name: &str,
    description: Option<String>,
    levels: &BTreeMap<Level, String>,
    position: i32,
) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO categories (id, parent_id, slug, name, description, levels, position)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(parent_id)
    .bind(slug)
    .bind(name)
    .bind(description)
    .bind(Jsonb(levels))
    .bind(position)
    .execute(db)
    .await
    .map_err(|e| match ApiError::from(e) {
        ApiError::Conflict(_) => ApiError::conflict(format!("a category with slug {slug:?} already exists")),
        other => other,
    })?;
    Ok(())
}

/// Get a category.
///
/// With its subcategories nested.
#[utoipa::path(
    get, operation_id = "getCategory", path = "/v1/categories/{id}", tag = "categories",
    params(("id" = String, Path, description = "Category id or slug")),
    responses((status = 200, body = Category), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    _principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<Json<Category>> {
    let tree = Tree::load(&state.db).await?;
    Ok(Json(tree.nested(tree.resolve(&id)?)))
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateCategory {
    /// The new parent's id or slug; `null` makes it a root category.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>)]
    pub parent: Option<Option<String>>,
    pub name: Option<String>,
    pub slug: Option<String>,
    /// An empty string clears it.
    pub description: Option<String>,
    /// Replaces all level descriptions.
    #[schema(value_type = Option<BTreeMap<String, String>>)]
    pub levels: Option<BTreeMap<String, String>>,
    pub position: Option<i32>,
}

/// Update a category.
///
/// Also moves it (and its subtree) under another parent.
#[utoipa::path(
    patch, operation_id = "updateCategory", path = "/v1/categories/{id}", tag = "categories",
    params(("id" = String, Path, description = "Category id or slug")), request_body = UpdateCategory,
    responses((status = 200, body = Category), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody))
)]
pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(body): Json<UpdateCategory>,
) -> ApiResult<Json<Category>> {
    principal.require_teacher()?;
    let tree = Tree::load(&state.db).await?;
    let current = tree.resolve(&id)?.clone();
    let parent_id = match body.parent {
        None => current.parent_id,
        Some(None) => None,
        Some(Some(p)) => {
            let parent = tree.resolve(&p)?.id;
            if tree.subtree(current.id).contains(&parent) {
                return Err(ApiError::bad_request("a category cannot move under itself or its subcategories"));
            }
            Some(parent)
        }
    };
    let name = match body.name {
        Some(n) => non_blank(Some(n)).ok_or_else(|| ApiError::bad_request("name cannot be blank"))?,
        None => current.name.clone(),
    };
    let slug = match body.slug {
        Some(s) => valid_slug(Some(s), &name)?,
        None => current.slug.clone(),
    };
    let description = body.description.map_or_else(|| current.description.clone(), |d| non_blank(Some(d)));
    let levels = body.levels.map(level_map).transpose()?.unwrap_or_else(|| current.levels.0.clone());
    let position = body.position.unwrap_or(current.position);
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE categories SET parent_id = $2, slug = $3, name = $4, description = $5, levels = $6, position = $7,
           updated_at = now() WHERE id = $1",
    )
    .bind(current.id)
    .bind(parent_id)
    .bind(&slug)
    .bind(&name)
    .bind(&description)
    .bind(Jsonb(&levels))
    .bind(position)
    .execute(&mut *tx)
    .await?;
    let diff = Diff::default()
        .field("parent_id", &current.parent_id, &parent_id)
        .field("slug", &current.slug, &slug)
        .field("name", &current.name, &name)
        .field("description", &current.description, &description)
        .field("levels", &current.levels.0, &levels)
        .field("position", &current.position, &position);
    if !diff.is_empty() {
        Event::new("category.updated", "category", current.id)
            .changes(diff.into_value())
            .record(&mut *tx, (&principal).into())
            .await?;
    }
    tx.commit().await?;
    let tree = Tree::load(&state.db).await?;
    Ok(Json(tree.nested(tree.get(current.id).expect("exists"))))
}

/// Delete a category.
///
/// Only an empty one: move or delete its subcategories and exercises first.
#[utoipa::path(
    delete, operation_id = "deleteCategory", path = "/v1/categories/{id}", tag = "categories",
    params(("id" = String, Path, description = "Category id or slug")),
    responses((status = 204), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody, description = "Not empty"))
)]
pub async fn delete(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    principal.require_teacher()?;
    let tree = Tree::load(&state.db).await?;
    let category = tree.resolve(&id)?;
    if tree.subtree(category.id).len() > 1 || category.exercises > 0 {
        return Err(ApiError::conflict(format!(
            "category {:?} has subcategories or exercises; move or delete them first",
            category.slug
        )));
    }
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM categories WHERE id = $1").bind(category.id).execute(&mut *tx).await?;
    Event::new("category.deleted", "category", category.id)
        .changes(serde_json::json!({ "slug": category.slug, "name": category.name }))
        .record(&mut *tx, (&principal).into())
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
