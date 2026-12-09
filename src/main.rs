use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ecm::{AppState, auth, config::Config, events::Actor, mail::Mailer};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: ecm [serve | migrate | create-key <email> [--teacher] | openapi]";

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["serve"] => serve().await,
        ["migrate"] => {
            let db = connect(&Config::from_env()?).await?;
            ecm::MIGRATOR.run(&db).await?;
            println!("migrations applied");
            Ok(())
        }
        ["create-key", email, flags @ ..] => create_key(email, flags.contains(&"--teacher")).await,
        ["openapi"] => {
            println!("{}", ecm::openapi(std::env::var("PUBLIC_URL").ok().as_deref()).to_pretty_json()?);
            Ok(())
        }
        ["-h" | "--help" | "help"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

async fn connect(config: &Config) -> Result<sqlx::PgPool> {
    PgPoolOptions::new().max_connections(10).connect(&config.database_url).await.context("connecting to the database")
}

async fn serve() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,tower_http=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let config = Config::from_env()?;
    let db = connect(&config).await?;
    ecm::MIGRATOR.run(&db).await?;
    let state = AppState {
        db,
        mailer: Arc::new(Mailer::from_config(config.smtp.as_ref(), &config.mail_from)?),
        public_url: config.public_url.clone(),
        rate_limiter: Arc::new(ecm::ratelimit::RateLimiter::new(config.rate_limit_per_minute)),
        google: config.google_client_id.clone().map(ecm::google::GoogleAuth::new).transpose()?.map(Arc::new),
        open_registration: config.open_registration,
        welcome_emails: config.welcome_emails,
        teacher_emails: config.teacher_emails.clone(),
        sealer: match &config.key_secret {
            Some(secret) => ecm::sealed::Sealer::from_hex(secret)?,
            None => {
                tracing::warn!("KEY_SECRET is not set; agent keys can be shown only until the next restart");
                ecm::sealed::Sealer::new(rand::random())
            }
        },
    };
    if state.google.is_none() {
        tracing::info!("GOOGLE_CLIENT_ID is not set; sign-in with Google is off");
    }
    ecm::ensure_teachers(&state, &config.teacher_emails).await?;
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", config.port)).await?;
    tracing::info!(port = config.port, "listening");
    axum::serve(listener, ecm::app(state)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

/// Prints a new key for a user, creating them (as a student, or a teacher with `--teacher`) if needed. For
/// bootstrapping the teacher without e-mail.
async fn create_key(email: &str, teacher: bool) -> Result<()> {
    let config = Config::from_env()?;
    let db = connect(&config).await?;
    ecm::MIGRATOR.run(&db).await?;
    let role = if teacher { "teacher" } else { "student" };
    let user_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO users (id, email, role) VALUES ($1, $2, $3::user_role)
         ON CONFLICT (lower(email)) DO UPDATE
           SET role = CASE WHEN $3 = 'teacher' THEN 'teacher'::user_role ELSE users.role END, updated_at = now()
         RETURNING id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(email)
    .bind(role)
    .fetch_one(&db)
    .await?;
    let key = auth::create_key(&mut *db.acquire().await?, user_id, Some("created with ecm create-key"), Actor::System)
        .await?;
    println!("{}", key.key);
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async { tokio::signal::ctrl_c().await.ok() };
    #[cfg(unix)]
    let term = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler").recv().await
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}
