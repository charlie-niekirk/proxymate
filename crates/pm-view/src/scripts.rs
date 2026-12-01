//! Scripts (G10; `lib/scripts.ts`): the kinds' labels and help, the
//! editor's completions (globals, their members, message fields and entry
//! points as snippets), how view scripts' output joins the body viewer's
//! dropdown, and the Scripts window's texts (the console's lines, the
//! dry run's before and after). The script API itself is
//! `crates/pm-core/src/scripts/proxymate.d.ts`; a test here checks the
//! completions against it and `scripts/api_surface.txt`.

use pm_model::{
    BodyPart, ConsoleEntry, ConsoleLevel, ContentKind, Matcher, Pattern, RequestHead, ResponseHead, Rule, Script,
    ScriptKind, ScriptView, ScriptViewKind, ViewConfig, ViewResult,
};

use crate::body::registry::ViewerId;
use crate::http::display_header_name;

/// List order: views first, then rewrites, then mocks.
pub const KIND_ORDER: [ScriptKind; 3] = [ScriptKind::View, ScriptKind::Rewrite, ScriptKind::Mock];

pub fn kind_label(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::View => "View",
        ScriptKind::Rewrite => "Rewrite",
        ScriptKind::Mock => "Mock",
    }
}

pub fn kind_help(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::View => "Adds views of matching bodies to the inspector's viewer menu (onView).",
        ScriptKind::Rewrite => {
            "Changes requests (onRequest), responses (onResponse) and WebSocket messages (onWsMessage) when a rule \
             runs it."
        }
        ScriptKind::Mock => "Answers requests without the upstream (onMock) when a rule runs it.",
    }
}

/// `"view"`, `"rewrite"`, `"mock"` (the dev remote, element ids).
pub fn kind_id(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::View => "view",
        ScriptKind::Rewrite => "rewrite",
        ScriptKind::Mock => "mock",
    }
}

pub fn kind_from_id(id: &str) -> Option<ScriptKind> {
    KIND_ORDER.into_iter().find(|k| kind_id(*k) == id)
}

pub const WINDOW_DESCRIPTION: &str = "JavaScript that decodes bodies into extra views, rewrites traffic or mocks \
responses. Scripts have no network or file access.";
pub const EMPTY: &str = "Select a script, or start one from a template.";
pub const NO_SCRIPTS: &str = "No scripts yet.";
pub const TOOLBAR_TIP: &str = "Scripts: decode bodies, rewrite and mock with JavaScript";

/// A new, unsaved script: `name` and `source` from a template (the
/// template's own name), or "New <kind> script" from the kind's first.
pub fn new_script(kind: ScriptKind, name: Option<&str>, source: &str) -> Script {
    Script {
        id: String::new(),
        name: name.map_or_else(
            || format!("New {} script", kind_label(kind).to_lowercase()),
            str::to_owned,
        ),
        kind,
        enabled: true,
        source: source.to_owned(),
        origin: pm_model::RuleOrigin::User,
        view: (kind == ScriptKind::View).then(ViewConfig::default),
        updated_at_ms: 0.0,
    }
}

/// The flow menu's "Script ›": a new script named after the flow; a view
/// script also matches its host and path (`newScriptForFlow`).
pub fn script_for_flow(kind: ScriptKind, source: &str, host: &str, path: &str) -> Script {
    let mut script = new_script(kind, None, source);
    script.name = format!("{} · {host}{path}", kind_label(kind));
    if let Some(view) = &mut script.view {
        view.matcher.host = Some(Pattern::exact(host));
        view.matcher.path = Some(Pattern::exact(path));
    }
    script
}

/// Switches an unsaved script's kind (the header's kind picker).
pub fn with_kind(mut script: Script, kind: ScriptKind) -> Script {
    script.view = match kind {
        ScriptKind::View => Some(script.view.take().unwrap_or_default()),
        _ => None,
    };
    script.kind = kind;
    script
}

/// "Duplicate": a user script named "<name> copy".
pub fn duplicate(script: &Script) -> Script {
    let name = if script.name.is_empty() {
        "Untitled"
    } else {
        &script.name
    };
    Script {
        id: String::new(),
        name: format!("{name} copy"),
        origin: pm_model::RuleOrigin::User,
        ..script.clone()
    }
}

/// The list's label for a script.
pub fn display_name(script: &Script) -> &str {
    if script.name.is_empty() {
        "Untitled"
    } else {
        &script.name
    }
}

/// A script differs from what was opened (or it was never saved).
pub fn is_unsaved(script: &Script, initial: &Script) -> bool {
    script.id.is_empty() || script != initial
}

/// Scripts in list order (kind, then as the engine sorted them).
pub fn grouped(scripts: &[Script]) -> Vec<(ScriptKind, Vec<&Script>)> {
    KIND_ORDER
        .into_iter()
        .map(|k| (k, scripts.iter().filter(|s| s.kind == k).collect::<Vec<_>>()))
        .filter(|(_, list)| !list.is_empty())
        .collect()
}

pub fn agent_scripts(scripts: &[Script]) -> usize {
    scripts
        .iter()
        .filter(|s| matches!(s.origin, pm_model::RuleOrigin::Agent { .. }))
        .count()
}

/// A safe file name for an exported script.
pub fn file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " ._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    format!("{}.js", if cleaned.is_empty() { "script" } else { cleaned })
}

// ---- "Where it runs" (view scripts) ----

pub const PARTS: [(BodyPart, &str); 2] = [
    (BodyPart::Response, "Response bodies"),
    (BodyPart::Request, "Request bodies"),
];

pub const KINDS: [(ContentKind, &str); 11] = [
    (ContentKind::Json, "JSON"),
    (ContentKind::FormUrlEncoded, "Form"),
    (ContentKind::Text, "Text"),
    (ContentKind::Xml, "XML"),
    (ContentKind::Html, "HTML"),
    (ContentKind::GraphQl, "GraphQL"),
    (ContentKind::Javascript, "JavaScript"),
    (ContentKind::Multipart, "Multipart"),
    (ContentKind::Binary, "Binary"),
    (ContentKind::Image, "Image"),
    (ContentKind::None, "No body"),
];

/// Adds `item` to the list, or takes it out.
pub fn toggle<T: PartialEq + Copy>(list: &mut Vec<T>, item: T) {
    match list.iter().position(|x| *x == item) {
        Some(i) => {
            list.remove(i);
        }
        None => list.push(item),
    }
}

/// A view config's matcher held in a scratch rule, so the matcher fields
/// are edited with `rules::edit`'s `m.*` keys like the rule form's.
pub fn matcher_rule(matcher: &Matcher) -> Rule {
    Rule {
        matcher: matcher.clone(),
        ..crate::rules::new_rule()
    }
}

// ---- "Used by rules" ----

/// The rules whose actions run `script_id`.
pub fn rules_using<'a>(rules: &'a [Rule], script_id: &str) -> Vec<&'a Rule> {
    rules
        .iter()
        .filter(|r| {
            r.actions
                .iter()
                .any(|a| matches!(a, pm_model::Action::Script { script_id: id } if id == script_id))
        })
        .collect()
}

/// "Create rule for selected flow": the engine's drafted rule (Rewrite, or
/// Map Local for a mock script) running only this script, named after it.
pub fn rule_for_script(mut draft: Rule, script: &Script) -> Rule {
    let target = draft
        .name
        .split_once('·')
        .map_or(draft.name.as_str(), |(_, rest)| rest.trim_start())
        .to_owned();
    draft.name = format!("{} · {target}", script.name);
    draft.origin = pm_model::RuleOrigin::User;
    draft.actions = vec![pm_model::Action::Script {
        script_id: script.id.clone(),
    }];
    draft
}

pub fn used_by_empty(saved: bool) -> &'static str {
    if saved {
        "No rule runs this script yet; it does nothing until one does."
    } else {
        "Save the script, then add it to a rule with a Run script action."
    }
}

pub fn rule_for_flow_hint(saved: bool, flow: bool) -> &'static str {
    if !saved {
        "Save the script first"
    } else if !flow {
        "Select a flow first"
    } else {
        "Matches its method, host and path"
    }
}

// ---- Editor completions ----

/// A member of a global, or a message field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub label: &'static str,
    pub detail: &'static str,
}

/// A global the editor completes, with its members.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Global {
    pub name: &'static str,
    pub detail: &'static str,
    pub members: &'static [Member],
}

const fn m(label: &'static str, detail: &'static str) -> Member {
    Member { label, detail }
}

const CONSOLE_DETAIL: &str = "(...args)";

/// The globals the editor completes, with their members. Hand-kept: a test
/// checks it against `proxymate.d.ts` and `scripts/api_surface.txt`.
pub const GLOBALS: &[Global] = &[
    Global {
        name: "Proxymate",
        detail: "Proxymate helpers",
        members: &[
            m("base64Decode", "(text) → Uint8Array; standard or URL-safe"),
            m("base64DecodeText", "(text) → string"),
            m("base64DecodeJson", "(text) → any; big integers as BigInt"),
            m("base64Encode", "(data, { urlSafe }?) → string"),
            m(
                "decompress",
                "(bytes, \"gzip\" | \"deflate\" | \"br\" | \"zstd\") → Uint8Array",
            ),
            m("parseJson", "(text) → any; big integers as BigInt"),
            m("stringifyJson", "(value, space?) → string"),
        ],
    },
    Global {
        name: "crypto",
        detail: "hashes, HMAC and UUIDs",
        members: &[
            m("sha1", "(data, \"hex\" | \"base64\" | \"bytes\"?) → string"),
            m("sha256", "(data, \"hex\" | \"base64\" | \"bytes\"?) → string"),
            m("sha512", "(data, \"hex\" | \"base64\" | \"bytes\"?) → string"),
            m("hmac", "(\"sha256\", key, data, encoding?) → string"),
            m("randomUUID", "() → string"),
        ],
    },
    Global {
        name: "console",
        detail: "the script console",
        members: &[
            m("debug", CONSOLE_DETAIL),
            m("log", CONSOLE_DETAIL),
            m("info", CONSOLE_DETAIL),
            m("warn", CONSOLE_DETAIL),
            m("error", CONSOLE_DETAIL),
            m("trace", CONSOLE_DETAIL),
        ],
    },
    Global {
        name: "performance",
        detail: "timing",
        members: &[m("now", "() → milliseconds")],
    },
    Global {
        name: "TextEncoder",
        detail: "class: string → UTF-8 bytes",
        members: &[],
    },
    Global {
        name: "TextDecoder",
        detail: "class: UTF-8 bytes → string",
        members: &[],
    },
    Global {
        name: "URL",
        detail: "class: WHATWG URL",
        members: &[],
    },
    Global {
        name: "URLSearchParams",
        detail: "class: query strings",
        members: &[],
    },
    Global {
        name: "DOMException",
        detail: "class",
        members: &[],
    },
    Global {
        name: "atob",
        detail: "(base64) → binary string",
        members: &[],
    },
    Global {
        name: "btoa",
        detail: "(binary string) → base64",
        members: &[],
    },
];

/// An entry point, completed as a snippet at the top level. `${}` is where
/// the cursor goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint {
    pub label: &'static str,
    pub snippet: &'static str,
}

pub fn entry_points(kind: ScriptKind) -> &'static [EntryPoint] {
    match kind {
        ScriptKind::Rewrite => &[
            EntryPoint {
                label: "onRequest",
                snippet: "export function onRequest(context, url, request) {\n  ${}\n  return request;\n}",
            },
            EntryPoint {
                label: "onResponse",
                snippet: "export function onResponse(context, url, request, response) {\n  ${}\n  return response;\n}",
            },
            EntryPoint {
                label: "onWsMessage",
                snippet: "export function onWsMessage(context, message) {\n  ${}\n  return message;\n}",
            },
        ],
        ScriptKind::Mock => &[EntryPoint {
            label: "onMock",
            snippet: "export function onMock(context, url, request) {\n  ${}\n  return null;\n}",
        }],
        ScriptKind::View => &[EntryPoint {
            label: "onView",
            snippet: "export function onView(context, flow) {\n  ${}\n  return [];\n}",
        }],
    }
}

/// Fields of the messages and `context`, completed after a `.`.
pub const MESSAGE_FIELDS: &[Member] = &[
    m("method", "request: upper-case method"),
    m("url", "request: absolute URL"),
    m("scheme", "request"),
    m("host", "request"),
    m("port", "request"),
    m("path", "request: without the query"),
    m("query", "request: decoded parameters"),
    m("status", "response"),
    m("direction", "WebSocket message: sent or received"),
    m("type", "WebSocket message: text or binary"),
    m("headers", "lower-case names; repeated → string[]"),
    m("body", "parsed JSON, form fields, text, or null"),
    m("text", "the body as UTF-8"),
    m("rawBody", "the body's bytes"),
    m("bodyTooLarge", "over 16 MB: no body"),
    m("shared", "context: kept between runs"),
    m("flowId", "context"),
    m("part", "context (views): request or response"),
    m("request", "flow (views)"),
    m("response", "flow (views)"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Variable,
    Function,
    Property,
    /// An entry point's snippet.
    Snippet,
}

/// One entry of the completion list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub detail: String,
    pub kind: CompletionKind,
    /// The text that replaces the word being typed.
    pub insert: String,
    /// Where the cursor goes in `insert` (a snippet's `${}`), in bytes.
    pub cursor: Option<usize>,
}

/// The list for the text before the cursor: `from` is where the word it
/// replaces starts (a byte offset into that text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completions {
    pub from: usize,
    pub items: Vec<Completion>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Whether typing `typed` should ask for completions: a `.` or a word
/// character.
pub fn is_trigger(typed: &str) -> bool {
    typed == "." || (!typed.is_empty() && typed.chars().all(is_word))
}

/// A snippet with its `${}` taken out and each new line indented like the
/// line it starts on, and where the cursor goes.
pub fn expand_snippet(snippet: &str, indent: &str) -> (String, Option<usize>) {
    let indented = snippet.replace('\n', &format!("\n{indent}"));
    match indented.find("${}") {
        Some(at) => (indented.replacen("${}", "", 1), Some(at)),
        None => (indented, None),
    }
}

/// Matches as CodeMirror's list does, close enough: a case-insensitive
/// prefix first, then the label containing what was typed.
fn filter(word: &str, items: Vec<Completion>) -> Vec<Completion> {
    if word.is_empty() {
        return items;
    }
    let w = word.to_lowercase();
    let (mut prefix, mut inner): (Vec<_>, Vec<_>) = (Vec::new(), Vec::new());
    for item in items {
        let label = item.label.to_lowercase();
        if label.starts_with(&w) {
            prefix.push(item);
        } else if label.contains(&w) {
            inner.push(item);
        }
    }
    prefix.extend(inner);
    prefix
}

/// What to complete at the end of `before` (the text up to the cursor):
/// after `name.` a global's members (or the message fields for any other
/// name); else, within a word or when asked (`explicit`), the globals and
/// the kind's entry points as snippets. `None`: nothing to offer.
pub fn complete(before: &str, kind: ScriptKind, explicit: bool) -> Option<Completions> {
    let word_start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(before.len(), |(i, _)| i);
    let word = &before[word_start..];
    // `object.` or `object?.` right before the word.
    let head = &before[..word_start];
    if let Some(head) = head.strip_suffix('.') {
        let head = head.strip_suffix('?').unwrap_or(head);
        let object_start = head
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map(|(i, _)| i)?;
        let object = &head[object_start..];
        let items: Vec<Completion> = match GLOBALS.iter().find(|g| g.name == object) {
            Some(global) => global
                .members
                .iter()
                .map(|m| Completion {
                    label: m.label.into(),
                    detail: m.detail.into(),
                    kind: CompletionKind::Function,
                    insert: m.label.into(),
                    cursor: None,
                })
                .collect(),
            None => MESSAGE_FIELDS
                .iter()
                .map(|m| Completion {
                    label: m.label.into(),
                    detail: m.detail.into(),
                    kind: CompletionKind::Property,
                    insert: m.label.into(),
                    cursor: None,
                })
                .collect(),
        };
        return Some(Completions {
            from: word_start,
            items: filter(word, items),
        });
    }
    if word.is_empty() && !explicit {
        return None;
    }
    let line_start = before[..word_start].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = before[line_start..word_start]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let mut items: Vec<Completion> = GLOBALS
        .iter()
        .map(|g| Completion {
            label: g.name.into(),
            detail: g.detail.into(),
            kind: CompletionKind::Variable,
            insert: g.name.into(),
            cursor: None,
        })
        .collect();
    items.extend(entry_points(kind).iter().map(|e| {
        let (insert, cursor) = expand_snippet(e.snippet, &indent);
        Completion {
            label: e.label.into(),
            detail: "entry point".into(),
            kind: CompletionKind::Snippet,
            insert,
            cursor,
        }
    }));
    Some(Completions {
        from: word_start,
        items: filter(word, items),
    })
}

/// After a completion went in: where a snippet's cursor belongs, if the
/// text before the cursor ends with one of the kind's expanded snippets.
/// Returns how many bytes back from the cursor it is.
pub fn snippet_cursor(before: &str, kind: ScriptKind) -> Option<usize> {
    let line_start = |text: &str| text.rfind('\n').map_or(0, |i| i + 1);
    entry_points(kind).iter().find_map(|e| {
        // The snippet started on a line whose indent we don't know: try
        // each indent the text before it could have.
        let plain = expand_snippet(e.snippet, "").0;
        let first = plain.lines().next()?;
        let at = before.rfind(first)?;
        let indent: String = before[line_start(&before[..at])..at]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let (insert, cursor) = expand_snippet(e.snippet, &indent);
        before
            .ends_with(&insert)
            .then(|| cursor.map(|c| insert.len() - c))
            .flatten()
    })
}

// ---- View scripts in the body viewer ----

pub const SCRIPT_VALUE_PREFIX: &str = "script:";

/// One script view, as an entry of the viewer dropdown.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptViewOption {
    /// `script:<script id>:<index>`.
    pub value: String,
    pub label: String,
    pub script_id: String,
    pub script_name: String,
    pub view: ScriptView,
}

pub fn is_script_value(value: &str) -> bool {
    value.starts_with(SCRIPT_VALUE_PREFIX)
}

/// Every view the scripts produced, in script order.
pub fn script_view_options(results: &[ViewResult]) -> Vec<ScriptViewOption> {
    results
        .iter()
        .flat_map(|r| {
            r.views.iter().enumerate().map(move |(i, view)| ScriptViewOption {
                value: format!("{SCRIPT_VALUE_PREFIX}{}:{i}", r.script_id),
                label: if r.views.len() > 1 || view.title != r.script_name {
                    view.title.clone()
                } else {
                    r.script_name.clone()
                },
                script_id: r.script_id.clone(),
                script_name: r.script_name.clone(),
                view: view.clone(),
            })
        })
        .collect()
}

/// A script that failed on a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptFailure {
    pub script_id: String,
    pub script_name: String,
    pub error: String,
}

pub fn script_errors(results: &[ViewResult]) -> Vec<ScriptFailure> {
    results
        .iter()
        .filter_map(|r| {
            r.error.as_ref().map(|e| ScriptFailure {
                script_id: r.script_id.clone(),
                script_name: r.script_name.clone(),
                error: e.clone(),
            })
        })
        .collect()
}

/// "View script “<name>” failed: <first line>".
pub fn failure_text(f: &ScriptFailure) -> String {
    format!(
        "View script “{}” failed: {}",
        f.script_name,
        f.error.lines().next().unwrap_or_default()
    )
}

pub const VIEW_CUT: &str = "The script's view was cut at 8 MB.";

/// What the dropdown shows: the script view the user picked (when this
/// body has it), else the first script view unless the user chose to stay
/// with the built-in viewers, else the built-in viewer (`None`).
pub fn choose_view<'a>(
    options: &'a [ScriptViewOption],
    picked: Option<&str>,
    opted_out: bool,
) -> Option<&'a ScriptViewOption> {
    if let Some(p) = picked
        && let Some(o) = options.iter().find(|o| o.value == p)
    {
        return Some(o);
    }
    if !opted_out {
        return options.first();
    }
    None
}

/// The built-in viewer a script view shows in.
pub fn viewer_for(kind: ScriptViewKind) -> ViewerId {
    match kind {
        ScriptViewKind::Json => ViewerId::Json,
        ScriptViewKind::Xml => ViewerId::Xml,
        ScriptViewKind::Html => ViewerId::Html,
        ScriptViewKind::Hex => ViewerId::Hex,
        ScriptViewKind::Image => ViewerId::Image,
        ScriptViewKind::Text => ViewerId::Text,
    }
}

pub fn view_kind_label(kind: ScriptViewKind) -> &'static str {
    match kind {
        ScriptViewKind::Json => "json",
        ScriptViewKind::Xml => "xml",
        ScriptViewKind::Html => "html",
        ScriptViewKind::Hex => "hex",
        ScriptViewKind::Image => "image",
        ScriptViewKind::Text => "text",
    }
}

/// A script view's content as bytes, for the built-in viewers.
pub fn view_bytes(view: &ScriptView) -> Vec<u8> {
    match &view.base64 {
        Some(b64) => crate::copy_formats::from_base64(b64).unwrap_or_default(),
        None => view.text.clone().unwrap_or_default().into_bytes(),
    }
}

/// The MIME type a script view is shown as.
pub fn view_mime(view: &ScriptView) -> String {
    match view.kind {
        ScriptViewKind::Json => "application/json".into(),
        ScriptViewKind::Xml => "application/xml".into(),
        ScriptViewKind::Html => "text/html".into(),
        ScriptViewKind::Image => view.mime.clone().unwrap_or_else(|| "image/png".into()),
        ScriptViewKind::Hex => "application/octet-stream".into(),
        ScriptViewKind::Text => "text/plain".into(),
    }
}

/// The enabled view scripts, as a version: the body viewer runs them again
/// when it changes, and not at all when it is empty
/// (`useViewScriptsVersion`).
pub fn views_version(scripts: &[Script]) -> String {
    scripts
        .iter()
        .filter(|s| s.kind == ScriptKind::View && s.enabled)
        .map(|s| format!("{}@{}", s.id, s.updated_at_ms))
        .collect::<Vec<_>>()
        .join(",")
}

// ---- Console and dry run ----

pub const CONSOLE_EMPTY: &str = "Nothing logged yet. Use console.log in a script.";

pub fn level_label(level: ConsoleLevel) -> &'static str {
    match level {
        ConsoleLevel::Debug => "debug",
        ConsoleLevel::Log => "log",
        ConsoleLevel::Info => "info",
        ConsoleLevel::Warn => "warn",
        ConsoleLevel::Error => "error",
    }
}

/// `12:00:01`, local time.
pub fn console_time(time_ms: f64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(time_ms as i64)
        .single()
        .map_or_else(String::new, |t| t.format("%H:%M:%S").to_string())
}

/// `12:00:01 [warn] Script name: message`, for copying.
pub fn console_line(e: &ConsoleEntry) -> String {
    format!(
        "{} [{}] {}: {}",
        console_time(e.time_ms),
        level_label(e.level),
        e.script_name,
        e.message
    )
}

/// The entries shown: one script's, or all.
pub fn console_shown<'a>(entries: &'a [ConsoleEntry], only: Option<&str>) -> Vec<&'a ConsoleEntry> {
    entries
        .iter()
        .filter(|e| only.is_none_or(|id| e.script_id == id))
        .collect()
}

/// "Flow #N" in the console and the Test tab (ids are shown from 1).
pub fn flow_label(id: pm_model::FlowId) -> String {
    format!("#{}", id + 1)
}

/// A message's start line and headers, as the Test tab shows them.
pub fn request_lines(head: &RequestHead) -> Vec<String> {
    let mut out = vec![format!("{} {}", head.method, head.url)];
    out.extend(
        head.headers
            .iter()
            .map(|h| format!("{}: {}", display_header_name(&h.name), h.value)),
    );
    out
}

pub fn response_lines(head: &ResponseHead) -> Vec<String> {
    let mut out = vec![format!("{} {}", head.status, head.reason)];
    out.extend(
        head.headers
            .iter()
            .map(|h| format!("{}: {}", display_header_name(&h.name), h.value)),
    );
    out
}

/// A message's head, a blank line and its body, as lines.
pub fn message_lines(head: Vec<String>, body: Option<&str>) -> Vec<String> {
    let mut out = head;
    out.push(String::new());
    out.extend(body.unwrap_or_default().split('\n').map(str::to_owned));
    out
}

/// Before and after: each line marked when the other side doesn't have it
/// (blank lines never are).
pub fn changed_lines(before: &[String], after: &[String]) -> (Vec<bool>, Vec<bool>) {
    use std::collections::HashSet;
    let a: HashSet<&str> = before.iter().map(String::as_str).collect();
    let b: HashSet<&str> = after.iter().map(String::as_str).collect();
    (
        before
            .iter()
            .map(|l| !l.is_empty() && !b.contains(l.as_str()))
            .collect(),
        after.iter().map(|l| !l.is_empty() && !a.contains(l.as_str())).collect(),
    )
}

/// The Test tab shows this many lines of each side (copies take all).
pub const TEST_LINES: usize = 400;
/// … and this much of a mocked body.
pub const TEST_BODY: usize = 8000;

pub fn test_flow_hint(flow: Option<pm_model::FlowId>) -> String {
    match flow {
        None => "Select a flow in the table first".into(),
        Some(id) => format!("Flow {}", flow_label(id)),
    }
}

pub fn ran_in(ms: f64) -> String {
    format!("Ran in {ms:.1} ms")
}

/// The inspector's badge for a script that failed on the flow:
/// "Script “<name>” failed" and "<phase> · <first line>".
pub fn issue_texts(issue: &pm_model::ScriptIssue) -> (String, String) {
    let phase = match issue.phase {
        pm_model::ScriptPhase::Request => "request",
        pm_model::ScriptPhase::Response => "response",
        pm_model::ScriptPhase::Mock => "mock",
        pm_model::ScriptPhase::View => "view",
        pm_model::ScriptPhase::WsMessage => "ws_message",
    };
    (
        format!("Script “{}” failed", issue.script_name),
        format!("{phase} · {}", issue.message.lines().next().unwrap_or_default()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DTS: &str = include_str!("../../pm-core/src/scripts/proxymate.d.ts");
    const SURFACE: &str = include_str!("../../../scripts/api_surface.txt");

    fn surface() -> Vec<&'static str> {
        SURFACE
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    }

    fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
        v.sort();
        v
    }

    #[test]
    fn completions_cover_every_global_in_api_surface_and_only_those() {
        let globals: std::collections::BTreeSet<&str> =
            surface().iter().map(|l| l.split('.').next().unwrap()).collect();
        assert_eq!(
            sorted(GLOBALS.iter().map(|g| g.name).collect()),
            globals.into_iter().collect::<Vec<_>>()
        );
    }

    #[test]
    fn completions_list_exactly_the_documented_members() {
        for g in GLOBALS {
            let documented: Vec<&str> = surface()
                .iter()
                .filter_map(|l| l.strip_prefix(g.name)?.strip_prefix('.'))
                .collect();
            assert_eq!(
                sorted(g.members.iter().map(|m| m.label).collect()),
                sorted(documented),
                "{}",
                g.name
            );
        }
    }

    #[test]
    fn completions_are_all_declared_in_proxymate_d_ts() {
        for g in GLOBALS {
            let declared = ["const", "class", "function"].iter().any(|k| {
                DTS.contains(&format!("declare {k} {}:", g.name))
                    || DTS.contains(&format!("declare {k} {} ", g.name))
                    || DTS.contains(&format!("declare {k} {}(", g.name))
            });
            assert!(declared, "{}", g.name);
            for m in g.members {
                assert!(DTS.contains(&format!("{}(", m.label)), "{}.{}", g.name, m.label);
            }
        }
        for kind in KIND_ORDER {
            for e in entry_points(kind) {
                assert!(DTS.contains(&format!("declare function {}(", e.label)), "{}", e.label);
            }
        }
    }

    #[test]
    fn members_complete_after_a_global_and_fields_after_anything_else() {
        let c = complete("const h = crypto.sh", ScriptKind::Rewrite, false).unwrap();
        assert_eq!(c.from, "const h = crypto.".len());
        let labels: Vec<&str> = c.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["sha1", "sha256", "sha512"]);
        let c = complete("request?.he", ScriptKind::Rewrite, false).unwrap();
        assert_eq!(c.items[0].label, "headers");
        assert_eq!(c.items[0].kind, CompletionKind::Property);
        // Right after the dot: every member.
        let c = complete("console.", ScriptKind::View, false).unwrap();
        assert_eq!(c.items.len(), 6);
        assert_eq!(c.from, "console.".len());
    }

    #[test]
    fn words_complete_globals_and_the_kinds_entry_points() {
        assert_eq!(complete("let x = ", ScriptKind::View, false), None);
        let c = complete("let x = ", ScriptKind::View, true).unwrap();
        assert!(c.items.iter().any(|i| i.label == "onView"));
        assert!(!c.items.iter().any(|i| i.label == "onMock"));
        let c = complete("Pro", ScriptKind::Mock, false).unwrap();
        assert_eq!(c.items[0].label, "Proxymate");
        assert_eq!(c.from, 0);
        let c = complete("  onRe", ScriptKind::Rewrite, false).unwrap();
        let snippet = &c.items[0];
        assert_eq!(snippet.label, "onRequest");
        assert_eq!(snippet.kind, CompletionKind::Snippet);
        assert_eq!(
            snippet.insert,
            "export function onRequest(context, url, request) {\n    \n    return request;\n  }"
        );
        assert_eq!(
            &snippet.insert[..snippet.cursor.unwrap()],
            "export function onRequest(context, url, request) {\n    "
        );
        assert!(is_trigger(".") && is_trigger("a") && !is_trigger(" ") && !is_trigger("("));
    }

    #[test]
    fn the_cursor_finds_a_snippet_that_just_went_in() {
        let (insert, _) = expand_snippet(entry_points(ScriptKind::View)[0].snippet, "");
        let text = format!("// view\n{insert}");
        let back = snippet_cursor(&text, ScriptKind::View).unwrap();
        assert_eq!(&text[text.len() - back..], "\n  return [];\n}");
        assert_eq!(snippet_cursor("let a = 1;", ScriptKind::View), None);
    }

    fn result(id: &str, titles: &[&str], error: Option<&str>) -> ViewResult {
        ViewResult {
            script_id: id.into(),
            script_name: format!("Script {id}"),
            views: titles
                .iter()
                .map(|t| ScriptView {
                    title: (*t).into(),
                    kind: ScriptViewKind::Json,
                    text: Some("{}".into()),
                    base64: None,
                    mime: None,
                    truncated: false,
                })
                .collect(),
            error: error.map(Into::into),
            duration_ms: 1.0,
        }
    }

    #[test]
    fn script_views_join_the_viewer_dropdown() {
        let results = [
            result("a", &["Script a"], None),
            result("b", &["payload", "token"], None),
            result("c", &[], Some("Error: boom\n  at onView")),
        ];
        let options = script_view_options(&results);
        let pairs: Vec<(&str, &str)> = options.iter().map(|o| (o.value.as_str(), o.label.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("script:a:0", "Script a"),
                ("script:b:0", "payload"),
                ("script:b:1", "token")
            ]
        );
        let errors = script_errors(&results);
        assert_eq!(errors.len(), 1);
        assert_eq!(failure_text(&errors[0]), "View script “Script c” failed: Error: boom");
        // The first script view unless picked or opted out.
        assert_eq!(choose_view(&options, None, false).unwrap().value, "script:a:0");
        assert_eq!(choose_view(&[], None, false), None);
        assert_eq!(
            choose_view(&options, Some("script:b:1"), false).unwrap().value,
            "script:b:1"
        );
        assert_eq!(
            choose_view(&options, Some("script:z:0"), false).unwrap().value,
            "script:a:0"
        );
        assert_eq!(choose_view(&options, None, true), None);
        assert_eq!(
            choose_view(&options, Some("script:b:0"), true).unwrap().value,
            "script:b:0"
        );
    }

    #[test]
    fn view_bytes_decode_base64_and_encode_text() {
        let view = ScriptView {
            title: String::new(),
            kind: ScriptViewKind::Hex,
            text: None,
            base64: Some("AAH/".into()),
            mime: None,
            truncated: false,
        };
        assert_eq!(view_bytes(&view), [0, 1, 255]);
        let text = ScriptView {
            kind: ScriptViewKind::Text,
            text: Some("é".into()),
            base64: None,
            ..view
        };
        assert_eq!(view_bytes(&text), "é".as_bytes());
        assert_eq!(view_mime(&text), "text/plain");
        assert_eq!(viewer_for(ScriptViewKind::Json), ViewerId::Json);
    }

    #[test]
    fn new_scripts_rules_and_files() {
        let s = new_script(ScriptKind::Mock, None, "x");
        assert_eq!(s.name, "New mock script");
        assert!(s.view.is_none());
        let v = script_for_flow(ScriptKind::View, "x", "api.example.com", "/v1/items");
        assert_eq!(v.name, "View · api.example.com/v1/items");
        assert_eq!(v.view.unwrap().matcher.host, Some(Pattern::exact("api.example.com")));
        assert_eq!(with_kind(s.clone(), ScriptKind::View).view, Some(ViewConfig::default()));
        assert_eq!(
            duplicate(&Script {
                id: "1".into(),
                ..s.clone()
            })
            .name,
            "New mock script copy"
        );
        assert_eq!(file_name("Decode: token/2"), "Decode- token-2.js");
        assert_eq!(file_name("  "), "script.js");
        let draft = Rule {
            name: "Rewrite · GET api.example.com/v1".into(),
            ..crate::rules::new_rule()
        };
        let saved = Script {
            id: "s1".into(),
            name: "Add".into(),
            ..s
        };
        let rule = rule_for_script(draft, &saved);
        assert_eq!(rule.name, "Add · GET api.example.com/v1");
        assert_eq!(rule.actions, [pm_model::Action::Script { script_id: "s1".into() }]);
        assert_eq!(rules_using(std::slice::from_ref(&rule), "s1").len(), 1);
        assert!(rules_using(&[rule], "s2").is_empty());
        let mut parts = vec![BodyPart::Response];
        toggle(&mut parts, BodyPart::Request);
        toggle(&mut parts, BodyPart::Response);
        assert_eq!(parts, [BodyPart::Request]);
    }

    #[test]
    fn the_test_tab_marks_changed_lines() {
        let before: Vec<String> = ["GET /a", "x: 1", "", "{}"].map(Into::into).to_vec();
        let after: Vec<String> = ["GET /a", "x: 2", "", "{}"].map(Into::into).to_vec();
        let (a, b) = changed_lines(&before, &after);
        assert_eq!(a, [false, true, false, false]);
        assert_eq!(b, [false, true, false, false]);
        let entry = ConsoleEntry {
            seq: 1,
            time_ms: 0.0,
            script_id: "s".into(),
            script_name: "S".into(),
            level: ConsoleLevel::Warn,
            message: "hi".into(),
            flow_id: Some(2),
        };
        assert!(console_line(&entry).ends_with(" [warn] S: hi"));
        assert_eq!(console_shown(std::slice::from_ref(&entry), Some("t")).len(), 0);
        assert_eq!(test_flow_hint(Some(2)), "Flow #3");
        assert_eq!(views_version(&[]), "");
    }
}
