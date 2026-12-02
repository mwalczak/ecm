use axum::extract::State;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{Page, Paging};
use crate::{
    AppState,
    auth::Principal,
    error::{ApiResult, ErrorBody},
    extract::{Json, Query},
};

/// One entry of the action log: who did what, when, and what changed.
#[derive(Serialize, ToSchema)]
pub struct EventEntry {
    pub id: Uuid,
    pub at: DateTime<Utc>,
    /// What happened, e.g. `exercise.created`, `assignment.created`, `attempt.submitted`, `attempt.reviewed`.
    #[schema(example = "attempt.submitted")]
    pub action: String,
    /// `user`, `key`, `category`, `exercise`, `assignment` or `attempt`.
    pub entity: String,
    pub entity_id: Uuid,
    /// The student the event concerns.
    pub student_id: Option<Uuid>,
    pub actor: EventActor,
    /// For updates `{"field": {"from": old, "to": new}}`; for creations the initial values.
    #[schema(value_type = Object, example = json!({"due_on": {"from": null, "to": "2026-12-10"}}))]
    pub changes: serde_json::Value,
}

#[derive(Serialize, ToSchema)]
pub struct EventActor {
    /// `user`, or `system` (startup and command-line tasks).
    pub kind: &'static str,
    pub id: Option<Uuid>,
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(sqlx::FromRow)]
struct EventRow {
    id: Uuid,
    at: DateTime<Utc>,
    action: String,
    entity: String,
    entity_id: Uuid,
    student_id: Option<Uuid>,
    actor_user_id: Option<Uuid>,
    user_name: Option<String>,
    user_email: Option<String>,
    changes: serde_json::Value,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListEvents {
    /// Exact action, e.g. `attempt.submitted`.
    pub action: Option<String>,
    pub entity: Option<String>,
    pub entity_id: Option<Uuid>,
    /// Events by this user.
    pub user_id: Option<Uuid>,
    /// Events about this student.
    pub student_id: Option<Uuid>,
    /// From this time on (inclusive).
    pub since: Option<DateTime<Utc>>,
    /// Before this time.
    pub until: Option<DateTime<Utc>>,
    /// 1 to 200, default 50.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// The action log.
///
/// Who did what and when, newest first.
#[utoipa::path(
    get, operation_id = "listEvents", path = "/v1/events", tag = "events", params(ListEvents),
    responses((status = 200, body = Page<EventEntry>), (status = 403, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<ListEvents>,
) -> ApiResult<Json<Page<EventEntry>>> {
    principal.require_teacher()?;
    let (limit, offset) = Paging { limit: query.limit, offset: query.offset }.resolve();
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT e.id, e.at, e.action, e.entity, e.entity_id, e.student_id, e.actor_user_id, u.name AS user_name,
                u.email AS user_email, e.changes
         FROM events e LEFT JOIN users u ON u.id = e.actor_user_id WHERE true",
    );
    if let Some(action) = query.action {
        qb.push(" AND e.action = ").push_bind(action);
    }
    if let Some(entity) = query.entity {
        qb.push(" AND e.entity = ").push_bind(entity);
    }
    if let Some(id) = query.entity_id {
        qb.push(" AND e.entity_id = ").push_bind(id);
    }
    if let Some(id) = query.user_id {
        qb.push(" AND e.actor_user_id = ").push_bind(id);
    }
    if let Some(id) = query.student_id {
        qb.push(" AND e.student_id = ").push_bind(id);
    }
    if let Some(since) = query.since {
        qb.push(" AND e.at >= ").push_bind(since);
    }
    if let Some(until) = query.until {
        qb.push(" AND e.at < ").push_bind(until);
    }
    qb.push(" ORDER BY e.at DESC, e.id DESC LIMIT ").push_bind(limit + 1).push(" OFFSET ").push_bind(offset);
    let rows: Vec<EventRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let entries = rows
        .into_iter()
        .map(|r| EventEntry {
            id: r.id,
            at: r.at,
            action: r.action,
            entity: r.entity,
            entity_id: r.entity_id,
            student_id: r.student_id,
            actor: match r.actor_user_id {
                Some(id) => EventActor { kind: "user", id: Some(id), name: r.user_name, email: r.user_email },
                None => EventActor { kind: "system", id: None, name: None, email: None },
            },
            changes: r.changes,
        })
        .collect();
    Ok(Json(Page::from_rows(entries, limit, offset)))
}
