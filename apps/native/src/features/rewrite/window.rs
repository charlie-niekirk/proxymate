//! The Rewrite window (`RewriteDialog.tsx`, `RewriteEditor.tsx`,
//! `MatcherChips.tsx`): the flow's URL and the rule's name, the "Applies
//! to" chips (Advanced… shows G7's MatcherBuilder), the Request and
//! Response sides with their tabs beside the Preview (the engine's dry run
//! of the rule as it stands, 300 ms after the last change) or the Actions
//! a save makes, and the footer with Cancel and Create rule / Save rule.
//!
//! Escape closes the window, except inside the JSON tree's inline edit and
//! the code editor, which keep it (`keepEscapeInEditor`).

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Selectable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Bounds, ClickEvent, Context, DragMoveEvent, Entity, FocusHandle, Focusable,
    FontWeight, Global, KeyBinding, Render, Role, SharedString, Subscription, Task, TitlebarOptions, WeakEntity,
    Window, WindowBounds, WindowOptions, div, px, size,
};
use pm_model::{Action, FlowId, Header, Phase, Rule, StoreId};
use pm_theme::Tokens;
use pm_theme::kit::TokensExt as _;
use pm_view::kv::KvOptions;
use pm_view::lines::DiffLine;
use pm_view::rewrite::matcher::{CHIPS, MatchChoice, MatchMode};
use pm_view::rewrite::session::{
    Built, Edits, Loaded, PREVIEW_LIMIT, PointerEdit, RequestEdits, ResponseEdits, TextMode, build_actions,
    edit_by_pointer,
};
use pm_view::rewrite::view::{self, Panel, PreviewState, Tab};
use pm_widgets::kv_editor::{KvChanged, KvEditor};

use super::body::SideBody;
use super::preview;
use crate::features::clipboard;
use crate::features::editing::{error_line, line_input, menus, method_pill};
use crate::features::rules::form::RuleForm;

pub const DEFAULT_SIZE: (f32, f32) = (1320., 820.);
pub const MIN_SIZE: (f32, f32) = (900., 560.);
pub const KEY_CONTEXT: &str = "RewriteWindow";
/// The preview's dry run waits this long after the last change.
pub const PREVIEW_AFTER: Duration = Duration::from_millis(300);
/// The editing side's share of the width, at first.
const SPLIT: f32 = 0.6;
const HANDLE: f32 = 6.;

gpui_kit::actions!(proxymate, [CancelRewrite, SaveRewrite]);

pub fn register(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CancelRewrite, Some(KEY_CONTEXT))]);
}

struct Open {
    window: AnyWindowHandle,
    view: WeakEntity<RewriteWindow>,
}

impl Global for Open {}

/// Opens the window (or brings it forward) and loads the flow.
pub(super) fn open_now(store: StoreId, flow: FlowId, rule: Option<Rule>, cx: &mut App) {
    if let Some((window, view)) = RewriteWindow::global(cx) {
        let _ = window.update(cx, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| w.start(store, flow, rule, window, cx));
        });
        return;
    }
    let title: SharedString = view::title(rule.as_ref().is_some_and(|r| !r.id.is_empty())).into();
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title),
            appears_transparent: false,
            traffic_light_position: None,
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)),
            cx,
        ))),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        app_id: Some(pm_app::BUNDLE_ID.into()),
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| RewriteWindow::new(cx));
        RewriteWindow::register(window.window_handle(), &view, cx);
        view.update(cx, |w, cx| w.start(store, flow, rule, window, cx));
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
    });
    match opened {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
        Err(err) => eprintln!("can't open Rewrite: {err}"),
    }
}

/// Closes the window, if it is open.
pub fn close(cx: &mut App) {
    if let Some((window, _)) = RewriteWindow::global(cx) {
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.remove_global::<Open>();
    }
}

pub enum Content {
    Loading,
    Failed(String),
    Ready(Entity<RewriteEditor>),
}

/// The window: loading, why the flow can't be edited, or the editor.
pub struct RewriteWindow {
    content: Content,
    /// Which load the content is for (a newer one wins).
    seq: u64,
    focus: FocusHandle,
    _load: Option<Task<()>>,
}

impl RewriteWindow {
    pub fn new(cx: &mut Context<Self>) -> Self {
        RewriteWindow {
            content: Content::Loading,
            seq: 0,
            focus: cx.focus_handle(),
            _load: None,
        }
    }

    pub fn register(window: AnyWindowHandle, view: &Entity<RewriteWindow>, cx: &mut App) {
        cx.set_global(Open {
            window,
            view: view.downgrade(),
        });
    }

    pub fn global(cx: &App) -> Option<(AnyWindowHandle, Entity<RewriteWindow>)> {
        let open = cx.try_global::<Open>()?;
        Some((open.window, open.view.upgrade()?))
    }

    pub fn content(&self) -> &Content {
        &self.content
    }

    pub fn editor(&self) -> Option<&Entity<RewriteEditor>> {
        match &self.content {
            Content::Ready(e) => Some(e),
            _ => None,
        }
    }

    /// Loads `flow` (and rebuilds `rule` on it) with the engine.
    pub fn start(
        &mut self,
        store: StoreId,
        flow: FlowId,
        rule: Option<Rule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.seq += 1;
        let seq = self.seq;
        self.content = Content::Loading;
        window.set_window_title(view::title(rule.as_ref().is_some_and(|r| !r.id.is_empty())));
        cx.notify();
        let (Some(engine), Some(runtime)) = (super::engine(cx), crate::bridge::Bridge::try_runtime(cx)) else {
            self.content = Content::Failed("there's no engine".into());
            return;
        };
        let task = runtime.spawn(super::load(engine, store, flow, rule));
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = task.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| {
                if this.seq != seq {
                    return;
                }
                match answer {
                    Ok(loaded) => this.set_loaded(loaded, window, cx),
                    Err(err) => this.set_failed(err, cx),
                }
            });
        }));
    }

    /// Shows the editor on `loaded` (tests and offscreen renders call this
    /// without an engine).
    pub fn set_loaded(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        window.set_window_title(view::title(!loaded.base.id.is_empty()));
        let editor = cx.new(|cx| RewriteEditor::new(loaded, window, cx));
        self.content = Content::Ready(editor);
        cx.notify();
    }

    pub fn set_failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.content = Content::Failed(error);
        cx.notify();
    }
}

impl Focusable for RewriteWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RewriteWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let saved = self.editor().is_some_and(|e| e.read(cx).is_saved_rule());
        let centered = |text: String| {
            div()
                .id("rewrite-loading")
                .role(Role::Status)
                .aria_label(SharedString::from(text.clone()))
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(t.muted_foreground.hsla())
                .child(text)
                .into_any_element()
        };
        let body = match &self.content {
            Content::Loading => centered(view::LOADING.into()),
            Content::Failed(err) => centered(format!("Can't edit this flow: {err}")),
            Content::Ready(editor) => div().flex_1().min_h_0().child(editor.clone()).into_any_element(),
        };
        div()
            .id("rewrite")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.background.hsla())
            .text_color(t.foreground.hsla())
            .on_action(|_: &CancelRewrite, _, cx| cx.defer(close))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .px(px(16.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(t.border.hsla())
                    .child(
                        div()
                            .id("rewrite-title")
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .role(Role::Heading)
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(pm_widgets::icon(
                                gpui_kit::assets::IconName::PencilLine,
                                t.foreground.hsla(),
                                16.,
                            ))
                            .child(view::title(saved)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.muted_foreground.hsla())
                            .child(view::DESCRIPTION),
                    ),
            )
            .child(body)
            .test_support()
    }
}

/// Which split handle is dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SplitDrag;

struct NoGhost;

impl Render for NoGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The editor over a loaded flow.
pub struct RewriteEditor {
    loaded: Loaded,
    name: Entity<InputState>,
    choice: MatchChoice,
    /// G7's MatcherBuilder, under Advanced….
    advanced: Option<Entity<RuleForm>>,
    side: Phase,
    tab_request: Tab,
    tab_response: Tab,
    panel: Panel,
    request_headers: Entity<KvEditor>,
    query: Entity<KvEditor>,
    status: Entity<InputState>,
    response_headers: Entity<KvEditor>,
    request_body: SideBody,
    response_body: SideBody,
    built: Built,
    preview: PreviewState,
    /// The rule the preview ran (or runs) for.
    previewed: Option<Rule>,
    preview_task: Option<Task<()>>,
    /// The preview body's line diff, per side, for `preview.result`.
    lines: [Option<Arc<Vec<DiffLine>>>; 2],
    lines_task: Option<Task<()>>,
    /// The line diffs for `preview.result` are still being worked out.
    lines_pending: bool,
    saving: bool,
    save_error: Option<String>,
    /// The editing side's share of the width.
    split: f32,
    pub(super) lines_scroll: gpui_kit::UniformListScrollHandle,
    /// Saved (the dev remote reads it).
    pub saved: Option<Rule>,
    _subscriptions: Vec<Subscription>,
    _advanced_sub: Option<Subscription>,
}

fn side_index(side: Phase) -> usize {
    match side {
        Phase::Request => 0,
        Phase::Response => 1,
    }
}

impl RewriteEditor {
    pub fn new(loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(loaded.base.name.clone()));
        subs.push(cx.subscribe_in(&name, window, |this, _, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                this.schedule_preview(cx);
                cx.notify();
            }
        }));
        let src = &loaded.source;
        let kv = |id: &str,
                  rows: Vec<pm_view::kv::KvRow>,
                  original: Vec<pm_view::kv::KvRow>,
                  opts: KvOptions,
                  add: &str,
                  cx: &mut Context<Self>| {
            let (id, add) = (id.to_owned(), add.to_owned());
            cx.new(|cx| {
                KvEditor::new(id, rows, original, opts, cx)
                    .add_label(add)
                    .on_menu(|req, window, cx| menus::removed_row(&req.row).show(req.position, window, cx))
            })
        };
        let headers = KvOptions {
            fold: true,
            framing_locked: true,
            names_locked: true,
            ..Default::default()
        };
        let request_headers = kv(
            "rewrite-headers-request",
            loaded.initial.request.headers.clone(),
            src.request.headers.clone(),
            headers,
            "Header",
            cx,
        );
        let query = kv(
            "rewrite-query",
            loaded.initial.request.query.clone(),
            src.request.query.clone(),
            KvOptions {
                repeated_read_only: true,
                names_locked: true,
                ..Default::default()
            },
            "Parameter",
            cx,
        );
        let response_headers = kv(
            "rewrite-headers-response",
            loaded
                .initial
                .response
                .as_ref()
                .map(|r| r.headers.clone())
                .unwrap_or_default(),
            src.headers(Phase::Response).to_vec(),
            headers,
            "Header",
            cx,
        );
        for editor in [&request_headers, &query, &response_headers] {
            subs.push(cx.subscribe_in(editor, window, |this, _, _: &KvChanged, _, cx| this.changed(cx)));
        }
        let status_text = loaded
            .initial
            .response
            .as_ref()
            .map(|r| r.status.to_string())
            .unwrap_or_default();
        let status = cx.new(|cx| InputState::new(window, cx).default_value(status_text));
        subs.push(cx.subscribe_in(&status, window, |this, _, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                this.changed(cx);
            }
        }));
        let request_body = SideBody::new(
            Phase::Request,
            &src.request.body,
            &loaded.initial.request.body,
            src.content_type(Phase::Request),
            &mut subs,
            window,
            cx,
        );
        let response_body = match (&src.response, &loaded.initial.response) {
            (Some(s), Some(e)) => SideBody::new(
                Phase::Response,
                &s.body,
                &e.body,
                s.content_type.as_deref(),
                &mut subs,
                window,
                cx,
            ),
            _ => SideBody::None { note: None },
        };
        let side = match &src.response {
            Some(r) if !matches!(r.body, pm_view::rewrite::session::BodySource::None { .. }) => Phase::Response,
            _ => Phase::Request,
        };
        let mut editor = RewriteEditor {
            choice: loaded.choice.clone(),
            loaded,
            name,
            advanced: None,
            side,
            tab_request: Tab::Body,
            tab_response: Tab::Body,
            panel: Panel::Preview,
            request_headers,
            query,
            status,
            response_headers,
            request_body,
            response_body,
            built: Built::default(),
            preview: PreviewState {
                busy: true,
                ..Default::default()
            },
            previewed: None,
            preview_task: None,
            lines: [None, None],
            lines_task: None,
            lines_pending: false,
            saving: false,
            save_error: None,
            split: SPLIT,
            lines_scroll: gpui_kit::UniformListScrollHandle::new(),
            saved: None,
            _subscriptions: subs,
            _advanced_sub: None,
        };
        if editor.choice.mode.is_none() {
            editor.show_advanced(window, cx);
        }
        editor.changed(cx);
        editor
    }

    // ---- State ----

    pub fn loaded(&self) -> &Loaded {
        &self.loaded
    }

    pub fn is_saved_rule(&self) -> bool {
        !self.loaded.base.id.is_empty()
    }

    pub fn side(&self) -> Phase {
        self.side
    }

    pub fn tab(&self, side: Phase) -> Tab {
        match side {
            Phase::Request => self.tab_request,
            Phase::Response => self.tab_response,
        }
    }

    pub fn panel(&self) -> Panel {
        self.panel
    }

    pub fn choice(&self) -> &MatchChoice {
        &self.choice
    }

    pub fn advanced(&self) -> Option<&Entity<RuleForm>> {
        self.advanced.as_ref()
    }

    pub fn built(&self) -> &Built {
        &self.built
    }

    pub fn preview(&self) -> &PreviewState {
        &self.preview
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    pub fn body(&self, side: Phase) -> &SideBody {
        match side {
            Phase::Request => &self.request_body,
            Phase::Response => &self.response_body,
        }
    }

    fn body_mut(&mut self, side: Phase) -> &mut SideBody {
        match side {
            Phase::Request => &mut self.request_body,
            Phase::Response => &mut self.response_body,
        }
    }

    pub fn headers(&self, side: Phase) -> &Entity<KvEditor> {
        match side {
            Phase::Request => &self.request_headers,
            Phase::Response => &self.response_headers,
        }
    }

    pub fn query(&self) -> &Entity<KvEditor> {
        &self.query
    }

    /// The dialog's own changes (the kept actions come after them).
    pub fn changes(&self) -> &[Action] {
        let n = self.built.actions.len() - self.loaded.kept.len();
        &self.built.actions[..n]
    }

    /// The status as typed, if it is one (100–999).
    fn status_value(&self, cx: &App) -> Option<u16> {
        self.status
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|s| (100..=999).contains(s))
    }

    /// What the user made of the flow.
    pub fn edits(&self, cx: &App) -> Edits {
        let src = &self.loaded.source;
        Edits {
            request: RequestEdits {
                headers: self.request_headers.read(cx).rows().to_vec(),
                query: self.query.read(cx).rows().to_vec(),
                body: self.request_body.edit(cx),
            },
            response: src.response.as_ref().map(|r| ResponseEdits {
                status: self.status_value(cx).unwrap_or(r.status),
                headers: self.response_headers.read(cx).rows().to_vec(),
                body: self.response_body.edit(cx),
            }),
        }
    }

    /// The rule a save makes.
    pub fn rule(&self, cx: &App) -> Rule {
        Rule {
            name: self.name.read(cx).value().to_string(),
            matcher: self.choice.matcher.clone(),
            actions: self.built.actions.clone(),
            ..self.loaded.base.clone()
        }
    }

    pub fn can_save(&self, cx: &App) -> bool {
        !self.saving && !self.built.actions.is_empty() && !self.name.read(cx).value().trim().is_empty()
    }

    // ---- Changes ----

    /// Something was edited: rebuild the actions, badge the trees, and run
    /// the preview again shortly.
    pub fn changed(&mut self, cx: &mut Context<Self>) {
        let edits = self.edits(cx);
        let l = &self.loaded;
        self.built = build_actions(&l.source, &edits, &l.pins, &l.kept);
        self.request_body.set_replaced(&self.built.replaced_request, cx);
        self.response_body.set_replaced(&self.built.replaced_response, cx);
        self.save_error = None;
        self.schedule_preview(cx);
        cx.notify();
    }

    /// A find/replace row of `side` was typed in: a filled last row gets a
    /// blank one after it.
    pub(super) fn pairs_changed(&mut self, side: Phase, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let grow = match self.body(side) {
            SideBody::Text { pairs, .. } => {
                row + 1 == pairs.len()
                    && pairs
                        .last()
                        .is_some_and(|p| !p.find.read(cx).value().is_empty() || !p.replace.read(cx).value().is_empty())
            }
            _ => false,
        };
        if grow {
            let mut subs = Vec::new();
            let added = super::body::blank_pair_row(side, row + 1, &mut subs, window, cx);
            if let SideBody::Text { pairs, .. } = self.body_mut(side) {
                pairs.push(added);
            }
            self._subscriptions.extend(subs);
        }
        self.changed(cx);
    }

    /// Fills find/replace pair `row` of `side` (as typing would; the dev
    /// remote's `rewriteEdit.find`).
    pub fn set_pair(
        &mut self,
        side: Phase,
        row: usize,
        find: &str,
        replace: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((f, r)) = (match self.body(side) {
            SideBody::Text { pairs, .. } => pairs.get(row).map(|p| (p.find.clone(), p.replace.clone())),
            _ => None,
        }) else {
            return false;
        };
        f.update(cx, |s, cx| s.set_value(find.to_owned(), window, cx));
        r.update(cx, |s, cx| s.set_value(replace.to_owned(), window, cx));
        self.pairs_changed(side, row, window, cx);
        true
    }

    fn schedule_preview(&mut self, cx: &mut Context<Self>) {
        let rule = self.rule(cx);
        let same = self
            .previewed
            .as_ref()
            .is_some_and(|r| r.matcher == rule.matcher && r.actions == rule.actions);
        if same {
            return;
        }
        self.previewed = Some(rule.clone());
        let (Some(engine), Some(runtime)) = (super::engine(cx), crate::bridge::Bridge::try_runtime(cx)) else {
            return;
        };
        let (store, flow) = (self.loaded.source.store, self.loaded.source.flow);
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.preview.busy = true;
                cx.notify();
            });
            let task = runtime.spawn(async move { engine.test_rule_in(store, &rule, flow, Some(PREVIEW_LIMIT)).await });
            let answer = match task.await {
                Ok(answer) => answer.map_err(|e| e.to_string()),
                Err(err) => Err(err.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.set_preview(
                    match answer {
                        Ok(result) => PreviewState {
                            result: Some(result),
                            busy: false,
                            error: None,
                        },
                        Err(error) => PreviewState {
                            result: None,
                            busy: false,
                            error: Some(error),
                        },
                    },
                    cx,
                )
            });
        }));
    }

    /// Shows a dry run's answer (and works out its body diffs).
    pub fn set_preview(&mut self, state: PreviewState, cx: &mut Context<Self>) {
        self.preview = state;
        self.lines = [None, None];
        self.lines_task = None;
        self.lines_pending = self.preview.result.is_some();
        if let Some(result) = &self.preview.result {
            let pairs: Vec<(String, Option<String>)> = [Phase::Request, Phase::Response]
                .into_iter()
                .map(|side| {
                    let before = self
                        .loaded
                        .source
                        .body(side)
                        .map(|b| b.text().to_owned())
                        .unwrap_or_default();
                    (before, view::after(result, side).2.map(str::to_owned))
                })
                .collect();
            let task = cx.background_spawn(async move {
                pairs
                    .into_iter()
                    .map(|(before, after)| after.map(|after| Arc::new(view::body_diff(&before, &after))))
                    .collect::<Vec<_>>()
            });
            self.lines_task = Some(cx.spawn(async move |this, cx| {
                let lines = task.await;
                let _ = this.update(cx, |this, cx| {
                    let mut it = lines.into_iter();
                    this.lines = [it.next().flatten(), it.next().flatten()];
                    this.lines_pending = false;
                    this.scroll_to_first_change();
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Whether the preview's line diffs are worked out.
    pub fn lines_ready(&self) -> bool {
        !self.lines_pending
    }

    /// The preview's body lines for the side shown, once worked out.
    pub fn lines(&self) -> Option<&Arc<Vec<DiffLine>>> {
        self.lines[side_index(self.side)].as_ref()
    }

    fn scroll_to_first_change(&self) {
        if let Some(first) = self
            .lines()
            .and_then(|l| l.iter().position(|l| l.kind != pm_view::lines::LineKind::Same))
        {
            self.lines_scroll
                .scroll_to_item(first.saturating_sub(3), gpui_kit::ScrollStrategy::Top);
        }
    }

    pub fn set_side(&mut self, side: Phase, cx: &mut Context<Self>) {
        if side == Phase::Response && self.loaded.source.response.is_none() {
            return;
        }
        self.side = side;
        self.scroll_to_first_change();
        cx.notify();
    }

    pub fn set_tab(&mut self, side: Phase, tab: Tab, cx: &mut Context<Self>) {
        if !view::tabs(side).contains(&tab) {
            return;
        }
        match side {
            Phase::Request => self.tab_request = tab,
            Phase::Response => self.tab_response = tab,
        }
        cx.notify();
    }

    pub fn set_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.panel = panel;
        cx.notify();
    }

    pub fn set_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |s, cx| s.set_value(name.to_owned(), window, cx));
        cx.notify();
    }

    pub fn set_status(&mut self, status: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.status
            .update(cx, |s, cx| s.set_value(status.to_string(), window, cx));
        self.changed(cx);
    }

    pub fn set_whole(&mut self, side: Phase, on: bool, cx: &mut Context<Self>) {
        if self.body_mut(side).set_whole(on) {
            self.changed(cx);
        }
    }

    pub fn set_text_mode(&mut self, side: Phase, mode: TextMode, cx: &mut Context<Self>) {
        if let SideBody::Text { mode: m, .. } = self.body_mut(side) {
            *m = mode;
            self.changed(cx);
        }
    }

    /// A tree edit by JSON pointer (the dev remote's `rewriteEdit.json`).
    pub fn edit_tree(&mut self, side: Phase, op: &PointerEdit, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(tree) = self.body(side).tree().cloned() else {
            return false;
        };
        tree.update(cx, |t, cx| {
            let next = edit_by_pointer(t.root(), op);
            t.update_model(|m| m.edit_root(next), window, cx)
        });
        true
    }

    /// Picks a chip (`None`: Advanced…).
    pub fn pick(&mut self, mode: Option<MatchMode>, window: &mut Window, cx: &mut Context<Self>) {
        self.choice = self.choice.pick(&self.loaded.source.target, mode);
        if mode.is_none() {
            self.show_advanced(window, cx);
        } else {
            self.advanced = None;
            self._advanced_sub = None;
        }
        self.schedule_preview(cx);
        cx.notify();
    }

    pub fn toggle_any_method(&mut self, cx: &mut Context<Self>) {
        self.choice = self.choice.toggle_any_method(&self.loaded.source.target);
        self.schedule_preview(cx);
        cx.notify();
    }

    fn show_advanced(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.advanced.is_some() {
            return;
        }
        let rule = Rule {
            matcher: self.choice.matcher.clone(),
            actions: vec![],
            ..self.loaded.base.clone()
        };
        let engine = super::engine(cx);
        let form = cx.new(|cx| RuleForm::new(rule, vec![], engine, cx).matcher_only());
        self._advanced_sub = Some(cx.observe(&form, |this, form, cx| {
            let matcher = form.read(cx).rule().matcher.clone();
            if this.choice.mode.is_none() && matcher != this.choice.matcher {
                this.choice.matcher = matcher;
                this.schedule_preview(cx);
                cx.notify();
            }
        }));
        self.advanced = Some(form);
    }

    /// Save rule / Create rule: the rule is saved and the window closes
    /// (an open Rules window shows it); an error stays in the footer.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if !self.can_save(cx) {
            return;
        }
        self.saving = true;
        self.save_error = None;
        let rule = self.rule(cx);
        let (done, failed) = (cx.weak_entity(), cx.weak_entity());
        crate::bridge::mutations::save_rule(
            rule,
            move |saved, cx| {
                let n = saved.actions.len();
                clipboard::success(
                    &format!("Saved “{}”", saved.name),
                    Some(format!("{n} action{}", if n == 1 { "" } else { "s" })),
                    cx,
                );
                if crate::features::rules::RulesWindow::global(cx).is_some() {
                    crate::features::rules::open(crate::features::rules::Target::Rule(saved.id.clone()), cx);
                }
                let _ = done.update(cx, |this, cx| {
                    this.saving = false;
                    this.saved = Some(saved);
                    cx.notify();
                });
                cx.defer(close);
            },
            move |err, cx| {
                let _ = failed.update(cx, |this, cx| {
                    this.saving = false;
                    this.save_error = Some(err);
                    cx.notify();
                });
            },
            cx,
        );
        cx.notify();
    }

    // ---- Rendering ----

    fn header(&self, t: &Tokens) -> AnyElement {
        let src = &self.loaded.source;
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.border.hsla())
            .child(method_pill(&src.target.method, t))
            .child(
                div()
                    .id("rewrite-url")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(preview::MONO)
                    .text_size(px(12.))
                    .text_color(t.muted_foreground.hsla())
                    .tooltip({
                        let url = SharedString::from(src.url.clone());
                        move |window, cx| gpui_kit::component::tooltip::Tooltip::new(url.clone()).build(window, cx)
                    })
                    .child(src.url.clone()),
            )
            .child(
                div()
                    .w(px(384.))
                    .flex()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(gpui_kit::Styled::h(
                        gpui_kit::component::input::Input::new(&self.name)
                            .id("rewrite-name")
                            .small()
                            .aria_label("Rule name"),
                        px(28.),
                    )),
            )
            .into_any_element()
    }

    fn chips(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.choice.mode;
        let any = self.choice.any_method;
        let chips = div()
            .id("rewrite-chips")
            .role(Role::Group)
            .aria_label("Applies to")
            .flex()
            .items_center()
            .gap(px(2.))
            .children(CHIPS.iter().map(|chip| {
                let on = chip.mode == mode;
                let m = chip.mode;
                segment(Button::new(SharedString::from(format!("match-{}", chip.id))), on)
                    .label(chip.label)
                    .tooltip(chip.title)
                    .accessibility_label(SharedString::from(format!("Applies to: {}", chip.label)))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(m, window, cx)))
            }));
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(12.))
            .child(
                div()
                    .mr(px(4.))
                    .text_color(t.muted_foreground.hsla())
                    .child("Applies to"),
            )
            .child(chips)
            .child(
                segment(Button::new("match-any-method"), any)
                    .label("Any method")
                    .disabled(mode.is_none())
                    .accessibility_label(SharedString::from(format!(
                        "Any method {}",
                        if any { "on" } else { "off" }
                    )))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_any_method(cx))),
            )
            .child(
                div()
                    .id("matcher-summary")
                    .ml_auto()
                    .min_w_0()
                    .truncate()
                    .font_family(preview::MONO)
                    .text_size(px(11.))
                    .text_color(t.muted_foreground.hsla())
                    .child(pm_view::rules::matcher_summary(&self.choice.matcher)),
            )
            .into_any_element();
        if let Some(form) = &self.advanced {
            row = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(row)
                .child(
                    div()
                        .id("rewrite-advanced")
                        .role(Role::Group)
                        .aria_label("Matcher")
                        .h(px(224.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.border.hsla())
                        .overflow_hidden()
                        .child(form.clone()),
                )
                .into_any_element();
        }
        div()
            .id("rewrite-matcher")
            .flex_none()
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.border.hsla())
            .child(row)
            .into_any_element()
    }

    fn left(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let changes = self.changes().to_vec();
        let side = self.side;
        let tab = self.tab(side);
        let mut sides = vec![(Phase::Request, "request")];
        if self.loaded.source.response.is_some() {
            sides.push((Phase::Response, "response"));
        }
        let side_switch = div()
            .id("rewrite-sides")
            .role(Role::Group)
            .aria_label("Side")
            .flex()
            .gap(px(2.))
            .children(sides.into_iter().map(|(s, id)| {
                let label = view::side_label(s, &changes);
                segment(Button::new(SharedString::from(format!("rewrite-side-{id}"))), s == side)
                    .label(label.clone())
                    .accessibility_label(SharedString::from(label))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_side(s, cx)))
            }));
        let tabs = div()
            .id("rewrite-tabs")
            .role(Role::TabList)
            .aria_label("Tabs")
            .flex()
            .gap(px(2.))
            .children(view::tabs(side).iter().map(|&tb| {
                segment(
                    Button::new(SharedString::from(format!("rewrite-tab-{}", tb.id()))),
                    tb == tab,
                )
                .label(tb.label())
                .accessibility_label(SharedString::from(format!("{} tab", tb.label())))
                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(side, tb, cx)))
            }));
        let pane = self.pane(side, tab, t, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .border_b_1()
                    .border_color(t.border.hsla())
                    .child(side_switch)
                    .child(div().w(px(1.)).h(px(16.)).bg(t.border.hsla()))
                    .child(tabs),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "rewrite-pane-{}-{}",
                        pm_view::rules::phase_id(side),
                        tab.id()
                    )))
                    .flex_1()
                    .min_h_0()
                    .child(pane),
            )
            .into_any_element()
    }

    fn pane(&self, side: Phase, tab: Tab, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let scroll = |id: &'static str, child: AnyElement| {
            div()
                .id(id)
                .size_full()
                .overflow_y_scroll()
                .p(px(8.))
                .child(child)
                .into_any_element()
        };
        match tab {
            Tab::Headers => scroll("rewrite-headers-scroll", self.headers(side).clone().into_any_element()),
            Tab::Query => scroll("rewrite-query-scroll", self.query.clone().into_any_element()),
            Tab::Status => {
                let was = self.loaded.source.response.as_ref().map(|r| r.status);
                let now = self.status_value(cx);
                let invalid = now.is_none();
                div()
                    .id("rewrite-status-pane")
                    .p(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .child(div().text_color(t.muted_foreground.hsla()).child("Status"))
                    .child(
                        div()
                            .w(px(80.))
                            .flex()
                            .child(line_input(&self.status, "rewrite-status", "Status", cx)),
                    )
                    .when(invalid, |d| {
                        d.child(
                            div()
                                .id("rewrite-status-error")
                                .role(Role::Alert)
                                .text_color(t.s_failed.hsla())
                                .child("A status is 100–999"),
                        )
                    })
                    .when(!invalid && now != was, |d| {
                        d.child(
                            div()
                                .text_color(t.muted_foreground.hsla())
                                .child(format!("was {}", was.unwrap_or_default())),
                        )
                    })
                    .into_any_element()
            }
            Tab::Body => self.body_pane(side, t, cx),
        }
    }

    fn body_pane(&self, side: Phase, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let body = self.body(side);
        let many = self.built.actions.len() > pm_view::rewrite::session::MANY_ACTIONS;
        let bar = |children: Vec<AnyElement>| {
            div()
                .flex_none()
                .h(px(30.))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .border_b_1()
                .border_color(t.border.hsla())
                .text_size(px(12.))
                .children(children)
                .into_any_element()
        };
        let note = |text: String, warn: bool| {
            div()
                .flex_none()
                .px(px(8.))
                .py(px(4.))
                .border_b_1()
                .border_color(t.border.hsla())
                .text_size(px(12.))
                .when(warn, |d| d.bg(t.s_4xx_bg.hsla()))
                .when(!warn, |d| d.text_color(t.muted_foreground.hsla()))
                .child(text)
                .into_any_element()
        };
        let whole_toggle = |on: bool, cx: &mut Context<Self>| {
            gpui_kit::component::switch::Switch::new(SharedString::from(format!(
                "rewrite-whole-{}",
                pm_view::rules::phase_id(side)
            )))
            .checked(on)
            .small()
            .label("Replace whole body")
            .tooltip(view::WHOLE_TIP)
            .on_click(cx.listener(move |this, on: &bool, _, cx| this.set_whole(side, *on, cx)))
            .into_any_element()
        };
        let col = div().size_full().flex().flex_col();
        match body {
            SideBody::None { note: n } => div()
                .id("rewrite-no-body")
                .role(Role::Status)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(t.muted_foreground.hsla())
                .child(n.clone().unwrap_or_else(|| "No body.".into()))
                .into_any_element(),
            SideBody::Tree {
                editor, whole, graphql, ..
            } => {
                let mut c = col;
                let mut tools: Vec<AnyElement> = Vec::new();
                if let Some(via) = graphql {
                    tools.push(
                        div()
                            .id("rewrite-graphql")
                            .text_color(t.muted_foreground.hsla())
                            .child(match via {
                                pm_view::rewrite::session::Via::Query => {
                                    "GraphQL variables (the variables query parameter)"
                                }
                                pm_view::rewrite::session::Via::Body => "GraphQL variables",
                            })
                            .into_any_element(),
                    );
                }
                if body.whole().is_some() {
                    tools.push(div().ml_auto().child(whole_toggle(*whole, cx)).into_any_element());
                }
                if !tools.is_empty() {
                    c = c.child(bar(tools));
                }
                if many && !whole {
                    c = c.child(note(view::many_hint(pm_view::rewrite::session::MANY_ACTIONS), true));
                }
                c.child(div().flex_1().min_h_0().child(editor.clone()))
                    .into_any_element()
            }
            SideBody::Form { rows, whole } => col
                .child(bar(vec![
                    div()
                        .text_color(t.muted_foreground.hsla())
                        .child("Form fields")
                        .into_any_element(),
                    div().ml_auto().child(whole_toggle(*whole, cx)).into_any_element(),
                ]))
                .child(
                    div()
                        .id("rewrite-form-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(8.))
                        .child(rows.clone()),
                )
                .into_any_element(),
            SideBody::Text {
                note: n,
                mode,
                replace,
                pairs,
            } => {
                let mode = *mode;
                let modes = div()
                    .id("rewrite-text-modes")
                    .role(Role::Group)
                    .aria_label("Text body")
                    .flex()
                    .gap(px(2.))
                    .children(
                        [
                            (TextMode::Find, "find", "Find & replace"),
                            (TextMode::Replace, "replace", "Replace whole body"),
                        ]
                        .map(|(m, id, label)| {
                            segment(Button::new(SharedString::from(format!("rewrite-text-{id}"))), m == mode)
                                .label(label)
                                .accessibility_label(label)
                                .on_click(cx.listener(move |this, _, _, cx| this.set_text_mode(side, m, cx)))
                        }),
                    );
                let mut c = col;
                if let Some(n) = n {
                    c = c.child(note(n.clone(), false));
                }
                c = c.child(bar(vec![modes.into_any_element()]));
                match mode {
                    TextMode::Replace => c
                        .child(div().flex_1().min_h_0().p(px(6.)).child(replace.clone()))
                        .into_any_element(),
                    TextMode::Find => {
                        let mono = preview::MONO;
                        c.child(
                            div()
                                .id("rewrite-find-replace")
                                .role(Role::Group)
                                .aria_label("Find and replace")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p(px(8.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .text_size(px(12.))
                                .child(div().text_color(t.muted_foreground.hsla()).child(view::FIND_HINT))
                                .children(pairs.iter().enumerate().map(|(i, p)| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .font_family(mono)
                                        .child(line_input(&p.find, &format!("rewrite-find-{i}"), "Find", cx))
                                        .child(div().text_color(t.muted_foreground.hsla()).child("→"))
                                        .child(line_input(
                                            &p.replace,
                                            &format!("rewrite-replace-{i}"),
                                            "Replace with",
                                            cx,
                                        ))
                                })),
                        )
                        .into_any_element()
                    }
                }
            }
        }
    }

    fn right(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let panel = self.panel;
        let actions_label = format!("Actions{}", view::count(self.built.actions.len()));
        let switch = div()
            .id("rewrite-panels")
            .role(Role::Group)
            .aria_label("Panel")
            .flex()
            .gap(px(2.))
            .child(
                segment(Button::new("rewrite-panel-preview"), panel == Panel::Preview)
                    .label("Preview")
                    .accessibility_label("Preview")
                    .on_click(cx.listener(|this, _, _, cx| this.set_panel(Panel::Preview, cx))),
            )
            .child(
                segment(Button::new("rewrite-panel-actions"), panel == Panel::Actions)
                    .label(actions_label.clone())
                    .accessibility_label(SharedString::from(actions_label))
                    .on_click(cx.listener(|this, _, _, cx| this.set_panel(Panel::Actions, cx))),
            );
        let content = match panel {
            Panel::Preview => preview::preview_panel(self, t, cx),
            Panel::Actions => preview::actions_panel(self.changes(), &self.loaded.kept, &self.built.problems, t),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .border_b_1()
                    .border_color(t.border.hsla())
                    .child(switch),
            )
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn footer(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let text = view::footer(self.changes().len(), self.loaded.kept.len(), &self.built.problems);
        let saved = self.is_saved_rule();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .border_t_1()
            .border_color(t.border.hsla())
            .map(|d| match &self.save_error {
                Some(err) => d.child(error_line("rewrite-error", Some(err), t)),
                None => d.child(
                    div()
                        .id("rewrite-footer")
                        .role(Role::Status)
                        .aria_label(SharedString::from(text.clone()))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.muted_foreground.hsla())
                        .child(text),
                ),
            })
            .child(
                Button::new("rewrite-cancel")
                    .ghost()
                    .small()
                    .label("Cancel")
                    .on_click(|_, _, cx| cx.defer(close)),
            )
            .child(
                Button::new("rewrite-save")
                    .primary()
                    .small()
                    .icon(gpui_kit::assets::IconName::Save)
                    .label(view::save_label(saved))
                    .disabled(!self.can_save(cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
            )
            .into_any_element()
    }

    fn handle(&self, t: &Tokens) -> AnyElement {
        div()
            .id("rewrite-split")
            .role(Role::Splitter)
            .aria_label("Resize the editor and the preview")
            .aria_orientation(gpui_kit::Orientation::Vertical)
            .aria_numeric_value((self.split * 100.) as f64)
            .flex_none()
            .w(px(HANDLE))
            .h_full()
            .cursor_col_resize()
            .border_l_1()
            .border_color(t.border.hsla())
            .hover(|s| s.bg(t.primary.hsla().opacity(0.3)))
            .on_drag(SplitDrag, |_, _, _, cx| cx.new(|_| NoGhost))
            .into_any_element()
    }
}

/// A segmented control's button: the chosen one stands out.
pub(super) fn segment(button: Button, on: bool) -> Button {
    let button = button.xsmall().selected(on);
    if on { button.primary() } else { button.ghost() }
}

impl Render for RewriteEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let split = self.split;
        div()
            .id("rewrite-editor")
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &SaveRewrite, _, cx| this.save(cx)))
            .child(self.header(&t))
            .child(self.chips(&t, cx))
            .when_some(self.loaded.note.clone(), |d, n| {
                d.child(
                    div()
                        .id("rewrite-note")
                        .role(Role::Status)
                        .flex_none()
                        .px(px(12.))
                        .py(px(4.))
                        .border_b_1()
                        .border_color(t.border.hsla())
                        .bg(t.s_4xx_bg.hsla())
                        .text_size(px(12.))
                        .child(n),
                )
            })
            .child(
                div()
                    .id("rewrite-split-area")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .on_drag_move(cx.listener(|this, e: &DragMoveEvent<SplitDrag>, _, cx| {
                        let left = f32::from(e.bounds.origin.x);
                        let width = f32::from(e.bounds.size.width).max(1.);
                        let x = (f32::from(e.event.position.x) - left).clamp(360., (width - 280.).max(360.));
                        this.split = x / width;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .h_full()
                            .flex_none()
                            .w(gpui_kit::relative(split))
                            .min_w(px(360.))
                            .child(self.left(&t, cx)),
                    )
                    .child(self.handle(&t))
                    .child(div().h_full().flex_1().min_w(px(280.)).child(self.right(&t, cx))),
            )
            .child(self.footer(&t, cx))
    }
}

/// The recorded headers on a side, as headers.
pub fn before_headers(editor: &RewriteEditor, side: Phase) -> Vec<Header> {
    pm_view::kv::to_headers(editor.loaded.source.headers(side))
}
