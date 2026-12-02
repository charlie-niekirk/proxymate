//! The main window's shell with the flow table (G1), its chrome (G2:
//! toolbar, sidebar, document tabs, filter bar, footer; the ⌘K palette)
//! and the inspector (G3: a decrypted flow with notes, an OpenAPI line and
//! rule badges on its TLS tab; a failed flow with its banner on Timing),
//! the stream panels (G6: a WebSocket's messages, badges, composer and an
//! edited message; an event stream's events and fields), the Rules
//! window (G7: groups, origin badges, a rule with every kind of action
//! form and a dry run), the Scripts window (G10: the list by kind, a
//! rewrite's dry run with its changed line, a view script's Where it
//! runs), the Breakpoint Editor and Compose (G8: header
//! tints, a removed header, a JSON body edited as a tree, a held message
//! as hex, Edit & Replay), the Settings window (G12: each of its eleven
//! pages from sample settings), and the Body tab with every text-family zoo
//! fixture (G4: JSON, JSON Tree, the 10 MB JSON in the CodeView, XML,
//! HTML, JS and CSS beautified, text, form, multipart, GraphQL, hex) and
//! every media and binary one (G5: PNG, JPEG with EXIF, animated GIF,
//! WebP, AVIF, ICO, BMP, a mislabelled PNG, SVG, MP4, MP3, PDF, WOFF2, the
//! HTML Preview, gRPC-web both ways, protobuf, MessagePack, CBOR),
//! rendered by gpui's real
//! offscreen renderer (Metal on macOS, WGPU on Linux; CI uses Mesa's
//! lavapipe) in both themes, from injected snapshots: no engine, no proxy.
//! The pane and row pixels must be their tokens, and each capture is
//! written to `target/native-snapshots/shell-<theme>.png` for review (CI
//! uploads them).
//!
//! It fails, rather than passing vacuously, when no renderer is available.
//! Its own harness (`harness = false`): the renderer wants the main thread.

fn main() {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    render::run();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    println!("render: skipped; gpui has no headless renderer on this platform");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod render {
    use std::path::PathBuf;
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, HeadlessAppContext, WindowBounds, WindowOptions, point, px, size};
    use pm_model::{
        AppCount, ContentGroup, ContentKind, DocumentInfo, DocumentKind, DomainNode, FlowLabel, FlowRow, FlowState,
        HostCount, HttpVersion, ProxyStatus, SaveProgress, Scheme, SentBy, SidebarSnapshot, StorageStatus, TlsStatus,
    };
    use pm_model::{AppliedRule, OperationMatch, Phase, RuleOrigin};
    use pm_theme::{Mode, Rgba};
    use pm_view::columns::{HEADER_HEIGHT, ROW_HEIGHT};
    use pm_view::sample;
    use proxymate_native::bridge::keys::{self, FlowKey, Inspected};
    use proxymate_native::bridge::stream::Latest;
    use proxymate_native::features::flow_table::FlowTable;
    use proxymate_native::features::inspector::{RequestTab, ResponseTab};
    use proxymate_native::shell::{self, MainWindow, Parts, filter_bar, tabs};
    use proxymate_native::workspace::{SaveJob, Workspace};

    const SIZE: (f32, f32) = (1200., 760.);

    fn context() -> HeadlessAppContext {
        let mut cx = HeadlessAppContext::with_platform(
            gpui_kit::platform::current_platform(true).text_system(),
            Arc::new(pm_widgets::Assets),
            gpui_kit::platform::current_headless_renderer,
        );
        cx.update(|cx| {
            gpui_kit::init(cx);
            proxymate_native::prefs::init(None, cx);
            proxymate_native::features::register(cx);
        });
        cx
    }

    /// Rows like the zoo's: every method, status class, state and badge.
    fn rows() -> Vec<FlowRow> {
        let methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"];
        let statuses = [Some(200), Some(304), Some(404), Some(500), Some(101), None];
        let hosts = ["api.example.com", "cdn.example.net", "localhost", "auth.example.org"];
        (0..60u32)
            .map(|i| {
                let i_ = i as usize;
                let state = match i % 11 {
                    5 => FlowState::Failed,
                    7 => FlowState::Active,
                    9 => FlowState::Tunnel,
                    _ => FlowState::Completed,
                };
                FlowRow(
                    i,
                    state,
                    if i % 4 == 2 { Scheme::Http } else { Scheme::Https },
                    methods[i_ % methods.len()].into(),
                    hosts[i_ % hosts.len()].into(),
                    if i % 4 == 2 { 3000 } else { 443 },
                    format!("/v1/items/{i}"),
                    if i % 3 == 0 { format!("page={i}") } else { String::new() },
                    statuses[i_ % statuses.len()],
                    ContentKind::Json,
                    Some(["Safari", "node", "Firefox"][i_ % 3].into()),
                    1_700_000_000_000.0 + i as f64 * 37.0,
                    Some(i * 13),
                    (i as u64 % 3) * 700,
                    i as u64 * 1500,
                    i % 6 == 0,
                    if i % 2 == 0 {
                        HttpVersion::Http2
                    } else {
                        HttpVersion::Http11
                    },
                    [
                        TlsStatus::Intercepted,
                        TlsStatus::Passthrough,
                        TlsStatus::None,
                        TlsStatus::LikelyPinned,
                    ][i_ % 4],
                    (i % 8 == 1).then(|| "GetViewer".into()),
                    [None, Some(SentBy::User), None, Some(SentBy::Agent)][i_ % 4],
                    i % 10 == 0,
                    (i % 9 == 4).then_some(5),
                    (i % 5 == 3).then_some(FlowLabel::Blue),
                    (i % 7 == 2).then(|| "check".into()),
                    vec![],
                )
            })
            .collect()
    }

    /// Apps and domains like a browsing session's.
    fn sidebar() -> SidebarSnapshot {
        let app = |name: &str, count| AppCount {
            name: name.into(),
            bundle_id: None,
            has_icon: false,
            remote: false,
            count,
        };
        SidebarSnapshot {
            store: 0,
            total: 60,
            apps: vec![app("Firefox", 20), app("node", 20), app("Safari", 20)],
            domains: vec![
                DomainNode {
                    domain: "example.com".into(),
                    count: 45,
                    hosts: vec![
                        HostCount {
                            host: "api.example.com".into(),
                            count: 30,
                        },
                        HostCount {
                            host: "cdn.example.net".into(),
                            count: 15,
                        },
                    ],
                },
                DomainNode {
                    domain: "localhost".into(),
                    count: 15,
                    hosts: vec![],
                },
            ],
        }
    }

    fn snapshot_dir() -> PathBuf {
        // `target/tmp` is Cargo's scratch dir for integration tests; its
        // sibling holds the captures (CARGO_TARGET_DIR is honoured).
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("../native-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn assert_pixel(image: &image::RgbaImage, scale: f32, at: (f32, f32), want: Rgba, what: &str) {
        let (x, y) = ((at.0 * scale) as u32, (at.1 * scale) as u32);
        let px = image.get_pixel(x, y).0;
        let got = [px[0], px[1], px[2]];
        let want = [want.r, want.g, want.b].map(|c| (c * 255.0).round() as i32);
        let close = (0..3).all(|i| (got[i] as i32 - want[i]).abs() <= 3);
        assert!(close, "{what} at {at:?}: got {got:?}, want {want:?}");
    }

    /// `fg` (maybe translucent, like `--pane-row-alt`) composited over `bg`.
    fn over(fg: Rgba, bg: Rgba) -> Rgba {
        let mix = |f: f32, b: f32| f * fg.a + b * (1. - fg.a);
        Rgba {
            r: mix(fg.r, bg.r),
            g: mix(fg.g, bg.g),
            b: mix(fg.b, bg.b),
            a: 1.,
        }
    }

    fn shell_renders(mode: Mode) {
        let mut cx = context();
        cx.update(|cx| {
            use proxymate_native::prefs::{self, Appearance};
            let forced = if mode.is_dark() {
                Appearance::Dark
            } else {
                Appearance::Light
            };
            prefs::update(cx, |p| p.appearance = forced);
            pm_theme::kit::apply(mode, cx);
        });
        let handle = cx
            .update(|cx| {
                let storage = cx.new(|_| Latest {
                    value: Some(StorageStatus {
                        flows: 1234,
                        pinned: 3,
                        disk_bytes: 5 << 20,
                        unrecorded: 12,
                        ..Default::default()
                    }),
                });
                let sidebar = cx.new(|_| Latest { value: Some(sidebar()) });
                let proxy = ProxyStatus {
                    listening: Some("127.0.0.1:9090".into()),
                    recording: true,
                    ..Default::default()
                };
                let workspace = cx.new(|cx| {
                    let mut ws = Workspace::new(None, proxy, cx);
                    ws.documents = vec![DocumentInfo {
                        store: 1,
                        kind: DocumentKind::Har,
                        name: "checkout.har".into(),
                        path: "/tmp/checkout.har".into(),
                        flows: 42,
                    }];
                    ws.filter.content = vec![ContentGroup::Json];
                    ws.filter.client = Some("Safari".into());
                    ws.set_save(
                        Some(SaveJob::new(
                            "Saving session",
                            SaveProgress {
                                done: 60,
                                total: 60,
                                finished: true,
                                error: None,
                                path: "/tmp/Proxymate 2026-11-20 10.00.proxymate".into(),
                            },
                        )),
                        cx,
                    );
                    ws
                });
                Workspace::set_global(workspace.clone(), cx);
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(SIZE.0), px(SIZE.1)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                };
                cx.open_window(options, |window, cx| {
                    let table = cx.new(|cx| FlowTable::snapshot(rows(), 60, cx));
                    let parts = Parts {
                        workspace,
                        storage,
                        sidebar,
                        engine: None,
                    };
                    let view = cx.new(|cx| MainWindow::new(parts, table, window, cx));
                    cx.new(|cx| shell::root(view, window, cx))
                })
            })
            .expect("open the window");
        // Let the rows load, then select row 1 (flow #2).
        cx.run_until_parked();
        cx.update(|cx| {
            let table = proxymate_native::features::flow_table::first(cx).expect("a table");
            let grid = table.read(cx).grid().clone();
            grid.update(cx, |g, cx| g.select_index(1, cx));
        });
        cx.run_until_parked();
        let scale = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.scale_factor()
            })
            .unwrap();
        let image = cx
            .capture_screenshot(handle.into())
            .expect("gpui's offscreen renderer must be available");
        let name = if mode.is_dark() { "dark" } else { "light" };
        let path = snapshot_dir().join(format!("shell-{name}.png"));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());

        let t = mode.tokens();
        let main_x = shell::SIDEBAR_WIDTH + 40.;
        assert_pixel(&image, scale, (main_x, 8.), t.pane_toolbar, "toolbar");
        // The table: its header, then rows 0 (plain), 1 (selected) and 3 (odd),
        // sampled in the # column's empty left part.
        // The document tabs (a document is open) and the filter bar.
        let tabs_y = shell::TOOLBAR_HEIGHT;
        assert_pixel(
            &image,
            scale,
            (main_x + 400., tabs_y + 4.),
            t.pane_toolbar,
            "document tabs",
        );
        let bar_y = tabs_y + tabs::TABS_HEIGHT;
        assert_pixel(&image, scale, (main_x + 380., bar_y + 4.), t.pane_toolbar, "filter bar");
        // The All protocol chip is on; JSON is the content chip on.
        assert_pixel(
            &image,
            scale,
            (shell::SIDEBAR_WIDTH + 11., bar_y + filter_bar::BAR_HEIGHT / 2.),
            over(t.primary_chip_bg, t.pane_toolbar),
            "the All protocol chip",
        );
        let top = bar_y + filter_bar::BAR_HEIGHT;
        let row_y = |i: f32| top + HEADER_HEIGHT + ROW_HEIGHT * i + ROW_HEIGHT / 2.;
        let x = shell::SIDEBAR_WIDTH + 6.;
        assert_pixel(
            &image,
            scale,
            (x, top + HEADER_HEIGHT / 2.),
            over(t.pane_header, t.pane_table),
            "table header",
        );
        assert_pixel(&image, scale, (x, row_y(0.)), t.pane_table, "row 0");
        assert_pixel(
            &image,
            scale,
            (x, row_y(1.)),
            over(t.selection_bg, t.pane_table),
            "selected row 1",
        );
        assert_pixel(
            &image,
            scale,
            (x, row_y(3.)),
            over(t.pane_row_alt, t.pane_table),
            "odd row 3",
        );
        // The inspector placeholder under the table's 58%.
        let content = SIZE.1 - top - shell::FOOTER_HEIGHT;
        assert_pixel(
            &image,
            scale,
            (main_x, top + content * shell::TABLE_SHARE + 40.),
            t.background,
            "inspector",
        );
        assert_pixel(&image, scale, (main_x + 300., SIZE.1 - 3.), t.pane_toolbar, "footer");
        if !cfg!(target_os = "macos") {
            // macOS leaves the sidebar clear for the vibrancy behind the window.
            // Under the sections, above the filter box at the bottom.
            assert_pixel(&image, scale, (4., SIZE.1 - 60.), t.sidebar, "sidebar");
        }

        inspector_renders(&mut cx, handle.into(), scale, mode, top, content);
        stream_renders(&mut cx, handle.into(), scale, mode);

        // The ⌘K palette over the shell, with the commands G2 registers.
        cx.update_window(handle.into(), |_, window, cx| {
            proxymate_native::features::commands::open_palette(window, cx)
        })
        .unwrap();
        for _ in 0..30 {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
        let image = cx.capture_screenshot(handle.into()).expect("a palette frame");
        let path = snapshot_dir().join(format!("palette-{name}.png"));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
        palette_checks(&image, scale, &t);
    }

    /// Shows `flow` (with `detail`) in the inspector by putting it in the
    /// cache and selecting its row.
    fn inspect(
        cx: &mut HeadlessAppContext,
        flow: pm_model::FlowSummary,
        detail: pm_model::FlowDetail,
        tabs: (RequestTab, ResponseTab),
        operation: Option<pm_model::OperationMatch>,
    ) {
        cx.update(|cx| {
            let caches = keys::caches(cx);
            let key = FlowKey::new(0, flow.id);
            let id = flow.id;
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
            caches.operation.update(cx, |c, cx| c.set(key, operation, cx));
            let inspector = shell::parts(cx)
                .and_then(|p| p.inspector.upgrade())
                .expect("the inspector");
            inspector.update(cx, |i, cx| {
                i.set_request_tab(tabs.0, cx);
                i.set_response_tab(tabs.1, cx);
            });
            let table = proxymate_native::features::flow_table::first(cx).expect("a table");
            let grid = table.read(cx).grid().clone();
            grid.update(cx, |g, cx| g.select(Some(id), cx));
        });
        cx.run_until_parked();
    }

    fn capture(cx: &mut HeadlessAppContext, handle: gpui_kit::AnyWindowHandle, file: String) -> image::RgbaImage {
        for _ in 0..3 {
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
        let image = cx.capture_screenshot(handle).expect("an inspector frame");
        let path = snapshot_dir().join(file);
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
        image
    }

    fn inspector_renders(
        cx: &mut HeadlessAppContext,
        handle: gpui_kit::AnyWindowHandle,
        scale: f32,
        mode: Mode,
        top: f32,
        content: f32,
    ) {
        let t = mode.tokens();
        let name = if mode.is_dark() { "dark" } else { "light" };
        // Under the table's 58%, its 1 px border and the 5 px handle.
        let inspector_top = top + content * shell::TABLE_SHARE + 6.;

        // A decrypted flow with a label, a comment, an OpenAPI operation and
        // two rules, on the TLS tab.
        let mut flow = sample::summary();
        flow.id = 1;
        flow.label = Some(FlowLabel::Blue);
        flow.comment = Some("check the page size".into());
        let mut detail = sample::detail();
        detail.id = 1;
        detail.rules.applied = vec![
            AppliedRule {
                rule_id: "r1".into(),
                name: "Mock users".into(),
                origin: RuleOrigin::User,
                phase: Phase::Response,
            },
            AppliedRule {
                rule_id: "r2".into(),
                name: "Slow down".into(),
                origin: RuleOrigin::Agent {
                    client: "claude".into(),
                    session: None,
                    created_at_ms: 0.,
                },
                phase: Phase::Request,
            },
        ];
        detail.rules.mocked = true;
        let operation = OperationMatch {
            spec_id: 1,
            spec_name: "Users API".into(),
            operation_id: Some("listUsers".into()),
            summary: Some("List the users, a page at a time".into()),
            method: "GET".into(),
            path: "/v1/users".into(),
        };
        inspect(
            cx,
            flow,
            detail,
            (RequestTab::Header, ResponseTab::Tls),
            Some(operation),
        );
        let image = capture(cx, handle, format!("inspector-{name}.png"));
        // The URL bar (its plain background between the URL and the pills).
        assert_pixel(&image, scale, (700., inspector_top + 16.), t.background, "the URL bar");
        // The first rule badge, under the URL bar (32), notes (24) and
        // OpenAPI line (24), above its text.
        assert_pixel(
            &image,
            scale,
            (300., inspector_top + 80. + 6.),
            over(t.rule_bg, t.background),
            "a rule badge",
        );

        // A failed flow: the banner above the Timing tab.
        let mut failed = sample::summary();
        failed.id = 5;
        failed.state = FlowState::Failed;
        failed.status = None;
        failed.resp_size = 0;
        let mut detail = sample::detail();
        detail.id = 5;
        detail.response = None;
        detail.error = Some("connecting to api.example.com:443 timed out".into());
        detail.error_kind = Some(pm_model::ErrorKind::Timeout);
        inspect(cx, failed, detail, (RequestTab::Raw, ResponseTab::Timing), None);
        let image = capture(cx, handle, format!("inspector-failed-{name}.png"));
        // The Response pane starts past the Request pane's half and the
        // 5 px handle; its banner is under the URL bar and the tab strip.
        let response_left = shell::SIDEBAR_WIDTH + (SIZE.0 - shell::SIDEBAR_WIDTH) * 0.5 + 5.;
        assert_pixel(
            &image,
            scale,
            (response_left + 320., inspector_top + 64. + 3.),
            over(t.s_5xx_bg, t.background),
            "the failure banner",
        );
    }

    /// Where element `id` was drawn.
    fn bounds_of(
        cx: &mut HeadlessAppContext,
        handle: gpui_kit::AnyWindowHandle,
        id: &'static str,
    ) -> (f32, f32, f32, f32) {
        cx.update_window(handle, |_, window, _| {
            let b = window.find(id).bounds();
            (
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width),
                f32::from(b.size.height),
            )
        })
        .unwrap()
    }

    /// The stream panels (G6), with the table shrunk so the inspector has
    /// room: an open WebSocket with its flags, the selected edited message
    /// and the composer; then an event stream with an event's fields.
    fn stream_renders(cx: &mut HeadlessAppContext, handle: gpui_kit::AnyWindowHandle, scale: f32, mode: Mode) {
        use proxymate_native::bridge::keys::{PageKey, SseListKey, WsListKey, WsPayloadKey};
        use proxymate_native::features::inspector::streams::StreamPanel;

        let t = mode.tokens();
        let name = if mode.is_dark() { "dark" } else { "light" };
        let main = cx.update(|cx| {
            shell::parts(cx)
                .and_then(|p| p.main.upgrade())
                .expect("the main window")
        });
        cx.update(|cx| main.update(cx, |m, cx| m.set_table_share(0.2, cx)));
        let panel = |cx: &mut HeadlessAppContext| -> gpui_kit::Entity<StreamPanel> {
            cx.update(|cx| {
                let inspector = shell::parts(cx)
                    .and_then(|p| p.inspector.upgrade())
                    .expect("the inspector");
                inspector.read(cx).stream_panel(cx).expect("a stream panel")
            })
        };

        // A WebSocket: every kind of message, open, message 4 (edited) selected.
        let messages = sample::ws_messages();
        cx.update(|cx| {
            let caches = keys::caches(cx);
            let flow = FlowKey::new(0, 6);
            let list = WsListKey {
                flow,
                direction: None,
                text: String::new(),
            };
            caches.ws_head.update(cx, |c, cx| {
                c.set(list.clone(), Arc::new(sample::ws_page(&messages, true)), cx)
            });
            let page = PageKey {
                list,
                page: 0,
                dropped: 0,
            };
            caches
                .ws_rows
                .update(cx, |c, cx| c.set(page, Arc::new(messages.clone()), cx));
            let payload = WsPayloadKey {
                flow,
                index: 4,
                original: false,
            };
            caches.ws_payload.update(cx, |c, cx| {
                c.set(payload, Some(Arc::new(br#"{"price":999}"#.to_vec())), cx)
            });
        });
        inspect(
            cx,
            sample::ws_summary(),
            sample::ws_detail(),
            (RequestTab::Header, ResponseTab::Header),
            None,
        );
        let ws = panel(cx);
        cx.update(|cx| ws.update(cx, |p, cx| p.select_index(4, cx)));
        cx.run_until_parked();
        let image = capture(cx, handle, format!("websocket-{name}.png"));
        let (x, y, w, h) = bounds_of(cx, handle, "stream-toolbar");
        assert_pixel(
            &image,
            scale,
            (x + w * 0.45, y + h / 2.),
            t.pane_toolbar,
            "the stream toolbar",
        );
        // The list follows its end; the badges say where rows 3 and 4 are.
        let (x, _, _, _) = bounds_of(cx, handle, "stream-list");
        let (_, ey, _, eh) = bounds_of(cx, handle, "ws-flag-12");
        assert_pixel(
            &image,
            scale,
            (x + 3., ey + eh / 2.),
            over(t.selection_bg, t.pane_table),
            "the selected message",
        );
        let (_, _, w, _) = bounds_of(cx, handle, "stream-list");
        assert_pixel(
            &image,
            scale,
            (x + w - 4., ey + eh / 2.),
            over(t.selection_bg, t.pane_table),
            "the selection's full width",
        );
        let (fx, fy, _, fh) = bounds_of(cx, handle, "ws-flag-9");
        assert_pixel(
            &image,
            scale,
            (fx + 1., fy + fh / 2.),
            over(t.diff_add_bg, over(t.pane_row_alt, t.pane_table)),
            "the Injected badge",
        );
        let (x, y, w, _) = bounds_of(cx, handle, "ws-composer");
        assert_pixel(&image, scale, (x + w * 0.6, y + 3.), t.pane_toolbar, "the composer");
        let (x, y, w, _) = bounds_of(cx, handle, "ws-edited-bar");
        assert_pixel(
            &image,
            scale,
            (x + w * 0.5, y + 2.),
            t.background,
            "the edited message's bar",
        );

        // An event stream, event 1 selected.
        let events = sample::sse_events();
        cx.update(|cx| {
            let caches = keys::caches(cx);
            let list = SseListKey {
                flow: FlowKey::new(0, 7),
                text: String::new(),
            };
            caches.sse_head.update(cx, |c, cx| {
                c.set(list.clone(), Arc::new(sample::sse_page(&events, true)), cx)
            });
            let page = PageKey {
                list,
                page: 0,
                dropped: 0,
            };
            caches
                .sse_rows
                .update(cx, |c, cx| c.set(page, Arc::new(events.clone()), cx));
        });
        inspect(
            cx,
            sample::sse_summary(),
            sample::sse_detail(),
            (RequestTab::Header, ResponseTab::Header),
            None,
        );
        let sse = panel(cx);
        cx.update(|cx| sse.update(cx, |p, cx| p.select_index(1, cx)));
        cx.run_until_parked();
        let image = capture(cx, handle, format!("sse-{name}.png"));
        let (x, y, w, h) = bounds_of(cx, handle, "stream-toolbar");
        assert_pixel(
            &image,
            scale,
            (x + w * 0.45, y + h / 2.),
            t.pane_toolbar,
            "the SSE toolbar",
        );
        let (x, y, _, _) = bounds_of(cx, handle, "stream-list");
        assert_pixel(
            &image,
            scale,
            (x + 3., y + 22. + 22. + 11.),
            over(t.selection_bg, t.pane_table),
            "the selected event",
        );
        assert_pixel(&image, scale, (x + 3., y + 22. + 11.), t.pane_table, "event 0");
        cx.update(|cx| main.update(cx, |m, cx| m.set_table_share(shell::TABLE_SHARE, cx)));
        cx.run_until_parked();
    }

    /// The palette's panel is drawn in the popover colour, centred under
    /// the toolbar.
    fn palette_checks(image: &image::RgbaImage, scale: f32, t: &pm_theme::Tokens) {
        // The panel's left padding (520 px wide, centred, 80 px down).
        let x = (SIZE.0 - 520.) / 2. + 6.;
        let px = image.get_pixel((x * scale) as u32, (300. * scale) as u32).0;
        let close = |want: pm_theme::Rgba| {
            let want = [want.r, want.g, want.b].map(|c| (c * 255.0).round() as i32);
            (0..3).all(|i| (px[i] as i32 - want[i]).abs() <= 3)
        };
        assert!(
            close(t.background) || close(t.popover),
            "palette panel at ({x}, 300): got {:?}, want the background or popover token",
            &px[..3]
        );
    }

    /// Rules in a group and out of one, from the user, a preset and an
    /// agent; the agent's rule selected, with a form for many action kinds
    /// and a matched dry run.
    fn rule_book() -> pm_model::RuleBook {
        use pm_model::{Action, MapLocalSource, Pattern, PresetKind, Rule, RuleGroup, WsOp};
        use pm_view::rules::{default_action, new_rule};
        let rule = |id: &str, name: &str, origin, group: Option<&str>, enabled| Rule {
            id: id.into(),
            name: name.into(),
            enabled,
            origin,
            group: group.map(Into::into),
            ..new_rule()
        };
        let mut agent = rule(
            "r-agent",
            "Mock the cart",
            RuleOrigin::Agent {
                client: "claude-code".into(),
                session: None,
                created_at_ms: 0.,
            },
            None,
            true,
        );
        agent.matcher.methods = vec!["GET".into(), "POST".into()];
        agent.matcher.host = Some(Pattern::glob("*.example.com"));
        agent.matcher.path = Some(Pattern::exact("/v1/cart"));
        agent.actions = vec![
            Action::MapLocal {
                source: MapLocalSource::Inline {
                    body: "{\"items\": []}".into(),
                },
                status: 200,
                headers: vec![],
                content_type: Some("application/json".into()),
            },
            default_action("JsonSet").unwrap(),
            Action::WsMessage {
                direction: None,
                filter: None,
                op: WsOp::Drop,
            },
            default_action("ServeFrom").unwrap(),
            default_action("Comment").unwrap(),
        ];
        let mut preset = rule(
            "r-preset",
            "Map Local · GET api.example.com/v1/users",
            RuleOrigin::Preset {
                preset: PresetKind::MapLocal,
            },
            None,
            true,
        );
        preset.actions = vec![default_action("MapLocal").unwrap()];
        let mut off = rule("r-off", "Slow 3G", RuleOrigin::User, Some("g1"), false);
        off.actions = vec![default_action("Throttle").unwrap()];
        let mut on = rule("r-on", "Strip cookies", RuleOrigin::User, Some("g1"), true);
        on.actions = vec![default_action("RemoveHeader").unwrap()];
        pm_model::RuleBook {
            rules: vec![agent, preset, off, on],
            groups: vec![RuleGroup {
                id: "g1".into(),
                name: "Ticket 42".into(),
                enabled: true,
                order: 1,
                origin: RuleOrigin::User,
            }],
        }
    }

    fn rules_renders(mode: Mode) {
        use proxymate_native::features::rules::form::TestState;
        use proxymate_native::features::rules::window::{LIST_WIDTH, RulesWindow, Target};

        let mut cx = context();
        cx.update(|cx| {
            use proxymate_native::prefs::{self, Appearance};
            prefs::update(cx, |p| {
                p.appearance = if mode.is_dark() {
                    Appearance::Dark
                } else {
                    Appearance::Light
                }
            });
            pm_theme::kit::apply(mode, cx);
        });
        let handle = cx
            .update(|cx| {
                let book = proxymate_native::bridge::rule_book(cx);
                book.update(cx, |b, _| b.value = Some(rule_book()));
                let settings = keys::rules_caches(cx).settings;
                settings.update(cx, |c, cx| c.set((), pm_model::RuleSettings::default(), cx));
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(SIZE.0), px(SIZE.1)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                };
                cx.open_window(options, |window, cx| {
                    let view = cx.new(|cx| {
                        let mut w = RulesWindow::new(book, None, window, cx);
                        w.go(Target::Rule("r-agent".into()), window, cx);
                        w
                    });
                    cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                })
            })
            .expect("open the Rules window");
        cx.run_until_parked();
        let form = cx
            .update_window(handle.into(), |root, _, cx| {
                let root = root.downcast::<gpui_kit::base::Root>().unwrap();
                let view = root.read(cx).view().clone().downcast::<RulesWindow>().unwrap();
                view.read(cx).form().cloned()
            })
            .unwrap()
            .expect("the agent rule's form");
        cx.update(|cx| {
            form.update(cx, |f, cx| {
                let request = pm_model::RequestHead {
                    method: "GET".into(),
                    url: "https://api.example.com/v1/cart".into(),
                    version: pm_model::HttpVersion::Http11,
                    headers: vec![],
                };
                f.set_test(
                    TestState {
                        result: Some(pm_model::RuleTestResult {
                            matched: true,
                            mismatch: None,
                            response_matched: Some(true),
                            request,
                            request_body: None,
                            response: None,
                            response_body: None,
                            notes: vec!["Answered by Map Local; the upstream isn't contacted.".into()],
                            request_body_truncated: false,
                            response_body_truncated: false,
                        }),
                        error: None,
                        busy: false,
                    },
                    cx,
                );
            });
        });
        let scale = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.scale_factor()
            })
            .unwrap();
        let name = if mode.is_dark() { "dark" } else { "light" };
        let image = capture(&mut cx, handle.into(), format!("rules-{name}.png"));
        let t = mode.tokens();
        // The form's pane: its plain background right of the name field
        // (left of G9's Edit visually button).
        assert_pixel(&image, scale, (SIZE.0 - 170., 75.), t.background, "the form");
        // The list: its tinted background, a selected row and a group header.
        let list = over(
            Rgba {
                a: t.muted.a * 0.2,
                ..t.muted
            },
            t.background,
        );
        assert_pixel(&image, scale, (LIST_WIDTH / 2., SIZE.1 - 90.), list, "the rule list");
        let column = |want: Rgba| {
            (60..SIZE.1 as u32 - 60).any(|y| {
                let px = image.get_pixel((4. * scale) as u32, (y as f32 * scale) as u32).0;
                let want = [want.r, want.g, want.b].map(|c| (c * 255.0).round() as i32);
                (0..3).all(|i| (px[i] as i32 - want[i]).abs() <= 3)
            })
        };
        assert!(column(over(t.selection_bg, list)), "a selected rule row");
        assert!(
            column(over(
                Rgba {
                    a: t.muted.a * 0.6,
                    ..t.muted
                },
                list
            )),
            "a group header"
        );
    }

    /// The Scripts window (G10): the list grouped by kind (an agent's
    /// script badged), a rewrite script's dry run with its before and after
    /// (the added header tinted), and a view script's "Where it runs" with
    /// its test views, in each theme.
    fn scripts_renders(mode: Mode) {
        use pm_model::{RequestHead, Script, ScriptKind, ScriptTestResult, ScriptView, ScriptViewKind};
        use proxymate_native::features::scripts::form::{Tab, TestState};
        use proxymate_native::features::scripts::window::{LIST_WIDTH, ScriptsWindow, Target};

        let mut cx = context();
        cx.update(|cx| {
            use proxymate_native::prefs::{self, Appearance};
            prefs::update(cx, |p| {
                p.appearance = if mode.is_dark() {
                    Appearance::Dark
                } else {
                    Appearance::Light
                }
            });
            pm_theme::kit::apply(mode, cx);
        });
        let script = |id: &str, name: &str, kind: ScriptKind, origin: RuleOrigin| Script {
            id: id.into(),
            origin,
            updated_at_ms: 1.0,
            ..pm_view::scripts::new_script(
                kind,
                Some(name),
                pm_core::Engine::script_templates()
                    .iter()
                    .find(|t| t.kind == kind)
                    .map_or("", |t| t.source),
            )
        };
        let list = vec![
            script("v1", "Decode base64 JSON field", ScriptKind::View, RuleOrigin::User),
            script("r1", "Add a header", ScriptKind::Rewrite, RuleOrigin::User),
            script(
                "r2",
                "Strip tracking",
                ScriptKind::Rewrite,
                RuleOrigin::Agent {
                    client: "Claude".into(),
                    session: None,
                    created_at_ms: 0.0,
                },
            ),
            script("m1", "Mock JSON", ScriptKind::Mock, RuleOrigin::User),
        ];
        let name = if mode.is_dark() { "dark" } else { "light" };
        let t = mode.tokens();
        let head = |headers: Vec<(&str, &str)>| RequestHead {
            method: "GET".into(),
            url: "https://api.example.com/v1/cart".into(),
            version: HttpVersion::Http11,
            headers: headers
                .into_iter()
                .map(|(n, v)| pm_model::Header {
                    name: n.into(),
                    value: v.into(),
                })
                .collect(),
        };
        for (target, file) in [("r1", "scripts-rewrite"), ("v1", "scripts-view")] {
            let entries = list.clone();
            let (handle, view) = open_offscreen(&mut cx, move |window, cx| {
                let scripts = proxymate_native::bridge::scripts(cx);
                scripts.update(cx, |l, _| l.value = Some(entries));
                cx.new(|cx| {
                    let mut w = ScriptsWindow::new(scripts, window, cx);
                    w.go(Target::Script(target.into()), window, cx);
                    w
                })
            });
            let form = cx
                .update(|cx| view.read(cx).form().cloned())
                .expect("the script's form");
            let result = if target == "r1" {
                ScriptTestResult {
                    kind: ScriptKind::Rewrite,
                    error: None,
                    request_before: Some(head(vec![("accept", "*/*")])),
                    request_body_before: None,
                    request: Some(head(vec![("accept", "*/*"), ("x-proxymate", "1")])),
                    request_body: None,
                    response_before: None,
                    response_body_before: None,
                    response: None,
                    response_body: None,
                    views: vec![],
                    console: vec![],
                    duration_ms: 0.4,
                    notes: vec!["The script doesn't export onResponse.".into()],
                }
            } else {
                ScriptTestResult {
                    kind: ScriptKind::View,
                    error: None,
                    request_before: None,
                    request_body_before: None,
                    request: None,
                    request_body: None,
                    response_before: None,
                    response_body_before: None,
                    response: None,
                    response_body: None,
                    views: vec![ScriptView {
                        title: "data.payload".into(),
                        kind: ScriptViewKind::Json,
                        text: Some("{\n  \"user\": \"ada\",\n  \"id\": 12345678901234567890\n}".into()),
                        base64: None,
                        mime: None,
                        truncated: false,
                    }],
                    console: vec![],
                    duration_ms: 0.2,
                    notes: vec![],
                }
            };
            cx.update(|cx| {
                form.update(cx, |f, cx| {
                    f.set_test(
                        TestState {
                            busy: false,
                            result: Some(result),
                            error: None,
                        },
                        cx,
                    );
                    if target == "v1" {
                        f.set_tab(Tab::Runs, cx);
                    }
                });
            });
            let scale = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    window.scale_factor()
                })
                .unwrap();
            let image = capture(&mut cx, handle, format!("{file}-{name}.png"));
            let list_bg = over(
                Rgba {
                    a: t.muted.a * 0.2,
                    ..t.muted
                },
                t.background,
            );
            assert_pixel(
                &image,
                scale,
                (LIST_WIDTH / 2., SIZE.1 - 30.),
                list_bg,
                "the script list",
            );
            assert!(
                has_pixel(&image, scale, 4..12, 60..400, over(t.selection_bg, list_bg)),
                "a selected script row"
            );
            if target == "r1" {
                // The added header's line in "Request after".
                assert!(
                    has_pixel(
                        &image,
                        scale,
                        LIST_WIDTH as u32..SIZE.0 as u32,
                        (SIZE.1 * 0.55) as u32..SIZE.1 as u32,
                        over(t.s_2xx_bg, t.background)
                    ),
                    "the changed line's tint"
                );
            } else {
                // The Where it runs panel paints the form's background.
                assert_pixel(&image, scale, (SIZE.0 - 30., SIZE.1 * 0.72), t.background, "the panel");
            }
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
    }

    /// Whether any pixel of `image` (in points `x`, `y` ranges) is `want`.
    fn has_pixel(
        image: &image::RgbaImage,
        scale: f32,
        xs: std::ops::Range<u32>,
        ys: std::ops::Range<u32>,
        want: Rgba,
    ) -> bool {
        let want = [want.r, want.g, want.b].map(|c| (c * 255.0).round() as i32);
        ys.step_by(2).any(|y| {
            xs.clone().step_by(2).any(|x| {
                let (px, py) = ((x as f32 * scale) as u32, (y as f32 * scale) as u32);
                if px >= image.width() || py >= image.height() {
                    return false;
                }
                let got = image.get_pixel(px, py).0;
                (0..3).all(|i| (got[i] as i32 - want[i]).abs() <= 3)
            })
        })
    }

    fn open_offscreen<V: 'static + gpui_kit::Render>(
        cx: &mut HeadlessAppContext,
        build: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> gpui_kit::Entity<V> + 'static,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<V>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(SIZE.0), px(SIZE.1)),
            })),
            focus: false,
            show: false,
            ..Default::default()
        };
        let handle = cx
            .update(|cx| {
                cx.open_window(options, |window, cx| {
                    let view = build(window, cx);
                    cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                })
            })
            .expect("open the window");
        cx.run_until_parked();
        let view = cx
            .update_window(handle.into(), |root, _, cx| {
                let root = root.downcast::<gpui_kit::base::Root>().unwrap();
                root.read(cx).view().clone().downcast::<V>().unwrap()
            })
            .unwrap();
        (handle.into(), view)
    }

    /// The Breakpoint Editor (G8): a paused request with a header changed,
    /// one added and one removed, its JSON body as a tree with an edit; a
    /// held WebSocket message as hex; and Compose (Edit & Replay), in
    /// each theme.
    fn editing_renders(mode: Mode) {
        use proxymate_native::features::breakpoints::window::{BreakpointsWindow, Pane, QUEUE_WIDTH};
        use proxymate_native::features::compose::ComposeWindow;
        use proxymate_native::features::editing::body::BodyMode;

        let mut cx = context();
        cx.update(|cx| pm_theme::kit::apply(mode, cx));
        let name = if mode.is_dark() { "dark" } else { "light" };
        let t = mode.tokens();
        let request = sample::breakpoint(1, Phase::Request);
        let mut message = sample::breakpoint(2, Phase::Request);
        message.request.method = "GET".into();
        message.request.url = "wss://api.example.com/socket".into();
        message.rule_name = "Hold sent messages".into();
        message.message = Some(pm_model::HeldMessage {
            direction: pm_model::WsDirection::Sent,
            opcode: pm_model::WsOpcode::Text,
        });
        let now = request.paused_at_ms + 12_000.;
        cx.update(|cx| {
            let bodies = keys::editing_caches(cx).breakpoint_body;
            bodies.update(cx, |c, cx| {
                c.set(1, Arc::new(sample::BREAKPOINT_BODY.as_bytes().to_vec()), cx);
                c.set(2, Arc::new(br#"{"op":"tick","n":0}"#.to_vec()), cx);
            });
            let queue = proxymate_native::bridge::breakpoints(cx);
            queue.update(cx, |q, _| q.value = Some(vec![request, message]));
        });
        let (handle, view) = open_offscreen(&mut cx, |window, cx| {
            let queue = proxymate_native::bridge::breakpoints(cx);
            cx.new(|cx| BreakpointsWindow::new(queue, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.set_now(now, cx));
            let Some(Pane::Http(form)) = view.read(cx).pane().cloned() else {
                panic!("the request's form")
            };
            form.update(cx, |f, cx| {
                f.set_head(
                    None,
                    Some("https://api.example.com/v1/orders?limit=3"),
                    None,
                    window,
                    cx,
                );
                let rows = f.headers().read(cx).rows().to_vec();
                f.headers().update(cx, |h, cx| {
                    h.set(rows[2].id, "accept", "application/json", window, cx);
                    h.remove(rows[0].id, cx);
                    h.push("x-debug", "1", cx);
                });
                let body = f.body().cloned().expect("the body");
                body.update(cx, |b, cx| b.set_mode(BodyMode::Tree, window, cx));
                let tree = body.read(cx).tree().cloned().expect("the tree");
                tree.update(cx, |t, cx| {
                    t.press(pm_view::json::editor::Key::Down, window, cx);
                    t.press(pm_view::json::editor::Key::Down, window, cx);
                    t.press(pm_view::json::editor::Key::Enter, window, cx);
                    t.type_text("13.00", window, cx);
                    t.commit_input(window, cx);
                    t.press(pm_view::json::editor::Key::Down, window, cx);
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        let scale = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.scale_factor()
            })
            .unwrap();
        let image = capture(&mut cx, handle, format!("breakpoint-request-{name}.png"));
        let queue_bg = t.muted;
        assert!(
            has_pixel(&image, scale, 8..(QUEUE_WIDTH as u32 - 8), 70..130, t.selection_bg),
            "the shown flow selected in the queue"
        );
        let _ = queue_bg;
        let form_x = QUEUE_WIDTH as u32 + 4..SIZE.0 as u32 - 8;
        assert!(
            has_pixel(
                &image,
                scale,
                form_x.clone(),
                70..SIZE.1 as u32,
                over(t.diff_add_bg, t.background)
            ),
            "an added header or row tinted"
        );
        assert!(
            has_pixel(
                &image,
                scale,
                form_x.clone(),
                70..SIZE.1 as u32,
                over(t.diff_change_bg, t.background)
            ),
            "a changed header or value tinted"
        );
        assert!(
            has_pixel(
                &image,
                scale,
                form_x.clone(),
                70..SIZE.1 as u32,
                over(t.diff_del_bg, t.background)
            ),
            "the removed header listed"
        );

        // The held message, as hex.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.select(2, window, cx));
            let Some(Pane::Message(form)) = view.read(cx).pane().cloned() else {
                panic!("the message's form")
            };
            form.update(cx, |f, cx| {
                f.switch_to(pm_view::breakpoints::MessageMode::Hex, window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let image = capture(&mut cx, handle, format!("breakpoint-message-{name}.png"));
        assert!(
            has_pixel(
                &image,
                scale,
                8..(QUEUE_WIDTH as u32 - 8),
                60..220,
                over(t.s_paused_bg, t.muted)
            ),
            "the phase pill in the queue"
        );
        assert_pixel(
            &image,
            scale,
            (SIZE.0 - 30., SIZE.1 - 120.),
            t.background,
            "the payload editor",
        );

        // Compose, from a recorded request with a JSON body.
        let spec = pm_model::RequestSpec {
            method: "POST".into(),
            url: "https://api.example.com/v1/orders".into(),
            headers: vec![
                sample::header("accept", "*/*"),
                sample::header("content-type", "application/json"),
            ],
            body: Some(sample::BREAKPOINT_BODY.into()),
            body_base64: false,
        };
        let (compose, composer) = open_offscreen(&mut cx, move |window, cx| {
            cx.new(|cx| ComposeWindow::new(Some(spec), window, cx))
        });
        cx.update_window(compose, |_, _, cx| {
            composer.update(cx, |w, cx| w.headers().update(cx, |h, cx| h.push("x-debug", "1", cx)));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(compose, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let image = capture(&mut cx, compose, format!("compose-{name}.png"));
        assert!(
            has_pixel(
                &image,
                scale,
                8..(SIZE.0 as u32 / 2),
                100..SIZE.1 as u32,
                over(t.diff_add_bg, t.background)
            ),
            "the added header tinted"
        );
        assert!(
            has_pixel(
                &image,
                scale,
                (SIZE.0 as u32 - 140)..SIZE.0 as u32,
                (SIZE.1 as u32 - 50)..SIZE.1 as u32,
                t.primary
            ),
            "the Send button"
        );
    }

    /// The Rewrite window (G9): the sample flow with its response's role
    /// edited, the preview from an injected dry run (a changed header, the
    /// body's changed lines), then the request's form and the Actions panel
    /// under Advanced…, in each theme.
    fn rewrite_renders(mode: Mode) {
        use pm_view::rewrite::session::PointerEdit;
        use pm_view::rewrite::view::{Panel, PreviewState};
        use proxymate_native::features::rewrite::RewriteWindow;
        use proxymate_native::features::rewrite::window::DEFAULT_SIZE;

        let mut cx = context();
        cx.update(|cx| pm_theme::kit::apply(mode, cx));
        let name = if mode.is_dark() { "dark" } else { "light" };
        let t = mode.tokens();
        let handle = cx
            .update(|cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                };
                cx.open_window(options, |window, cx| {
                    let view = cx.new(RewriteWindow::new);
                    view.update(cx, |w, cx| w.set_loaded(sample::rewrite(), window, cx));
                    cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                })
            })
            .expect("open the Rewrite window");
        cx.run_until_parked();
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        let editor = cx
            .update_window(handle, |root, _, cx| {
                let root = root.downcast::<gpui_kit::base::Root>().unwrap();
                let view = root.read(cx).view().clone().downcast::<RewriteWindow>().unwrap();
                view.read(cx).editor().cloned().unwrap()
            })
            .unwrap();
        // The edit, and the dry run an engine would answer with.
        let after = sample::REWRITE_BODY.replace("\"user\"", "\"admin\"");
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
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
                e.set_preview(
                    PreviewState {
                        result: Some(pm_model::RuleTestResult {
                            matched: true,
                            mismatch: None,
                            response_matched: Some(true),
                            request: sample::detail().request,
                            request_body: Some("item=42&qty=1&q=a".into()),
                            response: Some(pm_model::ResponseHead {
                                status: 200,
                                reason: "OK".into(),
                                version: pm_model::HttpVersion::Http2,
                                headers: vec![
                                    sample::header("content-type", "application/json"),
                                    sample::header("cache-control", "no-store"),
                                    sample::header("x-rewritten", "1"),
                                ],
                            }),
                            response_body: Some(after.clone()),
                            notes: vec![],
                            request_body_truncated: false,
                            response_body_truncated: false,
                        }),
                        busy: false,
                        error: None,
                    },
                    cx,
                );
            })
        })
        .unwrap();
        cx.run_until_parked();
        let scale = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.scale_factor()
            })
            .unwrap();
        let image = capture(&mut cx, handle, format!("rewrite-{name}.png"));
        let (w, h) = (DEFAULT_SIZE.0 as u32, DEFAULT_SIZE.1 as u32);
        let split = (DEFAULT_SIZE.0 * 0.6) as u32;
        assert_pixel(
            &image,
            scale,
            (DEFAULT_SIZE.0 - 6., DEFAULT_SIZE.1 - 60.),
            t.background,
            "the window",
        );
        assert!(
            has_pixel(
                &image,
                scale,
                8..split - 20,
                200..h - 60,
                over(t.diff_change_bg, t.background)
            ),
            "the edited value's row tinted"
        );
        assert!(
            has_pixel(
                &image,
                scale,
                split + 20..w - 8,
                200..h - 60,
                over(t.diff_add_bg, t.background)
            ),
            "the preview's added header and line"
        );
        assert!(
            has_pixel(
                &image,
                scale,
                split + 20..w - 8,
                200..h - 60,
                over(t.diff_del_bg, t.background)
            ),
            "the preview's removed line"
        );
        assert!(
            has_pixel(&image, scale, w - 140..w, h - 50..h, t.primary),
            "Create rule"
        );

        // The request's form, Advanced…'s builder and the Actions panel.
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |e, cx| {
                e.set_side(Phase::Request, cx);
                let form = e.body(Phase::Request).form().cloned().unwrap();
                form.update(cx, |f, cx| {
                    let qty = f.rows().iter().find(|r| r.name == "qty").unwrap().clone();
                    f.set(qty.id, &qty.name, "3", window, cx);
                });
                e.pick(None, window, cx);
                e.set_panel(Panel::Actions, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let image = capture(&mut cx, handle, format!("rewrite-advanced-{name}.png"));
        assert!(
            has_pixel(
                &image,
                scale,
                8..split - 20,
                400..h - 60,
                over(t.diff_change_bg, t.background)
            ),
            "the changed form field tinted"
        );
        assert!(
            has_pixel(&image, scale, w - 140..w, h - 50..h, t.primary),
            "Create rule, still enabled"
        );
    }

    /// The Settings window (G12): every page, from the sample settings.
    /// Each page's background, the page list's tint and its current row
    /// must be their tokens.
    fn settings_renders(mode: Mode) -> usize {
        use proxymate_native::features::settings::sample;
        use proxymate_native::features::settings::window::{DEFAULT_SIZE, NAV_WIDTH, SettingsWindow};

        let mut cx = context();
        cx.update(|cx| {
            use proxymate_native::prefs::{self, Appearance};
            prefs::update(cx, |p| {
                p.appearance = if mode.is_dark() {
                    Appearance::Dark
                } else {
                    Appearance::Light
                }
            });
            pm_theme::kit::apply(mode, cx);
            let ws = cx.new(|cx| Workspace::new(None, ProxyStatus::default(), cx));
            Workspace::set_global(ws, cx);
            sample::seed(cx);
        });
        let handle = cx
            .update(|cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                };
                cx.open_window(options, |window, cx| {
                    let view = cx.new(|cx| SettingsWindow::new("proxy", window, cx));
                    SettingsWindow::register(window.window_handle(), &view, cx);
                    cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                })
            })
            .expect("open the Settings window");
        cx.run_until_parked();
        let view = cx
            .update_window(handle.into(), |root, _, cx| {
                let root = root.downcast::<gpui_kit::base::Root>().unwrap();
                root.read(cx).view().clone().downcast::<SettingsWindow>().unwrap()
            })
            .unwrap();
        let t = mode.tokens();
        let name = if mode.is_dark() { "dark" } else { "light" };
        let nav = over(
            Rgba {
                a: t.muted.a * 0.3,
                ..t.muted
            },
            t.background,
        );
        let mut pages = 0;
        for (i, (page, _)) in pm_view::commands::SETTINGS_PAGES.iter().enumerate() {
            cx.update_window(handle.into(), |_, window, cx| {
                view.update(cx, |w, cx| w.go(page, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            let scale = cx
                .update_window(handle.into(), |_, window, cx| {
                    window.render_frame(cx);
                    window.scale_factor()
                })
                .unwrap();
            let image = capture(&mut cx, handle.into(), format!("settings-{page}-{name}.png"));
            assert_pixel(
                &image,
                scale,
                (DEFAULT_SIZE.0 - 6., DEFAULT_SIZE.1 - 6.),
                t.background,
                &format!("the {page} page"),
            );
            assert_pixel(&image, scale, (12., DEFAULT_SIZE.1 - 20.), nav, "the page list");
            // The current page's row: the accent somewhere in its band.
            let row = 8. + i as f32 * 30.;
            let accent = (row as u32 + 4..row as u32 + 24).any(|y| {
                (10..(NAV_WIDTH as u32 - 20)).any(|x| {
                    let px = image.get_pixel((x as f32 * scale) as u32, (y as f32 * scale) as u32).0;
                    let want = [t.accent.r, t.accent.g, t.accent.b].map(|c| (c * 255.0).round() as i32);
                    (0..3).all(|c| (px[c] as i32 - want[c]).abs() <= 3)
                })
            });
            assert!(accent, "{page}: its row in the page list is marked");
            pages += 1;
        }
        pages
    }

    pub fn run() {
        for mode in [Mode::Dark, Mode::Light] {
            println!("running shell_renders ({mode:?})");
            shell_renders(mode);
            println!("passed shell_renders ({mode:?})");
            println!("running rules_renders ({mode:?})");
            rules_renders(mode);
            println!("passed rules_renders ({mode:?})");
            println!("running scripts_renders ({mode:?})");
            scripts_renders(mode);
            println!("passed scripts_renders ({mode:?})");
            println!("running editing_renders ({mode:?})");
            editing_renders(mode);
            println!("passed editing_renders ({mode:?})");
            println!("running rewrite_renders ({mode:?})");
            rewrite_renders(mode);
            println!("passed rewrite_renders ({mode:?})");
            println!("running settings_renders ({mode:?})");
            let pages = settings_renders(mode);
            println!("passed settings_renders ({mode:?}): {pages} pages");
        }
        let mut cases = 0;
        for mode in [Mode::Dark, Mode::Light] {
            println!("running viewers_render ({mode:?})");
            cases += viewers::run(mode);
            println!("passed viewers_render ({mode:?})");
        }
        println!(
            "render: 12 + {cases} passed (real offscreen renderer; shell, inspector, stream panels, palette, \
             Rules window, Scripts window, Breakpoint Editor and Compose, the Rewrite window, the Settings window's eleven pages, and the zoo's text \
             viewers, in each theme)"
        );
    }

    /// The Body tab (G4) over each text-family zoo fixture, alone in a
    /// window, from injected bodies.
    mod viewers {
        use std::sync::Arc;

        use gpui_kit::prelude::*;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Context, Entity, HeadlessAppContext, Window, WindowBounds, WindowOptions, div};
        use gpui_kit::{point, px, size};
        use pm_model::{BodyInfo, BodyPart, ContentKind, Header};
        use pm_testkit::zoo;
        use pm_theme::kit::TokensExt as _;
        use pm_theme::{Mode, Rgba, Tokens};
        use pm_view::body::registry::ViewerId;
        use proxymate_native::bridge::keys::{self, DecodedBody, DecodedKey, FlowKey};
        use proxymate_native::features::body::{self, BodyInput, BodyPane};

        const SIZE: (f32, f32) = (900., 520.);

        struct Host {
            pane: Entity<BodyPane>,
        }

        impl Render for Host {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .bg(cx.tokens().background.hsla())
                    .text_color(cx.tokens().foreground.hsla())
                    .child(self.pane.clone())
            }
        }

        struct Case {
            name: &'static str,
            part: BodyPart,
            bytes: Vec<u8>,
            content_type: Option<String>,
            kind: ContentKind,
            viewer: Option<ViewerId>,
            decoded_from: Option<String>,
            /// Colours that must show, with what they prove.
            expect: Vec<(fn(&Tokens) -> Rgba, &'static str)>,
            /// The sniffed type (`BodyInfo.mime`), as the engine records it.
            mime: Option<String>,
            /// The engine's decoding (`<fixture>.<part>.decoded.json`) for
            /// gRPC and Decoded (G5).
            proto: Option<pm_model::DecodedBody>,
            /// `(pointer, value)` the pane's `describe()` must hold (G5).
            state: Vec<(&'static str, serde_json::Value)>,
        }

        /// A media or binary case (G5): the pane must describe `state`.
        fn media(
            name: &'static str,
            part: BodyPart,
            viewer: Option<ViewerId>,
            expect: Vec<(fn(&Tokens) -> Rgba, &'static str)>,
            state: Vec<(&'static str, serde_json::Value)>,
        ) -> Case {
            let mut case = match part {
                BodyPart::Response => response(name, viewer, expect),
                BodyPart::Request => request(name, expect),
            };
            case.viewer = viewer;
            let decoded = format!(
                "{name}.{}.decoded.json",
                match part {
                    BodyPart::Request => "request",
                    BodyPart::Response => "response",
                }
            );
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crates/pm-testkit/fixtures/zoo")
                .join(match name {
                    "msgpack" | "cbor" | "protobuf" | "grpc-web" => decoded,
                    _ => String::new(),
                });
            case.proto = std::fs::read_to_string(&path)
                .ok()
                .filter(|_| path.is_file())
                .map(|text| serde_json::from_str(&text).expect("a decoded body"));
            case.mime = pm_view::body::content::sniff(&case.bytes, case.content_type.as_deref())
                .mime
                .into();
            case.state = state;
            case
        }

        fn kind(s: &str) -> ContentKind {
            serde_json::from_value(serde_json::json!(s)).expect("a content kind")
        }

        fn response(
            name: &'static str,
            viewer: Option<ViewerId>,
            expect: Vec<(fn(&Tokens) -> Rgba, &'static str)>,
        ) -> Case {
            let f = zoo::fixture(name.split('+').next().unwrap()).expect("a zoo fixture");
            let bytes = match (&f.file, &f.encoding) {
                (Some(file), Some(_)) => zoo::file_bytes(file).to_vec(),
                _ => f.response_body(),
            };
            // A request fixture's flow kind is the request's; the response
            // body's own kind comes from its type.
            let body_kind = if f.request.is_some() {
                pm_view::body::content::kind_from_content_type(f.content_type.as_deref())
            } else {
                kind(&f.kind)
            };
            Case {
                name,
                part: BodyPart::Response,
                bytes,
                content_type: f.content_type.clone(),
                kind: body_kind,
                viewer,
                decoded_from: f.encoding.clone(),
                expect,
                mime: None,
                proto: None,
                state: Vec::new(),
            }
        }

        fn request(name: &'static str, expect: Vec<(fn(&Tokens) -> Rgba, &'static str)>) -> Case {
            let f = zoo::fixture(name).expect("a zoo fixture");
            let r = f.request.as_ref().expect("a request fixture");
            Case {
                name,
                part: BodyPart::Request,
                bytes: zoo::file_bytes(&r.file).to_vec(),
                content_type: Some(r.content_type.clone()),
                kind: kind(&f.kind),
                viewer: None,
                decoded_from: None,
                expect,
                mime: None,
                proto: None,
                state: Vec::new(),
            }
        }

        fn cases() -> Vec<Case> {
            let key: fn(&Tokens) -> Rgba = |t| t.syntax_key;
            let string: fn(&Tokens) -> Rgba = |t| t.syntax_string;
            let tag: fn(&Tokens) -> Rgba = |t| t.syntax_tag;
            let keyword: fn(&Tokens) -> Rgba = |t| t.syntax_keyword;
            let number: fn(&Tokens) -> Rgba = |t| t.syntax_number;
            let fg: fn(&Tokens) -> Rgba = |t| t.foreground;
            let comment: fn(&Tokens) -> Rgba = |t| t.syntax_comment;
            let card: fn(&Tokens) -> Rgba = |t| t.card;
            let header: fn(&Tokens) -> Rgba = |t| t.pane_header;
            vec![
                response("json", None, vec![(key, "JSON keys"), (string, "JSON strings")]),
                response(
                    "json+tree",
                    Some(ViewerId::JsonTree),
                    vec![(key, "tree keys"), (number, "tree numbers")],
                ),
                response("json-gzip", None, vec![(key, "decoded JSON keys")]),
                response("json-headerless", None, vec![(key, "sniffed JSON keys")]),
                response("json-base64", None, vec![(key, "JSON keys")]),
                response("json-10mb", None, vec![(fg, "the 10 MB text in the CodeView")]),
                response("xml", None, vec![(tag, "XML tags")]),
                response("html", None, vec![(tag, "HTML tags")]),
                response("js", None, vec![(keyword, "JavaScript keywords, beautified")]),
                response("css", None, vec![(key, "CSS properties, beautified")]),
                response("text", None, vec![(fg, "text")]),
                response("graphql", None, vec![(key, "the GraphQL response's JSON")]),
                request("form", vec![(key, "form field names")]),
                request("multipart", vec![(card, "part cards"), (key, "part names")]),
                request(
                    "graphql",
                    vec![(header, "the Query and Variables panes"), (key, "variables")],
                ),
                response(
                    "binary",
                    None,
                    vec![(comment, "hex offsets"), (string, "the ASCII column")],
                ),
            ]
            .into_iter()
            .chain(media_cases())
            .collect()
        }

        /// G5: every media and binary zoo fixture.
        fn media_cases() -> Vec<Case> {
            use serde_json::json;
            let table: fn(&Tokens) -> Rgba = |t| t.pane_table;
            let muted: fn(&Tokens) -> Rgba = |t| t.muted_foreground;
            let fg: fn(&Tokens) -> Rgba = |t| t.foreground;
            let key: fn(&Tokens) -> Rgba = |t| t.syntax_key;
            let ok: fn(&Tokens) -> Rgba = |t| t.s_2xx;
            let image = |name, state: Vec<(&'static str, serde_json::Value)>| {
                media(
                    name,
                    BodyPart::Response,
                    None,
                    vec![(table, "the image pane"), (muted, "the info line")],
                    state,
                )
            };
            let decoded = json!("decoded");
            vec![
                image("png", vec![("/detail/state", decoded.clone())]),
                image(
                    "jpeg-exif",
                    vec![
                        ("/detail/state", decoded.clone()),
                        ("/detail/info", json!("contains:EXIF")),
                    ],
                ),
                image(
                    "gif-animated",
                    vec![("/detail/state", decoded.clone()), ("/detail/animated", json!(true))],
                ),
                image("webp", vec![("/detail/state", decoded.clone())]),
                image("avif", vec![("/detail/state", json!("avif"))]),
                image("ico", vec![("/detail/state", decoded.clone())]),
                image("bmp", vec![("/detail/state", decoded.clone())]),
                image("png-mislabelled", vec![("/detail/state", decoded.clone())]),
                image(
                    "svg-script",
                    vec![("/detail/state", decoded.clone()), ("/viewer", json!("image"))],
                ),
                media(
                    "mp4",
                    BodyPart::Response,
                    None,
                    vec![(table, "the player's pane"), (muted, "the info line")],
                    vec![("/detail/kind", json!("video"))],
                ),
                media(
                    "mp3",
                    BodyPart::Response,
                    None,
                    vec![(table, "the player's pane"), (muted, "the info line")],
                    vec![("/detail/kind", json!("audio"))],
                ),
                media(
                    "pdf",
                    BodyPart::Response,
                    None,
                    vec![(table, "the PDF pane"), (muted, "the info line")],
                    vec![("/detail/kind", json!("PDF"))],
                ),
                media(
                    "font",
                    BodyPart::Response,
                    None,
                    vec![(fg, "the sample text in the font"), (table, "the glyph table")],
                    vec![("/detail/state", json!("loaded"))],
                ),
                media(
                    "html",
                    BodyPart::Response,
                    Some(ViewerId::HtmlPreview),
                    vec![(fg, "the rendered page"), (table, "the preview pane")],
                    vec![("/shown", json!("html-preview"))],
                ),
                media(
                    "grpc-web",
                    BodyPart::Response,
                    None,
                    vec![(key, "the message tree"), (ok, "the OK status pill")],
                    vec![("/detail/state", decoded.clone()), ("/detail/status", json!("OK"))],
                ),
                media(
                    "grpc-web",
                    BodyPart::Request,
                    None,
                    vec![(key, "the message tree")],
                    vec![("/detail/state", decoded.clone())],
                ),
                media(
                    "protobuf",
                    BodyPart::Response,
                    None,
                    vec![(key, "the message tree")],
                    vec![("/detail/state", decoded.clone())],
                ),
                media(
                    "msgpack",
                    BodyPart::Response,
                    None,
                    vec![(key, "the message tree")],
                    vec![("/detail/state", decoded.clone())],
                ),
                media(
                    "cbor",
                    BodyPart::Response,
                    None,
                    vec![(key, "the message tree")],
                    vec![("/detail/state", decoded)],
                ),
            ]
        }

        fn count_near(image: &image::RgbaImage, want: Rgba, tolerance: i32) -> usize {
            let want = [want.r, want.g, want.b].map(|c| (c * 255.0).round() as i32);
            image
                .pixels()
                .filter(|p| (0..3).all(|i| (p.0[i] as i32 - want[i]).abs() <= tolerance))
                .count()
        }

        fn render_case(cx: &mut HeadlessAppContext, mode: Mode, id: u32, case: &Case) {
            let key = FlowKey::new(0, id);
            let body_size = case.bytes.len() as u64;
            cx.update(|cx| {
                let caches = keys::caches(cx);
                let body = DecodedBody {
                    bytes: Arc::new(case.bytes.clone()),
                    decoded_from: case.decoded_from.clone(),
                    ..Default::default()
                };
                caches.decoded.update(cx, |c, cx| {
                    c.set(
                        DecodedKey {
                            flow: key,
                            part: case.part,
                            max: None,
                        },
                        Arc::new(body),
                        cx,
                    )
                });
                if let Some(proto) = &case.proto {
                    caches.proto.update(cx, |c, cx| {
                        c.set(
                            keys::BodyKey {
                                flow: key,
                                part: case.part,
                            },
                            Arc::new(proto.clone()),
                            cx,
                        )
                    });
                }
                let viewer = case
                    .viewer
                    .unwrap_or(pm_view::body::registry::viewers_for(case.kind)[0]);
                body::choose(case.kind, viewer, cx);
            });
            let input = BodyInput {
                key,
                part: case.part,
                info: BodyInfo {
                    size: body_size,
                    captured: body_size,
                    truncated: false,
                    encoding: case.decoded_from.clone(),
                    complete: true,
                    kind: case.kind,
                    mime: case.mime.clone(),
                },
                finished: true,
                headers: case
                    .content_type
                    .iter()
                    .map(|ct| Header {
                        name: "content-type".into(),
                        value: ct.clone(),
                    })
                    .collect(),
                url: format!("http://127.0.0.1/zoo/{}", case.name),
                terms: Vec::new(),
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(SIZE.0), px(SIZE.1)),
                })),
                focus: false,
                show: false,
                ..Default::default()
            };
            let part = case.part;
            let mut opened = None;
            let handle = cx
                .update(|cx| {
                    cx.open_window(options, |window, cx| {
                        let pane = cx.new(|cx| BodyPane::new(part, cx));
                        pane.update(cx, |p, cx| p.set_input(input, cx));
                        opened = Some(pane.clone());
                        let host = cx.new(|_| Host { pane });
                        cx.new(|cx| gpui_kit::base::Root::new(host, window, cx))
                    })
                })
                .expect("open a viewer window");
            let pane = opened.expect("the pane");
            // Preparing, the editor's deferred text, beautify and
            // highlighting; media decode on the background executor.
            for _ in 0..24 {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
                    .unwrap();
                if !case.state.is_empty() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            let described = cx.update(|cx| pane.read(cx).describe(cx));
            for (pointer, want) in &case.state {
                let got = described.pointer(pointer).cloned().unwrap_or_default();
                match want.as_str().and_then(|w| w.strip_prefix("contains:")) {
                    Some(part) => assert!(
                        got.as_str().is_some_and(|g| g.contains(part)),
                        "{}: {pointer} = {got}, wanted it to contain {part} ({described})",
                        case.name
                    ),
                    None => assert_eq!(&got, want, "{}: {pointer} ({described})", case.name),
                }
            }
            let image = cx.capture_screenshot(handle.into()).expect("a viewer frame");
            let theme = if mode.is_dark() { "dark" } else { "light" };
            let file = format!(
                "viewer-{}-{}-{theme}.png",
                match case.viewer {
                    Some(ViewerId::HtmlPreview) => "html-preview".to_owned(),
                    _ => case.name.replace('+', "-"),
                },
                match part {
                    BodyPart::Request => "request",
                    BodyPart::Response => "response",
                }
            );
            let path = super::snapshot_dir().join(file);
            image.save(&path).unwrap();
            println!("wrote {}", path.display());
            let t = mode.tokens();
            for (colour, what) in &case.expect {
                let n = count_near(&image, colour(&t), 10);
                assert!(n >= 12, "{} ({theme}): {what} not drawn ({n} pixels)", case.name);
            }
            cx.update_window(handle.into(), |_, window, _| window.remove_window())
                .unwrap();
        }

        pub fn run(mode: Mode) -> usize {
            let mut cx = super::context();
            cx.update(|cx| {
                use proxymate_native::prefs::{self, Appearance};
                let forced = if mode.is_dark() {
                    Appearance::Dark
                } else {
                    Appearance::Light
                };
                prefs::update(cx, |p| p.appearance = forced);
                pm_theme::kit::apply(mode, cx);
            });
            let cases = cases();
            for (i, case) in cases.iter().enumerate() {
                render_case(&mut cx, mode, 1000 + i as u32, case);
            }
            cases.len()
        }
    }
}
