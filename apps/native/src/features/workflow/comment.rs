//! "Comment…" (`SmallDialogs.tsx` `CommentDialog`): a flow's note, kept
//! with it in saved sessions and HAR exports. A dialog on the main window;
//! ⌘↩ or Save stores it, Remove clears it, and the engine's refusal (too
//! long, the flow is gone) shows inline.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Div, Entity, FocusHandle, Focusable, FontWeight, Global, Role, SharedString, Subscription, Window,
    div, px,
};
use pm_theme::kit::TokensExt as _;
use pm_view::workflow as view;

use crate::bridge::mutations;
use crate::features::inspector::actions::FlowRef;
use crate::features::integration::in_main_window;
use crate::workspace::Workspace;

/// The open Comment dialog.
#[derive(Default)]
pub struct Showing(pub Option<Entity<CommentDialog>>);

impl Global for Showing {}

pub fn showing(cx: &App) -> Option<Entity<CommentDialog>> {
    cx.try_global::<Showing>().and_then(|s| s.0.clone())
}

/// Opens the dialog on `flow`, filled with its comment: the table's row
/// when it is loaded, else the engine's summary.
pub fn open(flow: FlowRef, cx: &mut App) {
    if let Some(comment) = table_comment(flow, cx) {
        in_main_window(cx, move |window, cx| show(flow, comment, window, cx));
        return;
    }
    let Some(engine) = Workspace::global(cx).and_then(|w| w.read(cx).engine().cloned()) else {
        in_main_window(cx, move |window, cx| show(flow, String::new(), window, cx));
        return;
    };
    let task = cx.background_spawn(async move {
        engine
            .get_flow_in(flow.store, flow.id)
            .and_then(|f| f.comment.map(|c| c.to_string()))
            .unwrap_or_default()
    });
    cx.spawn(async move |cx| {
        let comment = task.await;
        cx.update(|cx| in_main_window(cx, move |window, cx| show(flow, comment, window, cx)));
    })
    .detach();
}

/// The comment of `flow` as the table shows it, if its row is loaded.
fn table_comment(flow: FlowRef, cx: &App) -> Option<String> {
    let table = crate::features::flow_table::first(cx)?;
    let t = table.read(cx);
    if t.store() != flow.store {
        return None;
    }
    let grid = t.grid().read(cx);
    let row = (0..grid.len())
        .filter_map(|i| grid.row(i))
        .find(|r| r.id() == flow.id)?;
    Some(row.row.23.as_deref().unwrap_or_default().to_owned())
}

/// Shows the dialog with `initial` in the field.
pub fn show(flow: FlowRef, initial: String, window: &mut Window, cx: &mut App) {
    if showing(cx).is_some() {
        return;
    }
    let dialog = cx.new(|cx| CommentDialog::new(flow, initial, window, cx));
    cx.set_global(Showing(Some(dialog.clone())));
    let content = dialog.clone();
    window.open_dialog(cx, move |d, _, _| {
        d.w(px(440.))
            .on_close(|_, _, cx| cx.set_global(Showing(None)))
            .child(content.clone())
    });
    // After the dialog took the focus: the field has it.
    dialog.update(cx, |d, cx| d.input.update(cx, |s, cx| s.focus(window, cx)));
}

/// Closes the dialog (after a save, or Cancel).
pub fn close(cx: &mut App) {
    if showing(cx).is_some() {
        cx.set_global(Showing(None));
        in_main_window(cx, |window, cx| window.close_dialog(cx));
    }
}

pub struct CommentDialog {
    pub flow: FlowRef,
    /// The comment it opened with (Remove shows when there is one).
    pub initial: String,
    pub input: Entity<TextareaState>,
    pub error: Option<String>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl CommentDialog {
    pub fn new(flow: FlowRef, initial: String, window: &mut Window, cx: &mut Context<Self>) -> CommentDialog {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder(view::COMMENT_PLACEHOLDER)
                .default_value(initial.clone())
        });
        // ⌘↩ saves (the textarea's secondary Enter never inserts a newline).
        let sub = cx.subscribe(&input, |this: &mut Self, _, e: &InputEvent, cx| {
            if let InputEvent::PressEnter { secondary: true, .. } = e {
                this.save(cx);
            }
        });
        CommentDialog {
            flow,
            initial,
            input,
            error: None,
            focus: cx.focus_handle(),
            _subscriptions: vec![sub],
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Save: the field's text (trimmed by the engine; empty removes it).
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        self.store(text, cx);
    }

    /// Remove: clears the comment.
    pub fn remove(&mut self, cx: &mut Context<Self>) {
        self.store(String::new(), cx);
    }

    fn store(&mut self, text: String, cx: &mut Context<Self>) {
        self.error = None;
        let this = cx.weak_entity();
        mutations::comment_flow(
            self.flow.store,
            self.flow.id,
            text,
            move |answer, cx| match answer {
                Ok(()) => close(cx),
                Err(err) => {
                    let _ = this.update(cx, |d, cx| {
                        d.error = Some(err);
                        cx.notify();
                    });
                }
            },
            cx,
        );
        cx.notify();
    }
}

impl Focusable for CommentDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A dialog's title and description (`DialogHeader`).
pub fn header(id: &'static str, title: impl Into<SharedString>, description: impl Into<SharedString>, cx: &App) -> Div {
    let t = cx.tokens();
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .id(id)
                .role(Role::Heading)
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(div().text_color(t.muted_foreground.hsla()).child(description.into()))
}

/// An error line under a form.
pub fn error_line(id: &'static str, error: Option<&str>, cx: &App) -> Option<impl IntoElement + use<>> {
    let t = cx.tokens();
    error.map(|e| {
        div()
            .id(id)
            .role(Role::Alert)
            .text_color(t.destructive.hsla())
            .child(e.to_owned())
            .test_support()
    })
}

impl Render for CommentDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let footer = div()
            .flex()
            .gap(px(8.))
            .mt(px(4.))
            .when(!self.initial.is_empty(), |d| {
                d.child(
                    Button::new("comment-remove")
                        .ghost()
                        .small()
                        .label("Remove")
                        .on_click(cx.listener(|d, _, _, cx| d.remove(cx))),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("comment-cancel")
                    .outline()
                    .small()
                    .label("Cancel")
                    .on_click(|_, _, cx| close(cx)),
            )
            .child(
                Button::new("comment-save")
                    .primary()
                    .small()
                    .label("Save")
                    .on_click(cx.listener(|d, _, _, cx| d.save(cx))),
            );
        div()
            .id("comment-dialog")
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(view::COMMENT_TITLE)
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(px(12.))
            .child(header(
                "comment-title",
                view::COMMENT_TITLE,
                view::COMMENT_DESCRIPTION,
                cx,
            ))
            .child(
                div()
                    .text_size(px(13.))
                    .child(Textarea::new(&self.input).aria_label("Comment")),
            )
            .children(error_line("comment-error", self.error.as_deref(), cx))
            .child(footer)
            .test_support()
    }
}
