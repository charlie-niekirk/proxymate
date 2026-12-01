//! "Repeat…" ⌥⌘R (`RepeatDialog.tsx`): sends a recorded request N times, C
//! at a time, each a new live flow marked as repeated
//! (`Engine::repeat`). Progress, the status counts and the latency
//! percentiles update as it runs (`RepeatProgress`, at most every 100 ms);
//! closing the dialog stops it.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Global, Role, SharedString, Window, div, px,
};
use pm_model::{RepeatId, RepeatProgress};
use pm_theme::kit::TokensExt as _;
use pm_view::workflow::{self as view, RepeatFields};
use pm_widgets::flow_grid::row::status_colors;

use super::comment::error_line;
use crate::bridge::mutations;
use crate::features::documents::with_workspace;
use crate::features::inspector::actions::FlowRef;
use crate::features::integration::in_main_window;

#[derive(Default)]
pub struct Showing(pub Option<Entity<RepeatDialog>>);

impl Global for Showing {}

pub fn showing(cx: &App) -> Option<Entity<RepeatDialog>> {
    cx.try_global::<Showing>().and_then(|s| s.0.clone())
}

/// Opens Repeat on `flow` (one dialog at a time: a second open is ignored).
pub fn open(flow: FlowRef, window: &mut Window, cx: &mut App) {
    if showing(cx).is_some() {
        return;
    }
    let dialog = cx.new(|cx| RepeatDialog::new(flow, RepeatFields::default(), window, cx));
    cx.set_global(Showing(Some(dialog.clone())));
    let content = dialog.clone();
    window.open_dialog(cx, move |d, _, _| {
        d.w(px(460.)).on_close(|_, _, cx| closed(cx)).child(content.clone())
    });
    dialog.update(cx, |d, cx| d.iterations.update(cx, |s, cx| s.focus(window, cx)));
}

/// The dialog went away: a repeat still running stops.
fn closed(cx: &mut App) {
    if let Some(dialog) = showing(cx) {
        dialog.update(cx, |d, cx| d.stop(cx));
    }
    cx.set_global(Showing(None));
}

pub fn close(cx: &mut App) {
    if showing(cx).is_some() {
        closed(cx);
        in_main_window(cx, |window, cx| window.close_dialog(cx));
    }
}

pub struct RepeatDialog {
    pub flow: FlowRef,
    pub iterations: Entity<InputState>,
    pub concurrency: Entity<InputState>,
    pub delay: Entity<InputState>,
    pub apply_rules: bool,
    /// The latest progress of the last run.
    pub progress: Option<RepeatProgress>,
    /// The repeat running now.
    pub running: Option<RepeatId>,
    /// Started, waiting for the engine's id.
    starting: bool,
    pub error: Option<String>,
    focus: FocusHandle,
}

impl RepeatDialog {
    pub fn new(flow: FlowRef, fields: RepeatFields, window: &mut Window, cx: &mut Context<Self>) -> RepeatDialog {
        let mut input =
            |text: String, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx).default_value(text));
        RepeatDialog {
            flow,
            iterations: input(fields.iterations, cx),
            concurrency: input(fields.concurrency, cx),
            delay: input(fields.delay, cx),
            apply_rules: fields.apply_rules,
            progress: None,
            running: None,
            starting: false,
            error: None,
            focus: cx.focus_handle(),
        }
    }

    /// The fields as typed.
    pub fn fields(&self, cx: &App) -> RepeatFields {
        let text = |s: &Entity<InputState>| s.read(cx).value().to_string();
        RepeatFields {
            iterations: text(&self.iterations),
            concurrency: text(&self.concurrency),
            delay: text(&self.delay),
            apply_rules: self.apply_rules,
        }
    }

    /// Fills the fields (the dev remote; tests).
    pub fn set_fields(&mut self, fields: RepeatFields, window: &mut Window, cx: &mut Context<Self>) {
        self.iterations
            .update(cx, |s, cx| s.set_value(fields.iterations, window, cx));
        self.concurrency
            .update(cx, |s, cx| s.set_value(fields.concurrency, window, cx));
        self.delay.update(cx, |s, cx| s.set_value(fields.delay, window, cx));
        self.apply_rules = fields.apply_rules;
        cx.notify();
    }

    /// Running, or about to.
    pub fn is_live(&self) -> bool {
        self.starting || self.running.is_some() || view::is_running(self.progress.as_ref())
    }

    /// Start / Run Again.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_live() {
            return;
        }
        self.error = None;
        self.progress = None;
        self.starting = true;
        let opts = self.fields(cx).opts();
        let (tx, rx) = async_channel::unbounded::<RepeatProgress>();
        // The engine's sink only enqueues; this task drains into the dialog.
        cx.spawn(async move |this, cx| {
            while let Ok(p) = rx.recv().await {
                let mut latest = p;
                while let Ok(more) = rx.try_recv() {
                    latest = more;
                }
                let finished = latest.finished;
                let alive = this.update(cx, |d, cx| {
                    if finished {
                        d.running = None;
                        d.starting = false;
                    }
                    d.progress = Some(latest);
                    cx.notify();
                });
                if alive.is_err() || finished {
                    break;
                }
            }
        })
        .detach();
        let this = cx.weak_entity();
        mutations::start_repeat(
            self.flow.store,
            self.flow.id,
            opts,
            Box::new(move |p| {
                let _ = tx.try_send(p);
            }),
            move |answer, cx| {
                let _ = this.update(cx, |d, cx| {
                    d.starting = false;
                    match answer {
                        // Unless it already finished.
                        Ok(id) if !d.progress.as_ref().is_some_and(|p| p.finished) => d.running = Some(id),
                        Ok(_) => {}
                        Err(err) => d.error = Some(err),
                    }
                    cx.notify();
                });
            },
            cx,
        );
        cx.notify();
    }

    /// Stop: requests in flight finish; the last progress says "Stopped.".
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self
            .running
            .or_else(|| self.progress.as_ref().filter(|p| !p.finished).map(|p| p.id))
        {
            mutations::cancel_repeat(id, cx);
        }
    }

    /// Show Flows: the live tab, unfiltered, the last repeated flow selected.
    pub fn show_flows(&mut self, cx: &mut Context<Self>) {
        let Some(last) = self.progress.as_ref().and_then(|p| p.last_flow) else {
            return;
        };
        with_workspace(cx, |w, cx| w.set_text(String::new(), cx));
        crate::features::replay::show_live_flow(last, cx);
        close(cx);
    }

    fn field(&self, label: &str, hint: &str, id: &'static str, state: &Entity<InputState>, live: bool) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().child(format!("{label} ({hint})")))
            .child(
                Input::new(state)
                    .id(id)
                    .small()
                    .disabled(live)
                    .aria_label(SharedString::from(label.to_owned())),
            )
            .into_any_element()
    }

    fn summary(&self, p: &RepeatProgress, cx: &App) -> AnyElement {
        let t = cx.tokens();
        let fraction = view::fraction(p);
        let bar = div()
            .flex_1()
            .h(px(6.))
            .rounded_full()
            .bg(t.muted.hsla())
            .overflow_hidden()
            .child(div().h_full().w(gpui_kit::relative(fraction)).bg(t.primary.hsla()));
        let chips = view::status_chips(&p.statuses).into_iter().map(|chip| {
            let (fg, bg) = status_colors(t, chip.tone);
            div()
                .px(px(6.))
                .py(px(2.))
                .rounded(px(3.))
                .font_family(super::compare::MONO)
                .text_color(fg.hsla())
                .when_some(bg, |d, bg| d.bg(bg.hsla()))
                .child(chip.label)
        });
        let latency = view::latency(p).map(|l| div().flex_1().child(l));
        div()
            .id("repeat-summary")
            .role(Role::Status)
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border.hsla())
            .bg(t.muted.hsla().opacity(0.4))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(bar)
                    .child(div().id("repeat-done").child(view::done_line(p)).test_support()),
            )
            .child(
                div()
                    .id("repeat-statuses")
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(chips)
                    .test_support(),
            )
            .child(div().flex().text_color(t.muted_foreground.hsla()).children(latency))
            .children(view::outcome(p).map(|(text, error)| {
                div()
                    .id("repeat-outcome")
                    .text_color(if error { t.destructive } else { t.muted_foreground }.hsla())
                    .child(text)
                    .test_support()
            }))
            .test_support()
            .into_any_element()
    }
}

/// A switch in a box the dev remote and tests can click by id.
fn switch_box(id: &'static str, switch: Switch) -> AnyElement {
    div().id(id).flex_none().child(switch).test_support().into_any_element()
}

impl Focusable for RepeatDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RepeatDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let live = self.is_live();
        let finished = self.progress.as_ref().is_some_and(|p| p.finished);
        let [iterations, concurrency, delay] = view::repeat_field_labels();
        let title = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .id("repeat-title")
            .role(Role::Heading)
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(pm_widgets::icon(IconName::Repeat, t.foreground.hsla(), 16.))
            .child(view::REPEAT_TITLE);
        let show_flows = finished && self.progress.as_ref().is_some_and(|p| p.last_flow.is_some());
        let footer = div()
            .flex()
            .gap(px(8.))
            .mt(px(4.))
            .when(show_flows, |d| {
                d.child(
                    Button::new("repeat-show")
                        .ghost()
                        .small()
                        .label("Show Flows")
                        .on_click(cx.listener(|d, _, _, cx| d.show_flows(cx))),
                )
            })
            .child(div().flex_1())
            .child(if live {
                Button::new("repeat-cancel")
                    .outline()
                    .small()
                    .label("Stop")
                    .on_click(cx.listener(|d, _, _, cx| d.stop(cx)))
            } else {
                Button::new("repeat-close")
                    .outline()
                    .small()
                    .label("Close")
                    .on_click(|_, _, cx| close(cx))
            })
            .child(
                Button::new("repeat-start")
                    .primary()
                    .small()
                    .label(view::start_label(self.progress.as_ref()))
                    .disabled(live)
                    .on_click(cx.listener(|d, _, _, cx| d.start(cx))),
            );
        div()
            .id("repeat-dialog")
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(view::REPEAT_TITLE)
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(px(12.))
            .child(
                div().flex().flex_col().gap(px(4.)).child(title).child(
                    div()
                        .text_color(t.muted_foreground.hsla())
                        .child(view::REPEAT_DESCRIPTION),
                ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .text_color(t.muted_foreground.hsla())
                    .child(div().flex_1().child(self.field(
                        iterations.0,
                        &iterations.1,
                        "repeat-iterations",
                        &self.iterations,
                        live,
                    )))
                    .child(div().flex_1().child(self.field(
                        concurrency.0,
                        &concurrency.1,
                        "repeat-concurrency",
                        &self.concurrency,
                        live,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .child(self.field(delay.0, &delay.1, "repeat-delay", &self.delay, live)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(switch_box(
                        "repeat-rules",
                        Switch::new("repeat-rules-switch")
                            .small()
                            .checked(self.apply_rules)
                            .disabled(live)
                            .accessibility_label(view::APPLY_RULES)
                            .on_click(cx.listener(|d, on: &bool, _, cx| {
                                d.apply_rules = *on;
                                cx.notify();
                            })),
                    ))
                    .child(view::APPLY_RULES),
            )
            .children(self.progress.as_ref().map(|p| self.summary(p, cx)))
            .children(error_line("repeat-error", self.error.as_deref(), cx))
            .child(footer)
            .test_support()
    }
}
