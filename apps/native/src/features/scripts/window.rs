//! The Scripts window (`ScriptsWindow.tsx`): a separate native window with
//! the scripts grouped by kind (View, Rewrite, Mock), each with its on/off
//! checkbox, name and origin badge, beside the selected script's form, or
//! the templates when nothing is selected. "New script" lists the
//! templates; Import… reads a `.js` file; Remove agent scripts shows while
//! an agent made some.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, Global,
    MouseButton, MouseDownEvent, Render, Role, SharedString, Subscription, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowOptions, div, px, size,
};
use pm_core::Engine;
use pm_model::Script;
use pm_theme::Tokens;
use pm_theme::kit::TokensExt as _;
use pm_view::scripts;

use super::form::{FormEvent, ScriptForm};
use super::{ImportScript, NewScriptFromTemplate, RemoveAgentScripts, SetScriptEnabled, menus};
use crate::bridge;
use crate::bridge::stream::Latest;
use crate::features::context_menu::Menu;
use crate::features::rules::form::control;
use crate::features::rules::window::origin_badge;

pub const DEFAULT_SIZE: (f32, f32) = (1180., 800.);
pub const MIN_SIZE: (f32, f32) = (820., 540.);
pub const LIST_WIDTH: f32 = 288.;

/// What to show when the window opens or comes forward.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Whatever it showed.
    Keep,
    /// A saved script, by id.
    Script(String),
    /// An unsaved script (a template, the flow menu's Script ›).
    Draft(Box<Script>),
}

struct Open {
    window: AnyWindowHandle,
    view: WeakEntity<ScriptsWindow>,
}

impl Global for Open {}

pub struct ScriptsWindow {
    scripts: Entity<Latest<Vec<Script>>>,
    selected: Option<String>,
    draft: bool,
    /// A script asked for before the list had it (just saved or imported).
    pending: Option<String>,
    form: Option<Entity<ScriptForm>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _form_events: Option<Subscription>,
}

/// Opens the Scripts window, or brings it forward, on `target`.
pub fn open_or_focus(target: Target, cx: &mut App) {
    if let Some((window, view)) = ScriptsWindow::global(cx) {
        let _ = window.update(cx, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| w.go(target, window, cx));
        });
        return;
    }
    let scripts = bridge::scripts(cx);
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Scripts".into()),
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
        let view = cx.new(|cx| {
            let mut w = ScriptsWindow::new(scripts, window, cx);
            w.go(target, window, cx);
            w
        });
        ScriptsWindow::register(window.window_handle(), &view, cx);
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
    });
    match opened {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
        Err(err) => eprintln!("can't open the Scripts window: {err}"),
    }
}

impl ScriptsWindow {
    pub fn new(scripts: Entity<Latest<Vec<Script>>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions =
            vec![cx.observe_in(&scripts, window, |this, _, window, cx| this.scripts_changed(window, cx))];
        ScriptsWindow {
            scripts,
            selected: None,
            draft: false,
            pending: None,
            form: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
            _form_events: None,
        }
    }

    /// Makes `view` the Scripts window the actions and the dev remote act
    /// on (tests open theirs directly).
    pub fn register(window: AnyWindowHandle, view: &Entity<ScriptsWindow>, cx: &mut App) {
        cx.set_global(Open {
            window,
            view: view.downgrade(),
        });
    }

    pub fn global(cx: &App) -> Option<(AnyWindowHandle, Entity<ScriptsWindow>)> {
        let open = cx.try_global::<Open>()?;
        Some((open.window, open.view.upgrade()?))
    }

    /// Runs `f` on the open window's view, in its window (deferred: an
    /// app-level action handler runs while its window is dispatching).
    pub fn update_global(
        cx: &mut App,
        f: impl FnOnce(&mut ScriptsWindow, &mut Window, &mut Context<ScriptsWindow>) + 'static,
    ) {
        cx.defer(move |cx| {
            let Some((window, view)) = ScriptsWindow::global(cx) else {
                return;
            };
            let _ = window.update(cx, |_, window, cx| view.update(cx, |w, cx| f(w, window, cx)));
        });
    }

    /// Runs `f` on the open form, in its window (deferred, as above).
    pub fn update_form(cx: &mut App, f: impl FnOnce(&mut ScriptForm, &mut Window, &mut Context<ScriptForm>) + 'static) {
        cx.defer(move |cx| {
            let Some((window, view)) = ScriptsWindow::global(cx) else {
                return;
            };
            let Some(form) = view.read(cx).form.clone() else { return };
            let _ = window.update(cx, |_, window, cx| form.update(cx, |f2, cx| f(f2, window, cx)));
        });
    }

    pub fn form(&self) -> Option<&Entity<ScriptForm>> {
        self.form.as_ref()
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn is_draft(&self) -> bool {
        self.draft
    }

    pub fn list(&self, cx: &App) -> Vec<Script> {
        self.scripts.read(cx).value.clone().unwrap_or_default()
    }

    pub fn go(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Keep => {}
            Target::Script(id) => self.select(Some(id), window, cx),
            Target::Draft(script) => {
                self.selected = None;
                self.pending = None;
                self.draft = true;
                self.set_form(Some(*script), window, cx);
            }
        }
        cx.notify();
    }

    /// Shows a saved script (or nothing).
    pub fn select(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = false;
        let script = id
            .as_ref()
            .and_then(|id| self.list(cx).into_iter().find(|s| &s.id == id));
        self.pending = match (&id, &script) {
            (Some(id), None) => Some(id.clone()),
            _ => None,
        };
        if self.selected == id
            && script.is_some()
            && self
                .form
                .as_ref()
                .is_some_and(|f| f.read(cx).initial().id == *id.as_ref().unwrap())
        {
            cx.notify();
            return;
        }
        self.selected = id;
        self.set_form(script, window, cx);
        cx.notify();
    }

    fn set_form(&mut self, script: Option<Script>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(script) = script else {
            self.form = None;
            self._form_events = None;
            return;
        };
        let form = cx.new(|cx| ScriptForm::new(script, window, cx));
        self._form_events = Some(
            cx.subscribe_in(&form, window, |this, _, e: &FormEvent, window, cx| match e {
                FormEvent::Saved(script) => {
                    this.draft = false;
                    this.pending = None;
                    this.selected = Some(script.id.clone());
                    let _ = window;
                    cx.notify();
                }
            }),
        );
        self.form = Some(form);
    }

    /// The script `id` was deleted: the form closes if it showed it.
    pub fn forget(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id) {
            self.select(None, window, cx);
        }
    }

    fn scripts_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.list(cx);
        if let Some(id) = self.pending.clone()
            && list.iter().any(|s| s.id == id)
        {
            self.select(Some(id), window, cx);
            return;
        }
        if let Some(id) = &self.selected
            && !self.draft
        {
            match list.iter().find(|s| &s.id == id) {
                Some(saved) => {
                    if let Some(form) = &self.form {
                        let saved = saved.clone();
                        form.update(cx, |f, cx| f.saved_changed(saved, window, cx));
                    }
                }
                None => {
                    self.selected = None;
                    self.form = None;
                }
            }
        }
        cx.notify();
    }

    /// A row's menu by key: `script:<id>`, or `templates` (the dev remote,
    /// tests).
    pub fn menu_for(&self, key: &str, cx: &App) -> Option<Menu> {
        if key == "templates" {
            return Some(menus::templates());
        }
        let id = key.strip_prefix("script:")?;
        let script = self.list(cx).into_iter().find(|s| s.id == id)?;
        Some(menus::script_row(
            &script,
            crate::features::rules::form::selected_flow(cx).is_some(),
        ))
    }

    // ---- Rendering ----

    fn row(&self, script: &Script, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected.as_deref() == Some(script.id.as_str()) && !self.draft;
        let name = scripts::display_name(script).to_owned();
        let id = script.id.clone();
        let (open_id, menu_id) = (id.clone(), id.clone());
        let check_id: SharedString = id.clone().into();
        let checkbox = Checkbox::new(SharedString::from(format!("script-enabled-{id}")))
            .checked(script.enabled)
            .tooltip(if script.enabled {
                "Enabled: click to turn it off"
            } else {
                "Disabled: click to turn it on"
            })
            .accessibility_label(SharedString::from(format!("{name} enabled")))
            .on_click(move |on, window, cx| {
                window.dispatch_action(
                    Box::new(SetScriptEnabled {
                        id: check_id.clone(),
                        enabled: *on,
                    }),
                    cx,
                );
            });
        let fg = if selected {
            t.selection_fg
        } else if script.enabled {
            t.foreground
        } else {
            t.muted_foreground
        };
        let label: SharedString = format!(
            "{name}, {} script{}",
            scripts::kind_label(script.kind).to_lowercase(),
            if script.enabled { "" } else { " (off)" }
        )
        .into();
        div()
            .id(SharedString::from(format!("script-row-{id}")))
            .role(Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(selected)
            .h(px(26.))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(6.))
            .rounded(px(4.))
            .text_size(px(12.))
            .when(selected, |d| d.bg(t.selection_bg.hsla()))
            .when(!selected, |d| d.hover(|s| s.bg(t.accent.hsla())))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.select(Some(open_id.clone()), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    if let Some(menu) = this.menu_for(&format!("script:{menu_id}"), cx) {
                        menu.show(e.position, window, cx);
                    }
                }),
            )
            .child(checkbox)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg.hsla())
                    .child(name),
            )
            .children(origin_badge(&script.origin, t))
            .test_support()
            .into_any_element()
    }

    fn list_pane(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let list = self.list(cx);
        let mut items: Vec<AnyElement> = Vec::new();
        if self.draft {
            items.push(
                div()
                    .id("script-draft-row")
                    .role(Role::ListBoxOption)
                    .aria_label("Unsaved script")
                    .aria_selected(true)
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .bg(t.selection_bg.hsla())
                    .text_color(t.selection_fg.hsla())
                    .text_size(px(12.))
                    .italic()
                    .child("Unsaved script")
                    .into_any_element(),
            );
        }
        if list.is_empty() && !self.draft {
            items.push(
                div()
                    .p(px(8.))
                    .text_size(px(12.))
                    .text_color(t.muted_foreground.hsla())
                    .child(scripts::NO_SCRIPTS)
                    .into_any_element(),
            );
        }
        for (kind, group) in scripts::grouped(&list) {
            items.push(
                div()
                    .id(SharedString::from(format!("script-group-{}", scripts::kind_id(kind))))
                    .role(Role::Heading)
                    .px(px(6.))
                    .pt(px(6.))
                    .pb(px(2.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted_foreground.hsla())
                    .child(scripts::kind_label(kind).to_uppercase())
                    .into_any_element(),
            );
            for script in group {
                items.push(self.row(script, t, cx));
            }
        }
        let agent = scripts::agent_scripts(&list);
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .p(px(8.))
            .border_b_1()
            .border_color(t.border.hsla())
            .child(new_script_button(t))
            .child(
                control(Button::new("import-script").ghost())
                    .accessibility_label("Import a .js file")
                    .tooltip("Import a .js file")
                    .child(icon_label(IconName::FileUp, "Import…", t))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ImportScript), cx)),
            )
            .when(agent > 0, |d| {
                d.child(
                    control(Button::new("remove-agent-scripts").ghost())
                        .accessibility_label("Remove agent scripts")
                        .tooltip("Delete every script an AI agent created that no rule runs")
                        .child(icon_label(IconName::Bot, "Remove agent scripts", t))
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(RemoveAgentScripts), cx)),
                )
            });
        div()
            .id("script-list-pane")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(LIST_WIDTH))
            .h_full()
            .bg(t.muted.hsla().opacity(0.2))
            .border_r_1()
            .border_color(t.border.hsla())
            .child(toolbar)
            .child(
                div()
                    .id("script-list")
                    .role(Role::ListBox)
                    .aria_label("Scripts")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .children(items),
            )
            .into_any_element()
    }

    /// Nothing selected: the templates, by kind, with their descriptions.
    fn empty(&self, t: &Tokens) -> AnyElement {
        let mut cards: Vec<AnyElement> = Vec::new();
        for kind in scripts::KIND_ORDER {
            cards.push(
                div()
                    .pt(px(8.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted_foreground.hsla())
                    .child(scripts::kind_label(kind).to_uppercase())
                    .into_any_element(),
            );
            for tpl in Engine::script_templates().iter().filter(|x| x.kind == kind) {
                let template: SharedString = tpl.id.into();
                cards.push(
                    div()
                        .id(SharedString::from(format!("template-{}", tpl.id)))
                        .role(Role::Button)
                        .aria_label(SharedString::from(format!(
                            "New script: {}. {}",
                            tpl.name, tpl.description
                        )))
                        .flex()
                        .flex_col()
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.accent.hsla()))
                        .text_size(px(12.))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(
                                Box::new(NewScriptFromTemplate {
                                    template: template.clone(),
                                }),
                                cx,
                            )
                        })
                        .child(div().font_weight(FontWeight::MEDIUM).child(tpl.name))
                        .child(div().text_color(t.muted_foreground.hsla()).child(tpl.description))
                        .test_support()
                        .into_any_element(),
                );
            }
        }
        div()
            .id("scripts-empty")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.muted_foreground.hsla())
                    .child(scripts::EMPTY),
            )
            .child(div().w(px(420.)).flex().flex_col().children(cards))
            .into_any_element()
    }
}

/// "New script": a native menu of the templates.
fn new_script_button(t: &Tokens) -> impl IntoElement {
    control(Button::new("new-script").outline())
        .accessibility_label("New script from a template")
        .child(icon_label(IconName::Plus, "New script", t))
        .on_click(|e: &ClickEvent, window, cx| menus::templates().show(e.position(), window, cx))
}

pub fn icon_label(icon: IconName, label: &'static str, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(pm_widgets::icon(icon, t.foreground.hsla(), 12.))
        .child(label)
        .into_any_element()
}

impl Focusable for ScriptsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ScriptsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let header = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(2.))
            .px(px(16.))
            .py(px(10.))
            .border_b_1()
            .border_color(t.border.hsla())
            .child(
                div()
                    .id("scripts-title")
                    .role(Role::Heading)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(pm_widgets::icon(IconName::FileCode, t.foreground.hsla(), 15.))
                    .child("Scripts"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.muted_foreground.hsla())
                    .child(scripts::WINDOW_DESCRIPTION),
            );
        let content: AnyElement = match &self.form {
            Some(form) => form.clone().into_any_element(),
            None => self.empty(&t),
        };
        div()
            .id("scripts-window")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.background.hsla())
            .text_color(t.foreground.hsla())
            .text_size(px(13.))
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.list_pane(&t, cx))
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            )
    }
}
