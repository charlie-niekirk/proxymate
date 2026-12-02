//! The Rewrite window (G9) driven like a user would: edits on both sides
//! become the actions a save makes, Escape stays in the JSON tree's inline
//! edit, the flow menu and the Rules window offer it, and, against a real
//! (in-memory) engine and a pm-testkit upstream, a captured JSON flow is
//! edited, saved and sent again with only the changed paths patched.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use pm_core::{Engine, EngineConfig};
use pm_model::{Action, BodyPart, Phase, ProxyStatus, RequestSpec, Scheme};
use pm_view::json::editor::Key;
use pm_view::rewrite::matcher::MatchMode;
use pm_view::rewrite::session::{PointerEdit, TextMode};
use pm_view::rewrite::view::{Panel, Tab};
use pm_view::sample;
use proxymate_native::features::flow_menu::RowContext;
use proxymate_native::features::rewrite::{self, RewriteEditor, RewriteWindow};
use proxymate_native::workspace::Workspace;

fn init(cx: &mut TestAppContext, engine: Option<Arc<Engine>>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        proxymate_native::prefs::init(None, cx);
        proxymate_native::features::register(cx);
        let ws = cx.new(|cx| Workspace::new(engine, ProxyStatus::default(), cx));
        Workspace::set_global(ws, cx);
    });
}

/// The window, registered as the open one, showing `loaded`.
fn open(
    cx: &mut TestAppContext,
    loaded: pm_view::rewrite::session::Loaded,
) -> (Entity<RewriteEditor>, &mut VisualTestContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RewriteWindow::new(cx));
    let v = view.clone();
    cx.update(|window, cx| {
        RewriteWindow::register(window.window_handle(), &v, cx);
        v.update(cx, |w, cx| w.set_loaded(loaded, window, cx));
    });
    cx.run_until_parked();
    let editor = cx.update(|_, cx| view.read(cx).editor().cloned()).expect("loaded");
    (editor, cx)
}

fn changes(editor: &Entity<RewriteEditor>, cx: &mut VisualTestContext) -> Vec<Action> {
    cx.update(|_, cx| editor.read(cx).changes().to_vec())
}

#[gpui_kit::test]
fn edits_on_both_sides_become_patches(cx: &mut TestAppContext) {
    init(cx, None);
    let (editor, cx) = open(cx, sample::rewrite());
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).side()),
        Phase::Response,
        "a response body opens first"
    );
    assert!(changes(&editor, cx).is_empty());

    // The response: a JSON value by pointer, a header, the status.
    editor.update_in(cx, |e, window, cx| {
        e.edit_tree(
            Phase::Response,
            &PointerEdit::Set {
                pointer: "/role".into(),
                raw: "\"admin\"".into(),
            },
            window,
            cx,
        );
        e.headers(Phase::Response)
            .clone()
            .update(cx, |h, cx| h.push("x-rewritten", "1", cx));
        e.set_status(201, window, cx);
    });
    // The request: a form field and a query parameter.
    editor.update_in(cx, |e, window, cx| {
        e.set_side(Phase::Request, cx);
        let form = e.body(Phase::Request).form().cloned().expect("a form body");
        form.update(cx, |f, cx| {
            let qty = f.rows().iter().find(|r| r.name == "qty").unwrap().clone();
            f.set(qty.id, &qty.name, "3", window, cx);
        });
        let query = e.query().clone();
        query.update(cx, |q, cx| {
            let page = q.rows()[0].clone();
            q.remove(page.id, cx);
        });
    });
    cx.run_until_parked();
    let got = changes(&editor, cx);
    assert_eq!(
        got,
        [
            Action::RemoveQuery { name: "page".into() },
            Action::FormSet {
                phase: Phase::Request,
                name: "qty".into(),
                value: "3".into()
            },
            Action::SetStatus { status: 201 },
            Action::SetHeader {
                phase: Phase::Response,
                name: "x-rewritten".into(),
                value: "1".into()
            },
            Action::JsonSet {
                phase: Phase::Response,
                pointer: "/role".into(),
                value: serde_json::Value::Null,
                raw: Some("\"admin\"".into())
            },
        ]
    );
    // The side switch counts each side's changes; the footer all of them.
    let labels = cx.update(|_, cx| {
        let c = editor.read(cx).changes().to_vec();
        (
            pm_view::rewrite::view::side_label(Phase::Request, &c),
            pm_view::rewrite::view::side_label(Phase::Response, &c),
        )
    });
    assert_eq!(labels, ("Request · 2".into(), "Response · 3".into()));

    // Replace whole body: one SetBody, key order and numbers as written.
    editor.update(cx, |e, cx| {
        e.set_side(Phase::Response, cx);
        e.set_whole(Phase::Response, true, cx);
    });
    let whole = changes(&editor, cx);
    let Some(Action::SetBody { body, .. }) = whole.last() else {
        panic!("a whole body: {whole:?}")
    };
    // Pretty like the recorded body; numbers and key order as written.
    let expected = pm_view::json::doc::parse(&sample::REWRITE_BODY.replace("\"user\"", "\"admin\""))
        .unwrap()
        .to_json(2);
    assert_eq!(body, &expected);
    assert!(body.contains("12345678901234567890") && body.contains("12.50"));
}

#[gpui_kit::test]
fn an_array_set_as_a_whole_is_badged(cx: &mut TestAppContext) {
    init(cx, None);
    let (editor, cx) = open(cx, sample::rewrite());
    editor.update_in(cx, |e, window, cx| {
        e.edit_tree(
            Phase::Response,
            &PointerEdit::Remove {
                pointer: "/tags/0".into(),
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        changes(&editor, cx),
        [Action::JsonSet {
            phase: Phase::Response,
            pointer: "/tags".into(),
            value: serde_json::Value::Null,
            raw: Some(r#"["b"]"#.into())
        }]
    );
    let badged = cx.update(|_, cx| {
        let tree = editor.read(cx).body(Phase::Response).tree().cloned().unwrap();
        tree.read(cx).replaced().len()
    });
    assert_eq!(badged, 1, "the tags row says it's replaced as a whole");
}

#[gpui_kit::test]
fn chips_set_the_matcher_and_advanced_shows_the_builder(cx: &mut TestAppContext) {
    init(cx, None);
    let (editor, cx) = open(cx, sample::rewrite());
    let choice = cx.update(|_, cx| editor.read(cx).choice().clone());
    assert_eq!(choice.mode, Some(MatchMode::Path));
    editor.update_in(cx, |e, window, cx| {
        e.pick(Some(MatchMode::Exact), window, cx);
        e.toggle_any_method(cx);
    });
    let m = cx.update(|_, cx| editor.read(cx).choice().matcher.clone());
    assert!(m.methods.is_empty());
    assert_eq!(m.query.len(), 1, "Exact URL matches the query too");
    editor.update_in(cx, |e, window, cx| e.pick(None, window, cx));
    cx.run_until_parked();
    let form = cx
        .update(|_, cx| editor.read(cx).advanced().cloned())
        .expect("Advanced… shows the builder");
    // The builder's edits become the rule's matcher.
    form.update_in(cx, |f, window, cx| f.type_text("m.path", "/v1/*", window, cx));
    cx.run_until_parked();
    let path = cx.update(|_, cx| editor.read(cx).rule(cx).matcher.path.unwrap().value);
    assert_eq!(path, "/v1/*");
}

#[gpui_kit::test]
fn text_bodies_find_and_replace(cx: &mut TestAppContext) {
    init(cx, None);
    let mut loaded = sample::rewrite();
    let text = pm_view::rewrite::session::body_source(
        b"hello world",
        Some("text/plain"),
        pm_model::ContentKind::Text,
        Phase::Response,
        &[],
        None,
    );
    loaded.source.response.as_mut().unwrap().body = text.clone();
    loaded.initial.response.as_mut().unwrap().body = pm_view::rewrite::session::unchanged(&text);
    let (editor, cx) = open(cx, loaded);
    let start = cx.update(|_, cx| match editor.read(cx).body(Phase::Response) {
        proxymate_native::features::rewrite::body::SideBody::Text { pairs, .. } => pairs.len(),
        _ => panic!("a text body"),
    });
    assert_eq!(start, 1, "one blank pair to start");
    editor.update_in(cx, |e, window, cx| {
        e.set_pair(Phase::Response, 0, "world", "there", window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        changes(&editor, cx),
        [Action::ReplaceBody {
            phase: Phase::Response,
            pattern: pm_model::Pattern::exact("world"),
            replacement: "there".into()
        }]
    );
    let rows = cx.update(|_, cx| match editor.read(cx).body(Phase::Response) {
        proxymate_native::features::rewrite::body::SideBody::Text { pairs, .. } => pairs.len(),
        _ => 0,
    });
    assert_eq!(rows, 2, "a filled last pair adds a blank one");
    editor.update(cx, |e, cx| e.set_text_mode(Phase::Response, TextMode::Replace, cx));
    assert!(changes(&editor, cx).is_empty(), "the text itself is unchanged");
}

#[gpui_kit::test]
fn escape_stays_in_the_trees_inline_edit(cx: &mut TestAppContext) {
    init(cx, None);
    let (editor, cx) = open(cx, sample::rewrite());
    let tree = cx
        .update(|_, cx| editor.read(cx).body(Phase::Response).tree().cloned())
        .unwrap();
    cx.update(|window, cx| {
        let focus = tree.focus_handle(cx);
        window.focus(&focus, cx);
    });
    tree.update_in(cx, |t, window, cx| {
        t.press(Key::Down, window, cx);
        t.press(Key::Enter, window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| tree.read(cx).model().editing().is_some()),
        "editing a value"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| tree.read(cx).model().editing().is_none()),
        "the edit was cancelled"
    );
    assert!(
        cx.update(|_, cx| RewriteWindow::global(cx).is_some()),
        "the window stayed open"
    );
    // With no edit open, Escape closes the window (Cancel).
    cx.simulate_keystrokes("escape");
    let app: &mut TestAppContext = cx;
    app.run_until_parked();
    assert!(app.update(|cx| RewriteWindow::global(cx).is_none()));
}

#[gpui_kit::test]
fn the_flow_menu_and_the_rules_menu_offer_it(cx: &mut TestAppContext) {
    init(cx, None);
    let menu = |row: pm_model::FlowRow, cx: &mut TestAppContext| {
        cx.update(|cx| {
            rewrite::rules_items(
                &RowContext {
                    store: 0,
                    row,
                    column: None,
                    live: true,
                },
                cx,
            )
        })
    };
    assert!(menu(sample::row(), cx).is_enabled("Rewrite…"));
    let mut ws = sample::row();
    ws.2 = Scheme::Wss;
    assert!(!menu(ws, cx).is_enabled("Rewrite…"), "off for WebSockets");

    let mut rule = pm_view::rules::new_rule();
    rule.id = "r1".into();
    let rules = vec![rule.clone()];
    let plain = proxymate_native::features::rules::menus::rule_menu(&rule, &rules, &[]);
    assert!(!plain.labels().contains(&"Edit visually…".to_owned()));
    rule.actions.push(Action::SetStatus { status: 404 });
    let visual = proxymate_native::features::rules::menus::rule_menu(&rule, &rules, &[]);
    assert!(visual.labels().contains(&"Edit visually…".to_owned()));
}

/// Waits (polling) for `done`, running the test's tasks.
fn wait(cx: &mut VisualTestContext, what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
    for _ in 0..500 {
        // The preview's debounce is a timer on the test's clock.
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

#[gpui_kit::test]
fn a_saved_rewrite_patches_only_the_changed_paths(cx: &mut TestAppContext) {
    // The engine's async calls run on tokio, whose threads wake the test.
    cx.executor().allow_parking();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let upstream = runtime.block_on(pm_testkit::Upstream::start());
    let engine = Engine::with_config(EngineConfig::default());
    init(cx, Some(engine.clone()));
    cx.update(|cx| proxymate_native::bridge::set_runtime(runtime.handle().clone(), cx));

    // A captured JSON flow (echoed back as sent).
    let body =
        "{ \"z\": 1.50,  \"id\": 12345678901234567890,\n  \"a\": {\"c\": \"x\"}, \"e\": 1E3, \"role\": \"user\" }";
    let spec = RequestSpec {
        method: "POST".into(),
        url: upstream.url("/echo"),
        headers: vec![sample::header("content-type", "application/json")],
        body: Some(body.into()),
        body_base64: false,
    };
    let send = |spec: RequestSpec| {
        let engine = engine.clone();
        runtime.block_on(async move {
            engine
                .send(
                    spec,
                    pm_model::SendOpts {
                        apply_rules: true,
                        wait: true,
                        origin: pm_model::SendOrigin::User,
                    },
                )
                .await
                .expect("sent")
        })
    };
    let first = send(spec.clone());
    engine.flush();

    let loaded = runtime
        .block_on(rewrite::load(engine.clone(), pm_model::LIVE_STORE, first, None))
        .expect("loads");
    let (editor, cx) = open(cx, loaded);
    editor.update_in(cx, |e, window, cx| {
        for (pointer, raw) in [("/a/c", "\"y\""), ("/role", "\"admin\"")] {
            e.edit_tree(
                Phase::Response,
                &PointerEdit::Set {
                    pointer: pointer.into(),
                    raw: raw.into(),
                },
                window,
                cx,
            );
        }
        e.set_panel(Panel::Preview, cx);
        e.set_tab(Phase::Response, Tab::Body, cx);
    });
    // The debounced dry run shows exactly the two changed lines.
    wait(cx, "the preview", |cx| {
        cx.update(|_, cx| {
            let e = editor.read(cx);
            e.preview().result.is_some() && e.lines_ready() && e.lines().is_some()
        })
    });
    let counted = cx.update(|_, cx| pm_view::rewrite::view::changed_lines(editor.read(cx).lines().unwrap()));
    assert_eq!(counted, "4 changed lines");

    editor.update(cx, |e, cx| e.save(cx));
    // A save closes the window.
    let app: &mut TestAppContext = cx;
    for _ in 0..500 {
        app.run_until_parked();
        if app.update(|cx| RewriteWindow::global(cx).is_none()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app.update(|cx| RewriteWindow::global(cx).is_none()), "saved and closed");
    let rules = engine.rules();
    let saved = rules.iter().find(|r| r.name.starts_with("Rewrite")).expect("the rule");
    assert_eq!(
        saved.actions.len(),
        2,
        "two JSON sets, no whole body: {:?}",
        saved.actions
    );

    // Sent again, the response differs only at the two paths.
    let again = send(spec);
    engine.flush();
    let got = engine
        .body_head_in(pm_model::LIVE_STORE, again, BodyPart::Response, true, None)
        .expect("a body")
        .bytes;
    let expected = body.replace("\"x\"", "\"y\"").replace("\"user\"", "\"admin\"");
    assert_eq!(String::from_utf8(got).unwrap(), expected);
}
