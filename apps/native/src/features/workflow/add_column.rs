//! "Add header column…" (`SmallDialogs.tsx` `AddColumnDialog`): a request
//! or response header shown as a flow table column, for every store. The
//! engine fills its values for existing flows in the background (M17).

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Selectable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, FocusHandle, Focusable, Global, Role, SharedString, Subscription, Window, div, px,
};
use pm_model::{BodyPart, HeaderColumn};
use pm_view::workflow as view;

use super::comment::{error_line, header};
use crate::features::integration::in_main_window;

#[derive(Default)]
pub struct Showing(pub Option<Entity<AddColumnDialog>>);

impl Global for Showing {}

pub fn showing(cx: &App) -> Option<Entity<AddColumnDialog>> {
    cx.try_global::<Showing>().and_then(|s| s.0.clone())
}

pub fn open(window: &mut Window, cx: &mut App) {
    if showing(cx).is_some() {
        return;
    }
    let dialog = cx.new(|cx| AddColumnDialog::new(window, cx));
    cx.set_global(Showing(Some(dialog.clone())));
    let content = dialog.clone();
    window.open_dialog(cx, move |d, _, _| {
        d.w(px(400.))
            .on_close(|_, _, cx| cx.set_global(Showing(None)))
            .child(content.clone())
    });
    dialog.update(cx, |d, cx| d.name.update(cx, |s, cx| s.focus(window, cx)));
}

pub fn close(cx: &mut App) {
    if showing(cx).is_some() {
        cx.set_global(Showing(None));
        in_main_window(cx, |window, cx| window.close_dialog(cx));
    }
}

pub struct AddColumnDialog {
    pub part: BodyPart,
    pub name: Entity<InputState>,
    pub error: Option<String>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl AddColumnDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> AddColumnDialog {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(view::ADD_COLUMN_PLACEHOLDER));
        let sub = cx.subscribe(&name, |this: &mut Self, _, e: &InputEvent, cx| match e {
            InputEvent::PressEnter { .. } => this.submit(cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            _ => {}
        });
        AddColumnDialog {
            part: BodyPart::Request,
            name,
            error: None,
            focus: cx.focus_handle(),
            _subscriptions: vec![sub],
        }
    }

    pub fn set_part(&mut self, part: BodyPart, cx: &mut Context<Self>) {
        self.part = part;
        cx.notify();
    }

    /// Add Column: checks the name, then adds it to the table (refused if
    /// it is there already or there are eight).
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if let Some(err) = view::header_name_error(&name) {
            self.error = Some(err.to_owned());
            cx.notify();
            return;
        }
        let column = HeaderColumn { part: self.part, name };
        let added = crate::features::flow_table::first(cx)
            .is_some_and(|table| table.update(cx, |t, cx| t.add_header_column(column, cx)));
        if added {
            close(cx);
        } else {
            self.error = Some(view::column_refused());
            cx.notify();
        }
    }
}

impl Focusable for AddColumnDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AddColumnDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let part = |part: BodyPart, label: &'static str, id: &'static str, cx: &mut Context<Self>| {
            let on = self.part == part;
            let b = Button::new(id).small().label(label).selected(on);
            (if on { b.primary() } else { b.outline() })
                .accessibility_label(SharedString::from(format!("Header of the {}", label.to_lowercase())))
                .on_click(cx.listener(move |d, _, _, cx| d.set_part(part, cx)))
        };
        let footer = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .mt(px(4.))
            .child(
                Button::new("add-column-cancel")
                    .outline()
                    .small()
                    .label("Cancel")
                    .on_click(|_, _, cx| close(cx)),
            )
            .child(
                Button::new("add-column-save")
                    .primary()
                    .small()
                    .label("Add Column")
                    .on_click(cx.listener(|d, _, _, cx| d.submit(cx))),
            );
        div()
            .id("add-column-dialog")
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(view::ADD_COLUMN_TITLE)
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(px(12.))
            .child(header(
                "add-column-title",
                view::ADD_COLUMN_TITLE,
                view::add_column_description(),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("add-column-part")
                            .role(Role::Group)
                            .aria_label("Request or response")
                            .flex()
                            .gap(px(4.))
                            .child(part(BodyPart::Request, "Request", "add-column-request", cx))
                            .child(part(BodyPart::Response, "Response", "add-column-response", cx)),
                    )
                    .child(
                        div().flex_1().font_family(super::compare::MONO).child(
                            Input::new(&self.name)
                                .id("add-column-name")
                                .small()
                                .aria_label("Header name"),
                        ),
                    ),
            )
            .children(error_line("add-column-error", self.error.as_deref(), cx))
            .child(footer)
            .test_support()
    }
}
