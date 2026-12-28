//! Values and validation for meeting assistance. Provider protocols stay outside Domain.
use crate::ValidationError;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingProvider {
    Claude,
    Codex,
}
impl MeetingProvider {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}
impl fmt::Display for MeetingProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeetingRoute {
    pub provider: MeetingProvider,
    pub model: String,
}
impl MeetingRoute {
    pub fn model_label(&self) -> &str {
        if self.model.is_empty() {
            "CLI default"
        } else {
            &self.model
        }
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.model.is_empty() {
            return Ok(());
        }
        if self.model.len() > 100
            || !self.model.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
        {
            return Err(ValidationError(
                "Enter a valid model name or alias for the selected CLI.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeetingAssistancePreferences {
    pub authorized: bool,
    pub route: Option<MeetingRoute>,
    pub automatic_titles: bool,
    pub automatic_notes: bool,
    pub revision: u64,
}
impl MeetingAssistancePreferences {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(route) = &self.route {
            route.validate()?;
        } else if self.authorized {
            return Err(ValidationError(
                "Choose a CLI and model before enabling meeting assistance.".into(),
            ));
        }
        if !self.authorized && (self.automatic_titles || self.automatic_notes) {
            return Err(ValidationError(
                "Enable meeting assistance before enabling automatic work.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotesTemplate {
    pub id: String,
    pub name: String,
    pub instructions: String,
}
impl NotesTemplate {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if uuid::Uuid::parse_str(&self.id).is_err()
            || !clean(&self.name, 80, false)
            || !clean(&self.instructions, 4000, true)
        {
            return Err(ValidationError(
                "Enter a template name up to 80 characters and instructions up to 4,000 characters.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotesSection {
    pub heading: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeetingActionItem {
    pub task: String,
    pub owner: Option<String>,
    pub due: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeetingNotes {
    pub summary: String,
    pub decisions: Vec<String>,
    pub action_items: Vec<MeetingActionItem>,
    pub notes: Vec<NotesSection>,
}
impl MeetingNotes {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !clean(&self.summary, 5000, true)
            || self.decisions.len() > 35
            || self.decisions.iter().any(|d| !clean(d, 600, false))
            || self.action_items.len() > 35
            || self.action_items.iter().any(|a| {
                !clean(&a.task, 600, false)
                    || a.owner.as_ref().is_some_and(|v| !clean(v, 100, false))
                    || a.due.as_ref().is_some_and(|v| !clean(v, 100, false))
            })
            || self.notes.len() > 15
            || self
                .notes
                .iter()
                .any(|n| !clean(&n.heading, 100, false) || !clean(&n.body, 2500, true))
        {
            return Err(ValidationError(
                "The CLI returned notes outside the supported format. Try generating them again."
                    .into(),
            ));
        }
        Ok(())
    }

    pub fn markdown(&self) -> String {
        self.format_notes("# ", "## ", markdown_text)
    }

    pub fn plain_text(&self) -> String {
        self.format_notes("", "", |text, _| text.to_owned())
    }

    fn format_notes(&self, title: &str, heading: &str, render: fn(&str, bool) -> String) -> String {
        let mut output = format!(
            "{title}Meeting notes\n\n{heading}Summary\n\n{}\n\n{heading}Decisions\n\n",
            render(&self.summary, true)
        );
        if self.decisions.is_empty() {
            output.push_str("No decisions recorded.\n");
        }
        for decision in &self.decisions {
            output.push_str(&format!("- {}\n", render(decision, false)));
        }
        output.push_str(&format!("\n{heading}Action items\n\n"));
        if self.action_items.is_empty() {
            output.push_str("No action items recorded.\n");
        }
        for item in &self.action_items {
            let owner = item
                .owner
                .as_deref()
                .map(|v| format!(" · Owner: {}", render(v, false)))
                .unwrap_or_default();
            let due = item
                .due
                .as_deref()
                .map(|v| format!(" · Due: {}", render(v, false)))
                .unwrap_or_default();
            output.push_str(&format!("- {}{owner}{due}\n", render(&item.task, false)));
        }
        for section in &self.notes {
            output.push_str(&format!(
                "\n{heading}{}\n\n{}\n",
                render(&section.heading, false),
                render(&section.body, true)
            ));
        }
        output
    }
}

fn markdown_text(text: &str, multiline: bool) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        match ch {
            '\n' if multiline => escaped.push_str("\n\n"),
            '\n' | '\t' => escaped.push(' '),
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '!' | '#' | '-' | '+' | '.' | '|' | '~' | '('
            | ')' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn clean(text: &str, limit: usize, multiline: bool) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && text.chars().count() <= limit
        && text.chars().all(|c| {
            (!c.is_control() || (multiline && matches!(c, '\n' | '\t')))
                && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

pub fn generated_meeting_title(raw: &str) -> Result<String, ValidationError> {
    let title = raw.trim();
    let alphanumeric_count = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .flat_map(str::chars)
        .count();
    let normalized = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if !clean(raw, 100, false)
        || title.starts_with(|c: char| !c.is_alphanumeric())
        || title.contains(['`', '<', '>'])
        || title.contains("://")
        || alphanumeric_count < 5
        || matches!(
            normalized.as_str(),
            "meeting"
                | "meeting notes"
                | "team meeting"
                | "general meeting"
                | "weekly meeting"
                | "daily meeting"
                | "untitled meeting"
                | "untitled"
                | "discussion"
                | "team discussion"
                | "meeting summary"
                | "no title"
                | "transcript"
                | "unknown"
                | "catch up"
                | "general discussion"
        )
        || normalized.starts_with("title ")
    {
        return Err(ValidationError(
            "The CLI did not return a specific meeting title. Try again or rename the meeting."
                .into(),
        ));
    }
    Ok(title.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_notes_keep_punctuation_while_export_escapes_markdown() {
        let notes = MeetingNotes {
            summary: "Review [launch] & budget.".into(),
            decisions: vec!["Ship Friday.".into()],
            action_items: vec![],
            notes: vec![],
        };
        assert!(notes.plain_text().contains("Review [launch] & budget."));
        assert!(!notes.plain_text().contains("##"));
        assert!(
            notes
                .markdown()
                .contains(r"Review \[launch\] &amp; budget\.")
        );
    }
}
