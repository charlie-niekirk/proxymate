//! The Font viewer (G5; `MediaViews.tsx` `FontView`): the font's bytes
//! (WOFF and WOFF2 unpacked with `wuff`) registered with gpui's text system,
//! an editable sample at five sizes, and a table of the characters its
//! `cmap` maps (read with `skrifa`).

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Global, Role, SharedString, Subscription, Task, Window, div, px};
use pm_theme::kit::TokensExt as _;
use pm_view::body::media::{FONT_SAMPLE, FONT_SIZES, format_label};
use pm_view::flow::format_size;
use skrifa::{MetadataProvider as _, raw::TableProvider as _, string::StringId};

use super::{bar, centered};

/// The glyph table shows at most this many characters.
pub const GLYPH_LIMIT: usize = 512;

/// A font read from a body.
#[derive(Clone, Debug, PartialEq)]
pub struct FontInfo {
    /// The bytes as an OpenType/TrueType file (WOFF unpacked).
    pub sfnt: Arc<Vec<u8>>,
    pub family: String,
    pub style: String,
    pub glyphs: u32,
    /// The characters it maps, in order (controls left out).
    pub chars: Vec<char>,
    /// "WOFF2", "TTF", …: what arrived.
    pub container: &'static str,
}

/// Unpacks and reads a font.
pub fn read_font(bytes: &[u8]) -> Result<FontInfo, String> {
    let (sfnt, container) = match bytes.get(..4) {
        Some(b"wOF2") => (wuff::decompress_woff2(bytes).map_err(|e| format!("{e:?}"))?, "WOFF2"),
        Some(b"wOFF") => (wuff::decompress_woff1(bytes).map_err(|e| format!("{e:?}"))?, "WOFF"),
        Some(b"OTTO") => (bytes.to_vec(), "OTF"),
        Some(b"ttcf") => (bytes.to_vec(), "TTC"),
        _ => (bytes.to_vec(), "TTF"),
    };
    let font = skrifa::FontRef::from_index(&sfnt, 0).map_err(|e| e.to_string())?;
    let name = |ids: &[StringId]| {
        ids.iter()
            .find_map(|id| font.localized_strings(*id).english_or_first())
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    let family = name(&[StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME]);
    if family.is_empty() {
        return Err("the font has no family name".into());
    }
    let style = name(&[StringId::TYPOGRAPHIC_SUBFAMILY_NAME, StringId::SUBFAMILY_NAME]);
    let glyphs = font.maxp().map(|m| u32::from(m.num_glyphs())).unwrap_or(0);
    let mut chars: Vec<char> = font
        .charmap()
        .mappings()
        .filter_map(|(c, _)| char::from_u32(c))
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect();
    chars.sort_unstable();
    chars.dedup();
    Ok(FontInfo {
        sfnt: Arc::new(sfnt),
        family,
        style,
        glyphs,
        chars,
        container,
    })
}

/// Fonts already given to gpui, by their bytes' hash: a font registers once.
#[derive(Default)]
struct Registered(HashSet<u64>);

impl Global for Registered {}

fn register_font(info: &FontInfo, cx: &mut App) -> Result<(), String> {
    let mut h = DefaultHasher::new();
    info.sfnt.hash(&mut h);
    let key = h.finish();
    if cx.default_global::<Registered>().0.contains(&key) {
        return Ok(());
    }
    cx.text_system()
        .add_fonts(vec![Cow::Owned(info.sfnt.to_vec())])
        .map_err(|e| e.to_string())?;
    cx.default_global::<Registered>().0.insert(key);
    Ok(())
}

pub struct FontView {
    id: SharedString,
    mime: String,
    size: u64,
    font: Option<Result<FontInfo, String>>,
    sample: Entity<InputState>,
    _load: Option<Task<()>>,
    _subscription: Subscription,
}

impl FontView {
    pub fn new(
        id: impl Into<SharedString>,
        bytes: Arc<Vec<u8>>,
        mime: String,
        size: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sample = cx.new(|cx| InputState::new(window, cx).default_value(FONT_SAMPLE));
        let subscription = cx.subscribe(&sample, |_, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify();
            }
        });
        let task = cx.background_spawn(async move { read_font(&bytes) });
        let load = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let result = result.and_then(|info| register_font(&info, cx).map(|()| info));
                this.font = Some(result);
                cx.notify();
            });
        });
        FontView {
            id: id.into(),
            mime,
            size,
            font: None,
            sample,
            _load: Some(load),
            _subscription: subscription,
        }
    }

    pub fn info(&self) -> Option<&FontInfo> {
        self.font.as_ref().and_then(|f| f.as_ref().ok())
    }

    pub fn describe(&self, cx: &App) -> serde_json::Value {
        match &self.font {
            None => serde_json::json!({ "state": "loading" }),
            Some(Err(e)) => serde_json::json!({ "state": "failed", "error": e }),
            Some(Ok(f)) => serde_json::json!({
                "state": "loaded",
                "family": f.family,
                "style": f.style,
                "glyphs": f.glyphs,
                "chars": f.chars.len(),
                "container": f.container,
                "sample": self.sample.read(cx).value().to_string(),
            }),
        }
    }

    pub fn set_sample(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sample.update(cx, |s, cx| s.set_value(text.to_owned(), window, cx));
        cx.notify();
    }
}

impl Render for FontView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let mono = cx.theme().mono_font_family.clone();
        let mut items = vec![format_label(&self.mime)];
        if let Some(f) = self.info() {
            items.insert(0, format!("{} {}", f.family, f.style).trim().to_owned());
            items.push(format!("{} glyphs", f.glyphs));
        }
        items.push(format_size(self.size));
        let header = bar(&t)
            .child(
                div()
                    .id(SharedString::from(format!("{}-info", self.id)))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(t.muted_foreground.hsla())
                    .child(items.join(" · "))
                    .test_support(),
            )
            .child(
                div().w(px(260.)).child(
                    Input::new(&self.sample)
                        .id(SharedString::from(format!("{}-sample", self.id)))
                        .aria_label("Sample text")
                        .xsmall(),
                ),
            );
        let content = match &self.font {
            None => centered("Loading font…", &t),
            Some(Err(e)) => centered(format!("Couldn't load this font: {e}"), &t),
            Some(Ok(f)) => {
                let family: SharedString = f.family.clone().into();
                let sample = self.sample.read(cx).value();
                let shown = f.chars.len().min(GLYPH_LIMIT);
                div()
                    .id(SharedString::from(format!("{}-scroll", self.id)))
                    .size_full()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .py(px(12.))
                    .bg(t.pane_table.hsla())
                    .children(FONT_SIZES.iter().map(|size| {
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(12.))
                            .child(
                                div()
                                    .w(px(32.))
                                    .flex_none()
                                    .text_right()
                                    .font_family(mono.clone())
                                    .text_size(px(10.))
                                    .text_color(t.muted_foreground.hsla())
                                    .child(format!("{size}")),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(family.clone())
                                    .text_size(px(*size))
                                    .line_height(px(size * 1.35))
                                    .child(sample.clone()),
                            )
                    }))
                    .child(
                        div()
                            .mt(px(12.))
                            .pt(px(8.))
                            .border_t_1()
                            .border_color(t.border.hsla())
                            .text_size(px(11.))
                            .text_color(t.muted_foreground.hsla())
                            .child(if f.chars.len() > shown {
                                format!("The first {shown} of {} characters", f.chars.len())
                            } else {
                                format!("{} characters", f.chars.len())
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-glyphs", self.id)))
                            .role(Role::Grid)
                            .aria_label("Characters in the font")
                            .mt(px(6.))
                            .flex()
                            .flex_wrap()
                            .gap(px(2.))
                            .children(f.chars.iter().take(shown).map(|c| {
                                div()
                                    .w(px(44.))
                                    .h(px(48.))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(t.border.hsla())
                                    .bg(t.card.hsla())
                                    .child(
                                        div()
                                            .font_family(family.clone())
                                            .text_size(px(20.))
                                            .line_height(px(26.))
                                            .child(c.to_string()),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_size(px(8.))
                                            .text_color(t.muted_foreground.hsla())
                                            .child(format!("{:04X}", *c as u32)),
                                    )
                            })),
                    )
                    .into_any_element()
            }
        };
        div()
            .id(self.id.clone())
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_zoo_woff2() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/pm-testkit/fixtures/zoo/font.woff2"
        ))
        .unwrap();
        let f = read_font(&bytes).unwrap();
        assert_eq!(f.container, "WOFF2");
        assert!(!f.family.is_empty());
        assert!(f.glyphs > 0);
        assert!(f.chars.contains(&'A'));
        assert!(&f.sfnt[..4] == b"\0\x01\0\0" || &f.sfnt[..4] == b"OTTO");
    }

    #[test]
    fn refuses_what_isnt_a_font() {
        assert!(read_font(b"not a font").is_err());
    }
}
