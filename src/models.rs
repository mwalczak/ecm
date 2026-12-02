//! Enums shared by the database and the API, and small helpers.
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, ToSchema)]
#[sqlx(type_name = "user_role", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Manages students, the category tree and exercises, and assigns and reviews work.
    Teacher,
    /// Does the exercises assigned to them, and can make their own (e.g. with their AI agent).
    Student,
}

/// A CEFR level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, sqlx::Type, ToSchema)]
#[sqlx(type_name = "cefr_level")]
pub enum Level {
    A1,
    A2,
    B1,
    B2,
    C1,
    C2,
}

impl Level {
    pub const ALL: [Self; 6] = [Self::A1, Self::A2, Self::B1, Self::B2, Self::C1, Self::C2];

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_uppercase();
        Self::ALL.into_iter().find(|l| format!("{l:?}") == s)
    }

    /// A level or a range such as `C1-C2` or `B2–C1`.
    pub fn parse_range(s: &str) -> Option<(Self, Option<Self>)> {
        match s.split_once(['-', '–']) {
            None => Some((Self::parse(s)?, None)),
            Some((from, to)) => {
                let (from, to) = (Self::parse(from)?, Self::parse(to)?);
                (from <= to).then_some((from, (from != to).then_some(to)))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, ToSchema)]
#[sqlx(type_name = "item_type", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum ItemType {
    /// Pick one of `options`; graded against `correct_option_id`.
    MultipleChoice,
    /// Type a word or phrase; graded against `answers` (case, spacing, quote style and final punctuation ignored).
    GapFill,
    /// A free answer (a sentence, a rewrite, a short text); the teacher grades it. `answers` are sample answers.
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, ToSchema)]
#[sqlx(type_name = "assignment_status", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum AssignmentStatus {
    /// Not tried yet.
    Assigned,
    /// The latest attempt has open answers waiting for the teacher.
    Submitted,
    /// The latest attempt is fully graded.
    Completed,
}

/// Distinguishes "field absent" (`None`) from "field set to null" (`Some(None)`) in PATCH bodies.
pub fn double_option<'de, T, D>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Trims a string, turning blank into `None`.
pub fn non_blank(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Whether `s` is a slug: lowercase letters and digits in dash-separated words, up to 60 characters.
pub fn is_slug(s: &str) -> bool {
    (1..=60).contains(&s.len())
        && s.split('-').all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// A slug made from a name: "Third conditional" → `third-conditional`.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out = out.trim_end_matches('-').to_owned();
    out.truncate(60);
    out.trim_end_matches('-').to_owned()
}

/// A language code such as `pl` or `pt-BR`, lowercased language part.
pub fn language_code(s: Option<String>) -> Result<Option<String>, String> {
    let Some(s) = non_blank(s) else { return Ok(None) };
    let (lang, region) = s.split_once('-').map_or((s.as_str(), None), |(l, r)| (l, Some(r)));
    let valid = (2..=3).contains(&lang.len())
        && lang.chars().all(|c| c.is_ascii_alphabetic())
        && region.is_none_or(|r| (2..=4).contains(&r.len()) && r.chars().all(|c| c.is_ascii_alphanumeric()));
    if !valid {
        return Err(format!("invalid language code {s:?}; use e.g. `pl` or `pt-BR`"));
    }
    Ok(Some(match region {
        Some(r) => format!("{}-{}", lang.to_lowercase(), r.to_uppercase()),
        None => lang.to_lowercase(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_ranges() {
        assert_eq!(Level::parse(" c1 "), Some(Level::C1));
        assert_eq!(Level::parse("D1"), None);
        assert_eq!(Level::parse_range("C1-C2"), Some((Level::C1, Some(Level::C2))));
        assert_eq!(Level::parse_range("B2–C1"), Some((Level::B2, Some(Level::C1))));
        assert_eq!(Level::parse_range("B1-B1"), Some((Level::B1, None)));
        assert_eq!(Level::parse_range("C2-C1"), None);
        assert!(Level::A2 < Level::B1);
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Alternatives to \"if\""), "alternatives-to-if");
        assert_eq!(slugify("  Third   conditional! "), "third-conditional");
        assert!(is_slug("cleft-c1"));
        assert!(!is_slug("Cleft"));
        assert!(!is_slug("a--b"));
        assert!(!is_slug("-a"));
    }

    #[test]
    fn language_codes() {
        assert_eq!(language_code(Some(" PL ".into())), Ok(Some("pl".into())));
        assert_eq!(language_code(Some("pt-br".into())), Ok(Some("pt-BR".into())));
        assert_eq!(language_code(Some("".into())), Ok(None));
        assert!(language_code(Some("polish".into())).is_err());
    }
}
