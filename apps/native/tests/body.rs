//! The Body and Raw tabs (G4) driven like a user would, from injected
//! bodies (no engine): the viewer follows the body's kind and the choice
//! sticks per kind, the menus copy the right text into the test clipboard,
//! the filter's body terms are marked, ⌘F searches a CodeView, the JSON
//! tree filters, big bodies get their notes, and Escape stays inside an
//! editable editor. G5: images decode, zoom and copy, AVIF and native
//! viewers fall back to "Open externally" where they can't show, the HTML
//! Preview renders a copy with nothing remote, and a live gRPC stream
//! follows its newest message until one is picked.

use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div,
};
use gpui_kit::{InteractiveElement as _, prelude::FluentBuilder as _};
use pm_model::{BodyPart, ContentKind, FlowSummary, ProxyStatus, SidebarSnapshot, StorageStatus};
use pm_view::body::LOAD_LIMIT;
use pm_view::body::registry::ViewerId;
use pm_view::sample;
use pm_widgets::code_editor::CodeEditor;
use proxymate_native::bridge::keys::{self, BodyKey, DecodedBody, DecodedKey, FlowKey, Inspected};
use proxymate_native::bridge::stream::Latest;
use proxymate_native::features::body::{self, BodyPane};
use proxymate_native::features::flow_table::FlowTable;
use proxymate_native::features::inspector::{Inspector, RequestTab, ResponseTab};
use proxymate_native::shell::{self, MainWindow, Parts};
use proxymate_native::workspace::Workspace;

const JSON: &str = r#"{"user":{"id":12345678901234567890,"name":"alice","price":1.50},"tags":["admin","alice"]}"#;

fn flows() -> Vec<FlowSummary> {
    (0..5u32)
        .map(|id| {
            let mut f = sample::summary();
            f.id = id;
            f
        })
        .collect()
}

struct Win {
    workspace: Entity<Workspace>,
    table: Entity<FlowTable>,
    inspector: Entity<Inspector>,
}

fn open(cx: &mut TestAppContext) -> (Win, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        proxymate_native::prefs::init(None, cx);
        proxymate_native::features::register(cx);
    });
    let workspace = cx.new(|cx| {
        Workspace::new(
            None,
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
    let sidebar = cx.new(|_| Latest {
        value: Some(SidebarSnapshot::default()),
    });
    let ws = workspace.clone();
    let (_root, cx) = cx.add_window_view(|window, cx| {
        let rows = flows().iter().map(sample::row_of).collect();
        let table = cx.new(|cx| FlowTable::snapshot(rows, 5, cx));
        let parts = Parts {
            workspace: ws,
            storage,
            sidebar,
            engine: None,
        };
        let main = cx.new(|cx| MainWindow::new(parts, table, window, cx));
        shell::root(main, window, cx)
    });
    cx.run_until_parked();
    let main = cx.update(|_, cx| {
        shell::parts(cx)
            .and_then(|p| p.main.upgrade())
            .expect("the main window")
    });
    let (table, inspector) = cx.update(|_, cx| {
        let m = main.read(cx);
        (m.table().clone(), m.inspector().clone())
    });
    (
        Win {
            workspace,
            table,
            inspector,
        },
        cx,
    )
}

/// Shows flow `id` with a JSON response body of `bytes` on the Body tab.
fn inspect_body(w: &Win, cx: &mut VisualTestContext, id: u32, bytes: &[u8], captured: Option<u64>) {
    inspect_kind(w, cx, id, bytes, captured, ContentKind::Json, None, true);
}

/// Shows flow `id` with a response body of `kind` (sniffed as `mime`).
#[allow(clippy::too_many_arguments)]
fn inspect_kind(
    w: &Win,
    cx: &mut VisualTestContext,
    id: u32,
    bytes: &[u8],
    captured: Option<u64>,
    kind: ContentKind,
    mime: Option<&str>,
    finished: bool,
) {
    let mut detail = sample::detail();
    detail.id = id;
    let size = bytes.len() as u64;
    detail.response_body.size = captured.unwrap_or(size);
    detail.response_body.captured = captured.unwrap_or(size);
    detail.response_body.kind = kind;
    detail.response_body.mime = mime.map(str::to_owned);
    detail.response_body.complete = finished;
    let mut flow = flows().remove(id as usize);
    if !finished {
        flow.state = pm_model::FlowState::Active;
    }
    let max = captured.filter(|c| *c > LOAD_LIMIT).map(|_| LOAD_LIMIT);
    cx.update(|_, cx| {
        let caches = keys::caches(cx);
        let key = FlowKey::new(0, id);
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
        let body = Arc::new(DecodedBody {
            bytes: Arc::new(bytes.to_vec()),
            ..Default::default()
        });
        caches.decoded.update(cx, |c, cx| {
            c.set(
                DecodedKey {
                    flow: key,
                    part: BodyPart::Response,
                    max,
                },
                body,
                cx,
            )
        });
        caches.body.update(cx, |c, cx| {
            c.set(
                BodyKey {
                    flow: key,
                    part: BodyPart::Response,
                },
                Arc::new(bytes.to_vec()),
                cx,
            )
        });
        w.inspector.update(cx, |i, cx| {
            i.set_request_tab(RequestTab::Header, cx);
            i.set_response_tab(ResponseTab::Body, cx);
        });
        let grid = w.table.read(cx).grid().clone();
        grid.update(cx, |g, cx| g.select(Some(id), cx));
    });
    settle(cx);
}

/// Lets the body load, its viewer be prepared and drawn.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn pane(w: &Win, cx: &mut VisualTestContext) -> Entity<BodyPane> {
    cx.update(|_, cx| w.inspector.read(cx).body_pane(BodyPart::Response).clone())
}

fn pane_in(w: &Win, cx: &gpui_kit::App) -> Entity<BodyPane> {
    w.inspector.read(cx).body_pane(BodyPart::Response).clone()
}

fn state(w: &Win, cx: &mut VisualTestContext) -> serde_json::Value {
    let pane = pane(w, cx);
    cx.update(|_, cx| pane.read(cx).describe(cx))
}

/// ⌘ on macOS, Ctrl elsewhere, as the key bindings are.
fn primary(key: &str) -> String {
    format!("{}-{key}", if cfg!(target_os = "macos") { "cmd" } else { "ctrl" })
}

fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|c| c.text())
}

#[gpui_kit::test]
fn the_viewer_follows_the_kind_and_the_choice_sticks_per_kind(cx: &mut TestAppContext) {
    let (w, cx) = open(cx);
    inspect_body(&w, cx, 3, JSON.as_bytes(), None);
    let s = state(&w, cx);
    assert_eq!(s["viewer"], "json");
    assert_eq!(s["viewers"], serde_json::json!(["json", "json-tree", "text", "hex"]));
    assert_eq!(s["shown"], "code-editor", "{s}");
    let pretty = cx.update(|_, cx| pane_in(&w, cx).read(cx).surface().map(|s| s.text(cx).to_string()));
    assert!(
        pretty.unwrap().contains("\"id\": 12345678901234567890"),
        "re-indented, the 64-bit id exact"
    );
    // The dropdown picks the tree; the next JSON body opens in it too.
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(body::ChooseViewer {
                kind: ContentKind::Json,
                viewer: ViewerId::JsonTree,
            }),
            cx,
        )
    });
    settle(cx);
    assert_eq!(state(&w, cx)["shown"], "json-tree");
    inspect_body(&w, cx, 2, b"[1,2,3]", None);
    let s = state(&w, cx);
    assert_eq!(s["viewer"], "json-tree");
    assert_eq!(s["detail"]["rows"], 4, "the root and its three items");
    // Hex is always there.
    cx.update(|_, cx| body::choose(ContentKind::Json, ViewerId::Hex, cx));
    settle(cx);
    assert_eq!(state(&w, cx)["shown"], "hex");
    cx.update(|_, cx| body::choose(ContentKind::Json, ViewerId::Json, cx));
}

#[gpui_kit::test]
fn the_body_menu_copies_the_body_as_text_and_base64(cx: &mut TestAppContext) {
    let (w, cx) = open(cx);
    inspect_body(&w, cx, 3, JSON.as_bytes(), None);
    let menu = cx.update(|_, cx| pane_in(&w, cx).read(cx).menu(None, cx));
    assert_eq!(
        menu.labels(),
        [
            "Copy all",
            "Select all",
            "Find…",
            "—",
            "Copy body",
            "Copy body as Base64",
            "Save body…"
        ]
    );
    assert!(menu.copy_text("Copy all").unwrap().starts_with("{\n  \"user\": {"));
    cx.update(|window, cx| assert!(menu.run("Copy body", window, cx)));
    settle(cx);
    assert_eq!(clipboard(cx).as_deref(), Some(JSON));
    cx.update(|window, cx| assert!(menu.run("Copy body as Base64", window, cx)));
    settle(cx);
    assert_eq!(
        clipboard(cx).as_deref(),
        Some(pm_view::copy_formats::base64(JSON.as_bytes()).as_str())
    );
}

#[gpui_kit::test]
fn the_filters_body_terms_are_marked_and_stepped(cx: &mut TestAppContext) {
    let (w, cx) = open(cx);
    cx.update(|_, cx| w.workspace.update(cx, |ws, cx| ws.set_text("body:alice", cx)));
    inspect_body(&w, cx, 3, JSON.as_bytes(), None);
    let s = state(&w, cx);
    assert_eq!(s["detail"]["matches"], 2, "{s}");
    let surface = cx.update(|_, cx| pane_in(&w, cx).read(cx).surface().cloned()).unwrap();
    let proxymate_native::features::body::Surface::Editor(editor) = surface else {
        panic!("a small body is in the editor")
    };
    cx.update(|window, cx| editor.update(cx, |e, cx| e.step(true, window, cx)));
    assert_eq!(cx.update(|_, cx| editor.read(cx).current_match()), Some(0));
    cx.update(|window, cx| editor.update(cx, |e, cx| e.step(false, window, cx)));
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).current_match()),
        Some(1),
        "round to the last"
    );
    // The tree marks keys and values, and reveals what it steps to.
    cx.update(|_, cx| body::choose(ContentKind::Json, ViewerId::JsonTree, cx));
    settle(cx);
    let tree = cx.update(|_, cx| pane_in(&w, cx).read(cx).tree().cloned()).unwrap();
    assert_eq!(cx.update(|_, cx| tree.read(cx).hit_count()), 2);
    cx.update(|window, cx| tree.update(cx, |t, cx| t.step(false, window, cx)));
    let shown: Vec<String> = cx.update(|_, cx| tree.read(cx).rows().iter().map(|r| r.ptr.clone()).collect());
    assert!(
        shown.contains(&"/tags/1".to_owned()),
        "the last hit's array opened: {shown:?}"
    );
    // A JSONPath filter.
    cx.update(|window, cx| tree.update(cx, |t, cx| t.set_filter("$..id", window, cx)));
    assert_eq!(cx.update(|_, cx| tree.read(cx).filter_result().clone()), Ok(Some(1)));
    let first = cx.update(|_, cx| tree.read(cx).rows()[0].clone());
    assert_eq!(first.value_text(), "12345678901234567890");
    cx.update(|_, cx| body::choose(ContentKind::Json, ViewerId::Json, cx));
}

#[gpui_kit::test]
fn the_raw_tab_highlights_and_searches_with_cmd_f(cx: &mut TestAppContext) {
    let (w, cx) = open(cx);
    inspect_body(&w, cx, 3, JSON.as_bytes(), None);
    cx.update(|_, cx| w.inspector.update(cx, |i, cx| i.set_response_tab(ResponseTab::Raw, cx)));
    settle(cx);
    let raw = cx
        .update(|_, cx| w.inspector.read(cx).raw_view(BodyPart::Response).cloned())
        .expect("the raw view");
    let text = cx.update(|_, cx| raw.read(cx).text().to_string());
    assert!(text.starts_with("HTTP/2 200"), "{text}");
    assert!(text.ends_with(JSON));
    // ⌘F in the view opens its find bar rather than the flow search.
    cx.update(|window, cx| {
        let focus = gpui_kit::Focusable::focus_handle(raw.read(cx), cx);
        window.focus(&focus, cx);
    });
    cx.simulate_keystrokes(&primary("f"));
    settle(cx);
    assert!(cx.update(|_, cx| raw.read(cx).is_find_open()), "⌘F opened the find bar");
    cx.simulate_input("alice");
    settle(cx);
    assert_eq!(cx.update(|_, cx| raw.read(cx).match_count()), 2);
    assert_eq!(
        cx.update(|_, cx| raw.read(cx).current_match()),
        Some(0),
        "typing jumps to the first"
    );
    cx.simulate_keystrokes("enter");
    assert_eq!(cx.update(|_, cx| raw.read(cx).current_match()), Some(1));
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!cx.update(|_, cx| raw.read(cx).is_find_open()), "Escape closed it");
    // ⌘A then the menu's Copy copies everything, rows off screen included.
    cx.simulate_keystrokes(&primary("a"));
    assert!(cx.update(|_, cx| raw.read(cx).is_all_selected()));
    let selection = cx.update(|window, cx| raw.update(cx, |r, cx| r.selected_text(window, cx)));
    let menu = cx
        .update(|_, cx| w.inspector.read(cx).menu_for("raw:response", selection, cx))
        .unwrap();
    assert_eq!(menu.copy_text("Copy").map(str::len), Some(text.len()));
    assert!(menu.copy_text("Copy status line").unwrap().starts_with("HTTP/2 200"));
}

#[gpui_kit::test]
fn big_bodies_load_the_first_20_mb_until_load_all(cx: &mut TestAppContext) {
    let (w, cx) = open(cx);
    inspect_body(&w, cx, 3, JSON.as_bytes(), Some(LOAD_LIMIT + 1));
    assert!(cx.update(|window, _| window.try_find("large-body-note").is_some()));
    let pane = pane(&w, cx);
    cx.update(|_, cx| pane.update(cx, |p, cx| p.load_all(cx)));
    settle(cx);
    let s = state(&w, cx);
    assert_eq!(s["loadAll"], true);
    assert!(
        cx.update(|window, _| window.try_find("large-body-note").is_none()),
        "the note goes with Load all"
    );
}

/// An editable editor inside a parent that, like the inspector, turns
/// Escape into "back to the table".
struct EscapeHost {
    editor: Entity<CodeEditor>,
    escapes: usize,
}

gpui_kit::actions!(body_test, [Back]);

impl Render for EscapeHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("Host")
            .size_full()
            .on_action(cx.listener(|this, _: &Back, _, _| this.escapes += 1))
            .child(self.editor.clone())
            .when(false, |d| d)
    }
}

#[gpui_kit::test]
fn escape_stays_inside_an_editable_editor(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        pm_widgets::code_editor::init(cx);
        cx.bind_keys([gpui_kit::KeyBinding::new("escape", Back, Some("Host"))]);
    });
    for (read_only, swallowed) in [(false, true), (true, false)] {
        let (host, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                let mut e = CodeEditor::new("ed", "Editor", "json", read_only, window, cx);
                e.set_text("{\"a\": 1}".into(), window, cx);
                e
            });
            EscapeHost { editor, escapes: 0 }
        });
        cx.update(|window, cx| {
            let focus: FocusHandle = gpui_kit::Focusable::focus_handle(host.read(cx).editor.read(cx), cx);
            window.focus(&focus, cx);
        });
        cx.simulate_keystrokes("escape");
        let escapes = cx.update(|_, cx| host.read(cx).escapes);
        assert_eq!(escapes == 0, swallowed, "read only: {read_only}");
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 128]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Lets background decodes finish (they run on real threads).
fn settle_media(cx: &mut VisualTestContext) {
    for _ in 0..20 {
        settle(cx);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[gpui_kit::test]
fn an_image_decodes_zooms_and_copies(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (w, cx) = open(cx);
    inspect_kind(
        &w,
        cx,
        3,
        &png(30, 20),
        None,
        ContentKind::Image,
        Some("image/png"),
        true,
    );
    settle_media(cx);
    let s = state(&w, cx);
    assert_eq!(s["shown"], "image", "{s}");
    assert_eq!(s["detail"]["state"], "decoded", "{s}");
    let size = pm_view::flow::format_size(png(30, 20).len() as u64);
    assert_eq!(s["detail"]["info"], format!("30 × 20 px · PNG · {size}"));
    let image = cx.update(|_, cx| pane_in(&w, cx).read(cx).image().cloned()).unwrap();
    cx.update(|_, cx| image.update(cx, |i, cx| i.set_zoom(Some(1.0), cx)));
    cx.update(|_, cx| image.update(cx, |i, cx| i.step(true, cx)));
    assert_eq!(cx.update(|_, cx| image.read(cx).describe())["zoom"], "150%");
    cx.update(|_, cx| image.update(cx, |i, cx| i.set_zoom(Some(40.0), cx)));
    assert_eq!(
        cx.update(|_, cx| image.read(cx).describe())["zoom"],
        "1600%",
        "capped at 16×"
    );
    let menu = cx.update(|_, cx| pane_in(&w, cx).read(cx).menu(None, cx));
    assert_eq!(
        menu.labels(),
        [
            "Copy image",
            "Copy dimensions",
            "Save image…",
            "—",
            "Copy body",
            "Copy body as Base64",
            "Save body…"
        ]
    );
    assert!(!menu.is_enabled("Copy body"), "binary");
    cx.update(|window, cx| menu.run("Copy dimensions", window, cx));
    assert_eq!(clipboard(cx).as_deref(), Some("30 × 20"));
    cx.update(|window, cx| menu.run("Copy image", window, cx));
    settle_media(cx);
    let item = cx.read_from_clipboard().expect("a clipboard item");
    assert!(
        item.entries()
            .iter()
            .any(|e| matches!(e, gpui_kit::ClipboardEntry::Image(i) if i.format == gpui_kit::ImageFormat::Png)),
        "the image as PNG"
    );
}

#[gpui_kit::test]
fn avif_and_native_viewers_offer_open_externally(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (w, cx) = open(cx);
    let mut avif = vec![0, 0, 0, 24];
    avif.extend(b"ftypavif");
    avif.extend([0; 12]);
    avif.extend([0, 0, 0, 20]);
    avif.extend(b"ispe");
    avif.extend([0, 0, 0, 0, 0, 0, 0, 160, 0, 0, 0, 100]);
    inspect_kind(&w, cx, 3, &avif, None, ContentKind::Image, Some("image/avif"), true);
    settle_media(cx);
    let s = state(&w, cx);
    assert_eq!(s["detail"]["state"], "avif", "{s}");
    assert!(
        s["detail"]["info"].as_str().unwrap().starts_with("160 × 100 px · AVIF"),
        "{s}"
    );
    // No native views in a test window: the PDF says so and offers the file.
    inspect_kind(
        &w,
        cx,
        2,
        b"%PDF-1.4 not really",
        None,
        ContentKind::Pdf,
        Some("application/pdf"),
        true,
    );
    settle_media(cx);
    let s = state(&w, cx);
    assert_eq!(s["shown"], "native", "{s}");
    assert_eq!(s["detail"]["native"], false, "{s}");
    assert!(s["detail"]["info"].as_str().unwrap().starts_with("PDF"), "{s}");
    let menu = cx.update(|_, cx| pane_in(&w, cx).read(cx).menu(None, cx));
    assert!(menu.labels().contains(&"Save body…".to_owned()));
}

#[gpui_kit::test]
fn the_html_preview_renders_a_copy_with_nothing_remote(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (w, cx) = open(cx);
    cx.update(|_, cx| body::choose(ContentKind::Html, ViewerId::HtmlPreview, cx));
    let page = br#"<html><head><script src="http://x/a.js"></script></head><body onload="go()"><h1>Hi</h1><img src="http://x/i.png"><a href="https://x/">link</a></body></html>"#;
    inspect_kind(&w, cx, 3, page, None, ContentKind::Html, Some("text/html"), true);
    settle_media(cx);
    assert_eq!(state(&w, cx)["shown"], "html-preview");
    let doc = cx
        .update(|_, cx| {
            pane_in(&w, cx)
                .read(cx)
                .html()
                .and_then(|h| h.read(cx).document().cloned())
        })
        .expect("the safe copy");
    assert!(
        !doc.contains("http://x") && !doc.contains("https://x") && !doc.contains("onload"),
        "{doc}"
    );
    assert!(
        doc.contains("Content-Security-Policy") && doc.contains("<h1>Hi</h1>"),
        "{doc}"
    );
    cx.update(|_, cx| body::choose(ContentKind::Html, ViewerId::Html, cx));
}

#[gpui_kit::test]
fn a_live_grpc_stream_follows_its_newest_message_until_one_is_picked(cx: &mut TestAppContext) {
    let (w, cx) = open(cx);
    let mut decoded: pm_model::DecodedBody = serde_json::from_str(include_str!(
        "../../../crates/pm-testkit/fixtures/zoo/grpc-web.response.decoded.json"
    ))
    .unwrap();
    let one = decoded.messages[0].clone();
    decoded.messages = (0..3)
        .map(|i| pm_model::DecodedMessage {
            index: i,
            ..one.clone()
        })
        .collect();
    decoded.status = None;
    decoded.pending_bytes = 12;
    cx.update(|_, cx| {
        keys::caches(cx).proto.update(cx, |c, cx| {
            c.set(
                BodyKey {
                    flow: FlowKey::new(0, 3),
                    part: BodyPart::Response,
                },
                Arc::new(decoded.clone()),
                cx,
            )
        })
    });
    inspect_kind(&w, cx, 3, b"\0\0\0\0\x05hello", None, ContentKind::Grpc, None, false);
    let s = state(&w, cx);
    assert_eq!(s["shown"], "decoded", "{s}");
    assert_eq!(s["detail"]["live"], true, "{s}");
    assert_eq!(s["detail"]["shown"], 2, "the newest message: {s}");
    assert_eq!(s["detail"]["summary"], "gRPC-web · 3 messages · no schema");
    let view = cx.update(|_, cx| pane_in(&w, cx).read(cx).decoded().cloned()).unwrap();
    cx.update(|_, cx| view.update(cx, |v, cx| v.pick(0, cx)));
    assert_eq!(state(&w, cx)["detail"]["shown"], 0, "a pick sticks");
    let action = cx.update(|_, cx| view.read(cx).decode_as(Some("shop.v1.Order".into())));
    assert_eq!(action.part, BodyPart::Response);
    assert_eq!(action.message_type.as_deref(), Some("shop.v1.Order"));
    let tree = cx
        .update(|_, cx| view.read(cx).tree().cloned())
        .expect("the message's tree");
    assert!(cx.update(|_, cx| tree.read(cx).rows().len()) > 5);
}
