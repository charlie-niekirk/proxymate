//! Everyday workflow (G11): `lib/compare.ts` with `compare.test.ts`, and the
//! pure parts of `components/Workflow/*` and the flow menu's bulk items
//! (`FlowContextMenu.tsx` `BulkMenu`, `lib/actions.ts`): Compare's header
//! diff, body diff and timing table, the Repeat dialog's fields and
//! summary, the Comment and Add header column dialogs' texts and checks,
//! the six labels and Copy as Code's languages.

use std::collections::HashMap;

use pm_model::{
    BodyPart, CodeLanguage, FlowLabel, Header, MAX_HEADER_COLUMNS, RepeatOpts, RepeatProgress, StatusCount, Timing,
};

use crate::body::grouped;
use crate::flow::{StatusTone, format_ms, format_size, status_tone};
use crate::lines::{DiffLine, line_diff, pretty_for_diff};

// ---- Compare (`compare.ts`, `CompareDialog.tsx`) ----

/// Headers that change on every request, hidden by "Ignore volatile headers".
pub const VOLATILE_HEADERS: [&str; 20] = [
    "date",
    "age",
    "expires",
    "last-modified",
    "etag",
    "x-request-id",
    "x-correlation-id",
    "x-trace-id",
    "traceparent",
    "tracestate",
    "x-amzn-requestid",
    "x-amzn-trace-id",
    "x-amz-cf-id",
    "x-amz-request-id",
    "cf-ray",
    "server-timing",
    "x-runtime",
    "x-response-time",
    "report-to",
    "nel",
];

pub const COMPARE_TITLE: &str = "Compare";
pub const COMPARE_DESCRIPTION: &str = "Left is the older flow. Headers are compared by name, bodies line by line.";
pub const IGNORE_VOLATILE: &str = "Ignore volatile headers (date, request ids, traces)";
pub const FLOW_GONE: &str = "This flow is gone";
pub const LOADING: &str = "Loading…";
pub const NO_HEADERS: &str = "No headers to compare.";
/// Bodies are compared up to this size.
pub const BODY_MAX: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KvKind {
    Same,
    Changed,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvDiffRow {
    pub name: String,
    pub left: Option<String>,
    pub right: Option<String>,
    pub kind: KvKind,
    /// A header that differs between any two requests (dates, ids, traces).
    pub volatile: bool,
}

fn is_volatile(lower: &str) -> bool {
    VOLATILE_HEADERS.contains(&lower)
}

/// Headers by lower-cased name, in first-seen order; repeats joined by ", ".
fn grouped_headers(headers: &[Header]) -> (Vec<String>, HashMap<String, (String, String)>) {
    let mut order = Vec::new();
    let mut map: HashMap<String, (String, String)> = HashMap::new();
    for h in headers {
        let key = h.name.to_ascii_lowercase();
        match map.get_mut(&key) {
            Some((_, value)) => {
                value.push_str(", ");
                value.push_str(&h.value);
            }
            None => {
                order.push(key.clone());
                map.insert(key, (h.name.to_string(), h.value.to_string()));
            }
        }
    }
    (order, map)
}

/// A key/value diff of two header lists, in the left's order then the
/// right's additions. Names are compared case-insensitively and repeated
/// headers joined, so order doesn't count.
pub fn diff_headers(left: &[Header], right: &[Header], ignore_volatile: bool) -> Vec<KvDiffRow> {
    let (a_order, a) = grouped_headers(left);
    let (b_order, b) = grouped_headers(right);
    let mut rows = Vec::with_capacity(a_order.len() + b_order.len());
    for key in &a_order {
        let (name, l) = &a[key];
        let r = b.get(key).map(|(_, v)| v.clone());
        let kind = match &r {
            None => KvKind::Removed,
            Some(r) if r == l => KvKind::Same,
            Some(_) => KvKind::Changed,
        };
        rows.push(KvDiffRow {
            name: name.clone(),
            left: Some(l.clone()),
            right: r,
            kind,
            volatile: is_volatile(key),
        });
    }
    for key in &b_order {
        if !a.contains_key(key) {
            let (name, r) = &b[key];
            rows.push(KvDiffRow {
                name: name.clone(),
                left: None,
                right: Some(r.clone()),
                kind: KvKind::Added,
                volatile: is_volatile(key),
            });
        }
    }
    if ignore_volatile {
        rows.retain(|r| !r.volatile);
    }
    rows
}

/// How many rows differ.
pub fn changed_count(rows: &[KvDiffRow]) -> usize {
    rows.iter().filter(|r| r.kind != KvKind::Same).count()
}

/// Compare's tabs, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareTab {
    RequestHeaders,
    ResponseHeaders,
    RequestBody,
    ResponseBody,
    Timing,
}

impl CompareTab {
    pub const ALL: [CompareTab; 5] = [
        CompareTab::RequestHeaders,
        CompareTab::ResponseHeaders,
        CompareTab::RequestBody,
        CompareTab::ResponseBody,
        CompareTab::Timing,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CompareTab::RequestHeaders => "Request Headers",
            CompareTab::ResponseHeaders => "Response Headers",
            CompareTab::RequestBody => "Request Body",
            CompareTab::ResponseBody => "Response Body",
            CompareTab::Timing => "Timing",
        }
    }

    /// The id the dev remote and tests use (`compare-tab-<id>`).
    pub fn id(self) -> &'static str {
        match self {
            CompareTab::RequestHeaders => "request-headers",
            CompareTab::ResponseHeaders => "response-headers",
            CompareTab::RequestBody => "request-body",
            CompareTab::ResponseBody => "response-body",
            CompareTab::Timing => "timing",
        }
    }

    pub fn parse(id: &str) -> Option<CompareTab> {
        CompareTab::ALL.into_iter().find(|t| t.id() == id)
    }

    pub fn is_headers(self) -> bool {
        matches!(self, CompareTab::RequestHeaders | CompareTab::ResponseHeaders)
    }

    /// The body a body tab compares.
    pub fn body_part(self) -> Option<BodyPart> {
        match self {
            CompareTab::RequestBody => Some(BodyPart::Request),
            CompareTab::ResponseBody => Some(BodyPart::Response),
            _ => None,
        }
    }
}

/// A line of the Timing tab: the phase, A, B and B − A.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimingRow {
    pub phase: &'static str,
    pub a: String,
    pub b: String,
    pub delta: String,
}

/// What the Timing tab reads of one side: its detail's timing and its
/// summary's duration.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimingSide<'a> {
    pub timing: Option<&'a Timing>,
    pub total_ms: Option<u32>,
}

/// B − A, signed ("+12.0 ms", "−3 ms"), or "—" without both.
pub fn format_delta(a: Option<f64>, b: Option<f64>) -> String {
    let (Some(a), Some(b)) = (a, b) else {
        return "—".into();
    };
    let delta = b - a;
    let sign = if delta > 0.0 {
        "+"
    } else if delta < 0.0 {
        "−"
    } else {
        ""
    };
    format!("{sign}{}", format_ms(Some(delta.abs())))
}

/// The Timing tab: DNS, Connect, TLS, Waiting (TTFB), Receiving and Total.
pub fn timing_rows(a: TimingSide<'_>, b: TimingSide<'_>) -> Vec<TimingRow> {
    type Get = fn(&TimingSide<'_>) -> Option<f64>;
    let phases: [(&'static str, Get); 6] = [
        ("DNS", |s| s.timing.and_then(|t| t.dns_ms)),
        ("Connect", |s| s.timing.and_then(|t| t.connect_ms)),
        ("TLS", |s| s.timing.and_then(|t| t.tls_ms)),
        ("Waiting (TTFB)", |s| s.timing.and_then(|t| t.ttfb_ms)),
        ("Receiving", |s| s.timing.and_then(|t| t.transfer_ms)),
        ("Total", |s| s.total_ms.map(f64::from)),
    ];
    phases
        .into_iter()
        .map(|(phase, get)| {
            let (x, y) = (get(&a), get(&b));
            TimingRow {
                phase,
                a: format_ms(x),
                b: format_ms(y),
                delta: format_delta(x, y),
            }
        })
        .collect()
}

/// What a body tab shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyDiff {
    /// A message (neither has a body, binary bodies, the same body).
    Note(String),
    Lines(Vec<DiffLine>),
}

/// Text of a body read up to [`BODY_MAX`]: a character cut at the end is
/// dropped, anything else not UTF-8 (or a NUL early on) is binary.
fn body_text(bytes: &[u8]) -> Option<&str> {
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).ok(),
        Err(_) => None,
    }
}

/// A body tab's diff of two bodies (decoded, up to [`BODY_MAX`] each):
/// a line diff of their pretty-printed text, or a note.
pub fn body_diff(part: BodyPart, left: &[u8], right: &[u8]) -> BodyDiff {
    let part = part_name(part);
    if left.is_empty() && right.is_empty() {
        return BodyDiff::Note(format!("Neither flow has a {part} body."));
    }
    let (Some(l), Some(r)) = (body_text(left), body_text(right)) else {
        return BodyDiff::Note(format!(
            "Binary bodies ({} and {}): compare them in the Hex view.",
            size(left.len()),
            size(right.len())
        ));
    };
    let lines = line_diff(&pretty_for_diff(l), &pretty_for_diff(r));
    if lines.iter().all(|l| l.kind == crate::lines::LineKind::Same) {
        return BodyDiff::Note(format!("The {part} bodies are the same ({}).", size(left.len())));
    }
    BodyDiff::Lines(lines)
}

fn size(n: usize) -> String {
    format_size(n as u64)
}

fn part_name(part: BodyPart) -> &'static str {
    match part {
        BodyPart::Request => "request",
        BodyPart::Response => "response",
    }
}

/// The two selected flows in Compare's order: the older (lower id) left.
pub fn compare_order(ids: &[pm_model::FlowId]) -> Option<(pm_model::FlowId, pm_model::FlowId)> {
    match ids {
        [a, b] => Some((*a.min(b), *a.max(b))),
        _ => None,
    }
}

pub const CANT_COMPARE: (&str, &str) = ("Can't compare", "select exactly two flows");

/// "Compare with Marked (#N)", or "(#N, other tab)" across tabs.
pub fn compare_with_title(mark: pm_model::FlowId, other_tab: bool) -> String {
    let tab = if other_tab { ", other tab" } else { "" };
    format!("Compare with Marked (#{}{tab})", mark + 1)
}

// ---- Repeat (`RepeatDialog.tsx`) ----

/// Limits, as the engine checks them (`pm_core::MAX_REPEAT_*`).
pub const MAX_ITERATIONS: u32 = 10_000;
pub const MAX_CONCURRENCY: u32 = 64;
pub const MAX_DELAY_MS: u32 = 60_000;

pub const REPEAT_TITLE: &str = "Repeat";
pub const REPEAT_DESCRIPTION: &str = "Each request is recorded as a new flow in the live capture.";
pub const APPLY_RULES: &str = "Apply rules (rewrites, Map Local, breakpoints, the throttle)";

/// A field's number as `Math.round(Number(text))` reads it, within
/// `min..=max` (`min` when it isn't a number).
pub fn clamp(text: &str, min: u32, max: u32) -> u32 {
    let t = text.trim();
    let n = if t.is_empty() {
        0.0
    } else {
        t.parse::<f64>().unwrap_or(f64::NAN)
    };
    if !n.is_finite() {
        return min;
    }
    // `Math.round` rounds halves up.
    let rounded = (n + 0.5).floor();
    rounded.clamp(f64::from(min), f64::from(max)) as u32
}

/// The Repeat dialog's fields as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepeatFields {
    pub iterations: String,
    pub concurrency: String,
    pub delay: String,
    pub apply_rules: bool,
}

impl Default for RepeatFields {
    fn default() -> Self {
        RepeatFields {
            iterations: "100".into(),
            concurrency: "4".into(),
            delay: "0".into(),
            apply_rules: true,
        }
    }
}

impl RepeatFields {
    pub fn opts(&self) -> RepeatOpts {
        RepeatOpts {
            iterations: clamp(&self.iterations, 1, MAX_ITERATIONS),
            concurrency: clamp(&self.concurrency, 1, MAX_CONCURRENCY),
            delay_ms: clamp(&self.delay, 0, MAX_DELAY_MS),
            apply_rules: self.apply_rules,
        }
    }
}

/// The fields' labels and hints.
pub fn repeat_field_labels() -> [(&'static str, String); 3] {
    [
        ("Iterations", format!("1–{}", grouped(MAX_ITERATIONS.into()))),
        ("Concurrency", format!("1–{MAX_CONCURRENCY}")),
        ("Delay (ms)", "before each".into()),
    ]
}

/// Whether a repeat is still running.
pub fn is_running(progress: Option<&RepeatProgress>) -> bool {
    progress.is_some_and(|p| !p.finished)
}

/// The primary button: Start, or Run Again once one has finished.
pub fn start_label(progress: Option<&RepeatProgress>) -> &'static str {
    if progress.is_some_and(|p| p.finished) {
        "Run Again"
    } else {
        "Start"
    }
}

/// "1,000 / 1,000".
pub fn done_line(p: &RepeatProgress) -> String {
    format!("{} / {}", grouped(p.done.into()), grouped(p.total.into()))
}

/// How far along, 0 to 1 (the bar), rounded to whole percent as the Tauri bar is.
pub fn fraction(p: &RepeatProgress) -> f32 {
    if p.total == 0 {
        return 0.0;
    }
    (f64::from(p.done) / f64::from(p.total) * 100.0).round() as f32 / 100.0
}

/// One status chip: "200 × 1,000" with its colour, "failed × 3".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChip {
    pub label: String,
    pub tone: StatusTone,
}

pub fn status_chips(statuses: &[StatusCount]) -> Vec<StatusChip> {
    statuses
        .iter()
        .map(|s| {
            let count = grouped(s.count.into());
            match s.status {
                None => StatusChip {
                    label: format!("failed × {count}"),
                    tone: StatusTone::Failed,
                },
                Some(code) => StatusChip {
                    label: format!("{code} × {count}"),
                    tone: status_tone(Some(code), pm_model::FlowState::Completed, None),
                },
            }
        })
        .collect()
}

/// "min 1.2 ms", "p50 …", "p95 …", "max …".
pub fn latency(p: &RepeatProgress) -> [String; 4] {
    let ms = |v: Option<u32>| format_ms(v.map(f64::from));
    [
        format!("min {}", ms(p.min_ms)),
        format!("p50 {}", ms(p.p50_ms)),
        format!("p95 {}", ms(p.p95_ms)),
        format!("max {}", ms(p.max_ms)),
    ]
}

/// The last line once a repeat ends: the error (`true`), "Stopped.",
/// "Done." or "Done, N failed.".
pub fn outcome(p: &RepeatProgress) -> Option<(String, bool)> {
    if !p.finished {
        return None;
    }
    Some(match (&p.error, p.cancelled, p.failed) {
        (Some(err), _, _) => (err.clone(), true),
        (None, true, _) => ("Stopped.".into(), false),
        (None, false, 0) => ("Done.".into(), false),
        (None, false, n) => (format!("Done, {n} failed."), false),
    })
}

// ---- Comment and Add header column (`SmallDialogs.tsx`) ----

pub const COMMENT_TITLE: &str = "Comment";
pub const COMMENT_DESCRIPTION: &str =
    "Saved with the flow in sessions and HAR exports. Find commented flows with is:commented.";
pub const COMMENT_PLACEHOLDER: &str = "What's special about this flow?";

/// The flow menu's item: "Comment…", or "Edit Comment…" when it has one.
pub fn comment_item(has_comment: bool) -> &'static str {
    if has_comment { "Edit Comment…" } else { "Comment…" }
}

pub const ADD_COLUMN_TITLE: &str = "Add header column";
pub const ADD_COLUMN_PLACEHOLDER: &str = "x-request-id";

pub fn add_column_description() -> String {
    format!("Shows a header's value for every flow, existing ones included. Up to {MAX_HEADER_COLUMNS} columns.")
}

/// Why a header name can't be a column (an HTTP token, `/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/`).
pub fn header_name_error(name: &str) -> Option<&'static str> {
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    let name = name.trim();
    if name.is_empty() || !name.chars().all(token) {
        Some("Enter a header name, like x-request-id")
    } else {
        None
    }
}

/// The column is already there, or there are eight.
pub fn column_refused() -> String {
    format!("That column is already there, or there are {MAX_HEADER_COLUMNS} already")
}

// ---- Labels ----

/// "Red" … "Purple".
pub fn label_name(label: FlowLabel) -> &'static str {
    match label {
        FlowLabel::Red => "Red",
        FlowLabel::Orange => "Orange",
        FlowLabel::Yellow => "Yellow",
        FlowLabel::Green => "Green",
        FlowLabel::Blue => "Blue",
        FlowLabel::Purple => "Purple",
    }
}

/// `red` … `purple` (the DSL's and the palette's ids).
pub fn label_id(label: FlowLabel) -> &'static str {
    match label {
        FlowLabel::Red => "red",
        FlowLabel::Orange => "orange",
        FlowLabel::Yellow => "yellow",
        FlowLabel::Green => "green",
        FlowLabel::Blue => "blue",
        FlowLabel::Purple => "purple",
    }
}

pub fn parse_label(id: &str) -> Option<FlowLabel> {
    FlowLabel::ALL.into_iter().find(|l| label_id(*l) == id)
}

pub const NO_LABEL: &str = "No label";

// ---- The bulk menu ----

/// At most this many cURL commands are copied at once.
pub const CURL_MAX: usize = 500;

pub fn curl_too_many() -> String {
    format!("select at most {CURL_MAX} flows to copy as cURL")
}

/// The bulk menu's heading.
pub fn selected_title(count: usize) -> String {
    format!("{} flows selected", grouped(count as u64))
}

pub fn delete_title(count: usize) -> String {
    format!("Delete {} Flows", grouped(count as u64))
}

/// The toast after a delete of more than one flow.
pub fn deleted_toast(count: u32) -> Option<String> {
    (count > 1).then(|| format!("Deleted {} flows", grouped(count.into())))
}

// ---- Copy as Code ----

/// Copy as Code's languages (`CODE_LANGUAGES`), in menu order.
pub const CODE_LANGUAGES: [(CodeLanguage, &str, &str); 7] = [
    (CodeLanguage::Fetch, "fetch", "JavaScript (fetch)"),
    (CodeLanguage::Python, "python", "Python (requests)"),
    (CodeLanguage::Httpie, "httpie", "HTTPie"),
    (CodeLanguage::Go, "go", "Go (net/http)"),
    (CodeLanguage::Swift, "swift", "Swift (URLSession)"),
    (CodeLanguage::Kotlin, "kotlin", "Kotlin (OkHttp)"),
    (CodeLanguage::PowerShell, "powershell", "PowerShell"),
];

pub fn code_language(id: &str) -> Option<CodeLanguage> {
    CODE_LANGUAGES.iter().find(|(_, i, _)| *i == id).map(|(l, _, _)| *l)
}

pub fn code_label(language: CodeLanguage) -> &'static str {
    CODE_LANGUAGES
        .iter()
        .find(|(l, _, _)| *l == language)
        .map_or("cURL", |(_, _, label)| label)
}

/// What the "Copied …" toast names.
pub fn code_what(language: CodeLanguage) -> String {
    format!("{} code", code_label(language))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::LineKind;

    fn h(name: &str, value: &str) -> Header {
        crate::sample::header(name, value)
    }

    // `compare.test.ts`.
    #[test]
    fn compares_by_name_whatever_the_order_or_case() {
        let rows = diff_headers(
            &[
                h("Accept", "*/*"),
                h("X-A", "1"),
                h("Date", "Mon"),
                h("Cookie", "a=1"),
                h("cookie", "b=2"),
            ],
            &[
                h("date", "Tue"),
                h("accept", "*/*"),
                h("X-B", "2"),
                h("Cookie", "a=1, b=2"),
            ],
            false,
        );
        let got: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(
            got,
            [
                ("Accept", KvKind::Same),
                ("X-A", KvKind::Removed),
                ("Date", KvKind::Changed),
                ("Cookie", KvKind::Same),
                ("X-B", KvKind::Added),
            ]
        );
        assert_eq!(changed_count(&rows), 3);
        assert!(rows[2].volatile && !rows[0].volatile);
        assert_eq!(rows[1].right, None);
        assert_eq!(rows[4].left, None);
    }

    #[test]
    fn can_leave_out_volatile_headers() {
        let rows = diff_headers(
            &[h("date", "Mon"), h("x-request-id", "1"), h("a", "1")],
            &[h("date", "Tue"), h("a", "2")],
            true,
        );
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["a"]);
    }

    #[test]
    fn timing_rows_show_signed_deltas() {
        let a = Timing {
            connect_ms: Some(10.0),
            ttfb_ms: Some(120.0),
            ..Default::default()
        };
        let b = Timing {
            connect_ms: Some(4.5),
            ttfb_ms: Some(150.0),
            ..Default::default()
        };
        let rows = timing_rows(
            TimingSide {
                timing: Some(&a),
                total_ms: Some(200),
            },
            TimingSide {
                timing: Some(&b),
                total_ms: Some(200),
            },
        );
        let phases: Vec<_> = rows.iter().map(|r| r.phase).collect();
        assert_eq!(
            phases,
            ["DNS", "Connect", "TLS", "Waiting (TTFB)", "Receiving", "Total"]
        );
        assert_eq!(rows[0].delta, "—");
        assert_eq!((rows[1].a.as_str(), rows[1].b.as_str()), ("10.0 ms", "4.5 ms"));
        assert_eq!(rows[1].delta, "−5.5 ms");
        assert_eq!(rows[3].delta, "+30.0 ms");
        assert_eq!(rows[5].delta, "0.00 ms");
        let none = timing_rows(TimingSide::default(), TimingSide::default());
        assert!(none.iter().all(|r| r.a == "—" && r.delta == "—"));
    }

    #[test]
    fn body_diffs_say_what_they_are() {
        assert_eq!(
            body_diff(BodyPart::Request, b"", b""),
            BodyDiff::Note("Neither flow has a request body.".into())
        );
        assert_eq!(
            body_diff(BodyPart::Response, b"\0\x01", b"abc"),
            BodyDiff::Note("Binary bodies (2 B and 3 B): compare them in the Hex view.".into())
        );
        assert_eq!(
            body_diff(BodyPart::Response, br#"{"a":1}"#, b"{\n  \"a\": 1\n}"),
            BodyDiff::Note("The response bodies are the same (7 B).".into())
        );
        let BodyDiff::Lines(lines) = body_diff(BodyPart::Response, br#"{"a":1,"b":2}"#, br#"{"a":1,"b":3}"#) else {
            panic!("a line diff");
        };
        let changed: Vec<_> = lines.iter().filter(|l| l.kind != LineKind::Same).collect();
        assert_eq!(changed.len(), 2);
        assert_eq!(changed[0].text, r#"  "b": 2"#);
        // A character cut by the 2 MB limit doesn't make the body binary.
        let cut = [b"caf\xc3\xa9 x".as_slice(), b"\xc3"].concat();
        assert!(matches!(
            body_diff(BodyPart::Request, &cut, b"cafe"),
            BodyDiff::Lines(_)
        ));
    }

    #[test]
    fn compare_puts_the_older_flow_left() {
        assert_eq!(compare_order(&[9, 3]), Some((3, 9)));
        assert_eq!(compare_order(&[3]), None);
        assert_eq!(compare_with_title(4, false), "Compare with Marked (#5)");
        assert_eq!(compare_with_title(4, true), "Compare with Marked (#5, other tab)");
        assert_eq!(CompareTab::parse("timing"), Some(CompareTab::Timing));
        assert_eq!(CompareTab::ResponseBody.body_part(), Some(BodyPart::Response));
    }

    #[test]
    fn repeat_fields_clamp_like_math_round() {
        assert_eq!(clamp("12", 1, 100), 12);
        assert_eq!(clamp(" 2.5 ", 1, 100), 3);
        assert_eq!(clamp("", 1, 100), 1);
        assert_eq!(clamp("", 0, 100), 0);
        assert_eq!(clamp("abc", 1, 100), 1);
        assert_eq!(clamp("1e3", 1, 10_000), 1000);
        assert_eq!(clamp("99999", 1, 10_000), 10_000);
        assert_eq!(clamp("-4", 0, 100), 0);
        let opts = RepeatFields::default().opts();
        assert_eq!((opts.iterations, opts.concurrency, opts.delay_ms), (100, 4, 0));
        assert!(opts.apply_rules);
        let big = RepeatFields {
            iterations: "1000".into(),
            concurrency: "500".into(),
            delay: "70000".into(),
            apply_rules: false,
        }
        .opts();
        assert_eq!((big.iterations, big.concurrency, big.delay_ms), (1000, 64, 60_000));
        assert_eq!(repeat_field_labels()[0].1, "1–10,000");
    }

    #[test]
    fn repeat_summary_lines() {
        let mut p = RepeatProgress {
            id: 1,
            done: 250,
            total: 1000,
            statuses: vec![
                StatusCount { status: None, count: 3 },
                StatusCount {
                    status: Some(200),
                    count: 1240,
                },
                StatusCount {
                    status: Some(503),
                    count: 7,
                },
            ],
            min_ms: Some(1),
            p50_ms: Some(12),
            p95_ms: Some(140),
            max_ms: None,
            ..Default::default()
        };
        assert_eq!(done_line(&p), "250 / 1,000");
        assert_eq!(fraction(&p), 0.25);
        assert!(is_running(Some(&p)));
        assert_eq!(start_label(Some(&p)), "Start");
        let chips = status_chips(&p.statuses);
        assert_eq!(chips[0].label, "failed × 3");
        assert_eq!(chips[0].tone, StatusTone::Failed);
        assert_eq!(chips[1].label, "200 × 1,240");
        assert_eq!(chips[1].tone, StatusTone::S2xx);
        assert_eq!(chips[2].tone, StatusTone::S5xx);
        assert_eq!(latency(&p), ["min 1.0 ms", "p50 12.0 ms", "p95 140 ms", "max —"]);
        assert_eq!(outcome(&p), None);
        p.finished = true;
        assert_eq!(start_label(Some(&p)), "Run Again");
        assert_eq!(outcome(&p), Some(("Done.".into(), false)));
        p.failed = 3;
        assert_eq!(outcome(&p), Some(("Done, 3 failed.".into(), false)));
        p.cancelled = true;
        assert_eq!(outcome(&p), Some(("Stopped.".into(), false)));
        p.error = Some("bad URL".into());
        assert_eq!(outcome(&p), Some(("bad URL".into(), true)));
    }

    #[test]
    fn header_names_are_tokens() {
        assert_eq!(header_name_error("x-request-id"), None);
        assert_eq!(header_name_error("  X-Cache "), None);
        assert!(header_name_error("").is_some());
        assert!(header_name_error("has space").is_some());
        assert!(header_name_error("colon:").is_some());
        assert_eq!(column_refused(), "That column is already there, or there are 8 already");
        assert!(add_column_description().ends_with("Up to 8 columns."));
    }

    #[test]
    fn labels_and_languages() {
        assert_eq!(
            FlowLabel::ALL.map(label_name),
            ["Red", "Orange", "Yellow", "Green", "Blue", "Purple"]
        );
        assert_eq!(parse_label("purple"), Some(FlowLabel::Purple));
        assert_eq!(parse_label("pink"), None);
        // The palette's ids are the same.
        assert_eq!(FlowLabel::ALL.map(label_id), crate::commands::FLOW_LABELS);
        let ids: Vec<_> = CODE_LANGUAGES.iter().map(|(_, id, label)| (*id, *label)).collect();
        assert_eq!(ids, crate::commands::CODE_LANGUAGES);
        assert_eq!(code_language("go"), Some(CodeLanguage::Go));
        assert_eq!(code_what(CodeLanguage::Python), "Python (requests) code");
        for (language, id, _) in CODE_LANGUAGES {
            // The engine's spelling.
            assert_eq!(serde_json::to_value(language).unwrap(), id);
        }
    }

    #[test]
    fn bulk_texts() {
        assert_eq!(selected_title(1234), "1,234 flows selected");
        assert_eq!(delete_title(3), "Delete 3 Flows");
        assert_eq!(deleted_toast(1), None);
        assert_eq!(deleted_toast(2000).as_deref(), Some("Deleted 2,000 flows"));
        assert_eq!(curl_too_many(), "select at most 500 flows to copy as cURL");
        assert_eq!(comment_item(true), "Edit Comment…");
    }
}
