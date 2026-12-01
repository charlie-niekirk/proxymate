//! The Rewrite dialog's model, kept pure for tests (`lib/rewrite/session.ts`
//! and `Rewrite/load.ts`): what a flow offers to edit ([`Source`]), what the
//! user made of it ([`Edits`]), the rule actions that follow
//! ([`build_actions`], through [`super::diff`]), and rebuilding the edits of
//! a saved rule from its dry run ([`rebuild`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pm_model::{Action, ContentKind, Header, Pattern, Phase, Rule, RuleTestResult};

use super::diff::{
    Pins, action_pin, diff_form, diff_headers, diff_json, diff_query, diff_status, format_pairs, is_visual,
    parse_pairs, pin_key, uncovered,
};
use super::matcher::{FlowTarget, MatchChoice, MatchMode, matcher_for};
use crate::body::graphql;
use crate::json::doc::{Id, Node, align, new_id, node_at, parse, same_json, set_value};
use crate::kv::KvRow;

/// Bodies above this are edited as text, not as a tree.
pub const TREE_MAX: usize = 5 * 1024 * 1024;
/// The dialog's dry runs show bodies up to this.
pub const PREVIEW_LIMIT: usize = 2 * 1024 * 1024;
/// Above this many actions the dialog suggests replacing the whole body.
pub const MANY_ACTIONS: usize = 100;

/// A step into a JSON document: a member's key or an item's index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Key(String),
    Index(usize),
}

impl Token {
    fn text(&self) -> String {
        match self {
            Token::Key(k) => k.clone(),
            Token::Index(i) => i.to_string(),
        }
    }
}

/// Where GraphQL variables were found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// Inside a JSON body.
    Body,
    /// The `variables` query parameter of a GET.
    Query,
}

/// How a body is edited.
#[derive(Clone, Debug, PartialEq)]
pub enum BodySource {
    None {
        note: Option<String>,
    },
    Json {
        text: String,
        doc: Arc<Node>,
        pretty: bool,
    },
    /// GraphQL variables: inside a JSON body at `at`, or the `variables`
    /// query parameter of a GET.
    GraphQl {
        text: String,
        via: Via,
        full: Option<Arc<Node>>,
        at: Vec<Token>,
        vars: Arc<Node>,
    },
    Form {
        text: String,
        rows: Vec<KvRow>,
    },
    Text {
        text: String,
        note: Option<String>,
    },
}

impl BodySource {
    /// The body's text as recorded ("" without one).
    pub fn text(&self) -> &str {
        match self {
            BodySource::None { .. } => "",
            BodySource::Json { text, .. }
            | BodySource::GraphQl { text, .. }
            | BodySource::Form { text, .. }
            | BodySource::Text { text, .. } => text,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequestSource {
    pub headers: Vec<KvRow>,
    pub query: Vec<KvRow>,
    pub body: BodySource,
    pub content_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResponseSource {
    pub status: u16,
    pub headers: Vec<KvRow>,
    pub body: BodySource,
    pub content_type: Option<String>,
}

/// What a flow offers to edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub store: pm_model::StoreId,
    pub flow: pm_model::FlowId,
    pub target: FlowTarget,
    pub url: String,
    pub request: RequestSource,
    pub response: Option<ResponseSource>,
}

impl Source {
    pub fn body(&self, phase: Phase) -> Option<&BodySource> {
        match phase {
            Phase::Request => Some(&self.request.body),
            Phase::Response => self.response.as_ref().map(|r| &r.body),
        }
    }

    pub fn headers(&self, phase: Phase) -> &[KvRow] {
        match phase {
            Phase::Request => &self.request.headers,
            Phase::Response => self.response.as_ref().map_or(&[], |r| &r.headers),
        }
    }

    pub fn content_type(&self, phase: Phase) -> Option<&str> {
        match phase {
            Phase::Request => self.request.content_type.as_deref(),
            Phase::Response => self.response.as_ref().and_then(|r| r.content_type.as_deref()),
        }
    }
}

/// Text bodies: replace the whole body, or find and replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextMode {
    Find,
    Replace,
}

/// A find/replace pair.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindPair {
    pub find: String,
    pub replace: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BodyEdit {
    None,
    Json {
        doc: Arc<Node>,
        whole: bool,
    },
    GraphQl {
        vars: Arc<Node>,
        whole: bool,
    },
    Form {
        rows: Vec<KvRow>,
        whole: bool,
    },
    Text {
        text: String,
        mode: TextMode,
        pairs: Vec<FindPair>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequestEdits {
    pub headers: Vec<KvRow>,
    pub query: Vec<KvRow>,
    pub body: BodyEdit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResponseEdits {
    pub status: u16,
    pub headers: Vec<KvRow>,
    pub body: BodyEdit,
}

/// What the user made of a flow.
#[derive(Clone, Debug, PartialEq)]
pub struct Edits {
    pub request: RequestEdits,
    pub response: Option<ResponseEdits>,
}

pub fn header_rows(headers: &[Header]) -> Vec<KvRow> {
    crate::kv::from_headers(headers)
}

/// The raw query string of a URL, without `?` or fragment.
pub fn raw_query(url: &str) -> &str {
    let Some(q) = url.find('?') else { return "" };
    let rest = &url[q + 1..];
    rest.find('#').map_or(rest, |hash| &rest[..hash])
}

/// The `Content-Type` among headers.
pub fn content_type(headers: &[Header]) -> Option<String> {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone())
}

/// Decides how a body is edited: a JSON tree, GraphQL variables, a form
/// table or text. `doc` is the body as a document, if it was parsed
/// already (off the foreground thread).
pub fn body_source(
    bytes: &[u8],
    content_type: Option<&str>,
    kind: ContentKind,
    phase: Phase,
    query: &[KvRow],
    doc: Option<Arc<Node>>,
) -> BodySource {
    let ct = content_type.unwrap_or_default().to_lowercase();
    if bytes.is_empty() {
        let vars = query.iter().find(|r| r.name == "variables");
        if phase == Phase::Request
            && let Some(vars) = vars
            && query.iter().any(|r| r.name == "query")
            && let Ok(vars) = parse(&vars.value)
        {
            return BodySource::GraphQl {
                text: String::new(),
                via: Via::Query,
                full: None,
                at: vec![],
                vars,
            };
        }
        return BodySource::None { note: None };
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return BodySource::None {
            note: Some("A binary body can't be edited here.".into()),
        };
    };
    // `TextDecoder` drops a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).to_owned();
    if bytes.len() > TREE_MAX {
        return BodySource::Text {
            text,
            note: Some("Over 5 MB: edited as text.".into()),
        };
    }
    if phase == Phase::Request
        && graphql::parse_body(&text, content_type).is_some()
        && !ct.starts_with("application/graphql")
        && let Ok(full) = parse(&text)
    {
        let at = if matches!(*full, Node::Arr(_)) {
            vec![Token::Index(0), Token::Key("variables".into())]
        } else {
            vec![Token::Key("variables".into())]
        };
        let vars = node_at_tokens(&full, &at).unwrap_or_else(|| Arc::new(Node::Null));
        return BodySource::GraphQl {
            text,
            via: Via::Body,
            full: Some(full),
            at,
            vars,
        };
    }
    if ct.contains("x-www-form-urlencoded") || kind == ContentKind::FormUrlEncoded {
        let rows = parse_pairs(text.trim());
        return BodySource::Form { text, rows };
    }
    let t = text.trim_start();
    if (matches!(kind, ContentKind::Json | ContentKind::GraphQl)
        || ct.contains("json")
        || t.starts_with('{')
        || t.starts_with('['))
        && let Some(doc) = doc.or_else(|| parse(&text).ok())
    {
        let pretty = text.trim().contains('\n');
        return BodySource::Json { text, doc, pretty };
    }
    BodySource::Text { text, note: None }
}

/// The node at keys and indices (not ids).
pub fn node_at_tokens(root: &Arc<Node>, tokens: &[Token]) -> Option<Arc<Node>> {
    node_at(root, &id_path(root, tokens)?).cloned()
}

/// The id path of keys and indices: an object's last member of a repeated
/// key, as JSON readers take it.
pub fn id_path(root: &Arc<Node>, tokens: &[Token]) -> Option<Vec<Id>> {
    let mut path = Vec::with_capacity(tokens.len());
    let mut node = root;
    for t in tokens {
        let child = match (&**node, t) {
            (Node::Obj(m), Token::Key(k)) => m.iter().rev().find(|e| e.key.as_deref() == Some(k.as_str())),
            (Node::Arr(m), Token::Index(i)) => m.get(*i),
            _ => None,
        }?;
        path.push(child.id);
        node = &child.v;
    }
    Some(path)
}

/// A JSON pointer's tokens (unescaped), each a key, or an index under an
/// array.
pub fn pointer_tokens(root: &Arc<Node>, pointer: &str) -> Option<Vec<Token>> {
    if pointer.is_empty() {
        return Some(vec![]);
    }
    let mut node = root.clone();
    let mut out = Vec::new();
    for raw in pointer.strip_prefix('/')?.split('/') {
        let key = raw.replace("~1", "/").replace("~0", "~");
        let token = match &*node {
            Node::Arr(_) => Token::Index(key.parse().ok()?),
            _ => Token::Key(key),
        };
        let path = id_path(&node, std::slice::from_ref(&token))?;
        node = node_at(&node, &path)?.clone();
        out.push(token);
    }
    Some(out)
}

/// The edits that change nothing.
pub fn initial_edits(src: &Source) -> Edits {
    Edits {
        request: RequestEdits {
            headers: src.request.headers.clone(),
            query: src.request.query.clone(),
            body: unchanged(&src.request.body),
        },
        response: src.response.as_ref().map(|r| ResponseEdits {
            status: r.status,
            headers: r.headers.clone(),
            body: unchanged(&r.body),
        }),
    }
}

pub fn unchanged(body: &BodySource) -> BodyEdit {
    match body {
        BodySource::None { .. } => BodyEdit::None,
        BodySource::Json { doc, .. } => BodyEdit::Json {
            doc: doc.clone(),
            whole: false,
        },
        BodySource::GraphQl { vars, .. } => BodyEdit::GraphQl {
            vars: vars.clone(),
            whole: false,
        },
        BodySource::Form { rows, .. } => BodyEdit::Form {
            rows: rows.clone(),
            whole: false,
        },
        BodySource::Text { text, .. } => BodyEdit::Text {
            text: text.clone(),
            mode: TextMode::Find,
            pairs: vec![],
        },
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Built {
    pub actions: Vec<Action>,
    /// Ids of arrays set as a whole on the request side, for the tree's
    /// badges.
    pub replaced_request: HashSet<Id>,
    pub replaced_response: HashSet<Id>,
    pub problems: Vec<String>,
}

impl Built {
    pub fn replaced(&self, phase: Phase) -> &HashSet<Id> {
        match phase {
            Phase::Request => &self.replaced_request,
            Phase::Response => &self.replaced_response,
        }
    }
}

/// The rule actions for `edits` (request side first), then the `kept` ones.
pub fn build_actions(src: &Source, edits: &Edits, pins: &Pins, kept: &[Action]) -> Built {
    let mut out = Built::default();
    out.actions.extend(diff_headers(
        &src.request.headers,
        &edits.request.headers,
        Phase::Request,
        pins,
    ));
    let query = diff_query(&src.request.query, &edits.request.query, pins);
    out.problems.extend(query.problems);
    out.actions.extend(query.actions);
    let request = body_actions(
        &src.request.body,
        &edits.request.body,
        Phase::Request,
        pins,
        &mut out.replaced_request,
        &mut out.problems,
    );
    out.actions.extend(request);
    if let (Some(s), Some(e)) = (&src.response, &edits.response) {
        out.actions.extend(diff_status(s.status, e.status, pins));
        out.actions
            .extend(diff_headers(&s.headers, &e.headers, Phase::Response, pins));
        let response = body_actions(
            &s.body,
            &e.body,
            Phase::Response,
            pins,
            &mut out.replaced_response,
            &mut out.problems,
        );
        out.actions.extend(response);
    }
    out.actions.extend(kept.iter().cloned());
    out
}

fn set_body(phase: Phase, body: String) -> Action {
    Action::SetBody {
        phase,
        body,
        content_type: None,
    }
}

fn body_actions(
    src: &BodySource,
    edit: &BodyEdit,
    phase: Phase,
    pins: &Pins,
    replaced: &mut HashSet<Id>,
    problems: &mut Vec<String>,
) -> Vec<Action> {
    let indent = |pretty: bool| if pretty { 2 } else { 0 };
    match (src, edit) {
        (BodySource::Json { doc, pretty, .. }, BodyEdit::Json { doc: edited, whole }) => {
            if *whole {
                return vec![set_body(phase, edited.to_json(indent(*pretty)))];
            }
            let d = diff_json(doc, edited, phase, pins, "");
            if d.whole_body {
                return vec![set_body(phase, edited.to_json(indent(*pretty)))];
            }
            replaced.extend(d.replaced);
            d.actions
        }
        (
            BodySource::GraphQl {
                text,
                via,
                full,
                at,
                vars,
            },
            BodyEdit::GraphQl { vars: edited, whole },
        ) => {
            if *via == Via::Query {
                return if same_json(vars, edited) && !pins.contains(&pin_key::query("variables")) {
                    vec![]
                } else {
                    vec![Action::SetQuery {
                        name: "variables".into(),
                        value: edited.to_json(0),
                    }]
                };
            }
            let prefix: String = at.iter().map(|t| format!("/{}", t.text())).collect();
            if *whole && let Some(full) = full {
                let next = match id_path(full, at) {
                    Some(path) => set_value(full, &path, edited.clone()),
                    None => full.clone(),
                };
                return vec![set_body(phase, next.to_json(indent(text.trim().contains('\n'))))];
            }
            let d = diff_json(vars, edited, phase, pins, &prefix);
            replaced.extend(d.replaced);
            d.actions
        }
        (BodySource::Form { rows, .. }, BodyEdit::Form { rows: edited, whole }) => {
            if *whole {
                let text = format_pairs(edited);
                return if text == format_pairs(rows) {
                    vec![]
                } else {
                    vec![set_body(phase, text)]
                };
            }
            let d = diff_form(rows, edited, phase, pins);
            problems.extend(d.problems);
            d.actions
        }
        (
            BodySource::Text { text, .. },
            BodyEdit::Text {
                text: edited,
                mode,
                pairs,
            },
        ) => match mode {
            TextMode::Replace if edited == text => vec![],
            TextMode::Replace => vec![set_body(phase, edited.clone())],
            TextMode::Find => pairs
                .iter()
                .filter(|p| !p.find.is_empty())
                .map(|p| Action::ReplaceBody {
                    phase,
                    pattern: Pattern::exact(p.find.clone()),
                    replacement: p.replace.clone(),
                })
                .collect(),
        },
        _ => vec![],
    }
}

/// Gives `result` rows the ids of `original` rows with the same name and
/// occurrence.
pub fn align_rows(original: &[KvRow], result: &[(String, String)], fold: bool) -> Vec<KvRow> {
    let norm = |n: &str| if fold { n.to_lowercase() } else { n.to_owned() };
    let mut seen: HashMap<String, usize> = HashMap::new();
    result
        .iter()
        .map(|(name, value)| {
            let k = norm(name);
            let n = seen.entry(k.clone()).or_default();
            let matched = original.iter().filter(|o| norm(&o.name) == k).nth(*n);
            *n += 1;
            KvRow {
                id: matched.map_or_else(new_id, |m| m.id),
                name: name.clone(),
                value: value.clone(),
            }
        })
        .collect()
}

fn pairs_of(rows: Vec<KvRow>) -> Vec<(String, String)> {
    rows.into_iter().map(|r| (r.name, r.value)).collect()
}

fn header_pairs(headers: &[Header]) -> Vec<(String, String)> {
    headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rebuilt {
    pub edits: Edits,
    pub pins: Pins,
    /// Actions the dialog can't show as edits, kept as they are.
    pub kept: Vec<Action>,
}

/// The edits a saved rule makes to this flow, from a dry run of its visual
/// actions (`dry`). Paths those actions name are pinned, so one whose
/// value equals this flow's is kept; the rest of the rule is kept
/// unchanged.
pub fn rebuild(src: &Source, rule: &Rule, dry: &RuleTestResult) -> Rebuilt {
    let visual: Vec<Action> = rule.actions.iter().filter(|a| is_visual(a)).cloned().collect();
    let pins: Pins = visual.iter().filter_map(action_pin).collect();
    let sets = |phase: Phase| {
        visual
            .iter()
            .any(|a| matches!(a, Action::SetBody { phase: p, .. } if *p == phase))
    };
    let mut lost: Vec<Phase> = Vec::new();
    let mut body = |source: &BodySource, text: Option<&str>, truncated: bool, phase: Phase, query: &[KvRow]| {
        let start = unchanged(source);
        if let BodySource::GraphQl {
            via: Via::Query, vars, ..
        } = source
        {
            return match query.iter().find(|r| r.name == "variables").map(|r| parse(&r.value)) {
                Some(Ok(v)) => BodyEdit::GraphQl {
                    vars: align(vars, &v),
                    whole: false,
                },
                _ => start,
            };
        }
        let Some(text) = text.filter(|_| !truncated) else {
            if !matches!(source, BodySource::None { .. }) {
                lost.push(phase);
            }
            return start;
        };
        let parsed = match source {
            BodySource::Json { doc, .. } => parse(text).map(|d| BodyEdit::Json {
                doc: align(doc, &d),
                whole: sets(phase),
            }),
            BodySource::GraphQl { at, vars, .. } => parse(text).map(|d| BodyEdit::GraphQl {
                vars: align(vars, &node_at_tokens(&d, at).unwrap_or_else(|| Arc::new(Node::Null))),
                whole: sets(phase),
            }),
            BodySource::Form { rows, .. } => Ok(BodyEdit::Form {
                rows: align_rows(rows, &pairs_of(parse_pairs(text.trim())), false),
                whole: sets(phase),
            }),
            BodySource::Text { .. } if sets(phase) => Ok(BodyEdit::Text {
                text: text.to_owned(),
                mode: TextMode::Replace,
                pairs: vec![],
            }),
            _ => Ok(start.clone()),
        };
        parsed.unwrap_or_else(|_| {
            lost.push(phase);
            start
        })
    };
    let query = align_rows(
        &src.request.query,
        &pairs_of(parse_pairs(raw_query(&dry.request.url))),
        false,
    );
    let request_body = body(
        &src.request.body,
        dry.request_body.as_deref(),
        dry.request_body_truncated,
        Phase::Request,
        &query,
    );
    let response = match (&src.response, &dry.response) {
        (Some(s), Some(head)) => Some(ResponseEdits {
            status: head.status,
            headers: align_rows(&s.headers, &header_pairs(&head.headers), true),
            body: body(
                &s.body,
                dry.response_body.as_deref(),
                dry.response_body_truncated,
                Phase::Response,
                &[],
            ),
        }),
        (Some(s), None) => Some(ResponseEdits {
            status: s.status,
            headers: s.headers.clone(),
            body: unchanged(&s.body),
        }),
        _ => None,
    };
    let edits = Edits {
        request: RequestEdits {
            headers: align_rows(&src.request.headers, &header_pairs(&dry.request.headers), true),
            query,
            body: request_body,
        },
        response,
    };
    let rebuilt = build_actions(src, &edits, &pins, &[]).actions;
    let body_lost = |a: &Action| match a {
        Action::SetBody { phase, .. }
        | Action::JsonSet { phase, .. }
        | Action::JsonRemove { phase, .. }
        | Action::FormSet { phase, .. }
        | Action::FormRemove { phase, .. } => lost.contains(phase),
        _ => false,
    };
    let mut kept: Vec<Action> = rule
        .actions
        .iter()
        .filter(|a| !is_visual(a) || body_lost(a))
        .cloned()
        .collect();
    let still: Vec<Action> = visual.into_iter().filter(|a| !body_lost(a)).collect();
    kept.extend(uncovered(&still, &rebuilt));
    Rebuilt { edits, pins, kept }
}

/// What the dialog edits, as loaded: the flow, the rule it starts from (a
/// saved one, or the Rewrite preset's draft), the starting edits, and
/// what a saved rule keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub source: Source,
    pub base: Rule,
    pub initial: Edits,
    pub pins: Pins,
    pub kept: Vec<Action>,
    pub choice: MatchChoice,
    /// Why a saved rule's edits couldn't be rebuilt on this flow, if they
    /// couldn't.
    pub note: Option<String>,
}

impl Loaded {
    /// A new rewrite of `source` from the Rewrite preset's draft, matching
    /// "Ignore query".
    pub fn new_rewrite(source: Source, draft: Rule) -> Loaded {
        let matcher = matcher_for(&source.target, MatchMode::Path, false);
        Loaded {
            initial: initial_edits(&source),
            base: Rule {
                matcher: matcher.clone(),
                ..draft
            },
            pins: Pins::new(),
            kept: vec![],
            choice: MatchChoice {
                mode: Some(MatchMode::Path),
                any_method: false,
                matcher,
            },
            note: None,
            source,
        }
    }

    /// A saved rule reopened on `source`, from the dry run of its visual
    /// actions.
    pub fn saved(source: Source, rule: Rule, dry: &RuleTestResult) -> Loaded {
        let choice = MatchChoice::of(&source.target, rule.matcher.clone());
        if !dry.matched {
            return Loaded {
                initial: initial_edits(&source),
                pins: Pins::new(),
                kept: rule.actions.clone(),
                choice,
                note: Some(format!(
                    "The rule doesn't match this flow ({}): its actions are kept as they are.",
                    dry.mismatch.as_deref().unwrap_or("no match")
                )),
                base: rule,
                source,
            };
        }
        let rebuilt = rebuild(&source, &rule, dry);
        Loaded {
            initial: rebuilt.edits,
            pins: rebuilt.pins,
            kept: rebuilt.kept,
            choice,
            note: None,
            base: rule,
            source,
        }
    }

    /// The rule's visual actions alone, for the dry run that rebuilds it.
    pub fn visual(rule: &Rule) -> Rule {
        Rule {
            actions: rule.actions.iter().filter(|a| is_visual(a)).cloned().collect(),
            ..rule.clone()
        }
    }
}

/// A tree edit addressed by JSON pointer (`Rewrite/pointer.ts`, for the dev
/// remote's `rewriteEdit`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PointerEdit {
    Set {
        pointer: String,
        raw: String,
    },
    Rename {
        pointer: String,
        key: String,
    },
    Add {
        pointer: String,
        key: Option<String>,
        raw: String,
    },
    Remove {
        pointer: String,
    },
}

/// Applies `op` to `root` (unchanged if its pointer or JSON doesn't fit).
pub fn edit_by_pointer(root: &Arc<Node>, op: &PointerEdit) -> Arc<Node> {
    let path = |pointer: &str| {
        let tokens = pointer_tokens(root, pointer)?;
        id_path(root, &tokens)
    };
    match op {
        PointerEdit::Set { pointer, raw } => match (path(pointer), parse(raw)) {
            (Some(p), Ok(v)) => set_value(root, &p, v),
            _ => root.clone(),
        },
        PointerEdit::Rename { pointer, key } => match path(pointer) {
            Some(p) => crate::json::doc::rename(root, &p, key),
            None => root.clone(),
        },
        PointerEdit::Remove { pointer } => match path(pointer) {
            Some(p) => crate::json::doc::remove(root, &p),
            None => root.clone(),
        },
        PointerEdit::Add { pointer, key, raw } => match (path(pointer), parse(raw)) {
            (Some(p), Ok(v)) => {
                crate::json::doc::insert(root, &p, crate::json::doc::At::End, v, key.as_deref().unwrap_or("key")).0
            }
            _ => root.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use pm_model::{Matcher, PresetKind, RequestHead, ResponseHead, RuleOrigin, Scheme};
    use serde_json::Value;

    use super::*;
    use crate::json::doc::{At, insert, rename};

    const JSON: &str = "application/json";

    fn hdr(name: &str, value: &str) -> Header {
        Header {
            name: name.into(),
            value: value.into(),
        }
    }

    fn source(response_body: &str, request_body: &str, content_type: &str) -> Source {
        let query = vec![KvRow {
            id: 900_000,
            name: "page".into(),
            value: "1".into(),
        }];
        Source {
            store: 0,
            flow: 1,
            target: FlowTarget {
                method: "POST".into(),
                scheme: Scheme::Https,
                host: "api.test".into(),
                port: 443,
                path: "/x".into(),
                query: vec![("page".into(), "1".into())],
            },
            url: "https://api.test/x?page=1".into(),
            request: RequestSource {
                headers: header_rows(&[hdr("Content-Type", content_type)]),
                body: body_source(
                    request_body.as_bytes(),
                    Some(content_type),
                    ContentKind::None,
                    Phase::Request,
                    &query,
                    None,
                ),
                query,
                content_type: Some(content_type.into()),
            },
            response: Some(ResponseSource {
                status: 200,
                headers: header_rows(&[hdr("Content-Type", JSON), hdr("Content-Length", "10")]),
                body: body_source(
                    response_body.as_bytes(),
                    Some(JSON),
                    ContentKind::Json,
                    Phase::Response,
                    &[],
                    None,
                ),
                content_type: Some(JSON.into()),
            }),
        }
    }

    fn key_id(n: &Node, key: &str) -> Id {
        n.children().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().id
    }

    fn edit_response(src: &Source, edit: impl FnOnce(&Arc<Node>) -> Arc<Node>) -> Edits {
        let mut edits = initial_edits(src);
        let response = edits.response.as_mut().unwrap();
        let BodyEdit::Json { doc, .. } = &mut response.body else {
            panic!("not json")
        };
        *doc = edit(doc);
        edits
    }

    fn set(phase: Phase, pointer: &str, raw: &str) -> Action {
        Action::JsonSet {
            phase,
            pointer: pointer.into(),
            value: Value::Null,
            raw: Some(raw.into()),
        }
    }

    #[test]
    fn nothing_edited_is_no_actions() {
        let src = source(r#"{"a":1}"#, "", JSON);
        assert!(
            build_actions(&src, &initial_edits(&src), &Pins::new(), &[])
                .actions
                .is_empty()
        );
    }

    #[test]
    fn edit_a_value_rename_a_key_and_add_one() {
        let src = source(r#"{"id":12345678901234567890,"name":"Ana","role":"user"}"#, "", JSON);
        let edits = edit_response(&src, |d| {
            let d = set_value(d, &[key_id(d, "name")], Arc::new(Node::Str("Bea".into())));
            let d = rename(&d, &[key_id(&d, "role")], "kind");
            insert(&d, &[], At::End, Arc::new(Node::Bool(true)), "admin").0
        });
        assert_eq!(
            build_actions(&src, &edits, &Pins::new(), &[]).actions,
            [
                Action::JsonRemove {
                    phase: Phase::Response,
                    pointer: "/role".into()
                },
                set(Phase::Response, "/name", r#""Bea""#),
                set(Phase::Response, "/kind", r#""user""#),
                set(Phase::Response, "/admin", "true"),
            ]
        );
    }

    #[test]
    fn the_whole_body_toggle_sets_the_body_keeping_key_order_and_numbers() {
        let src = source("{\n  \"b\": 1.50,\n  \"a\": 12345678901234567890\n}", "", JSON);
        let mut edits = edit_response(&src, |d| {
            set_value(d, &[key_id(d, "b")], Arc::new(Node::Num("2.50".into())))
        });
        if let BodyEdit::Json { whole, .. } = &mut edits.response.as_mut().unwrap().body {
            *whole = true;
        }
        assert_eq!(
            build_actions(&src, &edits, &Pins::new(), &[]).actions,
            [Action::SetBody {
                phase: Phase::Response,
                body: "{\n  \"b\": 2.50,\n  \"a\": 12345678901234567890\n}".into(),
                content_type: None
            }]
        );
    }

    #[test]
    fn graphql_variables_and_form_fields() {
        let gql = source("{}", r#"{"query":"query Q($n: Int) { a }","variables":{"n":1}}"#, JSON);
        let mut edits = initial_edits(&gql);
        let BodyEdit::GraphQl { vars, .. } = &mut edits.request.body else {
            panic!("not graphql: {:?}", edits.request.body)
        };
        *vars = set_value(vars, &[key_id(vars, "n")], Arc::new(Node::Num("5".into())));
        assert_eq!(
            build_actions(&gql, &edits, &Pins::new(), &[]).actions,
            [set(Phase::Request, "/variables/n", "5")]
        );

        let form = source("{}", "a=1&b=two+words", "application/x-www-form-urlencoded");
        let mut f = initial_edits(&form);
        let BodyEdit::Form { rows, .. } = &mut f.request.body else {
            panic!("not a form")
        };
        for r in rows.iter_mut().filter(|r| r.name == "b") {
            r.value = "x".into();
        }
        assert_eq!(
            build_actions(&form, &f, &Pins::new(), &[]).actions,
            [Action::FormSet {
                phase: Phase::Request,
                name: "b".into(),
                value: "x".into()
            }]
        );
    }

    #[test]
    fn text_bodies_replace_or_find_and_replace() {
        let src = source("{}", "hello world", "text/plain");
        let mut edits = initial_edits(&src);
        edits.request.body = BodyEdit::Text {
            text: "hello world".into(),
            mode: TextMode::Find,
            pairs: vec![
                FindPair {
                    find: "world".into(),
                    replace: "there".into(),
                },
                FindPair::default(),
            ],
        };
        assert_eq!(
            build_actions(&src, &edits, &Pins::new(), &[]).actions,
            [Action::ReplaceBody {
                phase: Phase::Request,
                pattern: Pattern::exact("world"),
                replacement: "there".into()
            }]
        );
        edits.request.body = BodyEdit::Text {
            text: "bye".into(),
            mode: TextMode::Replace,
            pairs: vec![],
        };
        assert_eq!(
            build_actions(&src, &edits, &Pins::new(), &[]).actions,
            [Action::SetBody {
                phase: Phase::Request,
                body: "bye".into(),
                content_type: None
            }]
        );
    }

    #[test]
    fn decides_how_a_body_is_edited() {
        let q = parse_pairs("query=%7Ba%7D&variables=%7B%22n%22%3A1%7D");
        assert!(matches!(
            body_source(b"", None, ContentKind::None, Phase::Request, &q, None),
            BodySource::GraphQl { via: Via::Query, .. }
        ));
        assert!(matches!(
            body_source(b"", None, ContentKind::None, Phase::Response, &q, None),
            BodySource::None { note: None }
        ));
        assert_eq!(
            body_source(
                &[0xff, 0xfe, 0x00],
                None,
                ContentKind::Binary,
                Phase::Response,
                &[],
                None
            ),
            BodySource::None {
                note: Some("A binary body can't be edited here.".into())
            }
        );
        let BodySource::GraphQl { at, .. } = body_source(
            br#"[{"query":"{ a }","variables":{"x":1}}]"#,
            Some(JSON),
            ContentKind::Json,
            Phase::Request,
            &[],
            None,
        ) else {
            panic!("a batch is GraphQL")
        };
        assert_eq!(at, [Token::Index(0), Token::Key("variables".into())]);
        assert!(matches!(
            body_source(
                b"[1, 2]",
                Some("text/plain"),
                ContentKind::Text,
                Phase::Response,
                &[],
                None
            ),
            BodySource::Json { pretty: false, .. }
        ));
        assert!(matches!(
            body_source(b"{oops", Some(JSON), ContentKind::Json, Phase::Response, &[], None),
            BodySource::Text { note: None, .. }
        ));
        assert!(matches!(
            body_source(
                "\u{feff}{\n}".as_bytes(),
                Some(JSON),
                ContentKind::Json,
                Phase::Response,
                &[],
                None
            ),
            BodySource::Json { pretty: true, .. }
        ));
    }

    fn dry(src: &Source, response_body: &str, truncated: bool) -> RuleTestResult {
        RuleTestResult {
            matched: true,
            mismatch: None,
            response_matched: Some(true),
            request: RequestHead {
                method: "POST".into(),
                url: src.url.clone(),
                version: pm_model::HttpVersion::Http11,
                headers: crate::kv::to_headers(&src.request.headers),
            },
            request_body: Some(String::new()),
            response: Some(ResponseHead {
                status: 200,
                reason: "OK".into(),
                version: pm_model::HttpVersion::Http11,
                headers: vec![hdr("Content-Type", JSON), hdr("X-New", "1")],
            }),
            response_body: Some(response_body.into()),
            notes: vec![],
            request_body_truncated: false,
            response_body_truncated: truncated,
        }
    }

    fn rule(actions: Vec<Action>) -> Rule {
        Rule {
            id: "r".into(),
            name: "r".into(),
            enabled: true,
            order: 1,
            origin: RuleOrigin::Preset {
                preset: PresetKind::Rewrite,
            },
            group: None,
            matcher: Matcher::default(),
            actions,
        }
    }

    #[test]
    fn reopens_a_saved_rule_as_the_same_actions_pins_and_kept_ones() {
        let src = source(r#"{"name":"Ana","n":1,"items":[1]}"#, "", JSON);
        let actions = vec![
            Action::SetHeader {
                phase: Phase::Response,
                name: "X-New".into(),
                value: "1".into(),
            },
            // Equal to the flow's value: kept because it is pinned.
            set(Phase::Response, "/n", "1"),
            set(Phase::Response, "/name", r#""Bea""#),
            set(Phase::Response, "/items/-", "2"),
            set(Phase::Response, "/missing/x", "0"),
            Action::Delay {
                phase: Phase::Response,
                ms: 100,
            },
        ];
        let r = rebuild(
            &src,
            &rule(actions.clone()),
            &dry(&src, r#"{"name":"Bea","n":1,"items":[1,2],"missing":{"x":0}}"#, false),
        );
        let built = build_actions(&src, &r.edits, &r.pins, &r.kept).actions;
        assert_eq!(
            built,
            [
                actions[0].clone(),
                actions[2].clone(),
                actions[1].clone(),
                actions[3].clone(),
                actions[4].clone(),
                actions[5].clone()
            ]
        );
    }

    #[test]
    fn keeps_body_actions_it_cant_rebuild_a_truncated_dry_run() {
        let src = source(r#"{"a":1}"#, "", JSON);
        let actions = vec![set(Phase::Response, "/a", "2")];
        let r = rebuild(&src, &rule(actions.clone()), &dry(&src, r#"{"a":"#, true));
        assert_eq!(r.kept, actions);
    }

    #[test]
    fn a_saved_rule_that_doesnt_match_keeps_its_actions() {
        let src = source(r#"{"a":1}"#, "", JSON);
        let mut d = dry(&src, "", false);
        d.matched = false;
        d.mismatch = Some("host".into());
        let actions = vec![set(Phase::Response, "/a", "2")];
        let loaded = Loaded::saved(src.clone(), rule(actions.clone()), &d);
        assert_eq!(loaded.kept, actions);
        assert_eq!(loaded.initial, initial_edits(&src));
        assert!(loaded.note.unwrap().contains("(host)"));
    }

    #[test]
    fn a_new_rewrite_ignores_the_query() {
        let src = source(r#"{"a":1}"#, "", JSON);
        let loaded = Loaded::new_rewrite(src, rule(vec![]));
        assert_eq!(loaded.choice.mode, Some(MatchMode::Path));
        assert_eq!(loaded.base.matcher, loaded.choice.matcher);
        assert!(loaded.base.matcher.query.is_empty());
    }

    #[test]
    fn edits_by_pointer() {
        let root = parse(r#"{"a":{"b":[1,2]},"x/y":true}"#).unwrap();
        let set = |pointer: &str, raw: &str| PointerEdit::Set {
            pointer: pointer.into(),
            raw: raw.into(),
        };
        assert_eq!(
            edit_by_pointer(&root, &set("/a/b/1", "20")).to_json(0),
            r#"{"a":{"b":[1,20]},"x/y":true}"#
        );
        assert_eq!(
            edit_by_pointer(&root, &set("/x~1y", "false")).to_json(0),
            r#"{"a":{"b":[1,2]},"x/y":false}"#
        );
        assert_eq!(edit_by_pointer(&root, &set("/nope", "1")), root);
        let renamed = edit_by_pointer(
            &root,
            &PointerEdit::Rename {
                pointer: "/a".into(),
                key: "z".into(),
            },
        );
        assert_eq!(renamed.to_json(0), r#"{"z":{"b":[1,2]},"x/y":true}"#);
        let added = edit_by_pointer(
            &root,
            &PointerEdit::Add {
                pointer: "/a/b".into(),
                key: None,
                raw: "3".into(),
            },
        );
        assert_eq!(added.to_json(0), r#"{"a":{"b":[1,2,3]},"x/y":true}"#);
        let removed = edit_by_pointer(&root, &PointerEdit::Remove { pointer: "/a".into() });
        assert_eq!(removed.to_json(0), r#"{"x/y":true}"#);
    }

    #[test]
    fn raw_query_drops_the_fragment() {
        assert_eq!(raw_query("https://a/x?b=1&c#frag"), "b=1&c");
        assert_eq!(raw_query("https://a/x"), "");
    }
}
