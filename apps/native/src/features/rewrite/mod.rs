//! Rewrite (G9, `Rewrite/*.tsx`, `lib/actions.ts` `openRewrite`): a flow's
//! request and response as editable tables and trees. Saving turns the
//! edits into a rule that patches only what changed
//! (`pm_view::rewrite::diff`), previewed live with the engine's own dry
//! run. It opens from Rewrite… in the flow menu (live or a document), the
//! inspector's URL bar and the palette (all [`RewriteFlow`]), and from Edit
//! visually… in the Rules window ([`EditVisually`]), which reopens a saved
//! rule on a flow it matches.
//!
//! The dialog is a window ([`window::RewriteWindow`]) like G8's Compose,
//! holding a [`window::RewriteEditor`] once the flow has loaded.

pub mod body;
pub mod preview;
pub mod window;

use std::sync::Arc;

use gpui_kit::{App, AppContext as _, SharedString};
use pm_core::Engine;
use pm_model::{BodyPart, FlowId, Phase, PresetKind, Rule, StoreId};
use pm_view::compose::is_sendable;
use pm_view::rewrite::diff::{is_visual, parse_pairs};
use pm_view::rewrite::matcher::FlowTarget;
use pm_view::rewrite::session::{
    Loaded, PREVIEW_LIMIT, RequestSource, ResponseSource, Source, body_source, content_type, header_rows,
    raw_query,
};

use crate::features::chrome::RewriteFlow;
use crate::features::clipboard::report_error;
use crate::features::commands;
use crate::features::context_menu::Menu;
use crate::features::flow_menu::{self, RowContext, Slot};
use crate::workspace::Workspace;

pub use window::{RewriteEditor, RewriteWindow};

/// Edit visually…: a saved rule's rewrites on a flow it matches (the rule
/// as the form holds it, so unsaved edits come along).
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct EditVisually {
    pub id: SharedString,
}

pub fn register(cx: &mut App) {
    window::register(cx);
    cx.on_action(|a: &RewriteFlow, cx| open(a.store, a.id, None, cx));
    cx.on_action(|a: &EditVisually, cx| {
        let id = a.id.to_string();
        let rule = crate::features::rules::form_rule(&id, cx).or_else(|| {
            crate::features::rules::book(cx).and_then(|b| b.rules.into_iter().find(|r| r.id == id))
        });
        match rule {
            Some(rule) => edit_visually(rule, cx),
            None => report_error("Can't edit this rule visually", "it isn't in the rule list", cx),
        }
    });
    commands::add(
        "rewrite",
        |cx| crate::features::inspector::focused(cx).is_some(),
        |_, cx| {
            if let Some(flow) = crate::features::replay::sendable_focus(cx) {
                open(flow.store, flow.id, None, cx);
            }
        },
        cx,
    );
    flow_menu::extend(Slot::Rules, rules_items, cx);
}

/// The flow menu's Rewrite… (off for tunnels and WebSockets).
pub fn rules_items(ctx: &RowContext, _: &App) -> Menu {
    let action = RewriteFlow {
        store: ctx.store,
        id: ctx.row.0,
    };
    if is_sendable(&ctx.row.3, ctx.row.2) {
        Menu::new().item("Rewrite…", action)
    } else {
        Menu::new().disabled("Rewrite…", action)
    }
}

/// Whether a rule offers Edit visually: it has visual rewrites, or came
/// from the Rewrite preset.
pub fn offers_edit_visually(rule: &Rule) -> bool {
    rule.actions.iter().any(is_visual)
        || matches!(
            rule.origin,
            pm_model::RuleOrigin::Preset {
                preset: PresetKind::Rewrite
            }
        )
}

/// Opens the Rewrite window on a flow of `store`, or reopens `rule` on it.
pub fn open(store: StoreId, flow: FlowId, rule: Option<Rule>, cx: &mut App) {
    cx.defer(move |cx| window::open_now(store, flow, rule, cx));
}

/// Reopens a saved rule visually on a flow it matches in the tab shown:
/// the focused one if it does, else the newest.
pub fn edit_visually(rule: Rule, cx: &mut App) {
    let Some(engine) = engine(cx) else { return };
    let store = Workspace::global(cx).map_or(pm_model::LIVE_STORE, |w| w.read(cx).store);
    let focused = crate::features::inspector::focused(cx)
        .filter(|(s, _)| *s == store)
        .map(|(_, id)| id);
    let probe = rule.clone();
    let task = cx.background_spawn(async move { engine.flows_matching_rule(store, &probe, 500) });
    cx.spawn(async move |cx| {
        let matching = task.await;
        cx.update(|cx| match matching {
            Ok(ids) => {
                let flow = focused.filter(|f| ids.contains(f)).or_else(|| ids.first().copied());
                match flow {
                    Some(flow) => open(store, flow, Some(rule), cx),
                    None => report_error(
                        "No flow to edit this rule on",
                        "no recorded flow in this tab matches it: capture one first",
                        cx,
                    ),
                }
            }
            Err(err) => report_error("No flow to edit this rule on", err, cx),
        });
    })
    .detach();
}

pub(crate) fn engine(cx: &App) -> Option<Arc<Engine>> {
    Workspace::global(cx).and_then(|ws| ws.read(cx).engine().cloned())
}

/// What the dialog edits (`Rewrite/load.ts`): the flow as a [`Source`],
/// with the Rewrite preset's draft, read off the foreground thread.
pub fn load_source(engine: &Engine, store: StoreId, flow: FlowId) -> Result<(Source, Rule), String> {
    let missing = || format!("flow {} has no recorded messages", flow + 1);
    let summary = engine.get_flow_in(store, flow).ok_or_else(missing)?;
    let detail = engine
        .flow_detail_in(store, flow)
        .map_err(|e| e.to_string())?
        .ok_or_else(missing)?;
    let draft = engine
        .draft_rule_in(store, flow, PresetKind::Rewrite)
        .map_err(|e| e.to_string())?;
    let bytes = |part| {
        engine
            .body_head_in(store, flow, part, true, None)
            .map(|b| b.bytes)
            .unwrap_or_default()
    };
    let (request_bytes, response_bytes) = (bytes(BodyPart::Request), bytes(BodyPart::Response));
    let query = parse_pairs(raw_query(&detail.request.url));
    let target = FlowTarget {
        method: summary.method.to_string(),
        scheme: summary.scheme,
        host: summary.host.to_string(),
        port: summary.port,
        path: summary.path.clone(),
        query: query.iter().map(|r| (r.name.clone(), r.value.clone())).collect(),
    };
    let request_type = content_type(&detail.request.headers);
    let request = RequestSource {
        headers: header_rows(&detail.request.headers),
        body: body_source(
            &request_bytes,
            request_type.as_deref(),
            detail.request_body.kind,
            Phase::Request,
            &query,
            None,
        ),
        query,
        content_type: request_type,
    };
    let response = detail.response.as_ref().map(|head| {
        let response_type = content_type(&head.headers);
        ResponseSource {
            status: head.status,
            headers: header_rows(&head.headers),
            body: body_source(
                &response_bytes,
                response_type.as_deref(),
                detail.response_body.kind,
                Phase::Response,
                &[],
                None,
            ),
            content_type: response_type,
        }
    });
    let source = Source {
        store,
        flow,
        target,
        url: detail.request.url.clone(),
        request,
        response,
    };
    Ok((source, draft))
}

/// Loads the dialog: the flow, then (for a saved rule) the dry run of its
/// visual actions that rebuilds its edits.
pub async fn load(engine: Arc<Engine>, store: StoreId, flow: FlowId, rule: Option<Rule>) -> Result<Loaded, String> {
    let (source, draft) = engine
        .blocking(move |e| load_source(e, store, flow))
        .await
        .map_err(|e| e.to_string())??;
    let Some(rule) = rule else {
        return Ok(Loaded::new_rewrite(source, draft));
    };
    let dry = engine
        .test_rule_in(store, &Loaded::visual(&rule), flow, Some(PREVIEW_LIMIT))
        .await
        .map_err(|e| e.to_string())?;
    Ok(Loaded::saved(source, rule, &dry))
}
