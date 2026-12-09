pub mod auth;
pub mod config;
pub mod error;
pub mod events;
pub mod extract;
pub mod google;
pub mod items;
pub mod mail;
pub mod models;
pub mod ratelimit;
pub mod routes;
pub mod sealed;

use std::sync::Arc;

use sqlx::PgPool;

pub use routes::{app, openapi};

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub mailer: Arc<mail::Mailer>,
    /// Public base URL of the API, for links in e-mails.
    pub public_url: Option<String>,
    /// Requests per key per minute.
    pub rate_limiter: Arc<ratelimit::RateLimiter>,
    /// Sign-in with Google; `None` when `GOOGLE_CLIENT_ID` is not set.
    pub google: Option<Arc<google::GoogleAuth>>,
    /// Whether unknown Google users join as students (`OPEN_REGISTRATION`).
    pub open_registration: bool,
    /// Whether new students and teachers are e-mailed a welcome with a key (`WELCOME_EMAILS`).
    pub welcome_emails: bool,
    /// Teachers by configuration (`TEACHER_EMAILS`); the app can't make them students.
    pub teacher_emails: Vec<String>,
    /// Encrypts agent keys so people can see theirs again (`KEY_SECRET`).
    pub sealer: sealed::Sealer,
}

/// Makes the configured e-mails teachers, creating their users if needed. A teacher who never had a key gets one by
/// e-mail; without SMTP, use `ecm create-key <email> --teacher` instead.
pub async fn ensure_teachers(state: &AppState, emails: &[String]) -> anyhow::Result<()> {
    for email in emails {
        let before: Option<models::Role> = sqlx::query_scalar("SELECT role FROM users WHERE lower(email) = lower($1)")
            .bind(email)
            .fetch_optional(&state.db)
            .await?;
        let id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, email, role) VALUES ($1, $2, 'teacher')
             ON CONFLICT (lower(email)) DO UPDATE SET role = 'teacher',
               updated_at = CASE WHEN users.role = 'teacher' THEN users.updated_at ELSE now() END
             RETURNING id",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(email)
        .fetch_one(&state.db)
        .await?;
        let event = match before {
            None => Some(
                events::Event::new("user.created", "user", id)
                    .changes(serde_json::json!({ "email": email, "role": "teacher", "via": "TEACHER_EMAILS" })),
            ),
            Some(models::Role::Student) => Some(events::Event::new("user.updated", "user", id).changes(
                serde_json::json!({ "role": { "from": "student", "to": "teacher" }, "via": "TEACHER_EMAILS" }),
            )),
            Some(models::Role::Teacher) => None,
        };
        if let Some(event) = event {
            event.record(&state.db, events::Actor::System).await?;
        }
        let had_key: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM api_keys WHERE user_id = $1)")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
        if had_key {
            continue;
        }
        if !state.welcome_emails {
            continue;
        }
        if !state.mailer.delivers() {
            tracing::warn!(%email, "teacher has no key and SMTP is not configured; run `ecm create-key <email> --teacher`");
            continue;
        }
        let key = auth::create_key(&mut *state.db.acquire().await?, id, Some("welcome e-mail"), events::Actor::System)
            .await?;
        state.mailer.send(mail::welcome_mail(
            state.public_url.as_deref(),
            email,
            None,
            models::Role::Teacher,
            &key.key,
        ));
        tracing::info!(%email, "e-mailed a key to a new teacher");
    }
    Ok(())
}
