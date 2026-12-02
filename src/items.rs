//! The questions of an exercise: validation, what students may see, and grading.
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::models::{ItemType, non_blank};

pub const MAX_ITEMS: usize = 100;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ChoiceOption {
    #[schema(example = "c")]
    pub id: String,
    #[schema(example = "What")]
    pub text: String,
}

/// One question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Item {
    /// Unique within the exercise, e.g. `q1`.
    pub id: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    /// What the item practises, e.g. `wh-cleft` or `mixed-conditional`. Mistakes are summed up by skill, so use the
    /// same names across exercises.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[schema(example = "___ I really need right now is a long holiday.")]
    pub prompt: String,
    /// `multiple_choice` only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ChoiceOption>,
    /// `multiple_choice` only. Hidden from students until they submit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correct_option_id: Option<String>,
    /// `gap_fill`: the accepted answers. `open`: sample answers. Hidden from students until they submit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<String>,
    /// Shown before answering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Shown after answering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    /// A note for speakers of the exercise's `l1` (e.g. how Polish says it differently). Shown after answering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l1_note: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct OptionInput {
    /// Default `a`, `b`, `c`… by position.
    pub id: Option<String>,
    pub text: String,
}

/// A question as written by a teacher or an agent.
#[derive(Deserialize, ToSchema)]
pub struct ItemInput {
    /// Default `q1`, `q2`… by position.
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub skill: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<OptionInput>,
    pub correct_option_id: Option<String>,
    #[serde(default)]
    pub answers: Vec<String>,
    pub hint: Option<String>,
    pub explanation: Option<String>,
    pub l1_note: Option<String>,
}

/// Checks and normalizes the items of an exercise.
pub fn validate(inputs: Vec<ItemInput>) -> Result<Vec<Item>, String> {
    if inputs.is_empty() || inputs.len() > MAX_ITEMS {
        return Err(format!("an exercise needs 1 to {MAX_ITEMS} items"));
    }
    let mut items: Vec<Item> = Vec::with_capacity(inputs.len());
    for (i, input) in inputs.into_iter().enumerate() {
        let id = non_blank(input.id).unwrap_or_else(|| format!("q{}", i + 1));
        let at = format!("item {id:?}");
        if id.len() > 40 || items.iter().any(|it| it.id == id) {
            return Err(format!("{at}: ids must be unique and at most 40 characters"));
        }
        let prompt = non_blank(Some(input.prompt)).ok_or_else(|| format!("{at}: prompt is required"))?;
        let answers: Vec<String> = input.answers.into_iter().filter_map(|a| non_blank(Some(a))).collect();
        let mut options: Vec<ChoiceOption> = Vec::new();
        for (j, option) in input.options.into_iter().enumerate() {
            let option_id = non_blank(option.id).unwrap_or_else(|| option_letter(j));
            let text = non_blank(Some(option.text)).ok_or_else(|| format!("{at}: option {option_id:?} has no text"))?;
            if options.iter().any(|o| o.id == option_id) {
                return Err(format!("{at}: option id {option_id:?} is used twice"));
            }
            options.push(ChoiceOption { id: option_id, text });
        }
        let correct_option_id = non_blank(input.correct_option_id);
        match input.item_type {
            ItemType::MultipleChoice => {
                if !(2..=10).contains(&options.len()) {
                    return Err(format!("{at}: multiple_choice needs 2 to 10 options"));
                }
                if !correct_option_id.as_ref().is_some_and(|c| options.iter().any(|o| &o.id == c)) {
                    return Err(format!("{at}: correct_option_id must be the id of one of its options"));
                }
                if !answers.is_empty() {
                    return Err(format!("{at}: multiple_choice uses correct_option_id, not answers"));
                }
            }
            ItemType::GapFill | ItemType::Open => {
                if !options.is_empty() || correct_option_id.is_some() {
                    return Err(format!("{at}: only multiple_choice has options"));
                }
                if input.item_type == ItemType::GapFill && answers.is_empty() {
                    return Err(format!("{at}: gap_fill needs at least one accepted answer in answers"));
                }
            }
        }
        items.push(Item {
            id,
            item_type: input.item_type,
            skill: non_blank(input.skill),
            prompt,
            options,
            correct_option_id,
            answers,
            hint: non_blank(input.hint),
            explanation: non_blank(input.explanation),
            l1_note: non_blank(input.l1_note),
        });
    }
    Ok(items)
}

fn option_letter(i: usize) -> String {
    char::from(b'a' + (i % 26) as u8).to_string()
}

impl Item {
    /// The item as a student sees it before answering: no answers, explanations or L1 notes.
    pub fn redacted(&self) -> Self {
        Self { correct_option_id: None, answers: Vec::new(), explanation: None, l1_note: None, ..self.clone() }
    }

    /// The right answer(s) as text: the correct option, the accepted answers, or sample answers.
    pub fn expected(&self) -> Vec<String> {
        match self.item_type {
            ItemType::MultipleChoice => self
                .options
                .iter()
                .filter(|o| Some(&o.id) == self.correct_option_id.as_ref())
                .map(|o| o.text.clone())
                .collect(),
            ItemType::GapFill | ItemType::Open => self.answers.clone(),
        }
    }

    /// Grades an answer: the answer as text (a chosen option's text) and whether it is right, or `None` for open
    /// items, which the teacher grades. Multiple choice takes an option id or the option's text.
    pub fn grade(&self, given: &str) -> (String, Option<bool>) {
        let given = given.trim();
        match self.item_type {
            ItemType::MultipleChoice => {
                let chosen = self.options.iter().find(|o| o.id.eq_ignore_ascii_case(given)).or_else(|| {
                    let given = normalize(given);
                    self.options.iter().find(|o| normalize(&o.text) == given)
                });
                match chosen {
                    Some(o) => (o.text.clone(), Some(Some(&o.id) == self.correct_option_id.as_ref())),
                    None => (given.to_owned(), Some(false)),
                }
            }
            ItemType::GapFill => {
                let normalized = normalize(given);
                let right = !normalized.is_empty() && self.answers.iter().any(|a| normalize(a) == normalized);
                (given.to_owned(), Some(right))
            }
            ItemType::Open => (given.to_owned(), None),
        }
    }
}

/// Makes typed answers comparable: case, spacing, typographic quotes and dashes, and final punctuation don't count.
pub fn normalize(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '`' | '\u{b4}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            c => c,
        })
        .collect::<String>()
        .to_lowercase();
    let words = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    words.trim_matches(|c: char| ".,!?;:\"".contains(c)).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice() -> Item {
        validate(vec![ItemInput {
            id: None,
            item_type: ItemType::MultipleChoice,
            skill: Some(" wh-cleft ".into()),
            prompt: "___ I need is a holiday.".into(),
            options: ["That", "What", "It"].map(|t| OptionInput { id: None, text: t.into() }).into(),
            correct_option_id: Some("b".into()),
            answers: vec![],
            hint: None,
            explanation: Some("Wh-cleft.".into()),
            l1_note: None,
        }])
        .unwrap()
        .remove(0)
    }

    #[test]
    fn multiple_choice_defaults_and_grading() {
        let item = choice();
        assert_eq!(item.id, "q1");
        assert_eq!(item.skill.as_deref(), Some("wh-cleft"));
        assert_eq!(item.options[1], ChoiceOption { id: "b".into(), text: "What".into() });
        assert_eq!(item.grade("b"), ("What".into(), Some(true)));
        assert_eq!(item.grade("B"), ("What".into(), Some(true)));
        assert_eq!(item.grade(" what. "), ("What".into(), Some(true)), "the option's text works too");
        assert_eq!(item.grade("a"), ("That".into(), Some(false)));
        assert_eq!(item.grade("Which"), ("Which".into(), Some(false)));
        assert_eq!(item.expected(), vec!["What"]);
        let hidden = item.redacted();
        assert!(hidden.correct_option_id.is_none() && hidden.explanation.is_none());
        assert_eq!(hidden.options.len(), 3);
    }

    #[test]
    fn gap_fill_and_open() {
        let items = validate(vec![
            ItemInput {
                id: Some("g".into()),
                item_type: ItemType::GapFill,
                skill: None,
                prompt: "If I ___ (know), I would have told you.".into(),
                options: vec![],
                correct_option_id: None,
                answers: vec!["had known".into(), "'d known".into()],
                hint: None,
                explanation: None,
                l1_note: None,
            },
            ItemInput {
                id: None,
                item_type: ItemType::Open,
                skill: None,
                prompt: "Rewrite with a cleft.".into(),
                options: vec![],
                correct_option_id: None,
                answers: vec![],
                hint: None,
                explanation: None,
                l1_note: None,
            },
        ])
        .unwrap();
        assert_eq!(items[0].grade("  Had   KNOWN. ").1, Some(true));
        assert_eq!(items[0].grade("\u{2019}d known").1, Some(true), "typographic apostrophes are fine");
        assert_eq!(items[0].grade("knew").1, Some(false));
        assert_eq!(items[0].grade("").1, Some(false));
        assert_eq!(items[1].id, "q2");
        assert_eq!(items[1].grade("It was Tom who…").1, None);
    }

    #[test]
    fn rejects_bad_items() {
        let mc = |correct: &str| ItemInput {
            id: None,
            item_type: ItemType::MultipleChoice,
            skill: None,
            prompt: "p".into(),
            options: ["x", "y"].map(|t| OptionInput { id: None, text: t.into() }).into(),
            correct_option_id: Some(correct.into()),
            answers: vec![],
            hint: None,
            explanation: None,
            l1_note: None,
        };
        assert!(validate(vec![mc("z")]).unwrap_err().contains("correct_option_id"));
        assert!(validate(vec![]).is_err());
        let mut gap = mc("a");
        gap.item_type = ItemType::GapFill;
        assert!(validate(vec![gap]).unwrap_err().contains("only multiple_choice"));
    }
}
