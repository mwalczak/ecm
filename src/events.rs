//! The action log: who (a user or the system) did what to which record, when, and what changed.
use serde_json::{Map, Value, json};
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::auth::Principal;

#[derive(Clone, Copy, Debug)]
pub enum Actor {
    User(Uuid),
    /// Startup and command-line tasks.
    System,
}

impl From<&Principal> for Actor {
    fn from(p: &Principal) -> Self {
        Self::User(p.id)
    }
}

/// An entry for the log, e.g. `Event::new("exercise.updated", "exercise", id).changes(diff)`.
pub struct Event {
    action: &'static str,
    entity: &'static str,
    entity_id: Uuid,
    student_id: Option<Uuid>,
    changes: Value,
}

impl Event {
    pub fn new(action: &'static str, entity: &'static str, entity_id: Uuid) -> Self {
        Self { action, entity, entity_id, student_id: None, changes: json!({}) }
    }

    /// The student the event concerns, so it shows in their timeline.
    pub fn student(mut self, student_id: Uuid) -> Self {
        self.student_id = Some(student_id);
        self
    }

    pub fn changes(mut self, changes: Value) -> Self {
        self.changes = changes;
        self
    }

    pub async fn record(self, db: impl PgExecutor<'_>, actor: Actor) -> sqlx::Result<()> {
        let user_id = match actor {
            Actor::User(id) => Some(id),
            Actor::System => None,
        };
        sqlx::query(
            "INSERT INTO events (id, actor_user_id, action, entity, entity_id, student_id, changes)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(self.action)
        .bind(self.entity)
        .bind(self.entity_id)
        .bind(self.student_id)
        .bind(self.changes)
        .execute(db)
        .await?;
        Ok(())
    }
}

/// Collects field changes as `{"field": {"from": old, "to": new}}`, leaving out unchanged fields.
#[derive(Default)]
pub struct Diff(Map<String, Value>);

impl Diff {
    pub fn field<T: serde::Serialize + PartialEq>(mut self, name: &str, from: &T, to: &T) -> Self {
        if from != to {
            self.0.insert(name.to_owned(), json!({ "from": from, "to": to }));
        }
        self
    }

    /// A field too long to log in full (item lists, passages): records only that it changed.
    pub fn changed<T: PartialEq>(mut self, name: &str, from: &T, to: &T) -> Self {
        if from != to {
            self.0.insert(name.to_owned(), json!({ "changed": true }));
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }
}
