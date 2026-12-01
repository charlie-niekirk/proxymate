//! Workflow (G11) driven like a user would: the bulk menu of a right-click
//! inside a multi-selection, the flow menu's Copy as Code, Repeat…, Label,
//! Mark for Compare and Comment… items, Compare over injected caches
//! (header, body and timing diffs), the Comment and Add header column
//! dialogs, labels and deletes through an in-memory engine, and a
//! 1,000-iteration Repeat against a pm-testkit upstream whose counts must
//! come out exact.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, ElementId, Entity, TestAppContext, VisualTestContext};
use pm_core::{Engine, EngineConfig};
use pm_model::{
    BodyPart, FilterSpec, FlowId, FlowLabel, FlowSummary, LIVE_STORE, ProxyStatus, RequestSpec, SendOpts, SendOrigin,
    SortSpec, StatusCount, StorageStatus,
};
use pm_view::lines::LineKind;
use pm_view::sample;
use pm_view::workflow::{BodyDiff, CompareTab, KvKind, RepeatFields};
use proxymate_native::bridge::keys::{self, DecodedBody, DecodedKey, FlowKey, Inspected};
use proxymate_native::bridge::stream::Latest;
use proxymate_native::features::clipboard::Toasts;
use proxymate_native::features::commands;
use proxymate_native::features::context_menu::Menu;
use proxymate_native::features::flow_menu::RowContext;
use proxymate_native::features::flow_table::FlowTable;
use proxymate_native::features::inspector::actions::FlowRef;
use proxymate_native::features::workflow::{self, add_column, comment, compare, repeat};
use proxymate_native::shell::{self, Parts};
use proxymate_native::workspace::Workspace;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        proxymate_native::prefs::init(None, cx);
        proxymate_native::features::register(cx);
    });
}

/// The main window over a table of `rows` (and the engine, if any).
fn open(cx: &mut TestAppContext, engine: Option<Arc<Engine>>, rows: Vec<pm_model::FlowRow>) -> &mut VisualTestContext {
    init(cx);
    let workspace = cx.new(|cx| {
        Workspace::new(
            engine.clone(),
            ProxyStatus {
                listening: Some("127.0.0.1:9090".into()),
                recording: true,
                ..Default::default()
            },
            cx,
        )
    });
    cx.update(|cx| Workspace::set_global(workspace.clone(), cx));
    let storage = cx.new(|_| Latest {
        value: Some(StorageStatus::default()),
    });
    let sidebar = cx.new(|_| Latest { value: None });
    let (_root, cx) = cx.add_window_view(move |window, cx| {
        let total = rows.len();
        let table = cx.new(|cx| FlowTable::snapshot(rows, total, cx));
        let parts = Parts {
            workspace,
            storage,
            sidebar,
            engine,
        };
        let main = cx.new(|cx| shell::MainWindow::new(parts, table, window, cx));
        shell::root(main, window, cx)
    });
    cx.run_until_parked();
    cx
}

fn first(cx: &gpui_kit::App) -> Entity<FlowTable> {
    proxymate_native::features::flow_table::first(cx).expect("a table")
}

fn table(cx: &mut VisualTestContext) -> Entity<FlowTable> {
    cx.update(|_, cx| first(cx))
}

fn select(cx: &mut VisualTestContext, ids: &[FlowId]) {
    let grid = cx.update(|_, cx| first(cx).read(cx).grid().clone());
    let ids = ids.to_vec();
    cx.update(|_, cx| grid.update(cx, |g, cx| g.select_ids(&ids, cx)));
    cx.run_until_parked();
}

fn menu_for(cx: &mut VisualTestContext, id: FlowId) -> Menu {
    let t = table(cx);
    cx.update(|_, cx| t.read(cx).row_menu_for(id, None, cx))
        .expect("a menu")
}

fn run(cx: &mut VisualTestContext, menu: &Menu, label: &str) {
    let ran = cx.update(|window, cx| menu.run(label, window, cx));
    assert!(ran, "no entry {label:?} in {:?}", menu.labels());
    cx.run_until_parked();
}

fn run_on(cx: &mut VisualTestContext, id: FlowId, label: &str) {
    let menu = menu_for(cx, id);
    run(cx, &menu, label);
}

fn click(cx: &mut VisualTestContext, id: &str) {
    cx.update(|window, cx| {
        let id = ElementId::Name(id.to_owned().into());
        assert!(window.try_find(id.clone()).is_some(), "no element {id:?}");
        window.click(id, cx);
    });
    cx.run_until_parked();
}

fn toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| Toasts::last(cx).map(|t| t.title.to_string()))
}

fn rows_of(ids: &[FlowId]) -> Vec<pm_model::FlowRow> {
    ids.iter()
        .map(|&id| {
            let mut s = sample::summary();
            s.id = id;
            s.path = format!("/v1/users/{id}");
            sample::row_of(&s)
        })
        .collect()
}

/// Waits (polling, since tokio threads do the work) until `done`.
fn wait(cx: &mut VisualTestContext, what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
    for _ in 0..3000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// A live engine with `n` GET /json flows sent to a pm-testkit upstream.
struct Live {
    runtime: tokio::runtime::Runtime,
    _upstream: pm_testkit::Upstream,
    engine: Arc<Engine>,
    url: String,
    ids: Vec<FlowId>,
}

fn live(n: usize) -> Live {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let upstream = runtime.block_on(pm_testkit::Upstream::start());
    let engine = Engine::with_config(EngineConfig::default());
    let url = upstream.url("/json");
    let ids = (0..n)
        .map(|i| {
            let spec = RequestSpec {
                method: "GET".into(),
                url: format!("{url}?n={i}"),
                headers: vec![],
                body: None,
                body_base64: false,
            };
            let opts = SendOpts {
                apply_rules: false,
                wait: true,
                origin: SendOrigin::User,
            };
            runtime.block_on(engine.send(spec, opts)).expect("sent")
        })
        .collect();
    engine.flush();
    Live {
        runtime,
        _upstream: upstream,
        engine,
        url,
        ids,
    }
}

fn summary(engine: &Engine, id: FlowId) -> FlowSummary {
    engine.flush();
    engine.get_flow_in(LIVE_STORE, id).expect("a flow")
}

fn live_total(engine: &Arc<Engine>) -> u32 {
    engine.flush();
    let info = engine
        .create_view_in(LIVE_STORE, FilterSpec::default(), SortSpec::default())
        .unwrap();
    engine.drop_view(info.view);
    info.total
}

// ---- Menus ----

#[gpui_kit::test]
fn a_right_click_inside_a_multi_selection_is_the_bulk_menu(cx: &mut TestAppContext) {
    let cx = open(cx, None, rows_of(&[1, 2, 3, 4]));
    select(cx, &[1, 3]);
    let menu = menu_for(cx, 3);
    assert_eq!(
        menu.labels(),
        [
            "2 flows selected",
            "Copy URLs",
            "Copy as cURL",
            "—",
            "Replay in Order",
            "Compare",
            "—",
            "Pin",
            "Unpin",
            "Label",
            "—",
            "Export HAR…",
            "Save Session…",
            "—",
            "Delete 2 Flows",
        ]
    );
    assert!(!menu.is_enabled("2 flows selected"), "the heading isn't an action");
    assert!(menu.is_enabled("Compare"), "exactly two");
    assert!(menu.is_enabled("Label › Red") && !menu.is_enabled("Label › No label"));
    // Compare from the bulk menu: the older flow on the left.
    run(cx, &menu, "Compare");
    let view = cx.update(|_, cx| compare::showing(cx)).expect("Compare opened");
    cx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!((v.a.id, v.b.id), (1, 3));
    });
    // Three selected: Compare is off.
    cx.update(|_, cx| compare::close(cx));
    cx.run_until_parked();
    select(cx, &[1, 2, 4]);
    let menu = menu_for(cx, 2);
    assert_eq!(menu.labels()[0], "3 flows selected");
    assert!(!menu.is_enabled("Compare"));
    assert!(menu.labels().contains(&"Delete 3 Flows".to_owned()));
    // Outside the selection: that row's own menu.
    let one = menu_for(cx, 3);
    assert!(one.labels().contains(&"Copy URL".to_owned()));
}

#[gpui_kit::test]
fn the_row_menu_has_the_workflow_items(cx: &mut TestAppContext) {
    let mut rows = rows_of(&[1, 2]);
    rows[1].22 = Some(FlowLabel::Blue);
    rows[1].23 = Some("needs a look".into());
    let cx = open(cx, None, rows);
    let menu = menu_for(cx, 1);
    let labels = menu.labels();
    for item in ["Copy as Code", "Repeat…", "Label", "Mark for Compare", "Comment…"] {
        assert!(labels.contains(&item.to_owned()), "{item} in {labels:?}");
    }
    assert!(menu.is_enabled("Copy as Code › Go (net/http)"));
    assert!(menu.is_enabled("Repeat…"));
    // Labelled and commented: ✓ on Blue, No label on, Edit Comment….
    let menu = menu_for(cx, 2);
    assert!(menu.labels().contains(&"Edit Comment…".to_owned()));
    assert!(menu.is_enabled("Label › No label"));
    let Some(proxymate_native::features::context_menu::Entry::Submenu { menu: label, .. }) = menu.find("Label") else {
        panic!("a Label submenu");
    };
    let checked: Vec<_> = label
        .entries()
        .iter()
        .filter_map(|e| match e {
            proxymate_native::features::context_menu::Entry::Check {
                label, checked: true, ..
            } => Some(label.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(checked, ["Blue"]);

    // Mark for Compare, then Compare with Marked on another row.
    run_on(cx, 1, "Mark for Compare");
    assert!(
        !menu_for(cx, 1).labels().iter().any(|l| l.starts_with("Compare with")),
        "not on the marked flow itself"
    );
    let menu = menu_for(cx, 2);
    run(cx, &menu, "Compare with Marked (#2)");
    let view = cx.update(|_, cx| compare::showing(cx)).expect("Compare opened");
    cx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!((v.a.id, v.b.id), (1, 2));
        assert!(workflow::marked(cx).is_none(), "the mark is used up");
    });
}

#[gpui_kit::test]
fn tunnels_and_websockets_get_no_code_or_repeat(cx: &mut TestAppContext) {
    init(cx);
    let mut ws = sample::row();
    ws.2 = pm_model::Scheme::Wss;
    let ctx = RowContext {
        store: 0,
        row: ws,
        column: None,
        live: true,
    };
    let (copy, send) = cx.update(|cx| (workflow::copy_items(&ctx, cx), workflow::send_items(&ctx, cx)));
    assert!(!copy.is_enabled("Copy as Code › Python (requests)"));
    assert!(!send.is_enabled("Repeat…"));
}

#[gpui_kit::test]
fn a_header_column_cell_filters_by_its_value(cx: &mut TestAppContext) {
    init(cx);
    let mut row = sample::row();
    row.24 = vec![Some("HIT \"edge\"".into())];
    let column = pm_view::columns::header_column_def(
        &pm_model::HeaderColumn {
            part: BodyPart::Response,
            name: "x-cache".into(),
        },
        0,
    );
    let ctx = RowContext {
        store: 0,
        row,
        column: Some(column),
        live: true,
    };
    let menu = cx.update(|cx| workflow::filter_items(&ctx, cx));
    assert_eq!(menu.labels(), ["Filter by x-cache"]);
    let Some(proxymate_native::features::context_menu::Entry::Item { action, .. }) = menu.find("Filter by x-cache")
    else {
        panic!("an item");
    };
    let term = action
        .as_any()
        .downcast_ref::<proxymate_native::features::inspector::actions::AddFilterTerm>()
        .expect("a filter term")
        .term
        .to_string();
    assert_eq!(term, r#"resheader:"x-cache: HIT edge""#);
}

// ---- Compare ----

fn inspected(id: FlowId, headers: &[(&str, &str)], duration: u32, connect: f64) -> Arc<Inspected> {
    let mut flow = sample::summary();
    flow.id = id;
    flow.duration_ms = Some(duration);
    let mut detail = sample::detail();
    detail.id = id;
    if let Some(r) = &mut detail.response {
        r.headers = headers.iter().map(|(n, v)| sample::header(n, v)).collect();
    }
    detail.timing.connect_ms = Some(connect);
    Arc::new(Inspected {
        flow,
        detail: Some(detail),
    })
}

fn set_body(cx: &mut VisualTestContext, id: FlowId, part: BodyPart, body: &str) {
    let key = DecodedKey {
        flow: FlowKey::new(0, id),
        part,
        max: Some(pm_view::workflow::BODY_MAX),
    };
    let value = Arc::new(DecodedBody {
        bytes: Arc::new(body.as_bytes().to_vec()),
        ..Default::default()
    });
    cx.update(|_, cx| keys::caches(cx).decoded.update(cx, |c, cx| c.set(key, value, cx)));
}

#[gpui_kit::test]
fn compare_shows_header_body_and_timing_diffs(cx: &mut TestAppContext) {
    let cx = open(cx, None, rows_of(&[7, 9]));
    cx.update(|_, cx| {
        let caches = keys::caches(cx);
        caches.inspected.update(cx, |c, cx| {
            c.set(
                FlowKey::new(0, 7),
                Some(inspected(
                    7,
                    &[("content-type", "application/json"), ("date", "Mon"), ("x-a", "1")],
                    120,
                    10.0,
                )),
                cx,
            );
            c.set(
                FlowKey::new(0, 9),
                Some(inspected(
                    9,
                    &[("Content-Type", "application/json"), ("Date", "Tue"), ("x-b", "2")],
                    150,
                    4.0,
                )),
                cx,
            );
        });
    });
    set_body(cx, 7, BodyPart::Response, r#"{"id":1,"name":"Ada","tags":["a"]}"#);
    set_body(cx, 9, BodyPart::Response, r#"{"id":1,"name":"Grace","tags":["a"]}"#);
    cx.update(|window, cx| compare::open(FlowRef { store: 0, id: 7 }, FlowRef { store: 0, id: 9 }, window, cx));
    cx.run_until_parked();
    let view = cx.update(|_, cx| compare::showing(cx)).expect("Compare is open");
    // Response Headers first, volatile ones (Date) hidden.
    let rows = cx.update(|_, cx| view.update(cx, |v, cx| v.header_rows(BodyPart::Response, cx)));
    let got: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.kind)).collect();
    assert_eq!(
        got,
        [
            ("content-type", KvKind::Same),
            ("x-a", KvKind::Removed),
            ("x-b", KvKind::Added)
        ]
    );
    assert!(cx.update(|window, _| window.try_find(ElementId::Name("compare-header-x-a".into())).is_some()));
    // The switch shows them.
    click(cx, "compare-ignore-volatile");
    let rows = cx.update(|_, cx| view.update(cx, |v, cx| v.header_rows(BodyPart::Response, cx)));
    assert!(
        rows.iter()
            .any(|r| r.name == "date" && r.kind == KvKind::Changed && r.right.as_deref() == Some("Tue"))
    );
    // The body tab: a line diff of the pretty-printed JSON.
    cx.update(|_, cx| view.update(cx, |v, cx| v.set_tab(CompareTab::ResponseBody, cx)));
    let mut diff = None;
    for _ in 0..100 {
        cx.run_until_parked();
        diff = cx.update(|_, cx| view.update(cx, |v, cx| v.body_diff(BodyPart::Response, cx)));
        if diff.is_some() {
            break;
        }
    }
    let Some(BodyDiff::Lines(lines)) = diff.as_deref() else {
        panic!("a line diff, got {diff:?}");
    };
    let changed: Vec<_> = lines
        .iter()
        .filter(|l| l.kind != LineKind::Same)
        .map(|l| format!("{}{}", l.mark(), l.text))
        .collect();
    assert_eq!(changed, [r#"−  "name": "Ada","#, r#"+  "name": "Grace","#]);
    // No request bodies.
    cx.update(|_, cx| view.update(cx, |v, cx| v.set_tab(CompareTab::RequestBody, cx)));
    set_body(cx, 7, BodyPart::Request, "");
    set_body(cx, 9, BodyPart::Request, "");
    cx.run_until_parked();
    let note = cx.update(|_, cx| view.update(cx, |v, cx| v.body_diff(BodyPart::Request, cx)));
    assert_eq!(
        note.as_deref(),
        Some(&BodyDiff::Note("Neither flow has a request body.".into()))
    );
    // Timing: rendered with B − A.
    cx.update(|_, cx| view.update(cx, |v, cx| v.set_tab(CompareTab::Timing, cx)));
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.try_find(ElementId::Name("compare-timing".into())).is_some()));
}

#[gpui_kit::test]
fn compare_says_when_a_flow_is_gone(cx: &mut TestAppContext) {
    let cx = open(cx, None, rows_of(&[1, 2]));
    cx.update(|_, cx| {
        keys::caches(cx).inspected.update(cx, |c, cx| {
            c.set(FlowKey::new(0, 1), Some(inspected(1, &[], 10, 1.0)), cx);
            c.set(FlowKey::new(0, 2), None, cx);
        })
    });
    cx.update(|window, cx| compare::open(FlowRef { store: 0, id: 1 }, FlowRef { store: 0, id: 2 }, window, cx));
    cx.run_until_parked();
    let text = cx.update(|window, _| {
        window
            .try_find(ElementId::Name("compare-b".into()))
            .map(|_| ())
            .is_some()
    });
    assert!(text, "B's header is drawn");
    // Nothing to compare in either side's request headers once B is gone.
    let view = cx.update(|_, cx| compare::showing(cx)).unwrap();
    cx.update(|_, cx| view.update(cx, |v, cx| v.set_tab(CompareTab::ResponseHeaders, cx)));
    let rows = cx.update(|_, cx| view.update(cx, |v, cx| v.header_rows(BodyPart::Response, cx)));
    assert!(rows.iter().all(|r| r.kind == KvKind::Removed));
}

// ---- Dialogs and the engine ----

#[gpui_kit::test]
fn comments_save_remove_and_refuse_inline(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let live = live(1);
    let _guard = live.runtime.enter();
    let id = live.ids[0];
    let rows = vec![sample::row_of(&summary(&live.engine, id))];
    let cx = open(cx, Some(live.engine.clone()), rows);
    // The inspector's notes bar and the menu dispatch OpenComment.
    let menu = menu_for(cx, id);
    run(cx, &menu, "Comment…");
    wait(cx, "the dialog", |cx| cx.update(|_, cx| comment::showing(cx).is_some()));
    cx.simulate_input("flaky on Mondays");
    click(cx, "comment-save");
    wait(cx, "the save", |cx| cx.update(|_, cx| comment::showing(cx).is_none()));
    assert_eq!(summary(&live.engine, id).comment.as_deref(), Some("flaky on Mondays"));

    // Reopened with it; Remove clears it.
    let engine = live.engine.clone();
    cx.update(|window, cx| comment::show(FlowRef { store: 0, id }, "flaky on Mondays".into(), window, cx));
    cx.run_until_parked();
    let dialog = cx.update(|_, cx| comment::showing(cx)).unwrap();
    assert_eq!(cx.update(|_, cx| dialog.read(cx).text(cx)), "flaky on Mondays");
    click(cx, "comment-remove");
    wait(cx, "the removal", |cx| {
        cx.update(|_, cx| comment::showing(cx).is_none())
    });
    assert_eq!(summary(&engine, id).comment, None);

    // Too long: the engine refuses and the dialog stays with the error.
    cx.update(|window, cx| comment::show(FlowRef { store: 0, id }, String::new(), window, cx));
    cx.run_until_parked();
    let dialog = cx.update(|_, cx| comment::showing(cx)).unwrap();
    let long = "x".repeat(10_001);
    cx.update(|window, cx| {
        let input = dialog.read(cx).input.clone();
        input.update(cx, |s, cx| s.set_value(long, window, cx));
    });
    cx.update(|_, cx| dialog.update(cx, |d, cx| d.save(cx)));
    wait(cx, "the refusal", |cx| {
        cx.update(|_, cx| dialog.read(cx).error.is_some())
    });
    assert!(cx.update(|_, cx| comment::showing(cx).is_some()));
    assert!(cx.update(|window, _| window.try_find(ElementId::Name("comment-error".into())).is_some()));
}

#[gpui_kit::test]
fn labels_pins_copies_and_deletes_act_on_the_selection(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let live = live(3);
    let _guard = live.runtime.enter();
    let ids = live.ids.clone();
    let rows = ids
        .iter()
        .map(|&id| sample::row_of(&summary(&live.engine, id)))
        .collect();
    let cx = open(cx, Some(live.engine.clone()), rows);
    let engine = live.engine.clone();
    select(cx, &[ids[0], ids[2]]);

    // Label ▸ Purple from the bulk menu: both, not the third.
    run_on(cx, ids[0], "Label › Purple");
    wait(cx, "the labels", |_| {
        summary(&engine, ids[2]).label == Some(FlowLabel::Purple)
    });
    assert_eq!(summary(&engine, ids[0]).label, Some(FlowLabel::Purple));
    assert_eq!(summary(&engine, ids[1]).label, None);
    // The palette's "Remove label from selected flows".
    cx.update(|window, cx| assert!(commands::run("label-none", window, cx)));
    wait(cx, "no label", |_| summary(&engine, ids[0]).label.is_none());

    // Pin.
    run_on(cx, ids[0], "Pin");
    wait(cx, "the pins", |_| summary(&engine, ids[2]).pinned);

    // Copy URLs and Copy as cURL: one line each, a blank line apart.
    run_on(cx, ids[0], "Copy URLs");
    wait(cx, "the URLs", |cx| {
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .is_some_and(|t| t.lines().count() == 2)
    });
    let urls = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert_eq!(urls, format!("{}?n=0\n{}?n=2", live.url, live.url));
    run_on(cx, ids[0], "Copy as cURL");
    wait(cx, "the commands", |cx| {
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .is_some_and(|t| t.starts_with("curl"))
    });
    let curls = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert_eq!(curls.split("\n\n").count(), 2, "{curls}");

    // Copy as Code from one row's menu.
    select(cx, &[ids[1]]);
    run_on(cx, ids[1], "Copy as Code › Python (requests)");
    wait(cx, "the snippet", |cx| {
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .is_some_and(|t| t.contains("import requests"))
    });

    // Delete 2 Flows: they go, with a toast.
    select(cx, &[ids[0], ids[2]]);
    run_on(cx, ids[2], "Delete 2 Flows");
    wait(cx, "the delete", |_| live_total(&engine) == 1);
    assert_eq!(toast(cx).as_deref(), Some("Deleted 2 flows"));
}

#[gpui_kit::test]
fn add_header_column_checks_the_name_and_the_limit(cx: &mut TestAppContext) {
    let cx = open(cx, None, rows_of(&[1]));
    // The column menu's item and the palette both open it.
    cx.update(|window, cx| assert!(commands::run("add-header-column", window, cx)));
    cx.run_until_parked();
    let dialog = cx.update(|_, cx| add_column::showing(cx)).expect("the dialog");
    click(cx, "add-column-save");
    assert_eq!(
        cx.update(|_, cx| dialog.read(cx).error.clone()).as_deref(),
        Some("Enter a header name, like x-request-id")
    );
    click(cx, "add-column-response");
    cx.simulate_input("X-Cache");
    click(cx, "add-column-save");
    assert!(cx.update(|_, cx| add_column::showing(cx)).is_none(), "added and closed");
    let prefs = cx.update(|_, cx| first(cx).read(cx).grid().read(cx).prefs().clone());
    assert_eq!(
        prefs.header_columns,
        [pm_model::HeaderColumn {
            part: BodyPart::Response,
            name: "x-cache".into()
        }]
    );
    // The same one again is refused.
    cx.dispatch_action(pm_widgets::flow_grid::AddHeaderColumn);
    cx.run_until_parked();
    let dialog = cx.update(|_, cx| add_column::showing(cx)).expect("the dialog again");
    cx.update(|_, cx| dialog.update(cx, |d, cx| d.set_part(BodyPart::Response, cx)));
    cx.simulate_input("x-cache");
    click(cx, "add-column-save");
    assert_eq!(
        cx.update(|_, cx| dialog.read(cx).error.clone()).as_deref(),
        Some("That column is already there, or there are 8 already")
    );
}

#[gpui_kit::test]
fn a_thousand_iteration_repeat_reports_correct_counts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let live = live(1);
    let _guard = live.runtime.enter();
    let id = live.ids[0];
    init(cx);
    let engine = live.engine.clone();
    let ws = cx.new(|cx| Workspace::new(Some(engine.clone()), ProxyStatus::default(), cx));
    cx.update(|cx| Workspace::set_global(ws, cx));
    let flow = FlowRef { store: 0, id };
    let fields = RepeatFields {
        iterations: "1000".into(),
        concurrency: "16".into(),
        delay: "0".into(),
        apply_rules: true,
    };
    let (view, cx) = cx.add_window_view(|window, cx| repeat::RepeatDialog::new(flow, fields, window, cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| view.read(cx).fields(cx).opts().iterations), 1000);
    click(cx, "repeat-start");
    assert!(cx.update(|_, cx| view.read(cx).is_live()));
    wait(cx, "the repeat to finish", |cx| {
        cx.update(|_, cx| view.read(cx).progress.as_ref().is_some_and(|p| p.finished))
    });
    let p = cx.update(|_, cx| view.read(cx).progress.clone()).unwrap();
    assert_eq!((p.done, p.total, p.failed), (1000, 1000, 0));
    assert_eq!(
        p.statuses,
        [StatusCount {
            status: Some(200),
            count: 1000
        }]
    );
    assert!(!p.cancelled && p.error.is_none());
    assert!(p.min_ms.is_some() && p.p50_ms <= p.p95_ms && p.p95_ms <= p.max_ms);
    assert!(!cx.update(|_, cx| view.read(cx).is_live()));
    // Each one is a new live flow marked as repeated.
    assert_eq!(live_total(&engine), 1001);
    let last = summary(&engine, p.last_flow.expect("a last flow"));
    assert_eq!(last.sent_by, Some(pm_model::SentBy::Repeat));
    // The summary is drawn: "1,000 / 1,000", "200 × 1,000", "Done.".
    for id in ["repeat-summary", "repeat-done", "repeat-statuses", "repeat-outcome"] {
        assert!(
            cx.update(|window, _| window.try_find(ElementId::Name(id.into())).is_some()),
            "{id}"
        );
    }
    assert_eq!(pm_view::workflow::done_line(&p), "1,000 / 1,000");
    assert_eq!(pm_view::workflow::status_chips(&p.statuses)[0].label, "200 × 1,000");
    assert_eq!(pm_view::workflow::outcome(&p), Some(("Done.".into(), false)));
}

#[gpui_kit::test]
fn stopping_a_repeat_says_stopped(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let live = live(1);
    let _guard = live.runtime.enter();
    init(cx);
    let ws = cx.new(|cx| Workspace::new(Some(live.engine.clone()), ProxyStatus::default(), cx));
    cx.update(|cx| Workspace::set_global(ws, cx));
    let flow = FlowRef {
        store: 0,
        id: live.ids[0],
    };
    let fields = RepeatFields {
        iterations: "10000".into(),
        concurrency: "1".into(),
        delay: "20".into(),
        apply_rules: false,
    };
    let (view, cx) = cx.add_window_view(|window, cx| repeat::RepeatDialog::new(flow, fields, window, cx));
    cx.update(|_, cx| view.update(cx, |d, cx| d.start(cx)));
    wait(cx, "some progress", |cx| {
        cx.update(|_, cx| view.read(cx).progress.as_ref().is_some_and(|p| p.done > 2))
    });
    click(cx, "repeat-cancel");
    wait(cx, "the stop", |cx| {
        cx.update(|_, cx| view.read(cx).progress.as_ref().is_some_and(|p| p.finished))
    });
    let p = cx.update(|_, cx| view.read(cx).progress.clone()).unwrap();
    assert!(p.cancelled && p.done < 10_000);
    assert_eq!(pm_view::workflow::outcome(&p), Some(("Stopped.".into(), false)));
    // Run Again is offered.
    assert_eq!(pm_view::workflow::start_label(Some(&p)), "Run Again");
}

#[gpui_kit::test]
fn palette_commands_follow_the_selection(cx: &mut TestAppContext) {
    let cx = open(cx, None, rows_of(&[1, 2, 3]));
    let available = |cx: &mut VisualTestContext, id: &str| cx.update(|_, cx| commands::is_available(id, cx));
    assert!(!available(cx, "compare") && !available(cx, "label-red") && !available(cx, "repeat"));
    assert!(available(cx, "add-header-column"));
    select(cx, &[1, 3]);
    assert!(available(cx, "compare") && available(cx, "label-red") && available(cx, "copy-code-go"));
    cx.update(|window, cx| assert!(commands::run("compare", window, cx)));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| compare::showing(cx)).is_some());
}
