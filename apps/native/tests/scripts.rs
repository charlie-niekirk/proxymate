//! Scripts (G10) driven like a user would.
//!
//! - The Scripts window against a real in-memory engine: a template saved
//!   (its source evaluated), grouped by kind, the row menu's Disable,
//!   Duplicate, copies and Delete, an invalid script's error shown and not
//!   saved, a script a rule runs refused on Delete, Used by rules.
//! - The editor's completions over gpui-kit's rope, and a snippet's cursor.
//! - The Body tab from injected snapshots: a view script's view shown first
//!   with "<script> · mime", the dropdown's Scripts group, a built-in pick
//!   sticking, a failed view script's note.
//! - The inspector's script failure badge menu.

use std::sync::Arc;

use gpui_kit::base::input::Rope;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use pm_core::{Engine, EngineConfig};
use pm_model::{
    Action, BodyPart, ContentKind, FlowSummary, ProxyStatus, Script, ScriptIssue, ScriptKind, ScriptPhase, ScriptView,
    ScriptViewKind, SidebarSnapshot, StorageStatus, ViewResult,
};
use pm_view::sample;
use pm_view::scripts;
use pm_widgets::completions::Completer;
use proxymate_native::bridge::keys::{self, DecodedBody, DecodedKey, FlowKey, Inspected, ViewsKey};
use proxymate_native::bridge::stream::Latest;
use proxymate_native::bridge::{self};
use proxymate_native::features::body::{self as body_feature, BodyPane};
use proxymate_native::features::flow_table::FlowTable;
use proxymate_native::features::inspector::{Inspector, ResponseTab};
use proxymate_native::features::scripts::window::{ScriptsWindow, Target};
use proxymate_native::features::scripts::{self as feature};
use proxymate_native::shell::{self, MainWindow, Parts};
use proxymate_native::workspace::Workspace;

// ---- The Scripts window, against an engine ----

struct Harness<'a> {
    engine: Arc<Engine>,
    view: Entity<ScriptsWindow>,
    cx: &'a mut VisualTestContext,
}

fn open(cx: &mut TestAppContext, target: Target) -> Harness<'_> {
    cx.executor().allow_parking();
    let engine = Engine::with_config(EngineConfig::default());
    cx.update(|cx| {
        gpui_kit::init(cx);
        proxymate_native::prefs::init(None, cx);
        proxymate_native::features::register(cx);
        let ws = cx.new(|cx| Workspace::new(Some(engine.clone()), ProxyStatus::default(), cx));
        Workspace::set_global(ws, cx);
    });
    let list = cx.update(|cx| {
        let list = bridge::scripts(cx);
        list.update(cx, |l, _| l.value = Some(engine.scripts()));
        bridge::rule_book(cx).update(cx, |b, _| b.value = Some(engine.rule_book()));
        list
    });
    let (view, cx) = cx.add_window_view(move |window, cx| {
        let mut w = ScriptsWindow::new(list, window, cx);
        w.go(target, window, cx);
        w
    });
    let v = view.clone();
    cx.update(|window, cx| ScriptsWindow::register(window.window_handle(), &v, cx));
    cx.run_until_parked();
    Harness { engine, view, cx }
}

impl Harness<'_> {
    /// Lets writes (evaluated off the foreground) land.
    fn settle(&mut self) {
        for _ in 0..20 {
            self.cx.run_until_parked();
            let saving = self
                .cx
                .update(|_, cx| self.view.read(cx).form().is_some_and(|f| f.read(cx).is_saving()));
            if !saving {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        self.cx.run_until_parked();
    }

    fn save(&mut self) {
        let form = self.form();
        self.cx.update(|_, cx| form.update(cx, |f, cx| f.save(cx)));
        self.settle();
    }

    fn form(&mut self) -> Entity<proxymate_native::features::scripts::form::ScriptForm> {
        self.cx
            .update(|_, cx| self.view.read(cx).form().cloned())
            .expect("a form")
    }

    fn run_menu(&mut self, key: &str, label: &str) {
        let view = self.view.clone();
        let ran = self.cx.update(|window, cx| {
            let menu = view.read(cx).menu_for(key, cx).expect("the menu");
            menu.run(label, window, cx)
        });
        assert!(ran, "{key}: {label}");
        self.settle();
    }

    fn names(&self) -> Vec<String> {
        self.engine.scripts().into_iter().map(|s| s.name).collect()
    }
}

fn template(id: &str) -> Script {
    feature::from_template(Engine::script_template(id).expect(id))
}

#[gpui_kit::test]
fn a_template_saves_and_the_row_menu_acts(cx: &mut TestAppContext) {
    let mut h = open(cx, Target::Draft(Box::new(template("add-header"))));
    assert!(h.cx.update(|_, cx| h.view.read(cx).is_draft()));
    h.save();
    let saved = h.engine.scripts();
    assert_eq!(h.names(), ["Add a header"]);
    let id = saved[0].id.clone();
    // The window selects what it saved, and the form is clean.
    let (selected, unsaved) = h.cx.update(|_, cx| {
        let w = h.view.read(cx);
        (w.selected().map(str::to_owned), w.form().unwrap().read(cx).is_unsaved())
    });
    assert_eq!(selected.as_deref(), Some(id.as_str()));
    assert!(!unsaved);

    let key = format!("script:{id}");
    let labels =
        h.cx.update(|_, cx| h.view.read(cx).menu_for(&key, cx).unwrap().labels());
    assert_eq!(
        labels,
        [
            "Open",
            "Disable",
            "Duplicate",
            "Create rule for selected flow…",
            "Export…",
            "—",
            "Copy name",
            "Copy source",
            "—",
            "Delete"
        ]
    );
    // No flow selected: Create rule is off.
    assert!(!h.cx.update(|_, cx| {
        h.view
            .read(cx)
            .menu_for(&key, cx)
            .unwrap()
            .is_enabled("Create rule for selected flow…")
    }));

    h.run_menu(&key, "Copy name");
    assert_eq!(
        h.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("Add a header")
    );
    h.run_menu(&key, "Disable");
    assert!(!h.engine.script(&id).unwrap().enabled);
    // The list follows (the write sets the push).
    let listed = h.cx.update(|_, cx| h.view.read(cx).list(cx));
    assert!(!listed[0].enabled);
    h.run_menu(&key, "Duplicate");
    assert_eq!(h.names(), ["Add a header", "Add a header copy"]);
    h.run_menu(&key, "Delete");
    assert_eq!(h.names(), ["Add a header copy"]);
}

#[gpui_kit::test]
fn an_invalid_script_shows_why_and_isnt_saved(cx: &mut TestAppContext) {
    let mut h = open(cx, Target::Draft(Box::new(template("mock-json"))));
    let form = h.form();
    h.cx.update(|window, cx| {
        form.update(cx, |f, cx| {
            f.set_source("export function onRequest() { return null; }", window, cx)
        })
    });
    h.save();
    let error = h.cx.update(|_, cx| form.read(cx).error().map(str::to_owned));
    assert!(error.unwrap().contains("must export onMock"));
    assert!(h.names().is_empty());
    // The kind picker of an unsaved script: as a rewrite it saves.
    h.cx.update(|_, cx| form.update(cx, |f, cx| f.set_kind(ScriptKind::Rewrite, cx)));
    h.save();
    assert_eq!(h.engine.scripts()[0].kind, ScriptKind::Rewrite);
}

#[gpui_kit::test]
fn a_script_a_rule_runs_cant_be_deleted_and_is_listed_as_used(cx: &mut TestAppContext) {
    let mut h = open(cx, Target::Draft(Box::new(template("add-header"))));
    h.save();
    let id = h.engine.scripts()[0].id.clone();
    let rule = h
        .engine
        .create_rule(pm_model::Rule {
            name: "Runs it".into(),
            actions: vec![Action::Script { script_id: id.clone() }],
            ..pm_view::rules::new_rule()
        })
        .unwrap();
    let book = h.engine.rule_book();
    h.cx.update(|_, cx| {
        bridge::rule_book(cx).update(cx, |b, cx| {
            b.value = Some(book);
            cx.notify();
        })
    });
    h.run_menu(&format!("script:{id}"), "Delete");
    assert_eq!(h.engine.scripts().len(), 1);
    let form = h.form();
    let error = h.cx.update(|_, cx| form.read(cx).error().map(str::to_owned)).unwrap();
    assert!(error.contains("Runs it"), "{error}");
    let users: Vec<String> = scripts::rules_using(&h.engine.rules(), &id)
        .iter()
        .map(|r| r.id.clone())
        .collect();
    assert_eq!(users, [rule.id]);
}

// ---- Completions ----

#[test]
fn the_editor_completes_members_globals_and_entry_points() {
    let completer = Completer::new(
        std::rc::Rc::new(|before: &str, explicit| scripts::complete(before, ScriptKind::View, explicit)),
        std::rc::Rc::new(scripts::is_trigger),
    );
    let text = Rope::from("// view\nconst h = crypto.sh");
    let items = completer.items(&text, "// view\nconst h = crypto.sh".len(), false);
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, ["sha1", "sha256", "sha512"]);
    // Each replaces the word typed after the dot (line 1, characters 17–19).
    let Some(lsp_types::CompletionTextEdit::Edit(edit)) = &items[1].text_edit else {
        panic!("a text edit");
    };
    assert_eq!((edit.range.start.line, edit.range.start.character), (1, 17));
    assert_eq!(edit.range.end.character, 19);
    assert_eq!(edit.new_text, "sha256");

    let text = Rope::from("onV");
    let items = completer.items(&text, 3, false);
    assert_eq!(items[0].label, "onView");
    assert_eq!(items[0].kind, Some(lsp_types::CompletionItemKind::SNIPPET));
    // Once the snippet is in, the cursor goes where `${}` was.
    let inserted = "export function onView(context, flow) {\n  \n  return [];\n}";
    let back = completer.take_snippet(inserted).unwrap();
    assert_eq!(&inserted[inserted.len() - back..], "\n  return [];\n}");
    assert_eq!(completer.take_snippet(inserted), None, "offered once");
}

// ---- The Body tab and the inspector, from snapshots ----

struct Win {
    inspector: Entity<Inspector>,
    table: Entity<FlowTable>,
}

fn flows() -> Vec<FlowSummary> {
    (0..3u32)
        .map(|id| {
            let mut f = sample::summary();
            f.id = id;
            f
        })
        .collect()
}

fn main_window(cx: &mut TestAppContext) -> (Win, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        proxymate_native::prefs::init(None, cx);
        proxymate_native::features::register(cx);
    });
    let workspace = cx.new(|cx| Workspace::new(None, ProxyStatus::default(), cx));
    cx.update(|cx| Workspace::set_global(workspace.clone(), cx));
    let storage = cx.new(|_| Latest {
        value: Some(StorageStatus::default()),
    });
    let sidebar = cx.new(|_| Latest {
        value: Some(SidebarSnapshot::default()),
    });
    let (_root, cx) = cx.add_window_view(|window, cx| {
        let rows = flows().iter().map(sample::row_of).collect();
        let table = cx.new(|cx| FlowTable::snapshot(rows, 3, cx));
        let parts = Parts {
            workspace,
            storage,
            sidebar,
            engine: None,
        };
        let main = cx.new(|cx| MainWindow::new(parts, table, window, cx));
        shell::root(main, window, cx)
    });
    cx.run_until_parked();
    let (table, inspector) = cx.update(|_, cx| {
        let m = shell::parts(cx).and_then(|p| p.main.upgrade()).unwrap();
        let m = m.read(cx);
        (m.table().clone(), m.inspector().clone())
    });
    (Win { inspector, table }, cx)
}

const BODY: &[u8] = br#"{"data":{"payload":"eyJ1c2VyIjoiYWRhIn0"}}"#;

fn view_script() -> Script {
    Script {
        id: "s1".into(),
        updated_at_ms: 1.0,
        ..scripts::new_script(ScriptKind::View, Some("Decode payload"), "x")
    }
}

fn results() -> Vec<ViewResult> {
    vec![
        ViewResult {
            script_id: "s1".into(),
            script_name: "Decode payload".into(),
            views: vec![ScriptView {
                title: "data.payload".into(),
                kind: ScriptViewKind::Json,
                text: Some("{\n  \"user\": \"ada\"\n}".into()),
                base64: None,
                mime: None,
                truncated: true,
            }],
            error: None,
            duration_ms: 1.0,
        },
        ViewResult {
            script_id: "s2".into(),
            script_name: "Broken".into(),
            views: vec![],
            error: Some("TypeError: nope\n  at onView".into()),
            duration_ms: 1.0,
        },
    ]
}

/// Flow 1's JSON response on the Body tab, with the view scripts' output
/// (and a script issue) injected.
fn inspect(w: &Win, cx: &mut VisualTestContext) {
    let mut detail = sample::detail();
    detail.id = 1;
    detail.response_body.size = BODY.len() as u64;
    detail.response_body.captured = BODY.len() as u64;
    detail.response_body.kind = ContentKind::Json;
    detail.response_body.complete = true;
    detail.rules.scripts = vec![ScriptIssue {
        script_id: "s3".into(),
        script_name: "Add header".into(),
        rule_id: None,
        phase: ScriptPhase::Request,
        message: "Error: boom\n    at onRequest".into(),
    }];
    let flow = flows().remove(1);
    cx.update(|_, cx| {
        let list = vec![view_script()];
        let version = keys::views_version(&list).unwrap();
        bridge::scripts(cx).update(cx, |l, cx| {
            l.value = Some(list);
            cx.notify();
        });
        let key = FlowKey::new(0, 1);
        let caches = keys::caches(cx);
        caches.inspected.update(cx, |c, cx| {
            c.set(
                key,
                Some(Arc::new(Inspected {
                    flow,
                    detail: Some(detail),
                })),
                cx,
            )
        });
        caches.decoded.update(cx, |c, cx| {
            c.set(
                DecodedKey {
                    flow: key,
                    part: BodyPart::Response,
                    max: None,
                },
                Arc::new(DecodedBody {
                    bytes: Arc::new(BODY.to_vec()),
                    ..Default::default()
                }),
                cx,
            )
        });
        keys::script_caches(cx).views.update(cx, |c, cx| {
            c.set(
                ViewsKey {
                    flow: key,
                    part: BodyPart::Response,
                    version,
                },
                Arc::new(results()),
                cx,
            )
        });
        w.inspector
            .update(cx, |i, cx| i.set_response_tab(ResponseTab::Body, cx));
        let grid = w.table.read(cx).grid().clone();
        grid.update(cx, |g, cx| g.select(Some(1), cx));
    });
    for _ in 0..5 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn pane(w: &Win, cx: &mut VisualTestContext) -> Entity<BodyPane> {
    cx.update(|_, cx| w.inspector.read(cx).body_pane(BodyPart::Response).clone())
}

#[gpui_kit::test]
fn a_view_scripts_view_shows_first_and_a_built_in_pick_sticks(cx: &mut TestAppContext) {
    let (w, cx) = main_window(cx);
    inspect(&w, cx);
    let pane = pane(&w, cx);
    let shown = cx.update(|_, cx| pane.read(cx).describe(cx));
    assert_eq!(shown["scriptView"]["value"], "script:s1:0");
    assert_eq!(shown["scriptView"]["text"], "{\n  \"user\": \"ada\"\n}");
    // The failed script's note and the cut view's note.
    assert!(cx.update(|window, _| window.try_find("script-view-error").is_some()));
    assert!(cx.update(|window, _| window.try_find("script-view-cut").is_some()));
    let menu = body_feature::viewer_menu(
        ContentKind::Json,
        pm_view::body::registry::ViewerId::Json,
        pm_view::body::registry::viewers_for(ContentKind::Json),
        &[("script:s1:0".into(), "Decode payload".into())],
        Some(&"script:s1:0".into()),
    );
    assert_eq!(
        menu.labels(),
        ["JSON", "JSON Tree", "Text", "Hex", "—", "Scripts", "Decode payload"]
    );
    assert!(!menu.is_enabled("Scripts"));
    // Picking a built-in viewer stays with it, for this and other bodies.
    cx.update(|window, cx| {
        assert!(menu.run("JSON Tree", window, cx));
    });
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
    }
    let shown = cx.update(|_, cx| pane.read(cx).describe(cx));
    assert!(shown.get("scriptView").is_none(), "{shown}");
    assert_eq!(shown["viewer"], "json-tree");
    // …until a script view is picked again.
    cx.update(|_, cx| body_feature::pick_script_view(Some("script:s1:0".into()), cx));
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
    }
    let shown = cx.update(|_, cx| pane.read(cx).describe(cx));
    assert_eq!(shown["scriptView"]["value"], "script:s1:0");
}

#[gpui_kit::test]
fn a_failed_scripts_badge_copies_and_opens_it(cx: &mut TestAppContext) {
    let (w, cx) = main_window(cx);
    inspect(&w, cx);
    let menu = cx
        .update(|_, cx| w.inspector.read(cx).menu_for("script-issue:0", None, cx))
        .expect("the badge's menu");
    assert_eq!(menu.labels(), ["Copy error", "Copy script name", "—", "Open script"]);
    assert_eq!(menu.copy_text("Copy error"), Some("Error: boom\n    at onRequest"));
    let (title, detail) = scripts::issue_texts(&ScriptIssue {
        script_id: "s3".into(),
        script_name: "Add header".into(),
        rule_id: None,
        phase: ScriptPhase::Request,
        message: "Error: boom\n    at onRequest".into(),
    });
    assert_eq!(
        (title.as_str(), detail.as_str()),
        ("Script “Add header” failed", "request · Error: boom")
    );
}
