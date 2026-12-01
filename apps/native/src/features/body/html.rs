//! The HTML Preview (G5; `TextViews.tsx` `HtmlPreview`): the page's safe
//! copy (`pm_view::body::html_preview`, every remote URL and script gone)
//! rendered by gpui-kit's HTML renderer, a subset of HTML with no CSS
//! layout, with no loads of any kind: only `data:` images show, and links
//! are plain text. "Open in browser" opens the same safe copy, where its
//! Content-Security-Policy blocks anything left.

use std::sync::Arc;

use gpui_kit::base::{TestSupportExt as _, TextView};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Image, ImageFormat, ImageSource, Role, SharedString, SharedUri, Task, Window, div, px};
use pm_theme::kit::TokensExt as _;
use pm_view::body::html_preview::{data_url, preview};

use super::native::{media_dir, media_path};
use super::{centered, note};
use crate::features::clipboard::report_error;

/// What a preview image resolves to: `data:` URLs decoded, everything else
/// an image that never loads.
fn image_source(uri: &SharedUri) -> ImageSource {
    let image = data_url(uri.as_ref())
        .and_then(|(mime, bytes)| ImageFormat::from_mime_type(&mime).map(|f| Image::from_bytes(f, bytes)))
        .unwrap_or_else(|| Image::from_bytes(ImageFormat::Png, Vec::new()));
    ImageSource::Image(Arc::new(image))
}

pub struct HtmlPreview {
    id: SharedString,
    /// The safe copy, once made, and its body alone (what renders here).
    document: Option<(SharedString, SharedString)>,
    /// The page's file name, for "Open in browser".
    file_name: String,
    _prepare: Task<()>,
}

impl HtmlPreview {
    pub fn new(id: impl Into<SharedString>, html: SharedString, file_name: String, cx: &mut Context<Self>) -> Self {
        let task = cx.background_spawn(async move { preview(&html) });
        let prepare = cx.spawn(async move |this, cx| {
            let p = task.await;
            let _ = this.update(cx, |this, cx| {
                this.document = Some((p.document.into(), p.body.into()));
                cx.notify();
            });
        });
        HtmlPreview {
            id: id.into(),
            document: None,
            file_name,
            _prepare: prepare,
        }
    }

    /// The safe copy (tests, the dev remote).
    pub fn document(&self) -> Option<&SharedString> {
        self.document.as_ref().map(|(d, _)| d)
    }

    /// Writes the safe copy and opens it with the system's browser.
    pub fn open_in_browser(&self, cx: &mut App) {
        let Some((doc, _)) = self.document.clone() else {
            return;
        };
        let name = if self.file_name.to_ascii_lowercase().ends_with(".html") {
            self.file_name.clone()
        } else {
            format!("{}.html", self.file_name)
        };
        let path = media_path("preview", &name);
        let written = std::fs::create_dir_all(media_dir()).and_then(|()| std::fs::write(&path, doc.as_bytes()));
        match written {
            Ok(()) => cx.open_with_system(&path),
            Err(e) => report_error("Couldn't write the preview", e, cx),
        }
    }
}

impl Render for HtmlPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let content = match &self.document {
            None => centered("Preparing preview…", &t),
            Some((_, body)) => div()
                .id(SharedString::from(format!("{}-scroll", self.id)))
                .size_full()
                .overflow_y_scroll()
                .bg(t.pane_table.hsla())
                .text_color(t.foreground.hsla())
                .p(px(16.))
                .child(
                    TextView::html(SharedString::from(format!("{}-html", self.id)), body.clone())
                        .image_source(image_source)
                        .link(|_, _| None)
                        .selectable(true),
                )
                .into_any_element(),
        };
        div()
            .id(self.id.clone())
            .role(Role::Region)
            .aria_label("HTML preview")
            .size_full()
            .flex()
            .flex_col()
            .child(
                note("html-preview-note", false, &t)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child("Scripts, forms and network loads are blocked; layout is simplified."),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{}-open", self.id)))
                            .outline()
                            .xsmall()
                            .label("Open in browser")
                            .tooltip("Open the safe copy (remote URLs removed) in your browser")
                            .on_click(cx.listener(|this, _, _, cx| this.open_in_browser(cx))),
                    )
                    .test_support(),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}
