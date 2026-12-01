//! The Image viewer (G5; `MediaViews.tsx` `ImageView`): PNG, JPEG, GIF,
//! WebP, BMP and ICO decoded with the `image` crate (EXIF orientation
//! applied, every frame of an animation kept), SVG rasterised with resvg
//! with no loads of any kind (only `data:` images inside it), on a
//! checkerboard. Fit, actual size and 10–1600% zoom; dimensions, format,
//! the animated flag, size and EXIF orientation; Save and Copy (as PNG).
//!
//! AVIF needs a native AV1 decoder the `image` crate only has through
//! dav1d, so it shows its size (from the `ispe` box) and "Open
//! externally" instead (a G5 deviation).

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Bounds, Context, Global, ImageSource, MouseButton, MouseDownEvent, Pixels, RenderImage, Role, SharedString,
    Size, Task, WeakEntity, Window, canvas, div, fill, img, point, px, size,
};
use image::{DynamicImage, Frame, ImageDecoder as _, ImageFormat};
use pm_theme::Tokens;
use pm_theme::kit::TokensExt as _;
use pm_view::body::media::{
    avif_dimensions, fit_scale, format_label, is_animated, jpeg_orientation, orientation_label, step_zoom, zoom_label,
};
use pm_view::flow::format_size;

use super::menus::{self, BodyRef};
use super::{OpenExternally, SaveBody, bar, centered, note, open_elsewhere};
use crate::features::clipboard::{copy_image, report_error};
use crate::features::context_menu::Menu;

/// An SVG is rasterised at most this many device pixels on a side.
const SVG_MAX_SIDE: f32 = 8192.0;
/// A part's image in a multipart card is at most this tall.
const PART_MAX_HEIGHT: f32 = 240.0;

/// A decoded image, oriented.
pub struct Decoded {
    pub image: Arc<RenderImage>,
    /// The natural size in pixels (an SVG's in user units).
    pub width: u32,
    pub height: u32,
    pub animated: bool,
    pub orientation: Option<u8>,
    /// The SVG, kept to rasterise again for a bigger zoom.
    svg: Option<Arc<resvg::usvg::Tree>>,
    /// The scale an SVG was rasterised at.
    svg_scale: f32,
}

pub enum Failure {
    /// AVIF: its declared size, if it has one.
    Avif(Option<(u32, u32)>),
    Failed(String),
}

/// Copies the image an [`ImageView`] shows, as PNG.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct CopyImage {
    pub image: u64,
}

/// Every image view, by id, so a menu entry reaches it.
#[derive(Default)]
struct Shown {
    next: u64,
    views: HashMap<u64, WeakEntity<ImageView>>,
}

impl Global for Shown {}

pub fn register(cx: &mut App) {
    cx.default_global::<Shown>();
    cx.on_action(|a: &CopyImage, cx| copy(a.image, cx));
}

fn copy(id: u64, cx: &mut App) {
    let Some(view) = cx
        .try_global::<Shown>()
        .and_then(|s| s.views.get(&id))
        .and_then(|v| v.upgrade())
    else {
        return;
    };
    let Some(Ok(decoded)) = view.read(cx).decoded.clone() else {
        return;
    };
    let task = cx.background_spawn(async move { png_of(&decoded) });
    cx.spawn(async move |cx| match task.await {
        Ok(png) => cx.update(|cx| copy_image(png, "image", cx)),
        Err(err) => cx.update(|cx| report_error("Couldn't copy the image", err, cx)),
    })
    .detach();
}

/// The first frame as PNG.
fn png_of(d: &Decoded) -> Result<Vec<u8>, String> {
    let frame = d.image.as_bytes(0).ok_or("no frame")?;
    let s = d.image.size(0);
    let (w, h) = (s.width.0 as u32, s.height.0 as u32);
    let mut rgba = frame.to_vec();
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(w, h, rgba).ok_or("bad frame size")?;
    let mut out = Cursor::new(Vec::new());
    buffer.write_to(&mut out, ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

static FONTS: LazyLock<Arc<resvg::usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = resvg::usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

/// usvg's options with no loads: `data:` images only, never a file or URL.
fn svg_options() -> resvg::usvg::Options<'static> {
    use resvg::usvg::{ImageHrefResolver, Options};
    Options {
        fontdb: FONTS.clone(),
        image_href_resolver: ImageHrefResolver {
            resolve_data: ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        resources_dir: None,
        ..Options::default()
    }
}

fn rasterise(tree: &resvg::usvg::Tree, scale: f32) -> Result<(Arc<RenderImage>, f32), String> {
    let s = tree.size();
    let scale = scale.min(SVG_MAX_SIDE / s.width().max(s.height()).max(1.0)).max(0.01);
    let (w, h) = (
        (s.width() * scale).ceil().max(1.0) as u32,
        (s.height() * scale).ceil().max(1.0) as u32,
    );
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or("the SVG has no size")?;
    resvg::render(
        tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut data = pixmap.take();
    for p in data.as_chunks_mut::<4>().0 {
        gpui_kit::swap_rgba_pa_to_bgra(p);
    }
    let buffer = image::RgbaImage::from_raw(w, h, data).ok_or("bad raster size")?;
    Ok((Arc::new(RenderImage::new(vec![Frame::new(buffer)])), scale))
}

fn to_bgra(mut frames: Vec<Frame>) -> Vec<Frame> {
    for f in &mut frames {
        for p in f.buffer_mut().as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
    }
    frames
}

fn frames_of<'a>(decoder: impl image::AnimationDecoder<'a>) -> Result<Vec<Frame>, String> {
    decoder.into_frames().collect_frames().map_err(|e| e.to_string())
}

/// Decodes `bytes` (an SVG rasterised at `svg_scale`).
pub fn decode(bytes: &[u8], mime: &str, svg_scale: f32) -> Result<Decoded, Failure> {
    let failed = |e: &dyn std::fmt::Display| Failure::Failed(e.to_string());
    let svg = mime == "image/svg+xml" || {
        let head = &bytes[..bytes.len().min(512)];
        let text = String::from_utf8_lossy(head);
        text.trim_start().starts_with("<svg") || (text.contains("<?xml") && text.contains("<svg"))
    };
    if svg {
        let tree = resvg::usvg::Tree::from_data(bytes, &svg_options()).map_err(|e| failed(&e))?;
        let (image, scale) = rasterise(&tree, svg_scale).map_err(|e| failed(&e))?;
        let s = tree.size();
        return Ok(Decoded {
            image,
            width: s.width().round() as u32,
            height: s.height().round() as u32,
            animated: false,
            orientation: None,
            svg: Some(Arc::new(tree)),
            svg_scale: scale,
        });
    }
    let format = image::guess_format(bytes)
        .ok()
        .or_else(|| ImageFormat::from_mime_type(mime));
    if format == Some(ImageFormat::Avif) || mime == "image/avif" {
        return Err(Failure::Avif(avif_dimensions(bytes)));
    }
    let animated_frames = match format {
        Some(ImageFormat::Gif) if is_animated(bytes, "image/gif") => Some(frames_of(
            image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).map_err(|e| failed(&e))?,
        )),
        Some(ImageFormat::WebP) => {
            let d = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|e| failed(&e))?;
            d.has_animation().then(|| frames_of(d))
        }
        Some(ImageFormat::Png) if is_animated(bytes, "image/png") => {
            let d = image::codecs::png::PngDecoder::new(Cursor::new(bytes)).map_err(|e| failed(&e))?;
            Some(frames_of(d.apng().map_err(|e| failed(&e))?))
        }
        _ => None,
    };
    if let Some(frames) = animated_frames {
        let frames = frames.map_err(|e| failed(&e))?;
        let first = frames.first().ok_or_else(|| failed(&"no frames"))?;
        let (width, height) = first.buffer().dimensions();
        let animated = frames.len() > 1;
        return Ok(Decoded {
            image: Arc::new(RenderImage::new(to_bgra(frames))),
            width,
            height,
            animated,
            orientation: None,
            svg: None,
            svg_scale: 1.0,
        });
    }
    let reader = match format {
        Some(f) => image::ImageReader::with_format(Cursor::new(bytes), f),
        None => image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| failed(&e))?,
    };
    let mut decoder = reader.into_decoder().map_err(|e| failed(&e))?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| failed(&e))?;
    if let Some(o) = orientation {
        image.apply_orientation(o);
    }
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Decoded {
        image: Arc::new(RenderImage::new(to_bgra(vec![Frame::new(rgba)]))),
        width,
        height,
        animated: false,
        orientation: (format == Some(ImageFormat::Jpeg))
            .then(|| jpeg_orientation(bytes))
            .flatten(),
        svg: None,
        svg_scale: 1.0,
    })
}

/// What an [`ImageView`] shows.
#[derive(Clone)]
pub struct ImageInput {
    pub bytes: Arc<Vec<u8>>,
    pub mime: String,
    pub size: u64,
    /// The body the menus and Save act on (none for a multipart part).
    pub body: Option<BodyRef>,
}

pub struct ImageView {
    id: SharedString,
    key: u64,
    input: ImageInput,
    /// A multipart part: no bar, at most [`PART_MAX_HEIGHT`] tall, fitted.
    compact: bool,
    decoded: Option<Result<Arc<Decoded>, Arc<Failure>>>,
    /// `None` fits the pane.
    zoom: Option<f32>,
    viewport: Rc<Cell<Size<Pixels>>>,
    raster: Option<Task<()>>,
}

impl ImageView {
    pub fn new(id: impl Into<SharedString>, input: ImageInput, compact: bool, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let shown = cx.default_global::<Shown>();
        shown.next += 1;
        let key = shown.next;
        shown.views.insert(key, weak);
        cx.on_release(move |_, cx| {
            if cx.has_global::<Shown>() {
                cx.global_mut::<Shown>().views.remove(&key);
            }
        })
        .detach();
        let mut view = ImageView {
            id: id.into(),
            key,
            input,
            compact,
            decoded: None,
            zoom: None,
            viewport: Rc::new(Cell::new(Size::default())),
            raster: None,
        };
        view.start(2.0, cx);
        view
    }

    fn start(&mut self, svg_scale: f32, cx: &mut Context<Self>) {
        let (bytes, mime) = (self.input.bytes.clone(), self.input.mime.clone());
        let task = cx.background_spawn(async move { decode(&bytes, &mime, svg_scale) });
        self.raster = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.decoded = Some(result.map(Arc::new).map_err(Arc::new));
                this.raster = None;
                cx.notify();
            });
        }));
    }

    /// An SVG zoomed past its raster is rasterised again, sharper.
    fn sharpen(&mut self, wanted: f32, cx: &mut Context<Self>) {
        let Some(Ok(d)) = &self.decoded else {
            return;
        };
        let Some(tree) = d.svg.clone() else {
            return;
        };
        if self.raster.is_some() || wanted <= d.svg_scale * 1.05 {
            return;
        }
        let max = SVG_MAX_SIDE / (d.width.max(d.height).max(1) as f32);
        if d.svg_scale >= max * 0.99 {
            return;
        }
        let current = d.clone_meta();
        let task = cx.background_spawn(async move { rasterise(&tree, wanted).map(|r| (r, tree)) });
        self.raster = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.raster = None;
                if let Ok(((image, scale), tree)) = result {
                    this.decoded = Some(Ok(Arc::new(Decoded {
                        image,
                        svg: Some(tree),
                        svg_scale: scale,
                        ..current
                    })));
                    cx.notify();
                }
            });
        }));
    }

    /// What the dev remote and tests read.
    pub fn describe(&self) -> serde_json::Value {
        let (state, w, h, animated, frames) = match &self.decoded {
            None => ("decoding", 0, 0, false, 0),
            Some(Err(f)) => (
                match **f {
                    Failure::Avif(_) => "avif",
                    Failure::Failed(_) => "failed",
                },
                0,
                0,
                false,
                0,
            ),
            Some(Ok(d)) => ("decoded", d.width, d.height, d.animated, d.image.frame_count()),
        };
        serde_json::json!({
            "state": state,
            "width": w,
            "height": h,
            "animated": animated,
            "frames": frames,
            "zoom": zoom_label(self.zoom),
            "info": self.info(),
        })
    }

    pub fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom = zoom.map(|z| z.clamp(0.1, 16.0));
        cx.notify();
    }

    /// Zooms in or out a step from what shows.
    pub fn step(&mut self, up: bool, cx: &mut Context<Self>) {
        let current = self.zoom.unwrap_or_else(|| self.fit());
        self.set_zoom(Some(step_zoom(current, up)), cx);
    }

    fn fit(&self) -> f32 {
        match &self.decoded {
            Some(Ok(d)) => {
                let v = self.viewport.get();
                fit_scale(
                    d.width as f32,
                    d.height as f32,
                    (f32::from(v.width) - 24.0).max(1.0),
                    (f32::from(v.height) - 24.0).max(1.0),
                )
            }
            _ => 1.0,
        }
    }

    fn label(&self) -> String {
        format_label(&self.input.mime)
    }

    /// "640 × 480 px · PNG (animated) · 12 KB · EXIF: Rotated 90° CW".
    pub fn info(&self) -> String {
        let label = self.label();
        let mut items: Vec<String> = Vec::new();
        match &self.decoded {
            Some(Ok(d)) => {
                items.push(format!("{} × {} px", d.width, d.height));
                items.push(if d.animated {
                    format!("{label} (animated)")
                } else {
                    label
                });
            }
            Some(Err(f)) => {
                if let Failure::Avif(Some((w, h))) = **f {
                    items.push(format!("{w} × {h} px"));
                }
                items.push(label);
            }
            None => items.push(label),
        }
        items.push(format_size(self.input.size));
        if let Some(Ok(d)) = &self.decoded
            && let Some(o) = d.orientation.filter(|o| *o != 1)
        {
            items.push(format!("EXIF: {}", orientation_label(o)));
        }
        items.join(" · ")
    }

    fn dims(&self) -> Option<(u32, u32)> {
        match &self.decoded {
            Some(Ok(d)) => Some((d.width, d.height)),
            _ => None,
        }
    }

    /// The image menu (`image-menu`): Copy image, Copy dimensions, Save
    /// image…, then the body items.
    pub fn menu(&self) -> Menu {
        let dims = self.dims();
        let mut menu = if dims.is_some() {
            Menu::new().item("Copy image", CopyImage { image: self.key })
        } else {
            Menu::new().disabled("Copy image", CopyImage { image: self.key })
        };
        if let Some((w, h)) = dims {
            menu = menu.copy("Copy dimensions", format!("{w} × {h}"), "dimensions");
        }
        if let Some(b) = &self.input.body {
            menu = menu.item(
                "Save image…",
                SaveBody {
                    flow: b.flow,
                    part: b.part,
                    file_name: b.file_name.clone(),
                },
            );
        }
        menus::body_items(menu, self.input.body.as_ref())
    }

    fn icon_button(
        &self,
        id: &str,
        label: &'static str,
        icon: gpui_kit::assets::IconName,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(SharedString::from(format!("{}-{id}", self.id)))
            .ghost()
            .xsmall()
            .icon(icon)
            .tooltip(label)
            .on_click(cx.listener(move |this, _, _, cx| run(this, cx)))
    }

    fn render_bar(&self, t: &Tokens, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use gpui_kit::assets::IconName;
        let decoded = matches!(self.decoded, Some(Ok(_)));
        let key = self.key;
        let body = self.input.body.clone();
        bar(t)
            .id(SharedString::from(format!("{}-bar", self.id)))
            .child(self.icon_button("fit", "Fit", IconName::Maximize, cx, |this, cx| this.set_zoom(None, cx)))
            .child(
                self.icon_button("actual", "Actual size (100%)", IconName::Frame, cx, |this, cx| {
                    this.set_zoom(Some(1.0), cx)
                }),
            )
            .child(
                self.icon_button("zoom-out", "Zoom out", IconName::Minus, cx, |this, cx| {
                    this.step(false, cx)
                }),
            )
            .child(self.icon_button("zoom-in", "Zoom in", IconName::Plus, cx, |this, cx| this.step(true, cx)))
            .child(
                div()
                    .id(SharedString::from(format!("{}-zoom", self.id)))
                    .w(px(40.))
                    .text_center()
                    .text_color(t.muted_foreground.hsla())
                    .child(zoom_label(self.zoom))
                    .test_support(),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{}-info", self.id)))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(t.muted_foreground.hsla())
                    .child(self.info())
                    .test_support(),
            )
            .children(body.map(|b| {
                Button::new(SharedString::from(format!("{}-save", self.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Download)
                    .tooltip("Save image…")
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(
                            Box::new(SaveBody {
                                flow: b.flow,
                                part: b.part,
                                file_name: b.file_name.clone(),
                            }),
                            cx,
                        )
                    })
            }))
            .child(
                Button::new(SharedString::from(format!("{}-copy", self.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Copy)
                    .tooltip("Copy image")
                    .disabled(!decoded)
                    .on_click(move |_, window, cx| window.dispatch_action(Box::new(CopyImage { image: key }), cx)),
            )
            .into_any_element()
    }

    /// The image at `scale` on its checkerboard.
    fn picture(&self, d: &Decoded, scale: f32, t: &Tokens) -> gpui_kit::AnyElement {
        let (w, h) = (d.width as f32 * scale, d.height as f32 * scale);
        let (a, b) = (t.checker_a.hsla(), t.checker_b.hsla());
        div()
            .id(SharedString::from(format!("{}-image", self.id)))
            .role(Role::Image)
            .aria_label(SharedString::from(self.info()))
            .relative()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds: Bounds<Pixels>, _, window, _| {
                        // Only the squares on screen: a 1600% zoom is huge.
                        let visible = bounds.intersect(&window.content_mask().bounds);
                        window.paint_quad(fill(visible, b));
                        let cell = 8.0;
                        let (x0, y0) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                        let first_col = ((f32::from(visible.origin.x) - x0) / cell).floor().max(0.0) as i64;
                        let first_row = ((f32::from(visible.origin.y) - y0) / cell).floor().max(0.0) as i64;
                        let cols = (f32::from(visible.size.width) / cell).ceil() as i64 + 2;
                        let rows = (f32::from(visible.size.height) / cell).ceil() as i64 + 2;
                        for r in first_row..first_row + rows {
                            for c in first_col..first_col + cols {
                                if (r + c) % 2 != 0 {
                                    continue;
                                }
                                let sq = Bounds {
                                    origin: point(px(x0 + c as f32 * cell), px(y0 + r as f32 * cell)),
                                    size: size(px(cell), px(cell)),
                                };
                                let sq = sq.intersect(&visible);
                                if sq.size.width > px(0.) && sq.size.height > px(0.) {
                                    window.paint_quad(fill(sq, a));
                                }
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                img(ImageSource::Render(d.image.clone()))
                    .absolute()
                    .inset_0()
                    .w(px(w))
                    .h(px(h)),
            )
            .test_support()
            .into_any_element()
    }
}

impl Decoded {
    fn clone_meta(&self) -> Decoded {
        Decoded {
            image: self.image.clone(),
            width: self.width,
            height: self.height,
            animated: self.animated,
            orientation: self.orientation,
            svg: self.svg.clone(),
            svg_scale: self.svg_scale,
        }
    }
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let viewport = self.viewport.clone();
        let measure = canvas(
            move |bounds: Bounds<Pixels>, _, _| viewport.set(bounds.size),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let svg = self.input.mime == "image/svg+xml" || matches!(&self.decoded, Some(Ok(d)) if d.svg.is_some());
        let content: gpui_kit::AnyElement = match self.decoded.clone() {
            None => centered("Decoding…", &t),
            Some(Err(f)) => match &*f {
                Failure::Avif(_) => open_elsewhere(
                    &self.id,
                    "AVIF isn't decoded here: open it in an app that shows it.",
                    self.input.body.clone(),
                    &t,
                ),
                Failure::Failed(e) => centered(format!("Can't decode this {} image: {e}", self.label()), &t),
            },
            Some(Ok(d)) => {
                let measured = self.viewport.get();
                if measured.width <= px(0.) && !self.compact {
                    // The first frame measures the pane.
                    cx.on_next_frame(window, |_, _, cx| cx.notify());
                    div().into_any_element()
                } else {
                    let scale = match (self.compact, self.zoom) {
                        (true, _) => fit_scale(
                            d.width as f32,
                            d.height as f32,
                            (f32::from(measured.width) - 24.0).max(64.0),
                            PART_MAX_HEIGHT,
                        ),
                        (false, Some(z)) => z,
                        (false, None) => self.fit(),
                    };
                    self.sharpen(scale * window.scale_factor(), cx);
                    let picture = self.picture(&d, scale, &t);
                    if self.zoom.is_some() && !self.compact {
                        div()
                            .id(SharedString::from(format!("{}-scroll", self.id)))
                            .size_full()
                            .overflow_scroll()
                            .child(div().p(px(12.)).flex().child(picture))
                            .into_any_element()
                    } else {
                        div()
                            .size_full()
                            .p(px(12.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(picture)
                            .into_any_element()
                    }
                }
            }
        };
        let menu_view = cx.entity().downgrade();
        let body = div()
            .id(SharedString::from(format!("{}-content", self.id)))
            .relative()
            .flex_1()
            .min_h_0()
            .when(self.compact, |d| d.h(px(PART_MAX_HEIGHT + 24.)).flex_none())
            .bg(t.pane_table.hsla())
            .child(measure)
            .child(content)
            .on_mouse_down(MouseButton::Right, move |e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if let Some(v) = menu_view.upgrade() {
                    v.read(cx).menu().show(e.position, window, cx);
                }
            });
        div()
            .id(self.id.clone())
            .size_full()
            .flex()
            .flex_col()
            .when(!self.compact, |d| d.child(self.render_bar(&t, cx)))
            .when(svg && !self.compact, |d| {
                d.child(
                    note("svg-note", false, &t)
                        .child("Rendered as an image: its scripts and external resources never load."),
                )
            })
            .child(body)
    }
}

/// "Open externally": the body saved to a temporary file and opened with
/// the system's app for it.
pub fn open_button(id: &str, b: BodyRef) -> Button {
    Button::new(SharedString::from(format!("{id}-open-externally")))
        .outline()
        .xsmall()
        .label("Open externally")
        .on_click(move |_, window, cx| {
            window.dispatch_action(
                Box::new(OpenExternally {
                    flow: b.flow,
                    part: b.part,
                    file_name: b.file_name.clone(),
                }),
                cx,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 255]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn decodes_rasters_to_bgra() {
        let d = decode(&png(3, 2), "image/png", 2.0).ok().unwrap();
        assert_eq!((d.width, d.height, d.animated), (3, 2, false));
        assert_eq!(&d.image.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        assert_eq!(png_of(&d).map(|p| p[..4].to_vec()), Ok(b"\x89PNG".to_vec()));
    }

    #[test]
    fn rasterises_svgs_without_loading_anything() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <rect width="20" height="10" fill="red"/>
            <image href="/etc/hosts" width="5" height="5"/>
            <image href="http://example.com/x.png" width="5" height="5"/>
        </svg>"#;
        let d = decode(svg, "image/svg+xml", 2.0).ok().unwrap();
        assert_eq!((d.width, d.height), (20, 10));
        let s = d.image.size(0);
        assert_eq!((s.width.0, s.height.0), (40, 20));
    }

    #[test]
    fn avif_is_not_decoded() {
        let mut b = vec![0, 0, 0, 24];
        b.extend(b"ftypavif");
        b.extend([0; 12]);
        assert!(matches!(decode(&b, "image/avif", 1.0), Err(Failure::Avif(None))));
        assert!(matches!(decode(b"nope", "image/png", 1.0), Err(Failure::Failed(_))));
    }
}
