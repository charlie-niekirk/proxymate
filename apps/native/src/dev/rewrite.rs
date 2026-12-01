//! The dev remote's Rewrite verbs (G9), as `src/dev/remote.ts` has them;
//! see the list in `dev/mod.rs`. Each answers with the Rewrite window's
//! state: what it shows, the actions a save makes, the preview's verdict
//! and, after a save, the rule saved.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::{App, AsyncApp, Context, Entity, Window};
use pm_model::{Phase, Rule};
use pm_view::rewrite::matcher::MatchMode;
use pm_view::rewrite::session::{PointerEdit, TextMode};
use pm_view::rewrite::view::{self, Panel, Tab};
use pm_widgets::kv_editor::KvEditor;
use serde_json::{Value, json};

use crate::features::rewrite::window::{Content, RewriteEditor, close};
use crate::features::rewrite::{self, RewriteWindow};

const VERBS: [&str; 3] = ["rewrite", "rewriteEdit", "rewriteScreenshot"];

async fn until(limit: Duration, cx: &mut AsyncApp, done: impl Fn(&App) -> bool) {
    let step = Duration::from_millis(25);
    let mut waited = Duration::ZERO;
    while waited < limit && !cx.update(|cx| done(cx)) {
        cx.background_executor().timer(step).await;
        waited += step;
    }
}

fn editor(cx: &App) -> Option<Entity<RewriteEditor>> {
    RewriteWindow::global(cx).and_then(|(_, w)| w.read(cx).editor().cloned())
}

fn loaded_or_failed(cx: &App) -> bool {
    RewriteWindow::global(cx).is_none_or(|(_, w)| !matches!(w.read(cx).content(), Content::Loading))
}

fn phase(value: Option<&Value>) -> Option<Phase> {
    match value?.as_str()? {
        "request" => Some(Phase::Request),
        "response" => Some(Phase::Response),
        _ => None,
    }
}

fn pointer_edit(op: &Value) -> Option<PointerEdit> {
    let s = |k: &str| op.get(k).and_then(Value::as_str).map(str::to_owned);
    if let Some(pointer) = s("set") {
        return Some(PointerEdit::Set {
            pointer,
            raw: s("raw")?,
        });
    }
    if let Some(pointer) = s("rename") {
        return Some(PointerEdit::Rename {
            pointer,
            key: s("key")?,
        });
    }
    if let Some(pointer) = s("remove") {
        return Some(PointerEdit::Remove { pointer });
    }
    let pointer = s("add")?;
    Some(PointerEdit::Add {
        pointer,
        key: s("key"),
        raw: s("raw")?,
    })
}

/// `[{name, value | null}, …]` onto a table: `null` removes the name's
/// rows; with `replace`, the name's rows give way to one new row (headers),
/// else the first row of the name takes the value (query, form).
fn edit_rows(
    table: &Entity<KvEditor>,
    rows: &Value,
    fold: bool,
    replace: bool,
    window: &mut Window,
    cx: &mut Context<RewriteEditor>,
) {
    let same = |a: &str, b: &str| if fold { a.eq_ignore_ascii_case(b) } else { a == b };
    for row in rows.as_array().into_iter().flatten() {
        let Some(name) = row.get("name").and_then(Value::as_str) else {
            continue;
        };
        let value = row.get("value").and_then(Value::as_str);
        table.update(cx, |t, cx| {
            let matching: Vec<(u64, String)> = t
                .rows()
                .iter()
                .filter(|r| same(&r.name, name))
                .map(|r| (r.id, r.name.clone()))
                .collect();
            match value {
                None => matching.iter().for_each(|(id, _)| t.remove(*id, cx)),
                Some(v) if replace || matching.is_empty() => {
                    matching.iter().for_each(|(id, _)| t.remove(*id, cx));
                    t.push(name, v, cx);
                }
                Some(v) => {
                    let (id, n) = &matching[0];
                    t.set(*id, n, v, window, cx);
                }
            }
        });
    }
}

fn apply(e: &mut RewriteEditor, edit: &Value, window: &mut Window, cx: &mut Context<RewriteEditor>) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(side) = phase(edit.get("side")) {
        e.set_side(side, cx);
    }
    let side = e.side();
    if let Some(tab) = edit.get("tab").and_then(Value::as_str).and_then(Tab::from_label) {
        e.set_tab(side, tab, cx);
    }
    if let Some(name) = edit.get("name").and_then(Value::as_str) {
        e.set_name(name, window, cx);
    }
    if let Some(chip) = edit.get("chip").and_then(Value::as_str) {
        let mode = MatchMode::from_id(chip);
        if mode.is_none() && chip != "advanced" {
            problems.push(format!("no chip {chip}"));
        } else {
            e.pick(mode, window, cx);
        }
    }
    if let Some(any) = edit.get("anyMethod").and_then(Value::as_bool)
        && any != e.choice().any_method
    {
        e.toggle_any_method(cx);
    }
    for op in edit.get("json").and_then(Value::as_array).into_iter().flatten() {
        match pointer_edit(op) {
            Some(op) => {
                if !e.edit_tree(side, &op, window, cx) {
                    problems.push(format!("the {} body isn't a tree", pm_view::rules::phase_id(side)));
                }
            }
            None => problems.push(format!("not a pointer edit: {op}")),
        }
    }
    if let Some(rows) = edit.get("headers") {
        let table = e.headers(side).clone();
        edit_rows(&table, rows, true, true, window, cx);
    }
    if let Some(rows) = edit.get("query") {
        let table = e.query().clone();
        edit_rows(&table, rows, false, false, window, cx);
    }
    if let Some(rows) = edit.get("form") {
        match e.body(side).form().cloned() {
            Some(table) => edit_rows(&table, rows, false, false, window, cx),
            None => problems.push("the body isn't a form".into()),
        }
    }
    if let Some(status) = edit.get("status").and_then(Value::as_u64) {
        e.set_status(status as u16, window, cx);
    }
    if let Some(on) = edit.get("whole").and_then(Value::as_bool) {
        e.set_whole(side, on, cx);
    }
    if let Some(mode) = edit.get("textMode").and_then(Value::as_str) {
        e.set_text_mode(
            side,
            if mode == "replace" {
                TextMode::Replace
            } else {
                TextMode::Find
            },
            cx,
        );
    }
    // `"find": [["old", "new"], …]`: the find/replace pairs, in order.
    for (i, pair) in edit
        .get("find")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let (find, replace) = (pair.get(0).and_then(Value::as_str), pair.get(1).and_then(Value::as_str));
        if !e.set_pair(
            side,
            i,
            find.unwrap_or_default(),
            replace.unwrap_or_default(),
            window,
            cx,
        ) {
            problems.push("the body isn't text".into());
            break;
        }
    }
    if let Some(panel) = edit.get("panel").and_then(Value::as_str) {
        e.set_panel(
            if panel == "actions" {
                Panel::Actions
            } else {
                Panel::Preview
            },
            cx,
        );
    }
    problems
}

fn rule_json(rule: &Rule) -> Value {
    serde_json::to_value(rule).unwrap_or(Value::Null)
}

fn state(cx: &App) -> Value {
    let Some((_, window)) = RewriteWindow::global(cx) else {
        return json!({ "open": false });
    };
    let e = match window.read(cx).content() {
        Content::Loading => return json!({ "open": true, "loading": true }),
        Content::Failed(err) => return json!({ "open": true, "error": err }),
        Content::Ready(e) => e.read(cx),
    };
    let built = e.built();
    let preview = e.preview();
    let (status, matched) = view::preview_status(preview, e.side());
    let changed = e.lines().map(|l| view::changed_lines(l));
    let actions: Vec<Value> = e
        .changes()
        .iter()
        .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
        .collect();
    let kept: Vec<Value> = e
        .loaded()
        .kept
        .iter()
        .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
        .collect();
    json!({
        "open": true,
        "flow": e.loaded().source.flow,
        "url": e.loaded().source.url,
        "title": view::title(e.is_saved_rule()),
        "side": pm_view::rules::phase_id(e.side()),
        "tab": e.tab(e.side()).label(),
        "panel": if e.panel() == Panel::Preview { "preview" } else { "actions" },
        "body": e.body(e.side()).kind(),
        "chip": e.choice().mode.map_or("advanced", |m| m.id()),
        "anyMethod": e.choice().any_method,
        "matcher": pm_view::rules::matcher_summary(&e.choice().matcher),
        "actions": actions,
        "kept": kept,
        "problems": built.problems,
        "footer": view::footer(e.changes().len(), e.loaded().kept.len(), &built.problems),
        "note": e.loaded().note,
        "preview": {
            "busy": preview.busy,
            "status": status,
            "matched": matched,
            "notes": preview.result.as_ref().map(|r| r.notes.clone()),
            "changedLines": changed,
            "body": preview.result.as_ref().and_then(|r| view::after(r, e.side()).2.map(str::to_owned)),
        },
        "rule": rule_json(&e.rule(cx)),
        "saveError": e.save_error(),
        "saved": e.saved.as_ref().map(rule_json),
    })
}

/// Waits for the preview to run on the rule as it stands.
async fn settled(cx: &mut AsyncApp) {
    // The debounce, then the dry run.
    cx.background_executor()
        .timer(crate::features::rewrite::window::PREVIEW_AFTER + Duration::from_millis(50))
        .await;
    until(Duration::from_secs(5), cx, |cx| {
        editor(cx).is_none_or(|e| !e.read(cx).preview().busy && e.read(cx).lines_ready())
    })
    .await;
}

pub async fn command(command: &Value, cx: &mut AsyncApp) -> Option<Value> {
    if !VERBS.iter().any(|v| command.get(v).is_some()) {
        return None;
    }
    let mut extra = serde_json::Map::new();
    if let Some(open) = command.get("rewrite") {
        if open.is_null() {
            cx.update(close);
        } else {
            let store = cx.update(|cx| {
                crate::workspace::Workspace::global(cx).map_or(pm_model::LIVE_STORE, |w| w.read(cx).store)
            });
            if let Some(flow) = open.get("flow").and_then(Value::as_u64) {
                cx.update(|cx| rewrite::open(store, flow as u32, None, cx));
            } else if let Some(id) = open.get("rule").and_then(Value::as_str) {
                let rule = cx.update(|cx| {
                    crate::features::rules::book(cx).and_then(|b| b.rules.into_iter().find(|r| r.id == id))
                });
                match rule {
                    Some(rule) => cx.update(|cx| rewrite::edit_visually(rule, cx)),
                    None => return Some(json!({ "error": format!("no rule {id}") })),
                }
            } else {
                return Some(json!({ "error": "rewrite takes {\"flow\": N} or {\"rule\": \"<id>\"}" }));
            }
            until(Duration::from_secs(2), cx, |cx| RewriteWindow::global(cx).is_some()).await;
            cx.background_executor().timer(Duration::from_millis(50)).await;
            until(Duration::from_secs(5), cx, loaded_or_failed).await;
            settled(cx).await;
        }
    }
    if let Some(edit) = command.get("rewriteEdit") {
        let Some((handle, _)) = cx.update(|cx| RewriteWindow::global(cx)) else {
            return Some(json!({"error": "the Rewrite window isn't open"}));
        };
        let Some(view) = cx.update(|cx| editor(cx)) else {
            return Some(json!({"error": "the Rewrite window hasn't loaded a flow"}));
        };
        let edit = edit.clone();
        let problems = handle
            .update(cx, |_, window, cx| view.update(cx, |e, cx| apply(e, &edit, window, cx)))
            .unwrap_or_default();
        if !problems.is_empty() {
            extra.insert("problems".into(), json!(problems));
        }
        settled(cx).await;
        if edit.get("save").and_then(Value::as_bool) == Some(true) {
            let state_before = cx.update(|cx| state(cx));
            let _ = handle.update(cx, |_, _, cx| view.update(cx, |e, cx| e.save(cx)));
            until(Duration::from_secs(3), cx, |cx| {
                RewriteWindow::global(cx).is_none() || view.read(cx).save_error().is_some()
            })
            .await;
            let (saved, error) = cx.update(|cx| {
                let e = view.read(cx);
                (e.saved.as_ref().map(rule_json), e.save_error().map(str::to_owned))
            });
            let mut answer = state_before;
            if let Value::Object(map) = &mut answer {
                map.insert("saved".into(), json!(saved));
                map.insert("saveError".into(), json!(error));
                map.insert(
                    "open".into(),
                    json!(cx.update(|cx| RewriteWindow::global(cx).is_some())),
                );
                map.extend(extra);
            }
            return Some(answer);
        }
    }
    if let Some(path) = command.get("rewriteScreenshot").and_then(Value::as_str) {
        let Some((handle, _)) = cx.update(|cx| RewriteWindow::global(cx)) else {
            return Some(json!({"error": "the Rewrite window isn't open"}));
        };
        let shot = super::screenshot(handle, PathBuf::from(path), false, cx).await;
        extra.insert("screenshot".into(), shot);
    }
    let mut answer = cx.update(|cx| state(cx));
    if let Value::Object(map) = &mut answer {
        map.extend(extra);
    }
    Some(answer)
}
