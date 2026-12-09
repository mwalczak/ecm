use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub port: u16,
    /// Public base URL of the API, e.g. `https://ecm.example.com`, used in e-mails and the OpenAPI document.
    pub public_url: Option<String>,
    /// Users made teachers at startup.
    pub teacher_emails: Vec<String>,
    pub smtp: Option<Smtp>,
    pub mail_from: String,
    /// Requests per key per minute; 0 turns limiting off.
    pub rate_limit_per_minute: u32,
    /// OAuth client ID for sign-in with Google; without it, Google sign-in is off.
    pub google_client_id: Option<String>,
    /// Whether people unknown to ECM can join as students by signing in with Google. Default `true`.
    pub open_registration: bool,
    /// Whether new students (added by a teacher) and new teachers get a welcome e-mail with a key. Default `true`.
    pub welcome_emails: bool,
    /// 64 hex characters for encrypting agent keys. Without it a random one is used, and agent keys made before a
    /// restart can't be shown again (people reset them).
    pub key_secret: Option<String>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            database_url: std::env::var("DATABASE_URL").context("DATABASE_URL is not set")?,
            port: var("PORT").map(|p| p.parse()).transpose().context("PORT")?.unwrap_or(8080),
            public_url: var("PUBLIC_URL").map(|u| u.trim_end_matches('/').to_owned()),
            teacher_emails: var("TEACHER_EMAILS")
                .map(|v| v.split(',').map(|e| e.trim().to_owned()).filter(|e| !e.is_empty()).collect())
                .unwrap_or_default(),
            smtp: Smtp::from_env()?,
            rate_limit_per_minute: var("RATE_LIMIT_PER_MINUTE")
                .map(|v| v.parse())
                .transpose()
                .context("RATE_LIMIT_PER_MINUTE")?
                .unwrap_or(600),
            google_client_id: var("GOOGLE_CLIENT_ID"),
            open_registration: flag("OPEN_REGISTRATION", true)?,
            welcome_emails: flag("WELCOME_EMAILS", true)?,
            key_secret: var("KEY_SECRET"),
            mail_from: var("MAIL_FROM")
                .or_else(|| var("SMTP_USERNAME").map(|u| format!("ECM <{u}>")))
                .unwrap_or_else(|| "ECM <ecm@localhost>".to_owned()),
        })
    }
}

/// A true/false setting, with its default when unset.
fn flag(name: &str, default: bool) -> Result<bool> {
    var(name)
        .map(|v| match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => Err(anyhow::anyhow!("{name} must be true or false, not {v:?}")),
        })
        .transpose()
        .map(|v| v.unwrap_or(default))
}

/// Where e-mails go. Without either setting, they are only logged.
#[derive(Clone, Debug)]
pub enum Smtp {
    /// `SMTP_URL`, e.g. `smtp://localhost:1025` (Mailpit) or `smtps://user:pass@host:465`.
    Url(String),
    /// `SMTP_HOST`, `SMTP_PORT` (465: implicit TLS, otherwise STARTTLS), `SMTP_USERNAME`, `SMTP_PASSWORD`.
    Server { host: String, port: u16, username: String, password: String },
}

impl Smtp {
    fn from_env() -> Result<Option<Self>> {
        if let Some(url) = var("SMTP_URL") {
            return Ok(Some(Self::Url(url)));
        }
        let Some(host) = var("SMTP_HOST") else { return Ok(None) };
        Ok(Some(Self::Server {
            host,
            port: var("SMTP_PORT").map(|p| p.parse()).transpose().context("SMTP_PORT")?.unwrap_or(465),
            username: var("SMTP_USERNAME").context("SMTP_HOST is set but SMTP_USERNAME is not")?,
            password: var("SMTP_PASSWORD").context("SMTP_HOST is set but SMTP_PASSWORD is not")?,
        }))
    }
}

/// An environment variable, treating empty values as unset.
fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}
