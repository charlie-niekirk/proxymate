//! The dev remote's Scripts verbs (G10); see the list in `dev/mod.rs`. As
//! in the Tauri remote: `{"scripts": true | false | "<id>"}` opens (on a
//! script) or closes the window, `{"scriptTemplate": "decode-base64-json"}`
//! opens a new script from a template, `{"scriptSource": "…"}` replaces the
//! open form's source, `{"saveScript": true}` presses Save (and waits for
//! the engine), `{"testScript": "response" | "request" | true}` presses Test
//! (view scripts: that body). Also `{"scriptName": "…"}`, `{"scriptKind":
//! "mock"}` (an unsaved script), `{"scriptEnabled": false}`, `{"scriptTab":
//! "runs" | "test" | "console"}`, `{"scriptMatcher": [["m.host", "x.com"],
//! ["m.method", "POST"]]}` and `{"scriptParts": ["request"]}` (Where it
//! runs), `{"scriptMenu": "script:<id>" | "templates" | "console[:<seq>]" |
//! "test:<what>", "run": "<label>"}`, `{"scriptsClick": "<element id>"}`,
//! `{"pickScriptView": "script:<id>:0" | null}` (the Body tab's dropdown)
//! and `{"scriptsScreenshot": "/abs/x.png"}`. Each answers with the window's
//! state: the list, what the form shows (its script, unsaved, the error,
//! the tab, the test's answer) and the console.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{App, AsyncApp, ElementId};
use pm_model::BodyPart;
use pm_view::scripts;
use serde_json::{Value, json};

use crate::features::scripts::form::{ScriptForm, Tab};
use crate::features::scripts::{self as feature, ScriptsWindow, Target};

const VERBS: [&str; 15] = [
    "scripts",
    "scriptTemplate",
    "scriptSource",
    "saveScript",
    "testScript",
    "scriptName",
    "scriptKind",
    "scriptEnabled",
    "scriptTab",
    "scriptMatcher",
    "scriptParts",
    "scriptMenu",
    "scriptsClick",
    "pickScriptView",
    "scriptsScreenshot",
];

async fn until(limit: Duration, cx: &mut AsyncApp, done: impl Fn(&App) -> bool) {
    let step = Duration::from_millis(25);
    let mut waited = Duration::ZERO;
    while waited < limit && !cx.update(|cx| done(cx)) {
        cx.background_executor().timer(step).await;
        waited += step;
    }
}

fn form_of(cx: &App) -> Option<gpui_kit::Entity<ScriptForm>> {
    ScriptsWindow::global(cx).and_then(|(_, w)| w.read(cx).form().cloned())
}

/// Runs `f` on the open form in its window.
fn with_form(
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut ScriptForm, &mut gpui_kit::Window, &mut gpui_kit::Context<ScriptForm>),
) -> Result<(), String> {
    cx.update(|cx| {
        let (handle, _) = ScriptsWindow::global(cx).ok_or("the Scripts window isn't open")?;
        let form = form_of(cx).ok_or("no script open")?;
        handle
            .update(cx, |_, window, cx| form.update(cx, |x, cx| f(x, window, cx)))
            .map_err(|e| e.to_string())
    })
}

pub async fn command(command: &Value, cx: &mut AsyncApp) -> Option<Value> {
    if !VERBS.iter().any(|v| command.get(v).is_some()) {
        return None;
    }
    let mut extra = serde_json::Map::new();
    if let Some(v) = command.get("pickScriptView") {
        let value = v.as_str().map(str::to_owned);
        cx.update(|cx| crate::features::body::pick_script_view(value, cx));
        cx.background_executor().timer(Duration::from_millis(150)).await;
        if command.as_object().is_some_and(|o| o.len() == 1) {
            return Some(json!({ "pickScriptView": v }));
        }
    }
    match command.get("scripts") {
        Some(Value::Bool(true)) => cx.update(|cx| feature::open(Target::Keep, cx)),
        Some(Value::Bool(false)) => {
            cx.update(|cx| {
                if let Some((handle, _)) = ScriptsWindow::global(cx) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            });
            cx.background_executor().timer(Duration::from_millis(100)).await;
            return Some(json!({ "closed": true }));
        }
        Some(Value::String(id)) => cx.update(|cx| feature::open(Target::Script(id.clone()), cx)),
        _ => {}
    }
    if let Some(id) = command.get("scriptTemplate").and_then(Value::as_str) {
        let Some(t) = pm_core::Engine::script_template(id) else {
            return Some(json!({ "error": format!("no template {id:?}") }));
        };
        cx.update(|cx| feature::open(Target::Draft(Box::new(feature::from_template(t))), cx));
        until(Duration::from_secs(2), cx, |cx| {
            ScriptsWindow::global(cx).is_some_and(|(_, w)| w.read(cx).is_draft())
        })
        .await;
    }
    until(Duration::from_secs(2), cx, |cx| ScriptsWindow::global(cx).is_some()).await;
    if let Some(name) = command.get("scriptName").and_then(Value::as_str) {
        let name = name.to_owned();
        if let Err(err) = with_form(cx, move |f, window, cx| f.set_name(&name, window, cx)) {
            return Some(json!({ "error": err }));
        }
    }
    if let Some(kind) = command.get("scriptKind").and_then(Value::as_str) {
        let Some(kind) = scripts::kind_from_id(kind) else {
            return Some(json!({"error": "scriptKind takes view, rewrite or mock"}));
        };
        if let Err(err) = with_form(cx, move |f, _, cx| f.set_kind(kind, cx)) {
            return Some(json!({ "error": err }));
        }
    }
    if let Some(on) = command.get("scriptEnabled").and_then(Value::as_bool)
        && let Err(err) = with_form(cx, move |f, _, cx| f.set_enabled(on, cx))
    {
        return Some(json!({ "error": err }));
    }
    if let Some(source) = command.get("scriptSource").and_then(Value::as_str) {
        let source = source.to_owned();
        if let Err(err) = with_form(cx, move |f, window, cx| f.set_source(&source, window, cx)) {
            return Some(json!({ "error": err }));
        }
    }
    if let Some(parts) = command.get("scriptParts").and_then(Value::as_array) {
        let want: Vec<BodyPart> = parts
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|p| match p {
                "request" => Some(BodyPart::Request),
                "response" => Some(BodyPart::Response),
                _ => None,
            })
            .collect();
        let result = with_form(cx, move |f, _, cx| {
            let have = f.script().view.clone().unwrap_or_default().parts;
            for part in [BodyPart::Request, BodyPart::Response] {
                if have.contains(&part) != want.contains(&part) {
                    f.toggle_part(part, cx);
                }
            }
        });
        if let Err(err) = result {
            return Some(json!({ "error": err }));
        }
    }
    if let Some(edits) = command.get("scriptMatcher").and_then(Value::as_array) {
        for e in edits {
            let Some([key, value]) = serde_json::from_value::<[String; 2]>(e.clone()).ok() else {
                return Some(json!({"error": "scriptMatcher takes [[key, value], …]"}));
            };
            let result = with_form(cx, move |f, window, cx| {
                let rule = pm_view::scripts::matcher_rule(&f.script().view.clone().unwrap_or_default().matcher);
                if key == "m.method" || key == "m.response" || pm_view::rules::edit::chosen(&rule, &key).is_some() {
                    f.choose_matcher(&key, &value, window, cx);
                } else {
                    f.type_matcher(&key, &value, window, cx);
                }
            });
            if let Err(err) = result {
                return Some(json!({ "error": err }));
            }
        }
    }
    if let Some(tab) = command.get("scriptTab").and_then(Value::as_str) {
        let Some(tab) = Tab::from_id(tab) else {
            return Some(json!({"error": "scriptTab takes runs, test or console"}));
        };
        if let Err(err) = with_form(cx, move |f, _, cx| f.set_tab(tab, cx)) {
            return Some(json!({ "error": err }));
        }
    }
    if command.get("saveScript").and_then(Value::as_bool) == Some(true) {
        if let Err(err) = with_form(cx, |f, _, cx| f.save(cx)) {
            return Some(json!({ "error": err }));
        }
        until(Duration::from_secs(5), cx, |cx| {
            form_of(cx).is_some_and(|f| !f.read(cx).is_saving())
        })
        .await;
        // The window selects what was saved (its form's event).
        cx.background_executor().timer(Duration::from_millis(150)).await;
    }
    if let Some(t) = command.get("testScript") {
        let part = match t.as_str() {
            Some("request") => Some(BodyPart::Request),
            Some("response") => Some(BodyPart::Response),
            _ => None,
        };
        if let Err(err) = with_form(cx, move |f, _, cx| f.run_test(part, cx)) {
            return Some(json!({ "error": err }));
        }
        until(Duration::from_secs(10), cx, |cx| {
            form_of(cx).is_some_and(|f| !f.read(cx).test.busy)
        })
        .await;
        // The test's views format on the background executor.
        cx.background_executor().timer(Duration::from_millis(300)).await;
    }
    if let Some(name) = command.get("scriptMenu").and_then(Value::as_str) {
        let run = command.get("run").and_then(Value::as_str).map(str::to_owned);
        let answer: Result<Value, String> = cx.update(|cx| {
            let (handle, view) = ScriptsWindow::global(cx).ok_or("the Scripts window isn't open")?;
            let menu = if name.starts_with("console") || name.starts_with("test:") {
                form_of(cx).and_then(|f| f.read(cx).menu_for(name, cx))
            } else {
                view.read(cx).menu_for(name, cx)
            }
            .ok_or_else(|| format!("no menu {name:?} now"))?;
            let json = menu.to_json();
            if let Some(label) = run {
                let ran = handle
                    .update(cx, |_, window, cx| menu.run(&label, window, cx))
                    .map_err(|e| e.to_string())?;
                if !ran {
                    return Err(format!("no entry {label:?}"));
                }
            }
            Ok(json)
        });
        match answer {
            Ok(menu) => extra.insert("menu".into(), menu),
            Err(err) => return Some(json!({ "error": err })),
        };
        cx.background_executor().timer(Duration::from_millis(250)).await;
    }
    if let Some(id) = command.get("scriptsClick").and_then(Value::as_str) {
        let Some(handle) = cx.update(|cx| ScriptsWindow::global(cx).map(|(h, _)| h)) else {
            return Some(json!({"error": "the Scripts window isn't open"}));
        };
        let element = ElementId::Name(id.to_owned().into());
        let clicked = handle.update(cx, |_, window, cx| match window.try_find(element.clone()) {
            Some(_) => {
                window.click(element, cx);
                Ok(())
            }
            None => Err("no element with that id (does it have .test_support()?)"),
        });
        match clicked {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Some(json!({ "error": err })),
            Err(err) => return Some(json!({ "error": err.to_string() })),
        }
        cx.background_executor().timer(Duration::from_millis(200)).await;
    }
    cx.background_executor().timer(Duration::from_millis(120)).await;
    if let Some(path) = command.get("scriptsScreenshot").and_then(Value::as_str) {
        let Some(handle) = cx.update(|cx| ScriptsWindow::global(cx).map(|(h, _)| h)) else {
            return Some(json!({"error": "the Scripts window isn't open"}));
        };
        let shot = super::screenshot(handle, PathBuf::from(path), false, cx).await;
        extra.insert("screenshot".into(), shot);
    }
    let mut answer = cx.update(state);
    if let Value::Object(map) = &mut answer {
        map.extend(extra);
    }
    Some(answer)
}

/// The Scripts window's state and the last toast.
fn state(cx: &mut App) -> Value {
    let list = feature::list(cx);
    let window = ScriptsWindow::global(cx).map(|(_, w)| {
        let w = w.read(cx);
        let form = w.form().map(|f| {
            let f = f.read(cx);
            let test = f.test.result.as_ref().map(|r| {
                json!({
                    "kind": scripts::kind_id(r.kind),
                    "error": r.error,
                    "notes": r.notes,
                    "request": r.request.as_ref().map(scripts::request_lines),
                    "requestBefore": r.request_before.as_ref().map(scripts::request_lines),
                    "requestBody": r.request_body,
                    "response": r.response.as_ref().map(scripts::response_lines),
                    "responseBody": r.response_body.as_ref().map(|b| b.chars().take(400).collect::<String>()),
                    "views": r.views.iter().map(|v| json!({
                        "title": v.title,
                        "kind": scripts::view_kind_label(v.kind),
                        "text": v.text.as_ref().map(|t| t.chars().take(400).collect::<String>()),
                        "truncated": v.truncated,
                    })).collect::<Vec<_>>(),
                    "console": r.console.iter().map(scripts::console_line).collect::<Vec<_>>(),
                    "durationMs": r.duration_ms,
                })
            });
            let views: Vec<Value> = f
                .test_views()
                .iter()
                .map(|v| {
                    let v = v.read(cx);
                    json!({"shows": v.describe(), "text": v.text(cx).map(|t| t.chars().take(400).collect::<String>())})
                })
                .collect();
            let script = f.script();
            json!({
                "id": script.id,
                "name": script.name,
                "kind": scripts::kind_id(script.kind),
                "enabled": script.enabled,
                "view": script.view,
                "sourceLength": script.source.len(),
                "editorText": f.editor().read(cx).value(cx).len(),
                "unsaved": f.is_unsaved(),
                "saving": f.is_saving(),
                "error": f.error(),
                "tab": f.tab().id(),
                "test": test,
                "testError": f.test.error,
                "testViews": views,
                "console": f.console_entries(cx).iter().map(scripts::console_line).collect::<Vec<_>>(),
            })
        });
        json!({
            "selected": w.selected(),
            "draft": w.is_draft(),
            "form": form,
        })
    });
    json!({
        "scripts": list.iter().map(|s| json!({
            "id": s.id,
            "name": s.name,
            "kind": scripts::kind_id(s.kind),
            "enabled": s.enabled,
            "origin": pm_view::rules::origin_label(&s.origin),
        })).collect::<Vec<_>>(),
        "window": window,
        "toast": crate::features::clipboard::Toasts::last(cx).map(|t| json!({"title": t.title, "description": t.description})),
    })
}
