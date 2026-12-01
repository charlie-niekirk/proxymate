//! A line diff (`lib/rewrite/lines.ts`): Compare's body diff (G11) and the
//! Rewrite dialog's preview (G9). The engine's JSON edits keep every other
//! byte, so a line diff of the pretty-printed before and after shows
//! exactly the changed paths.

use crate::body::{json_doc, json_format};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineKind {
    Same,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
}

impl DiffLine {
    fn new(kind: LineKind, text: &str) -> DiffLine {
        DiffLine {
            kind,
            text: text.to_owned(),
        }
    }

    /// The gutter mark: "+", "−" or nothing.
    pub fn mark(&self) -> &'static str {
        match self.kind {
            LineKind::Same => "",
            LineKind::Added => "+",
            LineKind::Removed => "−",
        }
    }
}

/// Above this many cells the middle of a diff is shown as removed + added.
const LCS_CELLS: usize = 4_000_000;

/// The lines of `before` and `after`, each kept, removed or added: the
/// common head and tail are cut first, then the middle is a longest common
/// subsequence (or, when that would be too big, all removed then added).
pub fn line_diff(before: &str, after: &str) -> Vec<DiffLine> {
    let a: Vec<&str> = before.split('\n').collect();
    let b: Vec<&str> = after.split('\n').collect();
    let mut start = 0;
    while start < a.len() && start < b.len() && a[start] == b[start] {
        start += 1;
    }
    let (mut end_a, mut end_b) = (a.len(), b.len());
    while end_a > start && end_b > start && a[end_a - 1] == b[end_b - 1] {
        end_a -= 1;
        end_b -= 1;
    }
    let mut out: Vec<DiffLine> = a[..start].iter().map(|t| DiffLine::new(LineKind::Same, t)).collect();
    let (mid_a, mid_b) = (&a[start..end_a], &b[start..end_b]);
    let (n, m) = (mid_a.len(), mid_b.len());
    if n.saturating_mul(m) > LCS_CELLS {
        out.extend(mid_a.iter().map(|t| DiffLine::new(LineKind::Removed, t)));
        out.extend(mid_b.iter().map(|t| DiffLine::new(LineKind::Added, t)));
    } else {
        let w = m + 1;
        let mut lcs = vec![0u32; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * w + j] = if mid_a[i] == mid_b[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && mid_a[i] == mid_b[j] {
                out.push(DiffLine::new(LineKind::Same, mid_a[i]));
                i += 1;
                j += 1;
            } else if i < n && (j == m || lcs[(i + 1) * w + j] >= lcs[i * w + j + 1]) {
                out.push(DiffLine::new(LineKind::Removed, mid_a[i]));
                i += 1;
            } else {
                out.push(DiffLine::new(LineKind::Added, mid_b[j]));
                j += 1;
            }
        }
    }
    out.extend(a[end_a..].iter().map(|t| DiffLine::new(LineKind::Same, t)));
    out
}

/// JSON pretty-printed with its key order and number text kept; other
/// text (and JSON that doesn't parse) as is.
pub fn pretty_for_diff(text: &str) -> String {
    if json_doc::parse(text).is_err() {
        return text.to_owned();
    }
    json_format::format_json(text, "  ").unwrap_or_else(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(before: &str, after: &str) -> Vec<(LineKind, String)> {
        line_diff(before, after)
            .into_iter()
            .filter(|l| l.kind != LineKind::Same)
            .map(|l| (l.kind, l.text))
            .collect()
    }

    // `matcher.test.ts` › lineDiff.
    #[test]
    fn marks_changed_lines_and_keeps_the_rest() {
        let before = pretty_for_diff(r#"{"a":1,"b":{"c":2},"d":3}"#);
        let after = pretty_for_diff(r#"{"a":1,"b":{"c":5},"d":3,"e":true}"#);
        use LineKind::*;
        assert_eq!(
            changed(&before, &after),
            [
                (Removed, r#"    "c": 2"#.to_owned()),
                (Added, r#"    "c": 5"#.to_owned()),
                (Removed, r#"  "d": 3"#.to_owned()),
                (Added, r#"  "d": 3,"#.to_owned()),
                (Added, r#"  "e": true"#.to_owned()),
            ]
        );
    }

    #[test]
    fn keeps_key_order_and_number_text_when_pretty_printing() {
        assert_eq!(
            pretty_for_diff(r#"{"2":1.50,"1":12345678901234567890}"#),
            "{\n  \"2\": 1.50,\n  \"1\": 12345678901234567890\n}"
        );
        assert_eq!(pretty_for_diff("not json"), "not json");
        assert_eq!(pretty_for_diff(r#"{"cut": "#), r#"{"cut": "#);
    }

    #[test]
    fn same_text_is_all_same() {
        let lines = line_diff("a\nb", "a\nb");
        assert!(lines.iter().all(|l| l.kind == LineKind::Same));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn a_huge_middle_is_removed_then_added() {
        let a: String = (0..2100).map(|i| format!("a{i}\n")).collect();
        let b: String = (0..2100).map(|i| format!("b{i}\n")).collect();
        let lines = line_diff(&a, &b);
        assert_eq!(lines[0].kind, LineKind::Removed);
        assert_eq!(lines[2100].kind, LineKind::Added);
        assert_eq!(lines.last().unwrap().kind, LineKind::Same);
        assert_eq!(DiffLine::new(LineKind::Removed, "x").mark(), "−");
    }
}
