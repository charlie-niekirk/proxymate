//! The gRPC and Decoded viewers (G5; `BodyViewer/DecodedView.tsx`): gRPC,
//! protobuf, MessagePack and CBOR bodies decoded in Rust by
//! `Engine::decode_body_in` (the `proto` cache; MCP shares the decoder).
//! gRPC lists its messages (index, size, compressed) above the selected
//! one's tree with its badges, then the status and trailers; a live stream
//! is decoded again every 500 ms and follows its newest message until one
//! is picked. Protobuf can be decoded as a chosen message type ("Decode
//! as…", saved as a mapping for this flow's host and path).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Context, Entity, Role, SharedString, Task, Window, div, px, uniform_list};
use pm_model::{BodyPart, DecodedBody, DecodedFormat, FlowState};
use pm_theme::Tokens;
use pm_theme::kit::TokensExt as _;
use pm_view::body::decoded::{badge_map, lists_messages, mapping_for, preview, shown_index, summary, with_mapping};
use pm_view::flow::format_size;
use pm_widgets::flow_grid::row::status_colors;
use pm_widgets::json_tree::JsonTree;
use pm_widgets::{KvTable, Pill};

use super::menus::{self, BodyRef};
use super::{centered, note};
use crate::bridge::keys::{self, BodyKey, Caches, SettingsCaches};
use crate::bridge::mutations;
use crate::bridge::resource::Load;
use crate::features::clipboard::report_error;
use crate::features::context_menu::Menu;
use crate::features::inspector::actions::FlowRef;

/// A live stream is decoded again this often while it lasts.
pub const LIVE_REFRESH: Duration = Duration::from_millis(500);
/// Rows of the message list before it scrolls.
const LIST_ROWS: usize = 8;
const ROW_HEIGHT: f32 = 20.0;

/// "Decode as…": this flow's part decodes as `message_type` (or as its
/// default, with `None`), saved as a mapping.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct DecodeAs {
    pub flow: FlowRef,
    pub part: BodyPart,
    pub url: SharedString,
    pub message_type: Option<SharedString>,
}

pub fn register(cx: &mut App) {
    cx.on_action(|a: &DecodeAs, cx| decode_as(a, cx));
}

fn decode_as(a: &DecodeAs, cx: &mut App) {
    let settings = keys::settings_caches(cx);
    let current = settings.proto_mappings.read(cx).peek(&()).cloned().unwrap_or_default();
    let id = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let next = with_mapping(&current, &a.url, a.part, a.message_type.as_deref(), &id);
    mutations::set_proto_mappings(
        next,
        |err, cx| report_error("Couldn't set the message type", err, cx),
        cx,
    );
}

pub struct DecodedView {
    id: SharedString,
    key: BodyKey,
    url: SharedString,
    grpc: bool,
    finished: bool,
    body: Option<BodyRef>,
    caches: Caches,
    settings: SettingsCaches,
    /// The message the user picked; `None` follows a live stream.
    picked: Option<usize>,
    /// The shown message's tree, with what it was built from.
    tree: Option<(usize, usize, Entity<JsonTree>)>,
    refresh: Option<Task<()>>,
}

impl DecodedView {
    pub fn new(
        id: impl Into<SharedString>,
        key: BodyKey,
        url: String,
        grpc: bool,
        body: Option<BodyRef>,
        cx: &mut Context<Self>,
    ) -> Self {
        let caches = keys::caches(cx);
        let settings = keys::settings_caches(cx);
        cx.observe(&caches.proto, |_, _, cx| cx.notify()).detach();
        cx.observe(&settings.proto_mappings, |_, _, cx| cx.notify()).detach();
        cx.observe(&settings.proto_types, |_, _, cx| cx.notify()).detach();
        DecodedView {
            id: id.into(),
            key,
            url: url.into(),
            grpc,
            finished: true,
            body,
            caches,
            settings,
            picked: None,
            tree: None,
            refresh: None,
        }
    }

    pub fn key(&self) -> BodyKey {
        self.key
    }

    /// Whether the body is complete; while it isn't, it is decoded again
    /// every [`LIVE_REFRESH`].
    pub fn set_finished(&mut self, finished: bool, cx: &mut Context<Self>) {
        if self.finished == finished && (finished || self.refresh.is_some()) {
            return;
        }
        self.finished = finished;
        self.refresh = (!finished).then(|| {
            let key = self.key;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(LIVE_REFRESH).await;
                    let Ok(proto) = this.update(cx, |this, _| this.caches.proto.clone()) else {
                        return;
                    };
                    proto.update(cx, |c, cx| {
                        c.invalidate(|k, _| *k == key, cx);
                    });
                }
            })
        });
        cx.notify();
    }

    /// The "Decode as…" action for this body (the dev remote).
    pub fn decode_as(&self, message_type: Option<String>) -> DecodeAs {
        DecodeAs {
            flow: FlowRef {
                store: self.key.flow.store,
                id: self.key.flow.id,
            },
            part: self.key.part,
            url: self.url.clone(),
            message_type: message_type.map(SharedString::from),
        }
    }

    pub fn pick(&mut self, index: usize, cx: &mut Context<Self>) {
        self.picked = Some(index);
        cx.notify();
    }

    fn decoded(&self, cx: &mut Context<Self>) -> Load<Arc<DecodedBody>> {
        let key = self.key;
        self.caches.proto.update(cx, |c, cx| c.get(&key, cx))
    }

    pub fn tree(&self) -> Option<&Entity<JsonTree>> {
        self.tree.as_ref().map(|(_, _, t)| t)
    }

    pub fn describe(&self, cx: &App) -> serde_json::Value {
        let Some(body) = self.caches.proto.read(cx).peek(&self.key) else {
            return serde_json::json!({ "state": "decoding" });
        };
        let index = shown_index(self.picked, body.messages.len(), self.finished);
        serde_json::json!({
            "state": "decoded",
            "summary": summary(body, Some(index)),
            "messages": body.messages.len(),
            "shown": index,
            "status": body.status.as_ref().map(|s| s.name.clone()),
            "trailers": body.trailers.len(),
            "error": body.error,
            "live": !self.finished,
        })
    }

    fn ensure_tree(&mut self, body: &DecodedBody, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(message) = body.messages.get(index) else {
            self.tree = None;
            return;
        };
        if self
            .tree
            .as_ref()
            .is_some_and(|(i, len, _)| *i == index && *len == message.json.len())
        {
            return;
        }
        let doc = match pm_view::body::json_doc::parse(&message.json) {
            Ok(doc) => Arc::new(doc),
            Err(_) => {
                self.tree = None;
                return;
            }
        };
        let badges = badge_map(&message.badges)
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().map(SharedString::from).collect()))
            .collect();
        let menu_body = self.body.clone();
        let id = format!("{}-tree", self.id);
        let tree = cx.new(|cx| {
            let mut tree = JsonTree::new(id, doc, window, cx).on_menu(move |req, window, cx| {
                menus::tree(req.row.as_ref(), req.value, req.selection, menu_body.as_ref()).show(
                    req.position,
                    window,
                    cx,
                )
            });
            tree.set_badges(badges, cx);
            tree
        });
        self.tree = Some((index, message.json.len(), tree));
    }

    fn decode_as_button(&self, body: &DecodedBody, cx: &mut Context<Self>) -> Option<Button> {
        if !(body.format == DecodedFormat::Protobuf || self.grpc) {
            return None;
        }
        let types = self
            .settings
            .proto_types
            .update(cx, |c, cx| c.get(&(), cx))
            .ready()
            .cloned()?;
        if types.is_empty() {
            return None;
        }
        let mappings = self
            .settings
            .proto_mappings
            .update(cx, |c, cx| c.get(&(), cx))
            .ready()
            .cloned()
            .unwrap_or_default();
        let current = mapping_for(&mappings, &self.url, self.key.part).map(|m| m.message_type.clone());
        let label = match &current {
            Some(t) => format!("Decode as: {t} ▾"),
            None => "Decode as: automatic ▾".to_owned(),
        };
        let flow = FlowRef {
            store: self.key.flow.store,
            id: self.key.flow.id,
        };
        let (part, url) = (self.key.part, self.url.clone());
        Some(
            Button::new(SharedString::from(format!("{}-decode-as", self.id)))
                .outline()
                .xsmall()
                .label(SharedString::from(label))
                .tooltip("Decode as")
                .on_click(move |e: &ClickEvent, window, cx| {
                    let action = |t: Option<&String>| DecodeAs {
                        flow,
                        part,
                        url: url.clone(),
                        message_type: t.map(|t| SharedString::from(t.clone())),
                    };
                    let menu = types.iter().fold(
                        Menu::new()
                            .check("Decode as: automatic", current.is_none(), action(None))
                            .separator(),
                        |m, t| m.check(t.clone(), current.as_ref() == Some(t), action(Some(t))),
                    );
                    menu.show(e.position(), window, cx);
                }),
        )
    }

    fn message_list(
        &self,
        body: &Arc<DecodedBody>,
        index: usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let count = body.messages.len();
        let rows = Rc::new(
            body.messages
                .iter()
                .map(|m| {
                    (
                        SharedString::from(format!("#{}", m.index + 1)),
                        SharedString::from(format_size(u64::from(m.size))),
                        m.compressed,
                        m.schema_less,
                        m.error.is_some() && !m.schema_less,
                        SharedString::from(preview(&m.json, 120)),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let t = *t;
        let mono = cx.theme().mono_font_family.clone();
        let view = cx.weak_entity();
        let id = self.id.clone();
        div()
            .flex_none()
            .h(px(ROW_HEIGHT * count.clamp(1, LIST_ROWS) as f32))
            .border_b_1()
            .border_color(t.border.hsla())
            .child(
                uniform_list(
                    SharedString::from(format!("{id}-messages")),
                    count,
                    move |range, _, _| {
                        range
                            .map(|i| {
                                let (n, size, compressed, schema_less, error, text) = rows[i].clone();
                                let tag = |label: &'static str, warn: bool| {
                                    div()
                                        .px(px(4.))
                                        .rounded(px(2.))
                                        .border_1()
                                        .border_color(t.border.hsla())
                                        .text_size(px(10.))
                                        .line_height(px(14.))
                                        .text_color(if warn {
                                            t.s_failed.hsla()
                                        } else {
                                            t.muted_foreground.hsla()
                                        })
                                        .child(label)
                                };
                                let view = view.clone();
                                div()
                                    .id(SharedString::from(format!("{id}-message-{i}")))
                                    .role(Role::ListBoxOption)
                                    .aria_selected(i == index)
                                    .aria_label(SharedString::from(format!("Message {n}, {size}")))
                                    .h(px(ROW_HEIGHT))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .font_family(mono.clone())
                                    .text_size(px(11.))
                                    .cursor_pointer()
                                    .when(i == index, |d| d.bg(t.accent.hsla()))
                                    .hover(|d| d.bg(t.code_row_hover.hsla()))
                                    .on_click(move |_, _, cx| {
                                        if let Some(v) = view.upgrade() {
                                            v.update(cx, |v, cx| v.pick(i, cx));
                                        }
                                    })
                                    .child(
                                        div()
                                            .w(px(32.))
                                            .flex_none()
                                            .text_color(t.muted_foreground.hsla())
                                            .child(n),
                                    )
                                    .child(
                                        div()
                                            .w(px(56.))
                                            .flex_none()
                                            .text_right()
                                            .text_color(t.muted_foreground.hsla())
                                            .child(size),
                                    )
                                    .child(
                                        div()
                                            .w(px(150.))
                                            .flex_none()
                                            .flex()
                                            .gap(px(4.))
                                            .when(compressed, |d| d.child(tag("compressed", false)))
                                            .when(schema_less, |d| d.child(tag("schema-less", false)))
                                            .when(error, |d| d.child(tag("error", true))),
                                    )
                                    .child(div().min_w_0().truncate().child(text))
                                    .test_support()
                            })
                            .collect()
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn trailers(&self, body: &DecodedBody, t: &Tokens, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if body.status.is_none() && body.trailers.is_empty() {
            return None;
        }
        let mono = cx.theme().mono_font_family.clone();
        let rows: Rc<Vec<(SharedString, SharedString)>> = Rc::new(
            body.trailers
                .iter()
                .map(|h| (SharedString::from(h.name.clone()), SharedString::from(h.value.clone())))
                .collect(),
        );
        let menu_rows: Vec<(String, String)> = body
            .trailers
            .iter()
            .map(|h| (h.name.clone(), h.value.clone()))
            .collect();
        Some(
            div()
                .id(SharedString::from(format!("{}-trailers", self.id)))
                .flex_none()
                .max_h(px(120.))
                .overflow_y_scroll()
                .border_t_1()
                .border_color(t.border.hsla())
                .children(body.status.as_ref().map(|s| {
                    div()
                        .id(SharedString::from(format!("{}-status", self.id)))
                        .px(px(8.))
                        .py(px(4.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .child(
                            div()
                                .font_family(mono.clone())
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(format!("{} ({})", s.name, s.code)),
                        )
                        .children(s.message.clone().map(|m| {
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(t.muted_foreground.hsla())
                                .child(m)
                        }))
                        .test_support()
                }))
                .children(body.status.as_ref().and_then(|s| s.details.clone()).map(|d| {
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .border_t_1()
                        .border_color(t.border.hsla())
                        .font_family(mono.clone())
                        .text_size(px(11.))
                        .text_color(t.muted_foreground.hsla())
                        .child(d)
                }))
                .when(!rows.is_empty(), |d| {
                    d.child(
                        KvTable::new(
                            SharedString::from(format!("{}-trailer-list", self.id)),
                            "gRPC trailers",
                            rows,
                        )
                        .on_menu(move |index, position, window, cx| {
                            let selected = crate::features::context_menu::selected_text(window, cx);
                            crate::features::inspector::menus::kv(
                                &menu_rows,
                                pm_view::inspector::KvKind::Header,
                                None,
                                index,
                                selected,
                            )
                            .show(position, window, cx);
                        }),
                    )
                })
                .into_any_element(),
        )
    }
}

impl Render for DecodedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let body = match self.decoded(cx) {
            Load::Loading => return centered("Decoding…", &t),
            Load::Failed(e) => return centered(format!("Couldn't decode: {e}"), &t),
            Load::Ready(body) => body,
        };
        let count = body.messages.len();
        let index = shown_index(self.picked, count, self.finished);
        self.ensure_tree(&body, index, window, cx);
        let message = body.messages.get(index);
        let status_pill = body.status.as_ref().map(|s| {
            let tone = pm_view::flow::status_tone(Some(200), FlowState::Completed, Some(s.code));
            let (fg, bg) = status_colors(&t, tone);
            Pill::new(pm_view::flow::grpc_name(s.code), fg, bg.unwrap_or(t.background))
        });
        let header = super::bar(&t)
            .child(
                div()
                    .id(SharedString::from(format!("{}-summary", self.id)))
                    .min_w_0()
                    .truncate()
                    .text_color(t.muted_foreground.hsla())
                    .child(summary(&body, Some(index)))
                    .test_support(),
            )
            .children(self.decode_as_button(&body, cx))
            .child(div().flex_1())
            .children(status_pill);
        let mut notes: Vec<gpui_kit::AnyElement> = Vec::new();
        if let Some(e) = &body.error {
            notes.push(note("decoded-error", true, &t).child(e.clone()).into_any_element());
        }
        if !self.finished {
            let text = if body.pending_bytes > 0 {
                format!(
                    "Streaming · {} of the next message so far",
                    format_size(u64::from(body.pending_bytes))
                )
            } else {
                "Streaming · waiting for more".to_owned()
            };
            notes.push(
                note("decoded-live", false, &t)
                    .child(text)
                    .test_support()
                    .into_any_element(),
            );
        } else if body.pending_bytes > 0 {
            notes.push(
                note("decoded-pending", true, &t)
                    .child(format!(
                        "{} at the end aren't a whole message",
                        format_size(u64::from(body.pending_bytes))
                    ))
                    .into_any_element(),
            );
        }
        let list = (lists_messages(self.grpc, count) && count > 0).then(|| self.message_list(&body, index, &t, cx));
        let message_error = message.and_then(|m| {
            m.error.as_ref().map(|e| {
                note("decoded-message-error", true, &t)
                    .child(if m.schema_less {
                        format!("Shown schema-less: {e}")
                    } else {
                        e.clone()
                    })
                    .into_any_element()
            })
        });
        let content = match (&self.tree, message) {
            (Some((_, _, tree)), Some(_)) => tree.clone().into_any_element(),
            (_, Some(m)) => centered(m.json.clone(), &t),
            (_, None) => centered(
                if self.finished {
                    "No messages"
                } else {
                    "No messages yet"
                },
                &t,
            ),
        };
        let trailers = self.trailers(&body, &t, cx);
        div()
            .id(self.id.clone())
            .role(Role::Region)
            .aria_label("Decoded body")
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .children(notes)
            .children(list)
            .children(message_error)
            .child(div().flex_1().min_h_0().child(content))
            .children(trailers)
            .into_any_element()
    }
}
