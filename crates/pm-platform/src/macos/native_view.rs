//! PDFKit and AVKit views as children of a gpui window (G5, after G0's
//! spike b): each sits in a layer-backed container that clips it to the
//! visible part of its element, above gpui's Metal view. The host in the
//! app moves, hides and snapshots them.

// One scoped exception to the workspace's `unsafe_code = "deny"`: the
// window handle's raw `NSView` pointer (as in `window.rs`), and the PDFKit,
// AVFoundation and AVKit calls objc2 still marks unsafe (constructors and
// setters taking objects). Every call runs on the main thread with live,
// retained objects.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::path::Path;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::{AnyThread as _, MainThreadMarker, MainThreadOnly as _};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSView};
use objc2_av_foundation::{AVAssetTrack, AVMediaTypeVideo, AVPlayer, AVURLAsset};
use objc2_av_kit::{AVPlayerView, AVPlayerViewControlsStyle};
use objc2_foundation::{NSData, NSDictionary, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFView};

use crate::PlatformError;
use crate::window::{MediaInfo, NativeChild, NativeContent, Rect, Snapshot};

struct Child {
    content: Retained<NSView>,
    clip: Retained<NSView>,
    view: Retained<NSView>,
    pdf: Option<Retained<PDFView>>,
    player: Option<Retained<AVPlayer>>,
}

fn png_of(image: &NSImage, width: f64, height: f64) -> Option<Vec<u8>> {
    let mut rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(width, height));
    // SAFETY: `rect` outlives the call; no context or hints are passed.
    let cg = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg);
    // SAFETY: an empty properties dictionary is valid for PNG.
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
    Some(data.to_vec())
}

fn content_view(ns_view: NonNull<c_void>) -> Result<(MainThreadMarker, Retained<NSView>), PlatformError> {
    let mtm = MainThreadMarker::new().ok_or_else(|| PlatformError::Os("not on the main thread".into()))?;
    // SAFETY: an AppKit window handle's `ns_view` is a live NSView for as
    // long as the window is (the caller holds the window), on the main thread.
    let view: &NSView = unsafe { ns_view.cast::<NSView>().as_ref() };
    let window = view
        .window()
        .ok_or_else(|| PlatformError::Os("the view has no window".into()))?;
    let content = window
        .contentView()
        .ok_or_else(|| PlatformError::Os("the window has no content view".into()))?;
    Ok((mtm, content))
}

pub fn create(ns_view: NonNull<c_void>, content: NativeContent<'_>) -> Result<Box<dyn NativeChild>, PlatformError> {
    let (mtm, root) = content_view(ns_view)?;
    // Not a zero frame: AppKit's autoresizing can't grow subviews laid out
    // at zero size (AVPlayerView's video layer ends up mis-scaled).
    let zero = NSRect::new(NSPoint::new(0., 0.), NSSize::new(640., 360.));
    let (view, pdf, player): (Retained<NSView>, Option<Retained<PDFView>>, Option<Retained<AVPlayer>>) = match content {
        NativeContent::Pdf(bytes) => {
            let data = NSData::with_bytes(bytes);
            // SAFETY: PDFKit on the main thread with a live NSData.
            let doc = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }
                .ok_or_else(|| PlatformError::Os("PDFKit couldn't open this PDF".into()))?;
            // SAFETY: a new PDFView on the main thread, then setters with a
            // live document.
            let view = unsafe {
                let view = PDFView::initWithFrame(PDFView::alloc(mtm), zero);
                view.setDocument(Some(&doc));
                view.setAutoScales(true);
                view
            };
            (Retained::into_super(view.clone()), Some(view), None)
        }
        NativeContent::Player(path) => {
            let url = file_url(path);
            // SAFETY: AVFoundation and AVKit on the main thread with live objects.
            let (view, player) = unsafe {
                let player = AVPlayer::playerWithURL(&url, mtm);
                let view = AVPlayerView::initWithFrame(AVPlayerView::alloc(mtm), zero);
                view.setControlsStyle(AVPlayerViewControlsStyle::Inline);
                view.setShowsFullScreenToggleButton(false);
                view.setPlayer(Some(&player));
                (view, player)
            };
            (Retained::into_super(view), None, Some(player))
        }
    };
    let clip = NSView::initWithFrame(NSView::alloc(mtm), zero);
    clip.setWantsLayer(true);
    if let Some(layer) = clip.layer() {
        layer.setMasksToBounds(true);
    }
    clip.addSubview(&view);
    clip.setHidden(true);
    // Above gpui's Metal view (and the vibrancy view below it).
    root.addSubview(&clip);
    Ok(Box::new(Child {
        content: root,
        clip,
        view,
        pdf,
        player,
    }))
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

impl Child {
    /// `r` (window points from the top left) in the coordinates of a view
    /// of height `height`, flipped or not.
    fn to_view(r: Rect, flipped: bool, height: f64) -> NSRect {
        let y = if flipped { r.y } else { height - r.y - r.height };
        NSRect::new(NSPoint::new(r.x, y), NSSize::new(r.width.max(0.), r.height.max(0.)))
    }
}

impl NativeChild for Child {
    fn place(&self, frame: Rect, clip: Rect) {
        let height = self.content.bounds().size.height;
        self.clip
            .setFrame(Self::to_view(clip, self.content.isFlipped(), height));
        let inner = Rect {
            x: frame.x - clip.x,
            y: frame.y - clip.y,
            ..frame
        };
        self.view
            .setFrame(Self::to_view(inner, self.clip.isFlipped(), clip.height));
    }

    fn set_hidden(&self, hidden: bool) {
        if self.clip.isHidden() != hidden {
            self.clip.setHidden(hidden);
        }
    }

    fn snapshot(&self) -> Option<Snapshot> {
        // A PDFView's cached drawing shows its document from the wrong end,
        // so its current page is rendered by PDFKit and placed where the
        // view shows it.
        if let Some(pdf) = &self.pdf {
            // SAFETY: PDFKit reads on the main thread with live objects.
            unsafe {
                let page = pdf.currentPage()?;
                let in_view = pdf.convertRect_fromPage(page.boundsForBox(PDFDisplayBox::CropBox), &page);
                let (w, h) = (in_view.size.width, in_view.size.height);
                if w < 1. || h < 1. {
                    return None;
                }
                let scale = self.view.window().map_or(2., |w| w.backingScaleFactor());
                let image = page.thumbnailOfSize_forBox(NSSize::new(w * scale, h * scale), PDFDisplayBox::CropBox);
                let png = png_of(&image, w * scale, h * scale)?;
                let height = pdf.bounds().size.height;
                let y = if pdf.isFlipped() {
                    in_view.origin.y
                } else {
                    height - in_view.origin.y - h
                };
                return Some(Snapshot {
                    png,
                    at: Some(Rect {
                        x: in_view.origin.x,
                        y,
                        width: w,
                        height: h,
                    }),
                });
            }
        }
        let bounds = self.view.visibleRect();
        if bounds.size.width < 1. || bounds.size.height < 1. {
            return None;
        }
        let rep = self.view.bitmapImageRepForCachingDisplayInRect(bounds)?;
        self.view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
        // SAFETY: an empty properties dictionary of the right type.
        let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
        Some(Snapshot {
            png: data.to_vec(),
            at: None,
        })
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(player) = &self.player {
            // SAFETY: a live player on the main thread (the host drops it there).
            unsafe { player.pause() };
        }
        self.clip.removeFromSuperview();
    }
}

/// A PDF's page count (PDFKit).
pub fn pdf_pages(bytes: &[u8]) -> Option<usize> {
    let data = NSData::with_bytes(bytes);
    // SAFETY: PDFKit reads the data it is given; a document is usable off
    // the main thread for counting pages.
    let doc = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }?;
    Some(unsafe { doc.pageCount() })
}

/// A media file's duration and video size (AVFoundation). The synchronous
/// properties are deprecated in favour of async loading, but the probe runs
/// on a background thread, where blocking is what we want.
#[allow(deprecated)]
pub fn probe(path: &Path) -> Option<MediaInfo> {
    let url = file_url(path);
    // SAFETY: AVURLAsset is thread-safe for inspection; live objects only.
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
        let seconds = asset.duration().seconds();
        let (width, height) = match AVMediaTypeVideo {
            Some(video) => asset
                .tracksWithMediaType(video)
                .firstObject()
                .map(|t: Retained<AVAssetTrack>| {
                    let size = t.naturalSize();
                    (size.width.abs().round() as u32, size.height.abs().round() as u32)
                })
                .unwrap_or((0, 0)),
            None => (0, 0),
        };
        Some(MediaInfo {
            duration: (!seconds.is_nan()).then_some(seconds),
            width,
            height,
        })
    }
}
