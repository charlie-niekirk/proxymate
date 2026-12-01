//! The dev remote's workflow verbs (G11; the Tauri remote's M17 ones plus
//! the dialogs'), run after the table's (so `{"selectIds": [3, 5],
//! "label": "red"}` selects first). Each answers with the workflow state:
//! the open dialogs, Compare's tab and rows, Repeat's fields and progress,
//! the flow marked for Compare.
//!
//! - `{"label": "red"}` labels the selection (`null` removes it);
//! - `{"comment": {"flow": 3, "text": "…"}}` sets a comment (`""` removes
//!   it); without `text` it opens the Comment dialog; `{"commentText":
//!   "…"}` types into the open dialog, `{"commentSave": true}` saves it;
//! - `{"compare": [3, 5]}` opens Compare on two flows of the active tab,
//!   `{"compareTab": "response-body"}`, `{"compareVolatile": false}`;
//! - `{"markForCompare": 3}`;
//! - `{"repeat": 3}` opens Repeat on flow 3, `{"repeatStart": {"iterations":
//!   "1000", "concurrency": "16", "delay": "0", "rules": true}}` fills and
//!   starts it, `{"repeatWait": 60}` waits up to that many seconds for it to
//!   finish, `{"repeatStop": true}`, `{"repeatShowFlows": true}`;
//! - `{"code": {"flow": 3, "language": "python"}}` answers with Copy as
//!   Code's text (`code`) and copies it;
//! - `{"deleteSelection": true}` deletes the selection;
//! - `{"addColumn": {"part": "response", "name": "x-cache"}}` fills and
//!   submits the Add header column dialog (`true` only opens it);
//! - `{"closeDialog": true}` closes the workflow dialog that is open;
//! - `{"workflow": true}` answers with the state alone.

use std::time::Duration;

use gpui_kit::{AnyWindowHandle, App, AsyncApp};
use pm_model::{BodyPart, CodeLanguage, FlowLabel, StoreId};
use pm_view::workflow::{CompareTab, RepeatFields, code_language, parse_label};
use serde_json::{Value, json};

use crate::features::inspector::actions::FlowRef;
use crate::features::workflow::{self, add_column, comment, compare, repeat};

const VERBS: [&str; 18] = [
    "label",
    "comment",
    "commentText",
    "commentSave",
    "compare",
    "compareTab",
    "compareVolatile",
    "markForCompare",
    "repeat",
    "repeatStart",
    "repeatWait",
    "repeatStop",
    "repeatShowFlows",
    "code",
    "deleteSelection",
    "addColumn",
    "closeDialog",
    "workflow",
];

async fn until(limit: Duration, cx: &mut AsyncApp, done: impl Fn(&App) -> bool) {
    let step = Duration::from_millis(25);
    let mut waited = Duration::ZERO;
    while waited < limit && !cx.update(|cx| done(cx)) {
        cx.background_executor().timer(step).await;
        waited += step;
    }
}

fn store(cx: &App) -> StoreId {
    crate::features::flow_table::first(cx).map_or(pm_model::LIVE_STORE, |t| t.read(cx).store())
}

fn flow_of(v: &Value, cx: &App) -> Option<FlowRef> {
    Some(FlowRef {
        store: store(cx),
        id: v.as_u64()? as u32,
    })
}

pub async fn command(command: &Value, window: AnyWindowHandle, cx: &mut AsyncApp) -> Option<Value> {
    if !VERBS.iter().any(|v| command.get(v).is_some()) {
        return None;
    }
    let mut extra = serde_json::Map::new();
    let result: Result<(), String> = async {
        if let Some(label) = command.get("label") {
            let label: Option<FlowLabel> = match label {
                Value::Null => None,
                v => Some(v.as_str().and_then(parse_label).ok_or("label: red … purple, or null")?),
            };
            cx.update(|cx| workflow::label_selection(label, cx));
        }
        if let Some(c) = command.get("comment") {
            let flow = c
                .get("flow")
                .and_then(|f| cx.update(|cx| flow_of(f, cx)))
                .ok_or("comment: {flow, text}")?;
            match c.get("text").and_then(Value::as_str) {
                Some(text) => {
                    let (tx, rx) = async_channel::bounded(1);
                    cx.update(|cx| {
                        crate::bridge::mutations::comment_flow(
                            flow.store,
                            flow.id,
                            text.to_owned(),
                            move |answer, _| {
                                let _ = tx.try_send(answer);
                            },
                            cx,
                        )
                    });
                    rx.recv().await.map_err(|e| e.to_string())??;
                }
                None => {
                    cx.update(|cx| comment::open(flow, cx));
                    until(Duration::from_secs(2), cx, |cx| comment::showing(cx).is_some()).await;
                }
            }
        }
        if let Some(text) = command.get("commentText").and_then(Value::as_str) {
            let dialog = cx
                .update(|cx| comment::showing(cx))
                .ok_or("the Comment dialog isn't open")?;
            let text = text.to_owned();
            window
                .update(cx, |_, window, cx| {
                    let input = dialog.read(cx).input.clone();
                    input.update(cx, |s, cx| s.set_value(text, window, cx));
                })
                .map_err(|e| e.to_string())?;
        }
        if command.get("commentSave").and_then(Value::as_bool) == Some(true) {
            let dialog = cx
                .update(|cx| comment::showing(cx))
                .ok_or("the Comment dialog isn't open")?;
            cx.update(|cx| dialog.update(cx, |d, cx| d.save(cx)));
            until(Duration::from_secs(2), cx, |cx| comment::showing(cx).is_none()).await;
        }
        if let Some(id) = command.get("markForCompare") {
            let flow = cx.update(|cx| flow_of(id, cx)).ok_or("markForCompare: a flow id")?;
            cx.update(|cx| cx.set_global(workflow::Marked(Some(flow))));
        }
        if let Some(pair) = command.get("compare") {
            let ids: Vec<u32> = serde_json::from_value(pair.clone()).map_err(|e| format!("compare: {e}"))?;
            let [a, b] = ids[..] else {
                return Err("compare: two flow ids".into());
            };
            let s = cx.update(|cx| store(cx));
            window
                .update(cx, |_, window, cx| {
                    compare::open(FlowRef { store: s, id: a }, FlowRef { store: s, id: b }, window, cx)
                })
                .map_err(|e| e.to_string())?;
        }
        if let Some(tab) = command.get("compareTab").and_then(Value::as_str) {
            let tab = CompareTab::parse(tab)
                .ok_or("compareTab: request-headers, response-headers, request-body, response-body or timing")?;
            let view = cx.update(|cx| compare::showing(cx)).ok_or("Compare isn't open")?;
            cx.update(|cx| view.update(cx, |v, cx| v.set_tab(tab, cx)));
        }
        if let Some(on) = command.get("compareVolatile").and_then(Value::as_bool) {
            let view = cx.update(|cx| compare::showing(cx)).ok_or("Compare isn't open")?;
            cx.update(|cx| view.update(cx, |v, cx| v.set_ignore_volatile(on, cx)));
        }
        if let Some(id) = command.get("repeat") {
            let flow = cx.update(|cx| flow_of(id, cx)).ok_or("repeat: a flow id")?;
            window
                .update(cx, |_, window, cx| repeat::open(flow, window, cx))
                .map_err(|e| e.to_string())?;
        }
        if let Some(start) = command.get("repeatStart") {
            let dialog = cx.update(|cx| repeat::showing(cx)).ok_or("Repeat isn't open")?;
            let defaults = RepeatFields::default();
            let field = |k: &str, d: &str| match start.get(k) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => d.to_owned(),
            };
            let fields = RepeatFields {
                iterations: field("iterations", &defaults.iterations),
                concurrency: field("concurrency", &defaults.concurrency),
                delay: field("delay", &defaults.delay),
                apply_rules: start.get("rules").and_then(Value::as_bool).unwrap_or(true),
            };
            window
                .update(cx, |_, window, cx| {
                    dialog.update(cx, |d, cx| {
                        d.set_fields(fields, window, cx);
                        d.start(cx);
                    })
                })
                .map_err(|e| e.to_string())?;
        }
        if let Some(secs) = command.get("repeatWait").and_then(Value::as_f64) {
            until(Duration::from_secs_f64(secs), cx, |cx| {
                repeat::showing(cx).is_none_or(|d| {
                    let d = d.read(cx);
                    !d.is_live() && (d.progress.is_some() || d.error.is_some())
                })
            })
            .await;
        }
        if command.get("repeatStop").and_then(Value::as_bool) == Some(true) {
            let dialog = cx.update(|cx| repeat::showing(cx)).ok_or("Repeat isn't open")?;
            cx.update(|cx| dialog.update(cx, |d, cx| d.stop(cx)));
        }
        if command.get("repeatShowFlows").and_then(Value::as_bool) == Some(true) {
            let dialog = cx.update(|cx| repeat::showing(cx)).ok_or("Repeat isn't open")?;
            cx.update(|cx| dialog.update(cx, |d, cx| d.show_flows(cx)));
        }
        if let Some(code) = command.get("code") {
            let flow = code
                .get("flow")
                .and_then(|f| cx.update(|cx| flow_of(f, cx)))
                .ok_or("code: {flow, language}")?;
            let language: CodeLanguage = match code.get("language").and_then(Value::as_str) {
                Some("curl") => CodeLanguage::Curl,
                Some(id) => {
                    code_language(id).ok_or("code: fetch, python, httpie, go, swift, kotlin, powershell or curl")?
                }
                None => return Err("code: {flow, language}".into()),
            };
            let engine = cx
                .update(|cx| crate::workspace::Workspace::global(cx).and_then(|w| w.read(cx).engine().cloned()))
                .ok_or("no engine")?;
            let text = engine
                .code_snippet(flow.store, flow.id, language)
                .map_err(|e| e.to_string())?;
            extra.insert("code".into(), json!(text));
            cx.update(|cx| workflow::copy_code(flow, language, cx));
        }
        if command.get("deleteSelection").and_then(Value::as_bool) == Some(true) {
            let (s, selection, _) = cx.update(|cx| workflow::selection(cx)).ok_or("nothing is selected")?;
            cx.update(|cx| cx.dispatch_action(&workflow::DeleteFlows { store: s, selection }));
        }
        if let Some(add) = command.get("addColumn") {
            window
                .update(cx, |_, window, cx| add_column::open(window, cx))
                .map_err(|e| e.to_string())?;
            if let Some(name) = add.get("name").and_then(Value::as_str) {
                let dialog = cx
                    .update(|cx| add_column::showing(cx))
                    .ok_or("the dialog didn't open")?;
                let part = match add.get("part").and_then(Value::as_str) {
                    Some("response") => BodyPart::Response,
                    _ => BodyPart::Request,
                };
                let name = name.to_owned();
                window
                    .update(cx, |_, window, cx| {
                        dialog.update(cx, |d, cx| {
                            d.set_part(part, cx);
                            d.name.update(cx, |s, cx| s.set_value(name, window, cx));
                            d.submit(cx);
                        })
                    })
                    .map_err(|e| e.to_string())?;
            }
        }
        if command.get("closeDialog").and_then(Value::as_bool) == Some(true) {
            cx.update(|cx| {
                comment::close(cx);
                add_column::close(cx);
                compare::close(cx);
                repeat::close(cx);
            });
        }
        Ok(())
    }
    .await;
    if let Err(err) = result {
        return Some(json!({ "error": err }));
    }
    // Let deferred work (a dialog opening, a toast) land.
    cx.background_executor().timer(Duration::from_millis(100)).await;
    Some(cx.update(|cx| {
        let mut answer = state(cx);
        if let Value::Object(map) = &mut answer {
            map.extend(extra);
            map.insert(
                "toast".into(),
                json!(
                    crate::features::clipboard::Toasts::last(cx)
                        .map(|t| json!({"title": t.title, "description": t.description}))
                ),
            );
            map.insert(
                "clipboard".into(),
                json!(cx.read_from_clipboard().and_then(|c| c.text())),
            );
        }
        answer
    }))
}

/// The workflow dialogs' state.
pub fn state(cx: &mut App) -> Value {
    let marked = workflow::marked(cx).map(|m| json!({"store": m.store, "id": m.id}));
    let comment = comment::showing(cx).map(|d| {
        let d = d.read(cx);
        json!({"flow": d.flow.id, "initial": d.initial, "text": d.text(cx), "error": d.error})
    });
    let add_column = add_column::showing(cx).map(|d| {
        let d = d.read(cx);
        json!({"part": format!("{:?}", d.part).to_lowercase(), "name": d.name.read(cx).value().to_string(), "error": d.error})
    });
    let compare = compare::showing(cx).map(|v| {
        let (a, b, tab, volatile) = {
            let r = v.read(cx);
            (r.a, r.b, r.tab, r.ignore_volatile)
        };
        let mut rows = |part| {
            v.update(cx, |v, cx| v.header_rows(part, cx))
                .into_iter()
                .map(|r| json!({"name": r.name, "left": r.left, "right": r.right, "kind": format!("{:?}", r.kind).to_lowercase()}))
                .collect::<Vec<_>>()
        };
        let request = rows(BodyPart::Request);
        let response = rows(BodyPart::Response);
        let body = tab.body_part().map(|part| match v.update(cx, |v, cx| v.body_diff(part, cx)).as_deref() {
            None => json!({"loading": true}),
            Some(pm_view::workflow::BodyDiff::Note(text)) => json!({"note": text}),
            Some(pm_view::workflow::BodyDiff::Lines(lines)) => json!({
                "lines": lines.len(),
                "changed": lines.iter().filter(|l| l.kind != pm_view::lines::LineKind::Same).map(|l| format!("{}{}", l.mark(), l.text)).take(40).collect::<Vec<_>>(),
            }),
        });
        json!({
            "a": a.id, "b": b.id, "tab": tab.id(), "ignoreVolatile": volatile,
            "requestHeaders": request, "responseHeaders": response, "body": body,
        })
    });
    let repeat = repeat::showing(cx).map(|d| {
        let d = d.read(cx);
        let f = d.fields(cx);
        json!({
            "flow": d.flow.id,
            "fields": {"iterations": f.iterations, "concurrency": f.concurrency, "delay": f.delay, "rules": f.apply_rules},
            "live": d.is_live(),
            "progress": d.progress,
            "error": d.error,
        })
    });
    json!({
        "marked": marked,
        "comment": comment,
        "addColumn": add_column,
        "compare": compare,
        "repeat": repeat,
    })
}
