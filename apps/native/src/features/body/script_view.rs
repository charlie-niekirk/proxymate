//! A view a view script produced (G10; `ScriptViewBody.tsx`), shown through
//! the built-in viewer for its kind: JSON, XML, HTML and text in the code
//! editor (or the CodeView past the 2 MB limit), hex in the HexView, an
//! image in the image viewer. Used by the Body tab's "Scripts" group and
//! the Scripts window's Test tab. Formatting runs on the background
//! executor, as the pane's own viewers.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, Role, SharedString, Task, Window, div, px};
use pm_model::ScriptView;
use pm_theme::kit::TokensExt as _;
use pm_view::body::registry::ViewerId;
use pm_view::scripts::{view_bytes, view_kind_label, view_mime, viewer_for};
use pm_widgets::hex_view::HexView;

use super::menus::{self, BodyRef};
use super::view::{BINARY, Prepared, Surface, SurfaceOpts, prepare};
use super::{image, view};
use crate::features::context_menu::Menu;

enum Shown {
    Message(SharedString),
    Code(Surface),
    Hex(Entity<HexView>),
    Image(Entity<image::ImageView>),
}

pub struct ScriptViewBody {
    id: SharedString,
    view: ScriptView,
    /// The flow's body the menus' Copy body and Save… act on.
    body: Option<BodyRef>,
    shown: Option<Shown>,
    _preparing: Option<Task<()>>,
}

impl ScriptViewBody {
    pub fn new(
        id: impl Into<SharedString>,
        view: ScriptView,
        body: Option<BodyRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = ScriptViewBody {
            id: id.into(),
            view,
            body,
            shown: None,
            _preparing: None,
        };
        this.build(window, cx);
        this
    }

    pub fn view(&self) -> &ScriptView {
        &self.view
    }

    /// The text shown (code viewers), for tests and the dev remote.
    pub fn text(&self, cx: &gpui_kit::App) -> Option<SharedString> {
        match self.shown.as_ref()? {
            Shown::Code(s) => Some(s.text(cx)),
            _ => None,
        }
    }

    pub fn describe(&self) -> &'static str {
        match &self.shown {
            None => "preparing",
            Some(Shown::Message(_)) => "message",
            Some(Shown::Code(_)) => "code",
            Some(Shown::Hex(_)) => "hex",
            Some(Shown::Image(_)) => "image",
        }
    }

    fn build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bytes = Arc::new(view_bytes(&self.view));
        let viewer = viewer_for(self.view.kind);
        let mime = view_mime(&self.view);
        match viewer {
            ViewerId::Hex => {
                let (menu_bytes, body) = (bytes.clone(), self.body.clone());
                let id = format!("{}-hex", self.id);
                self.shown = Some(Shown::Hex(cx.new(|cx| {
                    HexView::new(id, bytes, cx).on_menu(move |req, window, cx| {
                        menus::hex(&menu_bytes, req.row, req.offset, req.selection, body.as_ref()).show(
                            req.position,
                            window,
                            cx,
                        )
                    })
                })));
            }
            ViewerId::Image => {
                let size = bytes.len() as u64;
                let id = format!("{}-image", self.id);
                self.shown = Some(Shown::Image(cx.new(|cx| {
                    image::ImageView::new(
                        id,
                        image::ImageInput {
                            bytes,
                            mime,
                            size,
                            body: None,
                        },
                        false,
                        cx,
                    )
                })));
            }
            _ => {
                let content_type = mime;
                let task = cx.background_spawn(async move { prepare(viewer, &bytes, Some(&content_type)) });
                let size = view_bytes_len(&self.view);
                self._preparing = Some(cx.spawn_in(window, async move |this, cx| {
                    let prepared = task.await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.shown = Some(this.surface(prepared, viewer, size, window, cx));
                        cx.notify();
                    });
                }));
            }
        }
    }

    fn surface(
        &self,
        prepared: Prepared,
        viewer: ViewerId,
        size: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Shown {
        let body = self.body.clone();
        let menu: view::CodeMenu = Rc::new(move |selection, text, position, window, cx| {
            menus::code(selection, text, Menu::new(), body.as_ref()).show(position, window, cx)
        });
        let opts = SurfaceOpts::for_size(size, false, viewer == ViewerId::Text);
        let id = format!("{}-code", self.id);
        let label = format!("Script view: {}", self.view.title);
        let text = match prepared {
            Prepared::Text { text, .. } | Prepared::Script { text, .. } | Prepared::Form { text, .. } => text,
            Prepared::Binary => return Shown::Message(BINARY.into()),
            // A JSON view goes to the JSON viewer, which never makes a tree;
            // the others don't apply to a script's text.
            _ => SharedString::from(self.view.text.clone().unwrap_or_default()),
        };
        Shown::Code(Surface::new(&id, &label, text, viewer, opts, menu, window, cx))
    }
}

fn view_bytes_len(view: &ScriptView) -> usize {
    view.text
        .as_ref()
        .map_or_else(|| view.base64.as_ref().map_or(0, |b| b.len() / 4 * 3), String::len)
}

impl Render for ScriptViewBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let content: AnyElement = match &self.shown {
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(t.muted_foreground.hsla())
                .child("Formatting…")
                .into_any_element(),
            Some(Shown::Message(text)) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(t.muted_foreground.hsla())
                .child(text.clone())
                .into_any_element(),
            Some(Shown::Code(surface)) => surface.element(),
            Some(Shown::Hex(v)) => v.clone().into_any_element(),
            Some(Shown::Image(v)) => v.clone().into_any_element(),
        };
        div()
            .id(self.id.clone())
            .role(Role::Region)
            .aria_label(SharedString::from(format!(
                "Script view {} ({})",
                self.view.title,
                view_kind_label(self.view.kind)
            )))
            .size_full()
            .child(content)
    }
}
