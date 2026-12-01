//! Workflow's dialogs (G11) rendered by gpui's real offscreen renderer
//! (Metal on macOS, WGPU on Linux; CI uses Mesa's lavapipe) in both
//! themes, from injected caches: no engine. The Comment dialog, Add header
//! column with its error, Compare on each kind of tab (the header diff's
//! added, removed and changed tints, the body's line diff, the timing
//! table) and Repeat's summary after a 1,000-iteration run. Each capture's
//! colours must be drawn, and is written to
//! `target/native-snapshots/workflow-<case>-<theme>.png` (CI uploads them).
//!
//! A sibling of `tests/render.rs` (same harness rules: its own `main`, the
//! renderer wants the main thread; it fails rather than passing vacuously
//! without a renderer).

fn main() {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    render::run();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    println!("render_workflow: skipped; gpui has no headless renderer on this platform");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod render {
    use std::path::PathBuf;
    use std::sync::Arc;

    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyView, App, Context, HeadlessAppContext, Render, Window, WindowBounds, WindowOptions, div, point, px, size,
    };
    use pm_model::{BodyPart, FlowId, ProxyStatus, RepeatProgress, StatusCount};
    use pm_theme::kit::TokensExt as _;
    use pm_theme::{Mode, Rgba, Tokens};
    use pm_view::sample;
    use pm_view::workflow::{CompareTab, RepeatFields};
    use proxymate_native::bridge::keys::{self, DecodedBody, DecodedKey, FlowKey, Inspected};
    use proxymate_native::features::inspector::actions::FlowRef;
    use proxymate_native::features::workflow::add_column::AddColumnDialog;
    use proxymate_native::features::workflow::comment::CommentDialog;
    use proxymate_native::features::workflow::compare::CompareView;
    use proxymate_native::features::workflow::repeat::RepeatDialog;
    use proxymate_native::workspace::Workspace;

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
            let ws = cx.new(|cx| Workspace::new(None, ProxyStatus::default(), cx));
            Workspace::set_global(ws, cx);
        });
        cx
    }

    fn snapshot_dir() -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("../native-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A dialog's content on the popover colour, as the dialog shows it.
    struct Host {
        view: AnyView,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let t = cx.tokens();
            div()
                .size_full()
                .p(px(16.))
                .bg(t.background.hsla())
                .text_color(t.foreground.hsla())
                .child(self.view.clone())
        }
    }

    type Make = fn(&mut Window, &mut App) -> AnyView;
    type Colour = fn(&Tokens) -> Rgba;

    struct Case {
        name: &'static str,
        size: (f32, f32),
        setup: fn(&mut App),
        make: Make,
        /// Colours that must be drawn (tints composited over the
        /// background), with what they are.
        expect: Vec<(Colour, &'static str)>,
    }

    const A: FlowId = 7;
    const B: FlowId = 9;

    fn inspected(id: FlowId, status: u16, headers: &[(&str, &str)], duration: u32, ttfb: f64) -> Arc<Inspected> {
        let mut flow = sample::summary();
        flow.id = id;
        flow.status = Some(status);
        flow.duration_ms = Some(duration);
        let mut detail = sample::detail();
        detail.id = id;
        if let Some(r) = &mut detail.response {
            r.status = status;
            r.headers = headers.iter().map(|(n, v)| sample::header(n, v)).collect();
        }
        detail.timing.ttfb_ms = Some(ttfb);
        Arc::new(Inspected {
            flow,
            detail: Some(detail),
        })
    }

    fn body(cx: &mut App, id: FlowId, text: &str) {
        let key = DecodedKey {
            flow: FlowKey::new(0, id),
            part: BodyPart::Response,
            max: Some(pm_view::workflow::BODY_MAX),
        };
        let value = Arc::new(DecodedBody {
            bytes: Arc::new(text.as_bytes().to_vec()),
            ..Default::default()
        });
        keys::caches(cx).decoded.update(cx, |c, cx| c.set(key, value, cx));
    }

    fn compare_setup(cx: &mut App) {
        keys::caches(cx).inspected.update(cx, |c, cx| {
            c.set(
                FlowKey::new(0, A),
                Some(inspected(
                    A,
                    200,
                    &[
                        ("content-type", "application/json"),
                        ("cache-control", "max-age=60"),
                        ("x-ratelimit-remaining", "41"),
                        ("x-old", "1"),
                        ("date", "Mon, 30 Nov 2026 10:00:00 GMT"),
                    ],
                    184,
                    120.0,
                )),
                cx,
            );
            c.set(
                FlowKey::new(0, B),
                Some(inspected(
                    B,
                    503,
                    &[
                        ("content-type", "application/json"),
                        ("cache-control", "no-store"),
                        ("x-ratelimit-remaining", "0"),
                        ("retry-after", "30"),
                        ("date", "Mon, 30 Nov 2026 10:00:05 GMT"),
                    ],
                    912,
                    880.5,
                )),
                cx,
            );
        });
        body(
            cx,
            A,
            r#"{"users":[{"id":1,"name":"Ada","active":true},{"id":2,"name":"Grace","active":true}],"page":2,"total":12345678901234567890}"#,
        );
        body(
            cx,
            B,
            r#"{"users":[{"id":1,"name":"Ada","active":false},{"id":2,"name":"Grace","active":true}],"page":2,"next":null,"total":12345678901234567890}"#,
        );
    }

    fn compare_on(tab: CompareTab, cx: &mut App) -> AnyView {
        cx.new(|cx| {
            let mut v = CompareView::new(FlowRef { store: 0, id: A }, FlowRef { store: 0, id: B }, cx);
            v.tab = tab;
            v
        })
        .into()
    }

    fn repeat_progress() -> RepeatProgress {
        RepeatProgress {
            id: 1,
            done: 1000,
            total: 1000,
            failed: 3,
            statuses: vec![
                StatusCount { status: None, count: 3 },
                StatusCount {
                    status: Some(200),
                    count: 990,
                },
                StatusCount {
                    status: Some(503),
                    count: 7,
                },
            ],
            min_ms: Some(2),
            p50_ms: Some(11),
            p95_ms: Some(48),
            max_ms: Some(310),
            first_flow: Some(10),
            last_flow: Some(1009),
            finished: true,
            cancelled: false,
            error: None,
        }
    }

    fn cases() -> Vec<Case> {
        let primary: Colour = |t| t.primary;
        vec![
            Case {
                name: "comment",
                size: (480., 280.),
                setup: |_| {},
                make: |window, cx| {
                    cx.new(|cx| {
                        CommentDialog::new(
                            FlowRef { store: 0, id: 3 },
                            "Flaky on Mondays: the CDN serves a stale 304.".into(),
                            window,
                            cx,
                        )
                    })
                    .into()
                },
                expect: vec![(primary, "Save")],
            },
            Case {
                name: "add-column",
                size: (440., 240.),
                setup: |_| {},
                make: |window, cx| {
                    cx.new(|cx| {
                        let mut d = AddColumnDialog::new(window, cx);
                        d.part = BodyPart::Response;
                        d.error = Some(pm_view::workflow::column_refused());
                        d
                    })
                    .into()
                },
                expect: vec![(primary, "Response and Add Column"), (|t| t.destructive, "the error")],
            },
            Case {
                name: "compare-headers",
                size: (1180., 560.),
                setup: compare_setup,
                make: |_, cx| compare_on(CompareTab::ResponseHeaders, cx),
                expect: vec![
                    (|t| over(t.background, t.diff_add_bg), "the added header"),
                    (|t| over(t.background, t.diff_del_bg), "the removed header"),
                    (|t| over(t.background, t.diff_change_bg), "the changed headers"),
                    (|t| over(t.background, t.s_5xx_bg), "B's 503"),
                ],
            },
            Case {
                name: "compare-body",
                size: (1180., 560.),
                setup: compare_setup,
                make: |_, cx| compare_on(CompareTab::ResponseBody, cx),
                expect: vec![
                    (|t| over(t.background, t.diff_add_bg), "the added lines"),
                    (|t| over(t.background, t.diff_del_bg), "the removed lines"),
                    (|t| t.diff_del, "the removed lines' text"),
                ],
            },
            Case {
                name: "compare-timing",
                size: (1180., 480.),
                setup: compare_setup,
                make: |_, cx| compare_on(CompareTab::Timing, cx),
                expect: vec![(|t| t.muted_foreground, "the deltas")],
            },
            Case {
                name: "repeat",
                size: (520., 400.),
                setup: |_| {},
                make: |window, cx| {
                    cx.new(|cx| {
                        let fields = RepeatFields {
                            iterations: "1000".into(),
                            concurrency: "16".into(),
                            delay: "0".into(),
                            apply_rules: true,
                        };
                        let mut d = RepeatDialog::new(FlowRef { store: 0, id: 3 }, fields, window, cx);
                        d.progress = Some(repeat_progress());
                        d
                    })
                    .into()
                },
                expect: vec![
                    (|t| t.s_2xx, "200 × 990"),
                    (|t| t.s_5xx, "503 × 7"),
                    (|t| t.s_failed, "failed × 3"),
                    (primary, "the full bar and Run Again"),
                ],
            },
        ]
    }

    /// `tint` (with its alpha) over `base`, as the renderer blends it.
    fn over(base: Rgba, tint: Rgba) -> Rgba {
        let mix = |b: f32, c: f32| b * (1.0 - tint.a) + c * tint.a;
        Rgba {
            r: mix(base.r, tint.r),
            g: mix(base.g, tint.g),
            b: mix(base.b, tint.b),
            a: 1.0,
        }
    }

    fn count_near(image: &image::RgbaImage, want: Rgba, tolerance: i32) -> usize {
        let want = [want.r, want.g, want.b].map(|c| (c * 255.0).round() as i32);
        image
            .pixels()
            .filter(|p| (0..3).all(|i| (p.0[i] as i32 - want[i]).abs() <= tolerance))
            .count()
    }

    fn render_case(cx: &mut HeadlessAppContext, mode: Mode, case: &Case) {
        cx.update(|cx| (case.setup)(cx));
        cx.run_until_parked();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(case.size.0), px(case.size.1)),
            })),
            focus: false,
            show: false,
            ..Default::default()
        };
        let make = case.make;
        let handle = cx
            .update(|cx| {
                cx.open_window(options, |window, cx| {
                    let view = make(window, cx);
                    let host = cx.new(|_| Host { view });
                    cx.new(|cx| gpui_kit::base::Root::new(host, window, cx))
                })
            })
            .expect("open a window");
        // The body diff is worked out on the background executor.
        for _ in 0..12 {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
        let image = cx.capture_screenshot(handle.into()).expect("a frame");
        let theme = if mode.is_dark() { "dark" } else { "light" };
        let path = snapshot_dir().join(format!("workflow-{}-{theme}.png", case.name));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
        let t = mode.tokens();
        assert!(
            count_near(&image, t.background, 3) > 1000,
            "{} ({theme}): the surface isn't on its pane colour",
            case.name
        );
        for (colour, what) in &case.expect {
            let n = count_near(&image, colour(&t), 6);
            assert!(n >= 12, "{} ({theme}): {what} not drawn ({n} pixels)", case.name);
        }
        cx.update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap();
    }

    pub fn run() {
        let mut total = 0;
        for mode in [Mode::Dark, Mode::Light] {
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
            for case in cases() {
                render_case(&mut cx, mode, &case);
                total += 1;
            }
        }
        println!("render_workflow: {total} passed (real offscreen renderer, both themes)");
    }
}
