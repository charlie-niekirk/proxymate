//! Compare (`CompareDialog.tsx`): two flows, from any tabs, side by side.
//! The request line, status and duration of each; headers as a key/value
//! diff by name (volatile ones hidden unless asked for); bodies (decoded,
//! up to 2 MB each) as a line diff of their pretty-printed text, worked
//! out on the background executor; and the timing phases with B − A.
//!
//! Both sides read the inspector's caches (`inspected`, `decoded`), so a
//! test or an offscreen render injects them and no engine is needed.

use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, Global, Role, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window, div, px, uniform_list,
};
use pm_model::BodyPart;
use pm_theme::Tokens;
use pm_theme::kit::TokensExt as _;
use pm_view::flow::{self, MethodTone};
use pm_view::lines::{DiffLine, LineKind};
use pm_view::workflow::{self as view, BodyDiff, CompareTab, KvDiffRow, KvKind, TimingSide};
use pm_widgets::Pill;
use pm_widgets::flow_grid::row::{method_colors, status_colors};

use crate::bridge::keys::{self, Caches, DecodedBody, DecodedKey, FlowKey, Inspected};
use crate::features::inspector::actions::FlowRef;
use crate::features::integration::in_main_window;

pub const MONO: &str = "Menlo";
/// A diff line's height.
const LINE: f32 = 18.;

#[derive(Default)]
pub struct Showing(pub Option<Entity<CompareView>>);

impl Global for Showing {}

pub fn showing(cx: &App) -> Option<Entity<CompareView>> {
    cx.try_global::<Showing>().and_then(|s| s.0.clone())
}

/// Opens Compare on `a` (left) and `b`; an open one is replaced.
pub fn open(a: FlowRef, b: FlowRef, window: &mut Window, cx: &mut App) {
    if showing(cx).is_some() {
        cx.set_global(Showing(None));
        window.close_dialog(cx);
    }
    let view = cx.new(|cx| CompareView::new(a, b, cx));
    cx.set_global(Showing(Some(view.clone())));
    let content = view.clone();
    window.open_dialog(cx, move |d, _, _| {
        d.w(px(1180.))
            .centered()
            .on_close(|_, _, cx| cx.set_global(Showing(None)))
            .child(content.clone())
    });
    view.update(cx, |v, cx| window.focus(&v.focus_handle(cx), cx));
}

pub fn close(cx: &mut App) {
    if showing(cx).is_some() {
        cx.set_global(Showing(None));
        in_main_window(cx, |window, cx| window.close_dialog(cx));
    }
}

/// One side as the caches have it.
enum Side {
    Loading,
    Gone,
    Ready(Arc<Inspected>),
}

/// The body diff being shown, and the bodies it was worked out from.
struct BodyState {
    part: BodyPart,
    inputs: (Arc<Vec<u8>>, Arc<Vec<u8>>),
    diff: Option<Arc<BodyDiff>>,
}

pub struct CompareView {
    pub a: FlowRef,
    pub b: FlowRef,
    pub tab: CompareTab,
    pub ignore_volatile: bool,
    caches: Caches,
    body: Option<BodyState>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl CompareView {
    pub fn new(a: FlowRef, b: FlowRef, cx: &mut Context<Self>) -> CompareView {
        let caches = keys::caches(cx);
        let subscriptions = vec![
            cx.observe(&caches.inspected, |_, _, cx| cx.notify()),
            cx.observe(&caches.decoded, |_, _, cx| cx.notify()),
        ];
        CompareView {
            a,
            b,
            tab: CompareTab::ResponseHeaders,
            ignore_volatile: true,
            caches,
            body: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn set_tab(&mut self, tab: CompareTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    pub fn set_ignore_volatile(&mut self, on: bool, cx: &mut Context<Self>) {
        self.ignore_volatile = on;
        cx.notify();
    }

    fn side(&self, flow: FlowRef, cx: &mut Context<Self>) -> Side {
        let key = FlowKey::new(flow.store, flow.id);
        match self.caches.inspected.update(cx, |c, cx| c.get(&key, cx)).ready() {
            None => Side::Loading,
            Some(None) => Side::Gone,
            Some(Some(i)) => Side::Ready(i.clone()),
        }
    }

    fn decoded(&self, flow: FlowRef, part: BodyPart, cx: &mut Context<Self>) -> Option<Arc<DecodedBody>> {
        let key = DecodedKey {
            flow: FlowKey::new(flow.store, flow.id),
            part,
            max: Some(view::BODY_MAX),
        };
        self.caches.decoded.update(cx, |c, cx| c.get(&key, cx)).ready().cloned()
    }

    /// The header rows of both sides' `part`, as the tab shows them.
    pub fn header_rows(&self, part: BodyPart, cx: &mut Context<Self>) -> Vec<KvDiffRow> {
        let headers = |s: &Side| -> Vec<pm_model::Header> {
            let Side::Ready(i) = s else { return Vec::new() };
            let Some(d) = &i.detail else { return Vec::new() };
            match part {
                BodyPart::Request => d.request.headers.clone(),
                BodyPart::Response => d.response.as_ref().map(|r| r.headers.clone()).unwrap_or_default(),
            }
        };
        let (l, r) = (self.side(self.a, cx), self.side(self.b, cx));
        view::diff_headers(&headers(&l), &headers(&r), self.ignore_volatile)
    }

    /// The body tab's diff once both bodies are in and it is worked out
    /// (on the background executor; `None` meanwhile).
    pub fn body_diff(&mut self, part: BodyPart, cx: &mut Context<Self>) -> Option<Arc<BodyDiff>> {
        let (Some(l), Some(r)) = (self.decoded(self.a, part, cx), self.decoded(self.b, part, cx)) else {
            return None;
        };
        let current = self.body.as_ref().is_some_and(|s| {
            s.part == part && Arc::ptr_eq(&s.inputs.0, &l.bytes) && Arc::ptr_eq(&s.inputs.1, &r.bytes)
        });
        if !current {
            let inputs = (l.bytes.clone(), r.bytes.clone());
            self.body = Some(BodyState {
                part,
                inputs: inputs.clone(),
                diff: None,
            });
            let task = cx.background_spawn(async move { view::body_diff(part, &inputs.0, &inputs.1) });
            let (lb, rb) = (l.bytes.clone(), r.bytes.clone());
            cx.spawn(async move |this, cx| {
                let diff = Arc::new(task.await);
                let _ = this.update(cx, |v, cx| {
                    let Some(state) = &mut v.body else { return };
                    if state.part != part || !Arc::ptr_eq(&state.inputs.0, &lb) || !Arc::ptr_eq(&state.inputs.1, &rb) {
                        return;
                    }
                    // The first change in view, with some context above it.
                    if let BodyDiff::Lines(lines) = &*diff
                        && let Some(first) = lines.iter().position(|l| l.kind != LineKind::Same)
                    {
                        v.scroll.scroll_to_item(first.saturating_sub(3), ScrollStrategy::Top);
                    }
                    state.diff = Some(diff);
                    cx.notify();
                });
            })
            .detach();
        }
        self.body.as_ref().and_then(|s| s.diff.clone())
    }

    fn flow_header(&self, label: &'static str, side: &Side, t: &Tokens) -> AnyElement {
        let base = div()
            .id(ElementId::Name(format!("compare-{}", label.to_lowercase()).into()))
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .flex_1()
            .px(px(12.))
            .py(px(8.))
            .bg(t.background.hsla())
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted_foreground.hsla())
                    .child(label),
            );
        match side {
            Side::Ready(i) => {
                let f = &i.flow;
                let url = i
                    .detail
                    .as_ref()
                    .map(|d| d.request.url.clone())
                    .unwrap_or_else(|| flow::flow_url(f.scheme, &f.host, f.port, &f.path, &f.query));
                let (mfg, mbg) = method_colors(t, MethodTone::of(&f.method));
                let (sfg, sbg) = status_colors(t, flow::status_tone(f.status, f.state, f.grpc_status));
                let status = flow::status_label(f.status, f.state, f.grpc_status);
                base.role(Role::Group)
                    .aria_label(SharedString::from(format!("{label}: {} {url} {status}", f.method)))
                    .child(Pill::new(f.method.to_string(), mfg, mbg))
                    .child(div().min_w_0().flex_1().truncate().font_family(MONO).child(url))
                    .child(Pill::new(status, sfg, sbg.unwrap_or(t.background)))
                    .child(
                        div()
                            .text_color(t.muted_foreground.hsla())
                            .child(flow::format_ms(f.duration_ms.map(f64::from))),
                    )
                    .test_support()
                    .into_any_element()
            }
            Side::Gone => base
                .child(div().text_color(t.muted_foreground.hsla()).child(view::FLOW_GONE))
                .test_support()
                .into_any_element(),
            Side::Loading => base
                .child(div().text_color(t.muted_foreground.hsla()).child(view::LOADING))
                .test_support()
                .into_any_element(),
        }
    }

    fn header_diff(rows: &[KvDiffRow], t: &Tokens) -> AnyElement {
        if rows.is_empty() {
            return note("compare-no-headers", view::NO_HEADERS, t);
        }
        let cell = |text: Option<&str>, t: &Tokens| {
            div()
                .flex_1()
                .min_w_0()
                .px(px(12.))
                .py(px(4.))
                .when(text.is_none(), |d| d.text_color(t.muted_foreground.hsla()))
                .child(text.unwrap_or("—").to_owned())
        };
        div()
            .id("compare-headers")
            .role(Role::Table)
            .size_full()
            .overflow_y_scroll()
            .font_family(MONO)
            .text_size(px(11.5))
            .children(rows.iter().map(|r| {
                let bg = match r.kind {
                    KvKind::Same => None,
                    KvKind::Added => Some(t.diff_add_bg),
                    KvKind::Removed => Some(t.diff_del_bg),
                    KvKind::Changed => Some(t.diff_change_bg),
                };
                let kind = match r.kind {
                    KvKind::Same => "same",
                    KvKind::Added => "added",
                    KvKind::Removed => "removed",
                    KvKind::Changed => "changed",
                };
                div()
                    .id(ElementId::Name(
                        format!("compare-header-{}", r.name.to_ascii_lowercase()).into(),
                    ))
                    .role(Role::Row)
                    .aria_label(SharedString::from(format!("{}: {kind}", r.name)))
                    .flex()
                    .items_start()
                    .border_b_1()
                    .border_color(t.border.hsla().opacity(0.5))
                    .when_some(bg, |d, bg| d.bg(bg.hsla()))
                    .child(
                        div()
                            .w(px(224.))
                            .flex_none()
                            .px(px(12.))
                            .py(px(4.))
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(r.name.clone()),
                    )
                    .child(cell(r.left.as_deref(), t))
                    .child(cell(r.right.as_deref(), t))
                    .test_support()
            }))
            .test_support()
            .into_any_element()
    }

    /// The line diff, virtualised (`diff` is a [`BodyDiff::Lines`]).
    fn lines(&self, diff: Arc<BodyDiff>, t: &Tokens) -> AnyElement {
        let t = *t;
        fn lines_of(d: &BodyDiff) -> &[DiffLine] {
            match d {
                BodyDiff::Lines(lines) => lines,
                BodyDiff::Note(_) => &[],
            }
        }
        let count = lines_of(&diff).len();
        uniform_list("compare-body", count, move |range, _, _| {
            let lines = lines_of(&diff);
            range
                .filter_map(|i| lines.get(i).map(|l| (i, l)))
                .map(|(i, line)| {
                    let (bg, fg) = match line.kind {
                        LineKind::Same => (None, t.foreground),
                        LineKind::Added => (Some(t.diff_add_bg), t.foreground),
                        LineKind::Removed => (Some(t.diff_del_bg), t.diff_del),
                    };
                    div()
                        .id(i)
                        .h(px(LINE))
                        .w_full()
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .text_color(fg.hsla())
                        .when_some(bg, |d, bg| d.bg(bg.hsla()))
                        .child(
                            div()
                                .w(px(16.))
                                .flex_none()
                                .text_center()
                                .text_color(t.muted_foreground.hsla())
                                .child(line.mark()),
                        )
                        .child(line.text.clone())
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .size_full()
        .font_family(MONO)
        .text_size(px(11.))
        .into_any_element()
    }

    fn timing(&self, left: &Side, right: &Side, t: &Tokens) -> AnyElement {
        let side = |s: &Side| match s {
            Side::Ready(i) => TimingSide {
                timing: None,
                total_ms: i.flow.duration_ms,
            },
            _ => TimingSide::default(),
        };
        let timing = |s: &Side| match s {
            Side::Ready(i) => i.detail.as_ref().map(|d| d.timing.clone()),
            _ => None,
        };
        let (lt, rt) = (timing(left), timing(right));
        let rows = view::timing_rows(
            TimingSide {
                timing: lt.as_ref(),
                ..side(left)
            },
            TimingSide {
                timing: rt.as_ref(),
                ..side(right)
            },
        );
        let row = |cells: [String; 4], head: bool, t: &Tokens| {
            let [phase, a, b, delta] = cells;
            div()
                .flex()
                .border_b_1()
                .border_color(if head {
                    t.border.hsla()
                } else {
                    t.border.hsla().opacity(0.5)
                })
                .when(head, |d| {
                    d.text_color(t.muted_foreground.hsla()).font_weight(FontWeight::MEDIUM)
                })
                .child(div().flex_1().px(px(12.)).py(px(4.)).child(phase))
                .child(div().w(px(120.)).px(px(12.)).py(px(4.)).text_right().child(a))
                .child(div().w(px(120.)).px(px(12.)).py(px(4.)).text_right().child(b))
                .child(
                    div()
                        .w(px(120.))
                        .px(px(12.))
                        .py(px(4.))
                        .text_right()
                        .when(!head, |d| d.text_color(t.muted_foreground.hsla()))
                        .child(delta),
                )
        };
        div()
            .id("compare-timing")
            .role(Role::Table)
            .max_w(px(672.))
            .child(row(["Phase".into(), "A".into(), "B".into(), "B − A".into()], true, t))
            .children(
                rows.into_iter()
                    .map(|r| row([r.phase.to_owned(), r.a, r.b, r.delta], false, t)),
            )
            .test_support()
            .into_any_element()
    }
}

fn note(id: &'static str, text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div()
        .id(id)
        .p(px(16.))
        .text_color(t.muted_foreground.hsla())
        .child(text.into())
        .test_support()
        .into_any_element()
}

impl Focusable for CompareView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let left = self.side(self.a, cx);
        let right = self.side(self.b, cx);
        let req = self.header_rows(BodyPart::Request, cx);
        let resp = self.header_rows(BodyPart::Response, cx);
        let count = |n: usize| if n == 0 { String::new() } else { format!(" ({n})") };
        let labels = CompareTab::ALL.map(|tab| match tab {
            CompareTab::RequestHeaders => format!("{}{}", tab.label(), count(view::changed_count(&req))),
            CompareTab::ResponseHeaders => format!("{}{}", tab.label(), count(view::changed_count(&resp))),
            _ => tab.label().to_owned(),
        });
        let selected = CompareTab::ALL.iter().position(|x| *x == self.tab).unwrap_or(0);
        let weak = cx.weak_entity();
        let tabs = TabBar::new("compare-tabs")
            .xsmall()
            .selected_index(selected)
            .children(labels.into_iter().map(|l| Tab::new().label(l)))
            .on_click(move |ix: &usize, _, cx| {
                let tab = CompareTab::ALL[*ix];
                let _ = weak.update(cx, |v, cx| v.set_tab(tab, cx));
            });
        let volatile = self.tab.is_headers().then(|| {
            div()
                .ml_auto()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_color(t.muted_foreground.hsla())
                .child(
                    div()
                        .id("compare-ignore-volatile")
                        .flex_none()
                        .child(
                            Switch::new("compare-ignore-volatile-switch")
                                .small()
                                .checked(self.ignore_volatile)
                                .accessibility_label(view::IGNORE_VOLATILE)
                                .on_click(cx.listener(|v, on: &bool, _, cx| v.set_ignore_volatile(*on, cx))),
                        )
                        .test_support(),
                )
                .child(view::IGNORE_VOLATILE)
        });
        let content = match self.tab {
            CompareTab::RequestHeaders => Self::header_diff(&req, &t),
            CompareTab::ResponseHeaders => Self::header_diff(&resp, &t),
            CompareTab::RequestBody | CompareTab::ResponseBody => {
                let part = self.tab.body_part().unwrap_or(BodyPart::Response);
                match self.body_diff(part, cx) {
                    None => note("compare-loading", view::LOADING, &t),
                    Some(diff) => match &*diff {
                        BodyDiff::Note(text) => note("compare-body-note", text.clone(), &t),
                        BodyDiff::Lines(_) => self.lines(diff.clone(), &t),
                    },
                }
            }
            CompareTab::Timing => self.timing(&left, &right, &t),
        };
        // A fixed height: the body diff is a virtualised list.
        let viewport = window.viewport_size().height;
        let height = (viewport * 0.86 - px(64.)).max(px(320.));
        div()
            .id("compare")
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(view::COMPARE_TITLE)
            .h(height)
            .flex()
            .flex_col()
            .text_size(px(12.))
            .child(super::comment::header(
                "compare-title",
                view::COMPARE_TITLE,
                view::COMPARE_DESCRIPTION,
                cx,
            ))
            .child(
                div()
                    .mt(px(10.))
                    .flex()
                    .gap(px(1.))
                    .bg(t.border.hsla())
                    .border_1()
                    .border_color(t.border.hsla())
                    .child(self.flow_header("A", &left, &t))
                    .child(self.flow_header("B", &right, &t)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(t.border.hsla())
                    .child(tabs)
                    .children(volatile),
            )
            .child(div().min_h_0().flex_1().child(content))
            .test_support()
    }
}
