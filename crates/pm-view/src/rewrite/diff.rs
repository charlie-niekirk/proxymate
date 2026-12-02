//! Turns the Rewrite dialog's edits into rule actions that patch only what
//! changed (`lib/rewrite/diff.ts`; `docs/PLAN.md`, "M13: Visual rewrite"):
//! - JSON: a changed scalar is a `JsonSet` of its exact text, a removed
//!   member a `JsonRemove`, an added one a `JsonSet` of its subtree, a
//!   rename both. Arrays take appends (`…/-`); any other insert, removal or
//!   reorder sets the whole array (the tree badges it). A new root type, or
//!   the "Replace whole body" toggle, is a `SetBody`.
//! - Headers (names compared case-insensitively): `SetHeader` or
//!   `RemoveHeader`; repeated ones a `RemoveHeader` and an `AddHeader` each.
//! - Query and form fields: `SetQuery`/`RemoveQuery`, `FormSet`/`FormRemove`.
//! - Status: `SetStatus`.
//!
//! `pins` (from a saved rule being reopened) are paths whose action is kept
//! even when the value equals the flow's: `json:<phase>:<pointer>`,
//! `header:<phase>:<name>`, `query:<name>`, `form:<phase>:<name>`, `status`.
//! Everything here is pure; the tests are `diff.test.ts`'s table.

use std::collections::HashSet;
use std::sync::Arc;

use pm_model::{Action, Phase};

use crate::json::doc::{Id, Member, Node, ROOT_ID, escape_token, new_id};
use crate::kv::{KvRow, is_framing};
use crate::rules::phase_id;

pub type Pins = HashSet<String>;

/// The keys of [`Pins`].
pub mod pin_key {
    use pm_model::Phase;

    use crate::rules::phase_id;

    pub fn json(phase: Phase, pointer: &str) -> String {
        format!("json:{}:{pointer}", phase_id(phase))
    }

    pub fn header(phase: Phase, name: &str) -> String {
        format!("header:{}:{}", phase_id(phase), name.to_lowercase())
    }

    pub fn query(name: &str) -> String {
        format!("query:{name}")
    }

    pub fn form(phase: Phase, name: &str) -> String {
        format!("form:{}:{name}", phase_id(phase))
    }

    pub fn status() -> String {
        "status".into()
    }
}

/// A JSON set of a node's exact text (`raw` wins over `value`, which stays
/// `null`).
pub fn json_set(phase: Phase, pointer: impl Into<String>, node: &Node) -> Action {
    Action::JsonSet {
        phase,
        pointer: pointer.into(),
        value: serde_json::Value::Null,
        raw: Some(node.to_json(0)),
    }
}

fn json_remove(phase: Phase, pointer: impl Into<String>) -> Action {
    Action::JsonRemove {
        phase,
        pointer: pointer.into(),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct JsonDiff {
    pub actions: Vec<Action>,
    /// Ids (of the member or item holding it; [`ROOT_ID`] for the root) of
    /// arrays set as a whole.
    pub replaced: HashSet<Id>,
    /// The root changed type (or value, for a scalar root): only a
    /// whole-body set can say that.
    pub whole_body: bool,
}

/// The actions that turn `original` into `edited` (`edited` derived from
/// `original`, so ids line up). `prefix` is where the documents sit in the
/// body (`/variables` for GraphQL variables).
pub fn diff_json(original: &Arc<Node>, edited: &Arc<Node>, phase: Phase, pins: &Pins, prefix: &str) -> JsonDiff {
    let json_prefix = format!("json:{}:", phase_id(phase));
    let pinned: Vec<&str> = pins
        .iter()
        .filter_map(|p| p.strip_prefix(json_prefix.as_str()))
        .collect();
    let mut walk = Walk {
        phase,
        pins,
        pinned,
        prefix,
        out: JsonDiff::default(),
    };
    walk.walk(original, edited, prefix, ROOT_ID);
    walk.out
}

struct Walk<'a> {
    phase: Phase,
    pins: &'a Pins,
    /// The pinned pointers of this phase.
    pinned: Vec<&'a str>,
    prefix: &'a str,
    out: JsonDiff,
}

impl Walk<'_> {
    fn set(&mut self, pointer: &str, node: &Node) {
        self.out.actions.push(json_set(self.phase, pointer, node));
    }

    /// A new member: one set, unless saved sets reach inside it (a reopened
    /// rule's `/a/b` that created `a`): then it is set down to those paths,
    /// so the rule still only adds them.
    fn added(&mut self, pointer: &str, node: &Node) {
        let inside = format!("{pointer}/");
        match node {
            Node::Obj(entries)
                if !entries.is_empty()
                    && !self.pins.contains(&pin_key::json(self.phase, pointer))
                    && self.pinned.iter().any(|p| p.starts_with(&inside)) =>
            {
                for e in entries {
                    let key = e.key.as_deref().unwrap_or_default();
                    self.added(&format!("{pointer}/{}", escape_token(key)), &e.v);
                }
            }
            _ => self.set(pointer, node),
        }
    }

    /// A changed value: set it, or (at the root) only a whole body can.
    fn changed(&mut self, pointer: &str, node: &Node) {
        if pointer.is_empty() {
            self.out.whole_body = true;
        } else {
            self.set(pointer, node);
        }
    }

    fn walk(&mut self, before: &Node, after: &Node, pointer: &str, holder: Id) {
        if pointer != self.prefix && self.pins.contains(&pin_key::json(self.phase, pointer)) {
            return self.set(pointer, after);
        }
        if before.t() != after.t() {
            return self.changed(pointer, after);
        }
        match (before, after) {
            (Node::Str(a), Node::Str(b)) | (Node::Num(a), Node::Num(b)) if a != b => self.changed(pointer, after),
            (Node::Bool(a), Node::Bool(b)) if a != b => self.changed(pointer, after),
            (Node::Obj(old), Node::Obj(now)) => self.object(old, now, pointer),
            (Node::Arr(old), Node::Arr(now)) => self.array(old, now, pointer, holder),
            _ => {}
        }
    }

    fn object(&mut self, old: &[Member], now: &[Member], pointer: &str) {
        let at = |m: &Member| format!("{pointer}/{}", escape_token(m.key.as_deref().unwrap_or_default()));
        let was: HashSet<Id> = old.iter().map(|m| m.id).collect();
        let mut removes = Vec::new();
        let mut sets: Vec<(String, &Member)> = Vec::new();
        let mut inner: Vec<(&Member, &Member)> = Vec::new();
        for e in old {
            match now.iter().find(|m| m.id == e.id) {
                None => removes.push(json_remove(self.phase, at(e))),
                Some(next) if next.key != e.key => {
                    removes.push(json_remove(self.phase, at(e)));
                    sets.push((at(next), next));
                }
                Some(next) => inner.push((e, next)),
            }
        }
        for e in now {
            if !was.contains(&e.id) {
                sets.push((at(e), e));
            }
        }
        // Removals first, so a rename onto a removed key (or a swap) lands.
        self.out.actions.extend(removes);
        for (e, next) in inner {
            self.walk(&e.v, &next.v, &at(e), e.id);
        }
        for (p, m) in sets {
            self.added(&p, &m.v);
        }
    }

    fn array(&mut self, old: &[Member], now: &[Member], pointer: &str, holder: Id) {
        let old_ids: HashSet<Id> = old.iter().map(|m| m.id).collect();
        let appends_only = now.len() >= old.len()
            && old.iter().zip(now).all(|(a, b)| a.id == b.id)
            && now[old.len()..].iter().all(|m| !old_ids.contains(&m.id));
        if !appends_only {
            if pointer.is_empty() {
                self.out.whole_body = true;
            } else {
                self.set(pointer, &Node::Arr(now.to_vec()));
                self.out.replaced.insert(holder);
            }
            return;
        }
        for (i, (a, b)) in old.iter().zip(now).enumerate() {
            self.walk(&a.v, &b.v, &format!("{pointer}/{i}"), a.id);
        }
        for item in &now[old.len()..] {
            self.set(&format!("{pointer}/-"), &item.v);
        }
    }
}

/// Rows grouped by name (`fold` lower-cases), in order of first appearance;
/// nameless rows are left out.
fn groups(rows: &[KvRow], fold: bool) -> Vec<(String, Vec<&KvRow>)> {
    let mut out: Vec<(String, Vec<&KvRow>)> = Vec::new();
    for r in rows {
        if r.name.trim().is_empty() {
            continue;
        }
        let k = if fold { r.name.to_lowercase() } else { r.name.clone() };
        match out.iter_mut().find(|(name, _)| *name == k) {
            Some((_, group)) => group.push(r),
            None => out.push((k, vec![r])),
        }
    }
    out
}

fn group<'a, 'b>(groups: &'a [(String, Vec<&'b KvRow>)], k: &str) -> Option<&'a [&'b KvRow]> {
    groups
        .iter()
        .find(|(name, _)| name == k)
        .map(|(_, rows)| rows.as_slice())
}

fn same_values(a: Option<&[&KvRow]>, b: &[&KvRow]) -> bool {
    a.is_some_and(|a| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.value == y.value))
}

pub fn diff_headers(original: &[KvRow], edited: &[KvRow], phase: Phase, pins: &Pins) -> Vec<Action> {
    let before = groups(original, true);
    let after = groups(edited, true);
    let mut out = Vec::new();
    for (k, rows) in &before {
        if group(&after, k).is_none() && !is_framing(k) {
            out.push(Action::RemoveHeader {
                phase,
                name: rows[0].name.clone(),
            });
        }
    }
    for (k, rows) in &after {
        if is_framing(k) {
            continue;
        }
        if same_values(group(&before, k), rows) && !pins.contains(&pin_key::header(phase, k)) {
            continue;
        }
        let name = rows[0].name.trim().to_owned();
        if let [row] = rows.as_slice() {
            out.push(Action::SetHeader {
                phase,
                name,
                value: row.value.clone(),
            });
        } else {
            out.push(Action::RemoveHeader {
                phase,
                name: name.clone(),
            });
            out.extend(rows.iter().map(|r| Action::AddHeader {
                phase,
                name: name.clone(),
                value: r.value.clone(),
            }));
        }
    }
    out
}

/// Actions for query parameters or form fields, and what couldn't be done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldsDiff {
    pub actions: Vec<Action>,
    pub problems: Vec<String>,
}

/// Query parameters or form fields. A repeated name can be removed but not
/// edited (the editor makes its rows read-only); `problems` says if one was.
fn diff_fields(
    original: &[KvRow],
    edited: &[KvRow],
    set: impl Fn(&str, &str) -> Action,
    remove: impl Fn(&str) -> Action,
    pin: impl Fn(&str) -> String,
    pins: &Pins,
) -> FieldsDiff {
    let before = groups(original, false);
    let after = groups(edited, false);
    let mut out = FieldsDiff::default();
    for (k, _) in &before {
        if group(&after, k).is_none() {
            out.actions.push(remove(k));
        }
    }
    for (k, rows) in &after {
        if same_values(group(&before, k), rows) && !pins.contains(&pin(k)) {
            continue;
        }
        if rows.len() > 1 {
            out.problems
                .push(format!("{k} is repeated: it can be removed, not edited"));
            continue;
        }
        out.actions.push(set(k, &rows[0].value));
    }
    out
}

pub fn diff_query(original: &[KvRow], edited: &[KvRow], pins: &Pins) -> FieldsDiff {
    diff_fields(
        original,
        edited,
        |name, value| Action::SetQuery {
            name: name.to_owned(),
            value: value.to_owned(),
        },
        |name| Action::RemoveQuery { name: name.to_owned() },
        pin_key::query,
        pins,
    )
}

pub fn diff_form(original: &[KvRow], edited: &[KvRow], phase: Phase, pins: &Pins) -> FieldsDiff {
    diff_fields(
        original,
        edited,
        |name, value| Action::FormSet {
            phase,
            name: name.to_owned(),
            value: value.to_owned(),
        },
        |name| Action::FormRemove {
            phase,
            name: name.to_owned(),
        },
        |name| pin_key::form(phase, name),
        pins,
    )
}

pub fn diff_status(original: u16, edited: u16, pins: &Pins) -> Vec<Action> {
    if original != edited || pins.contains(&pin_key::status()) {
        vec![Action::SetStatus { status: edited }]
    } else {
        Vec::new()
    }
}

/// `decodeURIComponent` after `+` → space; the text as it was if that fails
/// (a stray `%`, or bytes that aren't UTF-8), like the engine.
fn decode_component(s: &str) -> String {
    let spaced = s.replace('+', " ");
    let bytes = spaced.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(b) => {
                    out.push(b);
                    i += 3;
                }
                None => return s.to_owned(),
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// `encodeURIComponent`: everything but `A–Z a–z 0–9 - _ . ! ~ * ' ( )`.
fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `a=1&b=x%20y` as rows with fresh ids (decoded like the engine: `+` is a
/// space).
pub fn parse_pairs(text: &str) -> Vec<KvRow> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) => KvRow {
                id: new_id(),
                name: decode_component(name),
                value: decode_component(value),
            },
            None => KvRow {
                id: new_id(),
                name: decode_component(pair),
                value: String::new(),
            },
        })
        .collect()
}

/// Rows back to `a=1&b=x%20y` (for a whole-body form).
pub fn format_pairs(rows: &[KvRow]) -> String {
    rows.iter()
        .filter(|r| !r.name.is_empty())
        .map(|r| format!("{}={}", encode_component(&r.name), encode_component(&r.value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The key an action is pinned by, if it is one the dialog shows.
pub fn action_pin(a: &Action) -> Option<String> {
    match a {
        Action::JsonSet { phase, pointer, .. } => Some(pin_key::json(*phase, pointer)),
        Action::SetHeader { phase, name, .. } | Action::AddHeader { phase, name, .. } => {
            Some(pin_key::header(*phase, name))
        }
        Action::SetQuery { name, .. } => Some(pin_key::query(name)),
        Action::FormSet { phase, name, .. } => Some(pin_key::form(*phase, name)),
        Action::SetStatus { .. } => Some(pin_key::status()),
        _ => None,
    }
}

/// Actions the dialog can show as edits; a saved rule's others are kept as
/// they are.
pub fn is_visual(a: &Action) -> bool {
    matches!(
        a,
        Action::SetHeader { .. }
            | Action::AddHeader { .. }
            | Action::RemoveHeader { .. }
            | Action::SetQuery { .. }
            | Action::RemoveQuery { .. }
            | Action::SetBody { .. }
            | Action::JsonSet { .. }
            | Action::JsonRemove { .. }
            | Action::FormSet { .. }
            | Action::FormRemove { .. }
            | Action::SetStatus { .. }
    )
}

/// What identifies an action's target, to tell whether rebuilt edits cover
/// it.
pub fn action_target(a: &Action) -> Option<String> {
    match a {
        Action::JsonSet { phase, pointer, .. } | Action::JsonRemove { phase, pointer } => {
            Some(pin_key::json(*phase, pointer))
        }
        Action::SetHeader { phase, name, .. }
        | Action::AddHeader { phase, name, .. }
        | Action::RemoveHeader { phase, name } => Some(pin_key::header(*phase, name)),
        Action::SetQuery { name, .. } | Action::RemoveQuery { name } => Some(pin_key::query(name)),
        Action::FormSet { phase, name, .. } | Action::FormRemove { phase, name } => Some(pin_key::form(*phase, name)),
        Action::SetStatus { .. } => Some(pin_key::status()),
        Action::SetBody { phase, .. } => Some(format!("body:{}", phase_id(*phase))),
        _ => None,
    }
}

/// The phase an action acts in (`SetStatus` is the response's; query
/// edits are the request's).
pub fn action_phase(a: &Action) -> Option<Phase> {
    match a {
        Action::SetHeader { phase, .. }
        | Action::RemoveHeader { phase, .. }
        | Action::ReplaceHeaderValue { phase, .. }
        | Action::ReplaceBody { phase, .. }
        | Action::SetBody { phase, .. }
        | Action::JsonSet { phase, .. }
        | Action::JsonRemove { phase, .. }
        | Action::FormSet { phase, .. }
        | Action::FormRemove { phase, .. }
        | Action::AddHeader { phase, .. }
        | Action::Delay { phase, .. } => Some(*phase),
        Action::SetStatus { .. } => Some(Phase::Response),
        Action::SetQuery { .. } | Action::RemoveQuery { .. } => Some(Phase::Request),
        _ => None,
    }
}

/// Visual actions of a saved rule that rebuilt edits don't account for (a
/// pointer missing on this flow, say): they are kept as they are. One
/// under a JSON value the rebuilt edits set as a whole is covered by it.
pub fn uncovered(saved: &[Action], rebuilt: &[Action]) -> Vec<Action> {
    let targets: HashSet<Option<String>> = rebuilt.iter().map(action_target).collect();
    let wholes: Vec<(Phase, &str)> = rebuilt
        .iter()
        .filter_map(|a| match a {
            Action::JsonSet { phase, pointer, .. } => Some((*phase, pointer.as_str())),
            _ => None,
        })
        .collect();
    saved
        .iter()
        .filter(|a| {
            if !is_visual(a) || targets.contains(&action_target(a)) {
                return false;
            }
            match a {
                Action::JsonSet { phase, pointer, .. } | Action::JsonRemove { phase, pointer } => !wholes
                    .iter()
                    .any(|(p, w)| p == phase && (w.is_empty() || pointer.starts_with(&format!("{w}/")))),
                _ => true,
            }
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::json::doc::{At, align, insert, node_at, parse, remove, rename, set_value};

    /// The id path to a list of keys and indices.
    fn at(root: &Arc<Node>, steps: &[&str]) -> Vec<Id> {
        let mut path = Vec::new();
        let mut node = root.clone();
        for s in steps {
            let child = match &*node {
                Node::Obj(m) => m.iter().find(|e| e.key.as_deref() == Some(*s)),
                Node::Arr(m) => m.get(s.parse::<usize>().unwrap()),
                _ => None,
            }
            .unwrap_or_else(|| panic!("no {s}"))
            .clone();
            path.push(child.id);
            node = child.v;
        }
        path
    }

    fn num(raw: &str) -> Arc<Node> {
        Arc::new(Node::Num(raw.into()))
    }

    fn set(phase: Phase, pointer: &str, raw: &str) -> Action {
        Action::JsonSet {
            phase,
            pointer: pointer.into(),
            value: Value::Null,
            raw: Some(raw.into()),
        }
    }

    fn rm(phase: Phase, pointer: &str) -> Action {
        json_remove(phase, pointer)
    }

    fn none() -> Pins {
        Pins::new()
    }

    use Phase::{Request, Response};

    fn original() -> Arc<Node> {
        parse(r#"{"user":{"name":"Ana","id":12345678901234567890},"items":[1,2],"flag":true}"#).unwrap()
    }

    #[test]
    fn sets_only_a_changed_scalar_with_its_exact_text() {
        let o = original();
        let edited = set_value(&o, &at(&o, &["user", "id"]), num("12345678901234567891"));
        assert_eq!(
            diff_json(&o, &edited, Response, &none(), "").actions,
            [set(Response, "/user/id", "12345678901234567891")]
        );
    }

    #[test]
    fn compares_numbers_by_their_text() {
        let o = original();
        let edited = set_value(&o, &at(&o, &["items", "0"]), num("1.0"));
        assert_eq!(
            diff_json(&o, &edited, Response, &none(), "").actions,
            [set(Response, "/items/0", "1.0")]
        );
        assert!(diff_json(&o, &o, Response, &none(), "").actions.is_empty());
    }

    #[test]
    fn removes_adds_and_renames_members_removals_first() {
        let o = original();
        let mut edited = remove(&o, &at(&o, &["flag"]));
        edited = rename(&edited, &at(&edited, &["user", "name"]), "first");
        edited = insert(
            &edited,
            &at(&edited, &["user"]),
            At::End,
            Arc::new(Node::Obj(vec![])),
            "extra",
        )
        .0;
        assert_eq!(
            diff_json(&o, &edited, Request, &none(), "").actions,
            [
                rm(Request, "/flag"),
                rm(Request, "/user/name"),
                set(Request, "/user/first", r#""Ana""#),
                set(Request, "/user/extra", "{}"),
            ]
        );
    }

    #[test]
    fn a_swap_of_two_keys_survives() {
        let d = parse(r#"{"a":1,"b":2}"#).unwrap();
        let b_id = d.children()[1].id;
        let mut edited = rename(&d, &at(&d, &["a"]), "b");
        edited = rename(&edited, &[b_id], "a");
        let pointers: Vec<String> = diff_json(&d, &edited, Response, &none(), "")
            .actions
            .iter()
            .map(|a| match a {
                Action::JsonSet { pointer, .. } => format!("JsonSet {pointer}"),
                Action::JsonRemove { pointer, .. } => format!("JsonRemove {pointer}"),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(pointers, ["JsonRemove /a", "JsonRemove /b", "JsonSet /b", "JsonSet /a"]);
    }

    #[test]
    fn appends_to_arrays_and_sets_other_array_changes_whole_with_a_badge() {
        let o = original();
        let items = at(&o, &["items"]);
        let appended = insert(&o, &items, At::End, num("3"), "").0;
        let d = diff_json(&o, &appended, Response, &none(), "");
        assert_eq!(d.actions, [set(Response, "/items/-", "3")]);
        assert!(d.replaced.is_empty());

        let inserted = insert(&o, &items, At::Start, num("0"), "").0;
        let whole = diff_json(&o, &inserted, Response, &none(), "");
        assert_eq!(whole.actions, [set(Response, "/items", "[0,1,2]")]);
        assert_eq!(whole.replaced, HashSet::from([items[0]]));

        let shorter = remove(&o, &at(&o, &["items", "1"]));
        assert_eq!(
            diff_json(&o, &shorter, Response, &none(), "").actions[0],
            set(Response, "/items", "[1]")
        );
    }

    #[test]
    fn edits_inside_array_items_keep_their_index() {
        let d = parse(r#"[{"a":1},{"a":2}]"#).unwrap();
        let edited = set_value(&d, &at(&d, &["1", "a"]), num("5"));
        assert_eq!(
            diff_json(&d, &edited, Response, &none(), "").actions,
            [set(Response, "/1/a", "5")]
        );
    }

    #[test]
    fn a_new_root_type_is_a_whole_body_change() {
        assert!(diff_json(&original(), &parse("[]").unwrap(), Response, &none(), "").whole_body);
        assert!(
            diff_json(
                &parse(r#""a""#).unwrap(),
                &parse(r#""b""#).unwrap(),
                Response,
                &none(),
                ""
            )
            .whole_body
        );
    }

    #[test]
    fn escapes_pointer_tokens() {
        let d = parse(r#"{"a/b":{"c~d":1}}"#).unwrap();
        let edited = set_value(&d, &at(&d, &["a/b", "c~d"]), num("2"));
        assert_eq!(
            diff_json(&d, &edited, Response, &none(), "").actions,
            [set(Response, "/a~1b/c~0d", "2")]
        );
    }

    #[test]
    fn works_under_a_prefix_graphql_variables() {
        let vars = parse(r#"{"first":3}"#).unwrap();
        let edited = set_value(&vars, &at(&vars, &["first"]), num("10"));
        assert_eq!(
            diff_json(&vars, &edited, Request, &none(), "/variables").actions,
            [set(Request, "/variables/first", "10")]
        );
        assert_eq!(
            diff_json(&parse("null").unwrap(), &vars, Request, &none(), "/variables").actions,
            [set(Request, "/variables", r#"{"first":3}"#)]
        );
    }

    #[test]
    fn pins_keep_a_saved_set_whose_value_equals_the_flows() {
        let o = original();
        let pins = Pins::from([pin_key::json(Response, "/user/name")]);
        assert_eq!(
            diff_json(&o, &o, Response, &pins, "").actions,
            [set(Response, "/user/name", r#""Ana""#)]
        );
    }

    #[test]
    fn reconstructs_a_saved_rule_from_its_dry_run() {
        // The rule set /user/name, appended to /items and removed /flag.
        let o = original();
        let result = align(
            &o,
            &parse(r#"{"user":{"name":"Bea","id":12345678901234567890},"items":[1,2,9]}"#).unwrap(),
        );
        let pins = Pins::from([
            pin_key::json(Response, "/user/name"),
            pin_key::json(Response, "/items/-"),
        ]);
        assert_eq!(
            diff_json(&o, &result, Response, &pins, "").actions,
            [
                rm(Response, "/flag"),
                set(Response, "/user/name", r#""Bea""#),
                set(Response, "/items/-", "9"),
            ]
        );
        let name = node_at(&result, &at(&result, &["user", "name"])).unwrap();
        assert_eq!(**name, Node::Str("Bea".into()));
    }

    #[test]
    fn a_new_member_is_set_down_to_saved_paths_inside_it() {
        // A reopened rule's `/a/b` created `a`: it still only adds `/a/b`.
        let d = parse(r#"{"x":1}"#).unwrap();
        let result = align(&d, &parse(r#"{"x":1,"a":{"b":2}}"#).unwrap());
        let pins = Pins::from([pin_key::json(Response, "/a/b")]);
        assert_eq!(
            diff_json(&d, &result, Response, &pins, "").actions,
            [set(Response, "/a/b", "2")]
        );
    }

    fn rows(pairs: &[(&str, &str)]) -> Vec<KvRow> {
        pairs.iter().map(|(n, v)| KvRow::new(*n, *v)).collect()
    }

    fn header(name: &str, value: &str, kind: &str, phase: Phase) -> Action {
        match kind {
            "set" => Action::SetHeader {
                phase,
                name: name.into(),
                value: value.into(),
            },
            "add" => Action::AddHeader {
                phase,
                name: name.into(),
                value: value.into(),
            },
            _ => Action::RemoveHeader {
                phase,
                name: name.into(),
            },
        }
    }

    fn headers_original() -> Vec<KvRow> {
        rows(&[
            ("Accept", "*/*"),
            ("X-Tag", "a"),
            ("X-Tag", "b"),
            ("Content-Length", "10"),
        ])
    }

    #[test]
    fn headers_compare_names_case_insensitively() {
        let edited = rows(&[("accept", "*/*"), ("x-tag", "a"), ("x-tag", "b")]);
        assert!(diff_headers(&headers_original(), &edited, Request, &none()).is_empty());
    }

    #[test]
    fn headers_set_remove_and_re_add_repeated_ones() {
        let edited = rows(&[
            ("Accept", "application/json"),
            ("X-Tag", "a"),
            ("X-Tag", "c"),
            ("X-New", "1"),
        ]);
        assert_eq!(
            diff_headers(&headers_original(), &edited, Request, &none()),
            [
                header("Accept", "application/json", "set", Request),
                header("X-Tag", "", "remove", Request),
                header("X-Tag", "a", "add", Request),
                header("X-Tag", "c", "add", Request),
                header("X-New", "1", "set", Request),
            ]
        );
        assert_eq!(
            diff_headers(&headers_original(), &rows(&[("Accept", "*/*")]), Response, &none()),
            [header("X-Tag", "", "remove", Response)]
        );
    }

    #[test]
    fn headers_leave_the_framing_ones_to_the_proxy() {
        let o = headers_original();
        let mut edited = o[..3].to_vec();
        edited.extend(rows(&[("Content-Length", "99")]));
        assert!(diff_headers(&o, &edited, Request, &none()).is_empty());
    }

    #[test]
    fn headers_keep_a_pinned_one() {
        let o = headers_original();
        let pins = Pins::from([pin_key::header(Request, "ACCEPT")]);
        assert_eq!(
            diff_headers(&o, &o, Request, &pins),
            [header("Accept", "*/*", "set", Request)]
        );
    }

    #[test]
    fn parses_pairs_like_the_engine() {
        let pairs: Vec<(String, String)> = parse_pairs("a=1&b=x+y%21&c&&d=")
            .into_iter()
            .map(|r| (r.name, r.value))
            .collect();
        assert_eq!(
            pairs,
            [
                ("a".into(), "1".into()),
                ("b".into(), "x y!".into()),
                ("c".into(), String::new()),
                ("d".into(), String::new())
            ]
        );
        // A stray `%` keeps the text as it was.
        assert_eq!(parse_pairs("q=100%")[0].value, "100%");
        assert_eq!(parse_pairs("q=%E2%9C%93")[0].value, "✓");
    }

    #[test]
    fn formats_pairs_like_encode_uri_component() {
        assert_eq!(
            format_pairs(&rows(&[("a b", "x&y=✓"), ("", "z"), ("k", "(ok)")])),
            "a%20b=x%26y%3D%E2%9C%93&k=(ok)"
        );
    }

    #[test]
    fn sets_and_removes_fields_a_repeated_one_can_only_be_removed() {
        let o = parse_pairs("q=a&page=1&tag=x&tag=y");
        let mut edited: Vec<KvRow> = o
            .iter()
            .filter(|r| r.name != "page")
            .map(|r| {
                if r.name == "q" {
                    KvRow {
                        value: "b".into(),
                        ..r.clone()
                    }
                } else {
                    r.clone()
                }
            })
            .collect();
        edited.push(KvRow::new("new", "1"));
        assert_eq!(
            diff_query(&o, &edited, &none()),
            FieldsDiff {
                actions: vec![
                    Action::RemoveQuery { name: "page".into() },
                    Action::SetQuery {
                        name: "q".into(),
                        value: "b".into()
                    },
                    Action::SetQuery {
                        name: "new".into(),
                        value: "1".into()
                    },
                ],
                problems: vec![],
            }
        );
        let tagless: Vec<KvRow> = o.iter().filter(|r| r.name != "tag").cloned().collect();
        assert_eq!(
            diff_form(&o, &tagless, Request, &none()).actions,
            [Action::FormRemove {
                phase: Request,
                name: "tag".into()
            }]
        );
        let retagged: Vec<KvRow> = o
            .iter()
            .map(|r| {
                if r.name == "tag" {
                    KvRow {
                        value: "z".into(),
                        ..r.clone()
                    }
                } else {
                    r.clone()
                }
            })
            .collect();
        assert_eq!(
            diff_form(&o, &retagged, Request, &none()).problems,
            ["tag is repeated: it can be removed, not edited"]
        );
    }

    #[test]
    fn status() {
        assert!(diff_status(200, 200, &none()).is_empty());
        assert_eq!(diff_status(200, 404, &none()), [Action::SetStatus { status: 404 }]);
        assert_eq!(
            diff_status(200, 200, &Pins::from([pin_key::status()])),
            [Action::SetStatus { status: 200 }]
        );
    }

    #[test]
    fn uncovered_keeps_saved_actions_the_rebuilt_edits_dont_account_for() {
        let saved = vec![
            set(Response, "/missing/x", "1"),
            rm(Response, "/items/1"),
            header("X-A", "1", "set", Response),
            Action::Delay {
                phase: Response,
                ms: 10,
            },
        ];
        let rebuilt = vec![set(Response, "/items", "[1]"), header("x-a", "1", "set", Response)];
        assert_eq!(uncovered(&saved, &rebuilt), [saved[0].clone()]);
    }
}
