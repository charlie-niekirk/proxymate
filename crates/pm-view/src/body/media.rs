//! The media viewers' logic (`BodyViewer/MediaViews.tsx`, `lib/body/exif.ts`
//! and `formatLabel` in `BodyViewer/util.ts`): format labels, a JPEG's EXIF
//! orientation, whether an image is animated, the image zoom steps, media
//! times, and an AVIF's size from its `ispe` box (AVIF isn't decoded: see
//! G5's deviations).

/// `image/svg+xml` → `SVG`, `font/woff2` → `WOFF2`.
pub fn format_label(mime: &str) -> String {
    if mime.is_empty() {
        return "Unknown".into();
    }
    let sub = mime.split_once('/').map_or(mime, |(_, s)| s);
    let sub = sub.split(';').next().unwrap_or(sub).trim();
    match sub {
        "svg+xml" => "SVG".into(),
        "x-icon" | "vnd.microsoft.icon" => "ICO".into(),
        "jpeg" => "JPEG".into(),
        "mpeg" => "MP3".into(),
        "x-msvideo" => "AVI".into(),
        "quicktime" => "MOV".into(),
        other => other.strip_prefix("x-").unwrap_or(other).to_uppercase(),
    }
}

/// EXIF orientation (1–8) of a JPEG, or `None` if it has none.
pub fn jpeg_orientation(b: &[u8]) -> Option<u8> {
    if b.len() < 2 || b[0] != 0xff || b[1] != 0xd8 {
        return None;
    }
    let mut pos = 2;
    while pos + 4 <= b.len() && b[pos] == 0xff {
        let marker = b[pos + 1];
        let len = u16::from_be_bytes([b[pos + 2], b[pos + 3]]) as usize;
        if marker == 0xda {
            // Start of scan: no more metadata.
            break;
        }
        if marker == 0xe1 && b.get(pos + 4..pos + 8) == Some(b"Exif") {
            let start = pos + 10;
            let end = (pos + 2 + len).min(b.len());
            return tiff_orientation(b.get(start..end)?);
        }
        pos += 2 + len;
    }
    None
}

fn tiff_orientation(t: &[u8]) -> Option<u8> {
    if t.len() < 8 {
        return None;
    }
    let little = t[0..2] == [0x49, 0x49];
    let u16_at = |o: usize| -> Option<u16> {
        let b = [*t.get(o)?, *t.get(o + 1)?];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b = [*t.get(o)?, *t.get(o + 1)?, *t.get(o + 2)?, *t.get(o + 3)?];
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for i in 0..count {
        let entry = ifd + 2 + i * 12;
        if entry + 12 > t.len() {
            return None;
        }
        if u16_at(entry)? == 0x0112 {
            let value = u16_at(entry + 8)?;
            return (1..=8).contains(&value).then_some(value as u8);
        }
    }
    None
}

const ORIENTATIONS: [&str; 9] = [
    "",
    "Normal",
    "Mirrored",
    "Rotated 180°",
    "Mirrored vertically",
    "Mirrored, rotated 90° CCW",
    "Rotated 90° CW",
    "Mirrored, rotated 90° CW",
    "Rotated 90° CCW",
];

pub fn orientation_label(o: u8) -> String {
    match ORIENTATIONS.get(o as usize) {
        Some(label) if o > 0 => (*label).into(),
        _ => format!("Unknown ({o})"),
    }
}

fn has(b: &[u8], sig: &[u8], from: usize, to: usize) -> bool {
    let to = to.min(b.len());
    from < to && b[from..to].windows(sig.len()).any(|w| w == sig)
}

/// True for animated GIF, APNG and animated WebP.
pub fn is_animated(b: &[u8], mime: &str) -> bool {
    match mime {
        "image/gif" => {
            // More than one graphic control extension, or a loop block.
            let frames = b.windows(3).filter(|w| *w == [0x21, 0xf9, 0x04]).take(2).count();
            frames > 1 || has(b, b"NETSCAPE2.0", 0, b.len())
        }
        "image/png" | "image/apng" => has(b, b"acTL", 8, 4096),
        "image/webp" => has(b, b"ANIM", 12, 4096),
        _ => false,
    }
}

/// The zoom levels the image viewer steps through (10%–1600%).
pub const ZOOM_LEVELS: [f32; 13] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0];

/// The next zoom level from `current` (`up` zooms in); `current` at either
/// end stays.
pub fn step_zoom(current: f32, up: bool) -> f32 {
    let next = if up {
        ZOOM_LEVELS.iter().copied().find(|l| *l > current + 1e-6)
    } else {
        ZOOM_LEVELS.iter().rev().copied().find(|l| *l < current - 1e-6)
    };
    next.unwrap_or(current)
}

/// `Fit` or the scale as a percentage.
pub fn zoom_label(scale: Option<f32>) -> String {
    match scale {
        None => "Fit".into(),
        Some(s) => format!("{}%", (s * 100.0).round() as i64),
    }
}

/// The scale that fits `w`×`h` into `bw`×`bh`, never above 1 (small images
/// stay at their size, as `max-width: 100%` does).
pub fn fit_scale(w: f32, h: f32, bw: f32, bh: f32) -> f32 {
    if w <= 0.0 || h <= 0.0 {
        return 1.0;
    }
    (bw / w).min(bh / h).clamp(0.0, 1.0)
}

/// A media time: `m:ss.s`, or `live` for an unbounded stream.
pub fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "live".into();
    }
    let m = (seconds / 60.0).floor();
    format!("{}:{:04.1}", m as i64, seconds - m * 60.0)
}

/// The width and height an AVIF (or HEIF) declares in its `ispe` property.
pub fn avif_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(4..8) != Some(b"ftyp") {
        return None;
    }
    // `ispe`: a full box (version and flags), then width and height.
    let at = b.windows(4).position(|w| w == b"ispe")?;
    let read = |o: usize| b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]));
    Some((read(at + 8)?, read(at + 12)?))
}

/// The font viewer's sample text, its sizes and the glyph line.
pub const FONT_SAMPLE: &str = "The quick brown fox jumps over the lazy dog";
pub const FONT_SIZES: [f32; 5] = [12.0, 16.0, 24.0, 36.0, 48.0];

/// "1 page" or "3 pages".
pub fn pages(n: usize) -> String {
    format!("{n} page{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(orientation: u8, little: bool) -> Vec<u8> {
        let tiff: Vec<u8> = if little {
            vec![
                0x49,
                0x49,
                0x2a,
                0,
                8,
                0,
                0,
                0,
                1,
                0,
                0x12,
                0x01,
                3,
                0,
                1,
                0,
                0,
                0,
                orientation,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ]
        } else {
            vec![
                0x4d,
                0x4d,
                0,
                0x2a,
                0,
                0,
                0,
                8,
                0,
                1,
                0x01,
                0x12,
                0,
                3,
                0,
                0,
                0,
                1,
                0,
                orientation,
                0,
                0,
                0,
                0,
                0,
                0,
            ]
        };
        let mut app1 = b"Exif".to_vec();
        app1.extend([0, 0]);
        app1.extend(tiff);
        let len = app1.len() + 2;
        let mut out = vec![0xff, 0xd8, 0xff, 0xe1, (len >> 8) as u8, (len & 0xff) as u8];
        out.extend(app1);
        out.extend([0xff, 0xda, 0, 2]);
        out
    }

    #[test]
    fn reads_big_and_little_endian_exif() {
        assert_eq!(jpeg_orientation(&jpeg(6, false)), Some(6));
        assert_eq!(jpeg_orientation(&jpeg(3, true)), Some(3));
        assert_eq!(orientation_label(6), "Rotated 90° CW");
        assert_eq!(orientation_label(9), "Unknown (9)");
    }

    #[test]
    fn returns_none_without_exif() {
        assert_eq!(jpeg_orientation(&[0xff, 0xd8, 0xff, 0xda, 0, 2]), None);
        assert_eq!(jpeg_orientation(&[0x89, 0x50]), None);
        assert_eq!(jpeg_orientation(&jpeg(9, true)), None);
    }

    #[test]
    fn spots_animation_chunks() {
        let mut gif = b"GIF89a".to_vec();
        gif.extend([0x21, 0xf9, 0x04, 0, 0, 0x21, 0xf9, 0x04]);
        assert!(is_animated(&gif, "image/gif"));
        assert!(!is_animated(&gif[..9], "image/gif"));
        let mut png = vec![0u8; 40];
        png[20..24].copy_from_slice(b"acTL");
        assert!(is_animated(&png, "image/png"));
        assert!(!is_animated(&png, "image/jpeg"));
    }

    #[test]
    fn labels_formats() {
        assert_eq!(format_label("image/svg+xml"), "SVG");
        assert_eq!(format_label("font/woff2"), "WOFF2");
        assert_eq!(format_label("image/x-icon"), "ICO");
        assert_eq!(format_label("audio/mpeg"), "MP3");
        assert_eq!(format_label("image/x-portable-pixmap"), "PORTABLE-PIXMAP");
        assert_eq!(format_label("video/mp4; codecs=avc1"), "MP4");
        assert_eq!(format_label(""), "Unknown");
    }

    #[test]
    fn zoom_steps_between_levels() {
        assert_eq!(step_zoom(1.0, true), 1.5);
        assert_eq!(step_zoom(1.0, false), 0.75);
        assert_eq!(step_zoom(0.33, true), 0.5);
        assert_eq!(step_zoom(0.33, false), 0.25);
        assert_eq!(step_zoom(16.0, true), 16.0);
        assert_eq!(step_zoom(0.1, false), 0.1);
        assert_eq!(zoom_label(None), "Fit");
        assert_eq!(zoom_label(Some(0.25)), "25%");
        assert_eq!(fit_scale(400.0, 200.0, 200.0, 200.0), 0.5);
        assert_eq!(fit_scale(40.0, 20.0, 200.0, 200.0), 1.0);
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_time(3.25), "0:03.2");
        assert_eq!(format_time(75.0), "1:15.0");
        assert_eq!(format_time(f64::INFINITY), "live");
        assert_eq!(pages(1), "1 page");
        assert_eq!(pages(3), "3 pages");
    }

    #[test]
    fn reads_an_avif_size() {
        let mut b = vec![0, 0, 0, 24];
        b.extend(b"ftypavif");
        b.extend([0; 12]);
        b.extend([0, 0, 0, 20]);
        b.extend(b"ispe");
        b.extend([0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 200]);
        assert_eq!(avif_dimensions(&b), Some((256, 200)));
        assert_eq!(avif_dimensions(b"\x89PNG"), None);
    }
}
