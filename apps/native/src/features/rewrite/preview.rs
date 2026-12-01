//! The Rewrite window's right panel (`Preview.tsx`, `parts.tsx`): the live
//! dry run of the rule being built on the side being edited (the status,
//! the headers with changes tinted and removals struck through, and the
//! body as a line diff: the engine keeps every byte it doesn't change, so
//! changed lines are the changed paths), or the list of actions a save
//! makes, the ones kept from a saved rule and the problems.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, MouseButton, MouseDownEvent, Role, SharedString, div, px, uniform_list,
};
use pm_model::{Action, Header, Phase};
use pm_theme::Tokens;
use pm_view::copy_formats::header_line;
use pm_view::lines::{DiffLine, LineKind};
use pm_view::rewrite::view::{self, HeaderLine};
use pm_view::rules::{action_label, action_summary, action_type};

use super::window::{RewriteEditor, before_headers};
use crate::features::context_menu::Menu;

pub const MONO: &str = "Menlo";
const LINE: f32 = 18.;

/// The headers' menu: a row's line and value (when one was right-clicked),
/// then all of them after and before.
pub fn headers_menu(before: &[Header], after: &[Header], row: Option<&HeaderLine>) -> Menu {
    let line = |h: &Header| header_line(&pm_view::http::display_header_name(&h.name), &h.value);
    let mut menu = Menu::new();
    if let Some(r) = row {
        menu = menu
            .copy("Copy as “Name: value”", header_line(&r.name, &r.value), "header")
            .copy("Copy value", r.value.clone(), "header value")
            .separator();
    }
    menu.copy(
        "Copy headers after",
        after.iter().map(line).collect::<Vec<_>>().join("\n"),
        "headers",
    )
    .copy(
        "Copy headers before",
        before.iter().map(line).collect::<Vec<_>>().join("\n"),
        "headers",
    )
}

/// The body's menu: the body after and before the rule.
pub fn body_menu(side: Phase, before: &str, after: Option<&str>) -> Menu {
    let side = pm_view::rules::phase_id(side);
    let mut menu = Menu::new();
    if let Some(after) = after.filter(|a| !a.is_empty()) {
        menu = menu.copy(format!("Copy {side} body after"), after.to_owned(), "body");
    }
    if !before.is_empty() {
        menu = menu.copy(format!("Copy {side} body before"), before.to_owned(), "body");
    }
    menu
}

fn strip(t: &Tokens, text: impl Into<SharedString>) -> AnyElement {
    div()
        .flex_none()
        .h(px(20.))
        .flex()
        .items_center()
        .px(px(8.))
        .border_b_1()
        .border_color(t.border.hsla())
        .bg(t.pane_header.hsla())
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.muted_foreground.hsla())
        .child(text.into())
        .into_any_element()
}

pub fn preview_panel(editor: &RewriteEditor, t: &Tokens, cx: &mut Context<RewriteEditor>) -> AnyElement {
    let t = *t;
    let side = editor.side();
    let state = editor.preview();
    let (status_text, matched) = view::preview_status(state, side);
    let icon = match (state.busy, matched) {
        (true, _) => (gpui_kit::assets::IconName::LoaderCircle, t.muted_foreground),
        (false, Some(true)) => (gpui_kit::assets::IconName::CircleCheck, t.s_2xx),
        _ => (gpui_kit::assets::IconName::CircleX, t.s_failed),
    };
    let before_body = editor
        .loaded()
        .source
        .body(side)
        .map(|b| b.text().to_owned())
        .unwrap_or_default();
    let before = before_headers(editor, side);
    let was_status = editor.loaded().source.response.as_ref().map(|r| r.status);
    let after = state.result.as_ref().map(|r| view::after(r, side));
    let mut col = div()
        .id("rewrite-preview")
        .size_full()
        .flex()
        .flex_col()
        .text_size(px(12.))
        .child(
            div()
                .flex_none()
                .h(px(28.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .border_b_1()
                .border_color(t.border.hsla())
                .child(pm_widgets::icon(icon.0, icon.1.hsla(), 14.))
                .child(
                    div()
                        .id("preview-status")
                        .role(Role::Status)
                        .aria_label(SharedString::from(status_text.clone()))
                        .min_w_0()
                        .truncate()
                        .child(status_text),
                )
                .children(after.as_ref().and_then(|a| a.0).map(|status| {
                    let changed = Some(status) != was_status;
                    div()
                        .id("preview-status-code")
                        .ml_auto()
                        .px(px(4.))
                        .rounded(px(2.))
                        .font_family(MONO)
                        .when(changed, |d| {
                            d.bg(t.diff_change_bg.hsla()).text_color(t.diff_change.hsla())
                        })
                        .child(status.to_string())
                })),
        );
    if let Some(result) = &state.result
        && !result.notes.is_empty()
    {
        col = col.child(
            div()
                .id("preview-notes")
                .role(Role::List)
                .flex_none()
                .px(px(12.))
                .py(px(4.))
                .border_b_1()
                .border_color(t.border.hsla())
                .text_color(t.muted_foreground.hsla())
                .children(result.notes.iter().map(|n| div().child(format!("• {n}")))),
        );
    }
    if let Some((_, after_headers, _, _)) = &after {
        let lines = view::header_diff(&before, after_headers);
        let (b, a) = (before.clone(), after_headers.clone());
        let menu_lines = lines.clone();
        col = col.child(
            div()
                .id("preview-headers")
                .role(Role::List)
                .aria_label("Headers after the rule")
                .flex_none()
                .max_h(px(160.))
                .overflow_y_scroll()
                .py(px(2.))
                .border_b_1()
                .border_color(t.border.hsla())
                .font_family(MONO)
                .text_size(px(11.))
                .children(lines.iter().enumerate().map(|(i, l)| {
                    let (b, a, row) = (b.clone(), a.clone(), menu_lines.get(i).cloned());
                    div()
                        .id(("preview-header", i))
                        .role(Role::ListItem)
                        .aria_label(SharedString::from(format!(
                            "{}: {}{}",
                            l.name,
                            l.value,
                            if l.removed {
                                " (removed)"
                            } else if l.changed {
                                " (changed)"
                            } else {
                                ""
                            }
                        )))
                        .flex()
                        .gap(px(8.))
                        .px(px(8.))
                        .when(l.changed, |d| d.bg(t.diff_add_bg.hsla()))
                        .when(l.removed, |d| {
                            d.bg(t.diff_del_bg.hsla()).text_color(t.diff_del.hsla()).line_through()
                        })
                        .on_mouse_down(MouseButton::Right, move |e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            headers_menu(&b, &a, row.as_ref()).show(e.position, window, cx);
                        })
                        .child(
                            div()
                                .flex_none()
                                .when(!l.removed, |d| d.text_color(t.muted_foreground.hsla()))
                                .child(l.name.clone()),
                        )
                        .child(div().min_w_0().truncate().child(l.value.clone()))
                        .test_support()
                })),
        );
    }
    if after.as_ref().is_some_and(|a| a.3) {
        col = col.child(
            div()
                .id("preview-truncated")
                .flex_none()
                .px(px(8.))
                .py(px(4.))
                .border_b_1()
                .border_color(t.border.hsla())
                .bg(t.s_4xx_bg.hsla())
                .child(view::TRUNCATED),
        );
    }
    let lines = editor.lines().cloned();
    let counted = lines.as_ref().map(|l| view::changed_lines(l));
    col = col.child(
        div()
            .flex_none()
            .h(px(20.))
            .flex()
            .items_center()
            .px(px(8.))
            .border_b_1()
            .border_color(t.border.hsla())
            .bg(t.pane_header.hsla())
            .text_size(px(10.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.muted_foreground.hsla())
            .child("BODY")
            .children(counted.map(|c| div().id("preview-changed").ml_auto().child(c))),
    );
    let after_body = after.as_ref().and_then(|a| a.2.map(str::to_owned));
    let body = match lines {
        Some(lines) => line_list(lines, editor, &t),
        None => div()
            .p(px(8.))
            .text_color(t.muted_foreground.hsla())
            .child(if state.result.is_some() && after_body.is_some() {
                "…"
            } else {
                "No body."
            })
            .into_any_element(),
    };
    col.child(
        div()
            .id("preview-body-area")
            .flex_1()
            .min_h_0()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, e: &MouseDownEvent, window, cx| {
                    body_menu(side, &before_body, after_body.as_deref()).show(e.position, window, cx);
                }),
            )
            .child(body),
    )
    .into_any_element()
}

/// The body's line diff, virtualised.
fn line_list(lines: Arc<Vec<DiffLine>>, editor: &RewriteEditor, t: &Tokens) -> AnyElement {
    let t = *t;
    let count = lines.len();
    div()
        .id("preview-body")
        .role(Role::Region)
        .aria_label("Body diff")
        .size_full()
        .child(
            uniform_list("preview-lines", count, move |range, _, _| {
                range
                    .filter_map(|i| lines.get(i).map(|l| (i, l)))
                    .map(|(i, line)| {
                        let (bg, fg) = match line.kind {
                            LineKind::Same => (None, t.foreground),
                            LineKind::Added => (Some(t.diff_add_bg), t.foreground),
                            LineKind::Removed => (Some(t.diff_del_bg), t.diff_del),
                        };
                        div()
                            .id(("preview-line", i))
                            .h(px(LINE))
                            .w_full()
                            .flex()
                            .items_center()
                            .whitespace_nowrap()
                            .text_color(fg.hsla())
                            .when_some(bg, |d, bg| d.bg(bg.hsla()))
                            .child(
                                div()
                                    .w(px(16.))
                                    .flex_none()
                                    .text_center()
                                    .text_color(t.muted_foreground.hsla())
                                    .child(line.mark()),
                            )
                            .child(line.text.clone())
                    })
                    .collect()
            })
            .track_scroll(&editor.lines_scroll)
            .size_full()
            .font_family(MONO)
            .text_size(px(11.)),
        )
        .into_any_element()
}

fn action_row(id: (&'static str, usize), a: &Action, t: &Tokens) -> AnyElement {
    let none = HashMap::new();
    let label = action_label(action_type(a)).to_owned();
    let summary = action_summary(a, &none, &none);
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_label(SharedString::from(format!("{label}: {summary}")))
        .flex()
        .gap(px(8.))
        .font_family(MONO)
        .child(
            div()
                .w(px(112.))
                .flex_none()
                .text_color(t.muted_foreground.hsla())
                .child(label),
        )
        .child(div().min_w_0().child(summary))
        .into_any_element()
}

pub fn actions_panel(changes: &[Action], kept: &[Action], problems: &[String], t: &Tokens) -> AnyElement {
    let mut col = div()
        .id("rewrite-actions")
        .size_full()
        .overflow_y_scroll()
        .p(px(8.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .text_size(px(12.));
    if changes.is_empty() {
        col = col.child(div().text_color(t.muted_foreground.hsla()).child(view::NO_ACTIONS));
    }
    col = col.child(
        div()
            .id("rewrite-action-list")
            .role(Role::List)
            .aria_label("Actions")
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(
                changes
                    .iter()
                    .enumerate()
                    .map(|(i, a)| action_row(("rewrite-action", i), a, t)),
            ),
    );
    if !kept.is_empty() {
        col = col.child(div().mt(px(10.)).child(strip(t, view::KEPT_HEADING))).child(
            div()
                .id("rewrite-kept-list")
                .role(Role::List)
                .aria_label(view::KEPT_HEADING)
                .opacity(0.8)
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(
                    kept.iter()
                        .enumerate()
                        .map(|(i, a)| action_row(("rewrite-kept", i), a, t)),
                ),
        );
    }
    if !problems.is_empty() {
        col = col.child(
            div()
                .id("rewrite-problems")
                .role(Role::List)
                .aria_label("Problems")
                .mt(px(10.))
                .text_color(t.s_failed.hsla())
                .children(problems.iter().map(|p| div().child(format!("• {p}")))),
        );
    }
    col.into_any_element()
}
