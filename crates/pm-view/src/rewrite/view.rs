//! What the Rewrite dialog shows, without gpui (`RewriteEditor.tsx`,
//! `Preview.tsx`, `parts.tsx`): the sides and their tabs, the change
//! counts, the footer, the preview's status line, its header diff and its
//! body line diff.

use pm_model::{Action, Header, Phase, RuleTestResult};

use super::diff::action_phase;
use crate::http::display_header_name;
use crate::lines::{DiffLine, LineKind, line_diff, pretty_for_diff};

/// A side's tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Headers,
    Query,
    Body,
    Status,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Headers => "Headers",
            Tab::Query => "Query",
            Tab::Body => "Body",
            Tab::Status => "Status",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Tab::Headers => "headers",
            Tab::Query => "query",
            Tab::Body => "body",
            Tab::Status => "status",
        }
    }

    pub fn from_label(s: &str) -> Option<Tab> {
        [Tab::Headers, Tab::Query, Tab::Body, Tab::Status]
            .into_iter()
            .find(|t| t.label().eq_ignore_ascii_case(s) || t.id() == s)
    }
}

/// The tabs of a side.
pub fn tabs(side: Phase) -> &'static [Tab] {
    match side {
        Phase::Request => &[Tab::Headers, Tab::Query, Tab::Body],
        Phase::Response => &[Tab::Status, Tab::Headers, Tab::Body],
    }
}

/// The right panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Preview,
    Actions,
}

/// ` · 3`, or nothing for none.
pub fn count(n: usize) -> String {
    if n > 0 { format!(" · {n}") } else { String::new() }
}

/// How many of the dialog's own changes act on `side` (query edits are
/// the request's, the status the response's).
pub fn side_changes(changes: &[Action], side: Phase) -> usize {
    changes
        .iter()
        .filter(|a| action_phase(a).unwrap_or(Phase::Request) == side)
        .count()
}

pub fn side_label(side: Phase, changes: &[Action]) -> String {
    let name = match side {
        Phase::Request => "Request",
        Phase::Response => "Response",
    };
    format!("{name}{}", count(side_changes(changes, side)))
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// The footer's line: what a save would make.
pub fn footer(changes: usize, kept: usize, problems: &[String]) -> String {
    let mut out = if changes == 0 {
        "No changes yet.".to_owned()
    } else {
        plural(changes, "change")
    };
    if kept > 0 {
        out.push_str(&format!(" · {kept} kept from the saved rule"));
    }
    if !problems.is_empty() {
        out.push_str(&format!(" · {}", problems.join("; ")));
    }
    out
}

pub fn save_label(saved_rule: bool) -> &'static str {
    if saved_rule { "Save rule" } else { "Create rule" }
}

pub fn title(saved_rule: bool) -> &'static str {
    if saved_rule { "Edit rewrite" } else { "Rewrite" }
}

pub const DESCRIPTION: &str = "Edit the flow as it should be. Saving makes a rule that changes only what you changed, on every request it matches.";
pub const NO_ACTIONS: &str = "Edit the flow to add actions.";
pub const KEPT_HEADING: &str = "Kept from the saved rule";
pub const LOADING: &str = "Loading the flow…";
pub const TRUNCATED: &str = "The body is over 2 MB: the preview shows its start.";
pub const FIND_HINT: &str = "Each text found in the body is replaced, every time it occurs.";
pub const WHOLE_TIP: &str = "Send the edited body instead of patching only what changed";

pub fn many_hint(many: usize) -> String {
    format!("Over {many} changes: “Replace whole body” sends one body instead.")
}

/// The preview's state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreviewState {
    pub result: Option<RuleTestResult>,
    pub busy: bool,
    pub error: Option<String>,
}

/// The preview's status line, and whether the rule matched.
pub fn preview_status(state: &PreviewState, side: Phase) -> (String, Option<bool>) {
    if let Some(e) = &state.error {
        return (e.clone(), Some(false));
    }
    match &state.result {
        None => ("Dry run…".into(), None),
        Some(r) if r.matched => (
            format!(
                "The {} after the rule",
                match side {
                    Phase::Request => "request",
                    Phase::Response => "response",
                }
            ),
            Some(true),
        ),
        Some(r) => (
            format!("No match: {}", r.mismatch.as_deref().unwrap_or_default()),
            Some(false),
        ),
    }
}

/// One header row of the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderLine {
    pub name: String,
    pub value: String,
    /// Added or changed by the rule.
    pub changed: bool,
    /// Gone after the rule.
    pub removed: bool,
}

/// The headers after the rule (changed ones marked), then those it removed.
pub fn header_diff(before: &[Header], after: &[Header]) -> Vec<HeaderLine> {
    let key = |h: &Header| (h.name.to_lowercase(), h.value.clone());
    let was: std::collections::HashSet<_> = before.iter().map(key).collect();
    let now: std::collections::HashSet<_> = after.iter().map(key).collect();
    let line = |h: &Header, changed, removed| HeaderLine {
        name: display_header_name(&h.name),
        value: h.value.clone(),
        changed,
        removed,
    };
    after
        .iter()
        .map(|h| line(h, !was.contains(&key(h)), false))
        .chain(
            before
                .iter()
                .filter(|h| !now.contains(&key(h)))
                .map(|h| line(h, false, true)),
        )
        .collect()
}

/// The body's line diff: both sides pretty-printed (key order and number
/// text kept), so changed lines are the changed paths.
pub fn body_diff(before: &str, after: &str) -> Vec<DiffLine> {
    line_diff(&pretty_for_diff(before), &pretty_for_diff(after))
}

/// "unchanged", or "3 changed lines".
pub fn changed_lines(lines: &[DiffLine]) -> String {
    match lines.iter().filter(|l| l.kind != LineKind::Same).count() {
        0 => "unchanged".into(),
        1 => "1 changed line".into(),
        n => format!("{n} changed lines"),
    }
}

/// The side's head and body after the rule, from the dry run.
pub fn after(result: &RuleTestResult, side: Phase) -> (Option<u16>, Vec<Header>, Option<&str>, bool) {
    match side {
        Phase::Request => (
            None,
            result.request.headers.clone(),
            result.request_body.as_deref(),
            result.request_body_truncated,
        ),
        Phase::Response => (
            result.response.as_ref().map(|r| r.status),
            result.response.as_ref().map(|r| r.headers.clone()).unwrap_or_default(),
            result.response_body.as_deref(),
            result.response_body_truncated,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(name: &str, value: &str) -> Header {
        Header {
            name: name.into(),
            value: value.into(),
        }
    }

    #[test]
    fn the_footer_says_what_a_save_makes() {
        assert_eq!(footer(0, 0, &[]), "No changes yet.");
        assert_eq!(footer(1, 0, &[]), "1 change");
        assert_eq!(
            footer(3, 2, &["tag is repeated: it can be removed, not edited".into()]),
            "3 changes · 2 kept from the saved rule · tag is repeated: it can be removed, not edited"
        );
    }

    #[test]
    fn sides_count_their_own_changes() {
        let changes = vec![
            Action::SetQuery {
                name: "a".into(),
                value: "1".into(),
            },
            Action::SetStatus { status: 404 },
            Action::SetHeader {
                phase: Phase::Response,
                name: "x".into(),
                value: "1".into(),
            },
        ];
        assert_eq!(side_label(Phase::Request, &changes), "Request · 1");
        assert_eq!(side_label(Phase::Response, &changes), "Response · 2");
        assert_eq!(side_label(Phase::Request, &[]), "Request");
        assert_eq!(tabs(Phase::Response), [Tab::Status, Tab::Headers, Tab::Body]);
        assert_eq!(Tab::from_label("Query"), Some(Tab::Query));
    }

    #[test]
    fn the_header_diff_marks_changes_and_removals() {
        let before = [h("accept", "*/*"), h("x-a", "1"), h("x-gone", "z")];
        let after = [h("Accept", "*/*"), h("x-a", "2"), h("x-new", "y")];
        let lines = header_diff(&before, &after);
        let marks: Vec<(String, bool, bool)> = lines.iter().map(|l| (l.name.clone(), l.changed, l.removed)).collect();
        assert_eq!(
            marks,
            [
                ("Accept".into(), false, false),
                ("X-A".into(), true, false),
                ("X-New".into(), true, false),
                ("X-A".into(), false, true),
                ("X-Gone".into(), false, true),
            ]
        );
    }

    #[test]
    fn the_body_diff_counts_changed_lines() {
        let lines = body_diff(r#"{"a":1,"b":2}"#, r#"{"a":1,"b":3}"#);
        assert_eq!(changed_lines(&lines), "2 changed lines");
        assert_eq!(changed_lines(&body_diff("x", "x")), "unchanged");
        assert_eq!(changed_lines(&body_diff("", "x")), "2 changed lines");
        assert_eq!(changed_lines(&body_diff("a\nb", "a")), "1 changed line");
    }

    #[test]
    fn the_status_line() {
        let mut s = PreviewState::default();
        assert_eq!(preview_status(&s, Phase::Request).0, "Dry run…");
        s.error = Some("bad".into());
        assert_eq!(preview_status(&s, Phase::Request), ("bad".into(), Some(false)));
    }
}
