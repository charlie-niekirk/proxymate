//! Native window chrome for the native (gpui) app (G0): sidebar vibrancy
//! behind a transparent window, and window captures for the dev remote's
//! `screenshot`. macOS only; elsewhere vibrancy is unsupported (the app
//! paints the solid `--sidebar` token) and captures fail.
//!
//! G5 adds native children: PDFKit and AVKit views placed over the window
//! by the app's host element ([`NativeChild`]), and the media probes the
//! viewers' info lines use. Elsewhere they are unsupported, and the viewers
//! offer "Open externally".

use std::path::Path;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::PlatformError;

/// Puts an `NSVisualEffectView` (the Sidebar material, following the
/// window's active state) behind the content of `window`, which must be
/// transparent and paint its sidebar transparent. Call it on the main
/// thread, once per window. `Ok(false)` where there is no vibrancy.
pub fn apply_sidebar_vibrancy(window: &impl HasWindowHandle) -> Result<bool, PlatformError> {
    match handle(window)? {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => crate::macos::window::apply_sidebar_vibrancy(h.ns_view).map(|()| true),
        _ => Ok(false),
    }
}

/// The window server's number for `window` (`NSWindow.windowNumber`).
pub fn window_number(window: &impl HasWindowHandle) -> Result<i64, PlatformError> {
    match handle(window)? {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => crate::macos::window::window_number(h.ns_view),
        _ => Err(PlatformError::Unsupported),
    }
}

/// Saves a PNG of window `number` as the window server composites it
/// (vibrancy included), without its shadow. On macOS this is
/// `screencapture -l`, which needs Screen Recording permission for the
/// process that started the app.
pub fn capture(number: i64, path: &Path) -> Result<(), PlatformError> {
    if !cfg!(target_os = "macos") {
        return Err(PlatformError::Unsupported);
    }
    let output = std::process::Command::new("/usr/sbin/screencapture")
        .arg("-x")
        .arg("-o")
        .arg(format!("-l{number}"))
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(PlatformError::Os(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    // screencapture exits 0 with no file when it isn't allowed to record.
    if !path.exists() {
        return Err(PlatformError::Os(
            "screencapture wrote nothing (Screen Recording permission?)".into(),
        ));
    }
    Ok(())
}

/// A rectangle in window points from the top left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What a native child shows.
#[derive(Clone, Copy, Debug)]
pub enum NativeContent<'a> {
    /// A PDF, from its bytes (PDFKit).
    Pdf(&'a [u8]),
    /// A video or audio file, with the system's player controls (AVKit).
    Player(&'a Path),
}

/// A native view over a gpui window (G0 spike b): gpui draws under it, so
/// the app's host places it over its element each frame, clipped to the
/// element's visible part, and hides it (painting [`NativeChild::snapshot_png`]
/// instead) while a gpui overlay is open. Dropping it removes the view.
/// Main thread only.
pub trait NativeChild {
    /// `frame` is the element's bounds, `clip` the part of it on screen.
    fn place(&self, frame: Rect, clip: Rect);
    fn set_hidden(&self, hidden: bool);
    /// What the view shows, for painting while it is hidden.
    fn snapshot(&self) -> Option<Snapshot>;
}

/// A picture of a native view: a PNG and where it goes in the view
/// (points from the view's top left; `None` fills the visible part).
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub png: Vec<u8>,
    pub at: Option<Rect>,
}

/// Adds a native view showing `content` to `window`, hidden until placed.
pub fn native_child(
    window: &impl HasWindowHandle,
    content: NativeContent<'_>,
) -> Result<Box<dyn NativeChild>, PlatformError> {
    #[cfg(not(target_os = "macos"))]
    let _ = content;
    match handle(window)? {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => crate::macos::native_view::create(h.ns_view, content),
        _ => Err(PlatformError::Unsupported),
    }
}

/// A video or audio file's duration (seconds; infinite for a live stream)
/// and video size (0 × 0 for audio).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaInfo {
    pub duration: Option<f64>,
    pub width: u32,
    pub height: u32,
}

/// Reads a media file's duration and size. Blocking: run it off the main
/// thread. `None` where there is no media framework.
pub fn media_info(path: &Path) -> Option<MediaInfo> {
    #[cfg(target_os = "macos")]
    return crate::macos::native_view::probe(path);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// A PDF's page count, where the platform can read PDFs.
pub fn pdf_pages(bytes: &[u8]) -> Option<usize> {
    #[cfg(target_os = "macos")]
    return crate::macos::native_view::pdf_pages(bytes);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bytes;
        None
    }
}

fn handle(window: &impl HasWindowHandle) -> Result<RawWindowHandle, PlatformError> {
    window
        .window_handle()
        .map(|h| h.as_raw())
        .map_err(|err| PlatformError::Os(err.to_string()))
}
