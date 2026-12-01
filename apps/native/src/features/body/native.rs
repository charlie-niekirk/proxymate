//! PDF, video and audio (G5; `MediaViews.tsx` `PdfView` and `MediaView`):
//! PDFKit and AVKit views from `pm_platform::window::native_child`, hosted
//! over a gpui element (G0 spike b). Each frame the element places its view
//! over its bounds, clipped to what's on screen; a view whose element isn't
//! painted in a frame is hidden by [`frame_end`] (another tab, another
//! flow), and while a gpui overlay is open in the window (a dialog, a sheet,
//! a toast) the view is hidden and a snapshot of it is painted instead,
//! since gpui draws under native views.
//!
//! Where there are no native views (Linux, offscreen renders) the viewer
//! shows its info line and "Open externally".

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Bounds, Context, Corners, Global, MouseButton, MouseDownEvent, Pixels, RenderImage, Role, SharedString, Task,
    WeakEntity, Window, WindowId, canvas, div, px,
};
use image::Frame;
use pm_platform::window::{MediaInfo, NativeChild, NativeContent, Rect};
use pm_theme::Rgba;
use pm_theme::kit::TokensExt as _;
use pm_view::body::media::{format_label, format_time, pages};
use pm_view::flow::format_size;

use super::menus::{self, BodyRef};
use super::{bar, centered, open_elsewhere};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Video,
    Audio,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Pdf => "PDF",
            Kind::Video => "video",
            Kind::Audio => "audio",
        }
    }
}

/// What the viewers know before and after the native view loads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub pages: Option<usize>,
    pub media: Option<MediaInfo>,
}

/// The native views by window, and each window's frame count, so
/// [`frame_end`] can hide the views no element painted.
#[derive(Default)]
struct Hosts {
    frames: HashMap<WindowId, u64>,
    views: Vec<(WindowId, WeakEntity<NativeView>)>,
}

impl Global for Hosts {}

/// Ends a window's frame for its native views: those not painted in it are
/// hidden. The last child of a window that shows body viewers.
pub fn frame_end() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, cx| {
            let id = window.window_handle().window_id();
            let Some(hosts) = cx.try_global::<Hosts>() else {
                return;
            };
            let frame = hosts.frames.get(&id).copied().unwrap_or(0);
            let views: Vec<_> = hosts
                .views
                .iter()
                .filter(|(w, _)| *w == id)
                .filter_map(|(_, v)| v.upgrade())
                .collect();
            for view in views {
                view.update(cx, |v, _| {
                    if v.painted != Some(frame)
                        && let Some(child) = &v.child
                    {
                        child.set_hidden(true);
                    }
                });
            }
            let hosts = cx.default_global::<Hosts>();
            hosts.views.retain(|(_, v)| v.upgrade().is_some());
            *hosts.frames.entry(id).or_default() += 1;
        },
    )
    .absolute()
    .size_0()
}

/// Whether gpui is drawing an overlay a native view would cover.
fn overlay_open(window: &mut Window, cx: &mut App) -> bool {
    window.has_active_dialog(cx) || window.has_active_sheet(cx) || !window.notifications(cx).is_empty()
}

/// Where players read their files and "Open externally" writes: a folder
/// of this process's in the temp dir, removed at quit.
pub fn media_dir() -> PathBuf {
    std::env::temp_dir().join(format!("proxymate-media-{}", std::process::id()))
}

/// A file name that is safe to create in [`media_dir`].
pub fn media_path(prefix: &str, file_name: &str) -> PathBuf {
    let clean: String = file_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "._-@+".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    media_dir().join(format!("{prefix}-{clean}"))
}

pub struct NativeView {
    id: SharedString,
    kind: Kind,
    bytes: Arc<Vec<u8>>,
    mime: String,
    size: u64,
    body: Option<BodyRef>,
    /// A player's file, once written.
    file: Option<PathBuf>,
    meta: Meta,
    child: Option<Box<dyn NativeChild>>,
    /// Why there is no native view.
    error: Option<String>,
    /// Painted while an overlay hides the view, where it goes (points from
    /// the view's top left; `None` fills it).
    snapshot: Option<(Arc<RenderImage>, Option<Rect>)>,
    /// The window frame this view was last painted in.
    painted: Option<u64>,
    _prepare: Option<Task<()>>,
}

impl NativeView {
    pub fn new(
        id: impl Into<SharedString>,
        kind: Kind,
        bytes: Arc<Vec<u8>>,
        mime: String,
        size: u64,
        body: Option<BodyRef>,
        cx: &mut Context<Self>,
    ) -> Self {
        let file = body.as_ref().map(|b| {
            let part = match b.part {
                pm_model::BodyPart::Request => "request",
                pm_model::BodyPart::Response => "response",
            };
            media_path(&format!("{}-{}-{part}", b.flow.store, b.flow.id), &b.file_name)
        });
        let task = {
            let (bytes, file) = (bytes.clone(), file.clone());
            cx.background_spawn(async move {
                match kind {
                    Kind::Pdf => Ok((
                        None,
                        Meta {
                            pages: pm_platform::window::pdf_pages(&bytes),
                            media: None,
                        },
                    )),
                    Kind::Video | Kind::Audio => {
                        let file = file.unwrap_or_else(|| media_path("part", "media"));
                        std::fs::create_dir_all(media_dir()).map_err(|e| e.to_string())?;
                        std::fs::write(&file, &*bytes).map_err(|e| e.to_string())?;
                        let media = pm_platform::window::media_info(&file);
                        Ok((Some(file), Meta { pages: None, media }))
                    }
                }
            })
        };
        let prepare = cx.spawn(async move |this, cx| {
            let result: Result<(Option<PathBuf>, Meta), String> = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((file, meta)) => {
                        this.file = file;
                        this.meta = meta;
                    }
                    Err(e) => this.error = Some(e),
                }
                this._prepare = None;
                cx.notify();
            });
        });
        NativeView {
            id: id.into(),
            kind,
            bytes,
            mime,
            size,
            body,
            file: None,
            meta: Meta::default(),
            child: None,
            error: None,
            snapshot: None,
            painted: None,
            _prepare: Some(prepare),
        }
    }

    /// Sets what tests and offscreen renders can't probe.
    pub fn set_meta(&mut self, meta: Meta, cx: &mut Context<Self>) {
        self.meta = meta;
        cx.notify();
    }

    /// "PDF · 3 pages · 12 KB", "MP4 · 0:03.2 · 640 × 360 px · 1.2 MB".
    pub fn info(&self) -> String {
        let mut items = vec![match self.kind {
            Kind::Pdf => "PDF".to_owned(),
            _ => format_label(&self.mime),
        }];
        if let Some(n) = self.meta.pages {
            items.push(pages(n));
        }
        if let Some(m) = self.meta.media {
            if let Some(d) = m.duration {
                items.push(format_time(d));
            }
            if m.width > 0 {
                items.push(format!("{} × {} px", m.width, m.height));
            }
        }
        items.push(format_size(self.size));
        items.join(" · ")
    }

    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": self.kind.noun(),
            "native": self.child.is_some(),
            "error": self.error,
            "info": self.info(),
            "snapshot": self.snapshot.is_some(),
        })
    }

    pub fn has_native_view(&self) -> bool {
        self.child.is_some()
    }

    /// Makes the native view once its content is ready.
    fn ensure_child(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.child.is_some() || self.error.is_some() || self._prepare.is_some() {
            return;
        }
        let content = match self.kind {
            Kind::Pdf => NativeContent::Pdf(&self.bytes),
            Kind::Video | Kind::Audio => match &self.file {
                Some(f) => NativeContent::Player(f),
                None => return,
            },
        };
        match pm_platform::window::native_child(window, content) {
            Ok(child) => {
                self.child = Some(child);
                let id = window.window_handle().window_id();
                let weak = cx.weak_entity();
                cx.default_global::<Hosts>().views.push((id, weak));
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// Places the view over `bounds` (or paints its snapshot under an
    /// overlay).
    fn paint_at(&mut self, bounds: Bounds<Pixels>, overlay: bool, under: Rgba, window: &mut Window, cx: &mut App) {
        let Some(child) = &self.child else {
            return;
        };
        let id = window.window_handle().window_id();
        self.painted = Some(
            cx.try_global::<Hosts>()
                .and_then(|h| h.frames.get(&id).copied())
                .unwrap_or(0),
        );
        let clip = bounds.intersect(&window.content_mask().bounds);
        if overlay {
            if self.snapshot.is_none() {
                self.snapshot = child
                    .snapshot()
                    .and_then(|s| decode_png(&s.png).map(|image| (image, s.at)));
            }
            child.set_hidden(true);
            window.paint_quad(gpui_kit::fill(clip, under.hsla()));
            if let Some((image, at)) = &self.snapshot {
                let target = match at {
                    Some(r) => Bounds {
                        origin: gpui_kit::point(bounds.origin.x + px(r.x as f32), bounds.origin.y + px(r.y as f32)),
                        size: gpui_kit::size(px(r.width as f32), px(r.height as f32)),
                    },
                    None => clip,
                };
                let _ = window.paint_image(clip, target, Corners::default(), image.clone(), 0, false);
            }
            return;
        }
        self.snapshot = None;
        let rect = |b: Bounds<Pixels>| Rect {
            x: f64::from(f32::from(b.origin.x)),
            y: f64::from(f32::from(b.origin.y)),
            width: f64::from(f32::from(b.size.width)),
            height: f64::from(f32::from(b.size.height)),
        };
        child.place(rect(bounds), rect(clip));
        child.set_hidden(clip.size.width <= px(0.) || clip.size.height <= px(0.));
    }
}

fn decode_png(png: &[u8]) -> Option<Arc<RenderImage>> {
    let mut rgba = image::load_from_memory(png).ok()?.to_rgba8();
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
}

impl Render for NativeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        self.ensure_child(window, cx);
        let label = match self.kind {
            Kind::Pdf => "PDF".to_owned(),
            _ => format_label(&self.mime),
        };
        let header = bar(&t).child(
            div()
                .id(SharedString::from(format!("{}-info", self.id)))
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(t.muted_foreground.hsla())
                .child(self.info())
                .test_support(),
        );
        let content = if self.child.is_some() {
            let this = cx.weak_entity();
            let under = t.pane_table;
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let overlay = overlay_open(window, cx);
                    if let Some(v) = this.upgrade() {
                        v.update(cx, |v, cx| v.paint_at(bounds, overlay, under, window, cx));
                    }
                },
            )
            .size_full()
            .into_any_element()
        } else if self._prepare.is_some() {
            centered("Loading…", &t)
        } else {
            // PDFKit's own refusal is worth reading; a window without native
            // views (Linux, offscreen) isn't.
            let why = match &self.error {
                Some(e) if e.contains("PDFKit") => format!("{e}. Open it in its own app instead."),
                _ => format!("{label} can't be shown here: open it in its own app."),
            };
            open_elsewhere(&self.id, why, self.body.clone(), &t)
        };
        let body = self.body.clone();
        div()
            .id(self.id.clone())
            .role(Role::Region)
            .aria_label(SharedString::from(format!("{} viewer", self.kind.noun())))
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .id(SharedString::from(format!("{}-content", self.id)))
                    .flex_1()
                    .min_h_0()
                    .bg(t.pane_table.hsla())
                    .on_mouse_down(MouseButton::Right, move |e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        menus::body_items(crate::features::context_menu::Menu::new(), body.as_ref())
                            .show(e.position, window, cx);
                    })
                    .child(content),
            )
    }
}
