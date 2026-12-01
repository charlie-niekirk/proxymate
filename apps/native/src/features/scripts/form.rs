//! The script form (`ScriptForm`, `ScriptTestPanel.tsx`,
//! `ScriptConsole.tsx`): an edited copy of a script. The header has its
//! name, kind (a picker until it is saved), Enabled and origin; the code
//! editor completes the script API (`pm_view::scripts::complete`); under it
//! three tabs: "Where it runs" (a view script's bodies and flow matcher) or
//! "Used by rules", Test (the engine's dry run against the table's selected
//! flow) and Console; the footer has the save error, Copy type definitions,
//! Export…, Delete and Save. Saving evaluates the script, off the
//! foreground; its error shows in the footer.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, MouseButton, MouseDownEvent, Render, Role,
    SharedString, Subscription, Window, div, px,
};
use pm_model::{BodyPart, ConsoleEntry, ConsoleLevel, Rule, Script, ScriptKind, ScriptTestResult, ScriptTestSpec};
use pm_theme::Tokens;
use pm_theme::kit::TokensExt as _;
use pm_view::rules::{self, edit};
use pm_view::scripts;
use pm_widgets::code_editor::CodeEditor;
use pm_widgets::completions::Completer;

use super::menus;
use super::window::icon_label;
use super::{ClearScriptConsole, CopyScriptTypes, DeleteScript, ExportScript, RuleForScript, ShowConsoleFlow};
use crate::bridge::{self, keys, mutations};
use crate::features::body::script_view::ScriptViewBody;
use crate::features::chrome::OpenRule;
use crate::features::rules::form::{CONTROL_H, control, field_row, selected_flow};
use crate::features::rules::window::origin_badge;

pub enum FormEvent {
    Saved(Script),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// "Where it runs" (view scripts) or "Used by rules".
    Runs,
    Test,
    Console,
}

impl Tab {
    pub fn id(self) -> &'static str {
        match self {
            Tab::Runs => "runs",
            Tab::Test => "test",
            Tab::Console => "console",
        }
    }

    pub fn from_id(id: &str) -> Option<Tab> {
        [Tab::Runs, Tab::Test, Tab::Console].into_iter().find(|t| t.id() == id)
    }
}

/// The dry run: busy, its answer or why it couldn't run.
#[derive(Default, Clone)]
pub struct TestState {
    pub busy: bool,
    pub result: Option<ScriptTestResult>,
    pub error: Option<String>,
}

pub struct ScriptForm {
    initial: Script,
    script: Script,
    name: Entity<InputState>,
    editor: Entity<CodeEditor>,
    /// The kind the completer offers entry points for.
    kind: Rc<Cell<ScriptKind>>,
    tab: Tab,
    error: Option<String>,
    saving: bool,
    pub test: TestState,
    test_part: BodyPart,
    /// The test's views, as built-in viewers.
    test_views: Vec<Entity<ScriptViewBody>>,
    console_only: bool,
    /// A view script's matcher as a scratch rule (`rules::edit`'s keys).
    matcher: Rule,
    fields: HashMap<String, (Entity<InputState>, Subscription)>,
    field_errors: HashMap<String, String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FormEvent> for ScriptForm {}

impl ScriptForm {
    pub fn new(initial: Script, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Script name")
                .default_value(initial.name.clone())
        });
        let kind = Rc::new(Cell::new(initial.kind));
        let held = kind.clone();
        let completer = Rc::new(Completer::new(
            Rc::new(move |before: &str, explicit| scripts::complete(before, held.get(), explicit)),
            Rc::new(scripts::is_trigger),
        ));
        let source: SharedString = initial.source.clone().into();
        let editor = cx.new(|cx| {
            let mut e = CodeEditor::new("script-editor", "Script", "javascript", false, window, cx);
            e.set_completer(completer, window, cx);
            e.set_text(source, window, cx);
            e
        });
        let state = editor.read(cx).state().clone();
        let console = bridge::script_console(cx);
        let console_cache = keys::script_caches(cx).console;
        let book = bridge::rule_book(cx);
        let subscriptions = vec![
            cx.subscribe(&name, |this, state, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.script.name = state.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.subscribe(&state, |this, state, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.script.source = state.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.observe(&console, |_, _, cx| cx.notify()),
            cx.observe(&console_cache, |_, _, cx| cx.notify()),
            cx.observe(&book, |_, _, cx| cx.notify()),
        ];
        let matcher = scripts::matcher_rule(&initial.view.clone().unwrap_or_default().matcher);
        ScriptForm {
            tab: if initial.kind == ScriptKind::View {
                Tab::Runs
            } else {
                Tab::Test
            },
            console_only: !initial.id.is_empty(),
            script: initial.clone(),
            initial,
            name,
            editor,
            kind,
            error: None,
            saving: false,
            test: TestState::default(),
            test_part: BodyPart::Response,
            test_views: Vec::new(),
            matcher,
            fields: HashMap::new(),
            field_errors: HashMap::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn initial(&self) -> &Script {
        &self.initial
    }

    pub fn script(&self) -> &Script {
        &self.script
    }

    pub fn editor(&self) -> &Entity<CodeEditor> {
        &self.editor
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_unsaved(&self) -> bool {
        scripts::is_unsaved(&self.script, &self.initial)
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn test_views(&self) -> &[Entity<ScriptViewBody>] {
        &self.test_views
    }

    pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error;
        cx.notify();
    }

    pub fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    /// The saved script changed elsewhere (its list checkbox, an agent):
    /// the form follows it unless it has edits of its own.
    pub fn saved_changed(&mut self, saved: Script, window: &mut Window, cx: &mut Context<Self>) {
        if saved == self.initial {
            return;
        }
        let dirty = self.is_unsaved();
        self.initial = saved.clone();
        if !dirty {
            self.replace(saved, window, cx);
        } else {
            // The list's checkbox still flips Enabled here.
            self.script.enabled = saved.enabled;
        }
        cx.notify();
    }

    fn replace(&mut self, script: Script, window: &mut Window, cx: &mut Context<Self>) {
        self.name
            .update(cx, |s, cx| s.set_value(script.name.clone(), window, cx));
        let source: SharedString = script.source.clone().into();
        self.editor.update(cx, |e, cx| e.set_text(source, window, cx));
        self.matcher = scripts::matcher_rule(&script.view.clone().unwrap_or_default().matcher);
        self.fields.clear();
        self.kind.set(script.kind);
        self.script = script;
    }

    /// Replaces the source (the dev remote's `scriptSource`).
    pub fn set_source(&mut self, source: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text: SharedString = source.to_owned().into();
        self.editor.update(cx, |e, cx| e.set_text(text, window, cx));
        self.script.source = source.to_owned();
        cx.notify();
    }

    pub fn set_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |s, cx| s.set_value(name.to_owned(), window, cx));
        self.script.name = name.to_owned();
        cx.notify();
    }

    /// The kind picker of an unsaved script.
    pub fn set_kind(&mut self, kind: ScriptKind, cx: &mut Context<Self>) {
        if !self.script.id.is_empty() {
            return;
        }
        self.script = scripts::with_kind(self.script.clone(), kind);
        self.kind.set(kind);
        cx.notify();
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.script.enabled = enabled;
        cx.notify();
    }

    // ---- Save ----

    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.error = None;
        let this = cx.weak_entity();
        let failed = this.clone();
        mutations::save_script(
            self.script.clone(),
            move |saved, cx| {
                let _ = this.update(cx, |f, cx| {
                    f.saving = false;
                    f.initial = saved.clone();
                    f.script.id = saved.id.clone();
                    f.script.updated_at_ms = saved.updated_at_ms;
                    if f.script.name != saved.name {
                        // The engine named an empty one "Untitled script".
                        f.script.name = saved.name.clone();
                    }
                    f.console_only = true;
                    cx.emit(FormEvent::Saved(saved));
                    cx.notify();
                });
            },
            move |err, cx| {
                let _ = failed.update(cx, |f, cx| {
                    f.saving = false;
                    f.error = Some(err);
                    cx.notify();
                });
            },
            cx,
        );
        cx.notify();
    }

    // ---- Test ----

    pub fn set_test_part(&mut self, part: BodyPart, cx: &mut Context<Self>) {
        self.test_part = part;
        cx.notify();
    }

    /// "Test against selected flow": the engine's dry run of what is in the
    /// editor (saved or not).
    pub fn run_test(&mut self, part: Option<BodyPart>, cx: &mut Context<Self>) {
        let Some((store, flow)) = selected_flow(cx) else {
            self.test = TestState {
                error: Some("Select a flow in the table first".into()),
                ..TestState::default()
            };
            cx.notify();
            return;
        };
        if let Some(part) = part {
            self.test_part = part;
        }
        self.tab = Tab::Test;
        self.test.busy = true;
        let spec = ScriptTestSpec {
            script_id: (!self.script.id.is_empty()).then(|| self.script.id.clone()),
            source: Some(self.script.source.clone()),
            kind: Some(self.script.kind),
            part: Some(self.test_part),
        };
        let this = cx.weak_entity();
        mutations::test_script(
            store,
            flow,
            spec,
            move |answer, cx| {
                let _ = this.update(cx, |f, cx| {
                    f.test = match answer {
                        Ok(result) => TestState {
                            busy: false,
                            result: Some(result),
                            error: None,
                        },
                        Err(error) => TestState {
                            busy: false,
                            result: None,
                            error: Some(error),
                        },
                    };
                    f.test_views.clear();
                    cx.notify();
                });
            },
            cx,
        );
        cx.notify();
    }

    /// Shows a dry run's answer (tests and offscreen renders).
    pub fn set_test(&mut self, test: TestState, cx: &mut Context<Self>) {
        self.test = test;
        self.test_views.clear();
        self.tab = Tab::Test;
        cx.notify();
    }

    fn ensure_test_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(result) = &self.test.result else {
            return;
        };
        if !self.test_views.is_empty() || result.views.is_empty() {
            return;
        }
        let views = result.views.clone();
        self.test_views = views
            .into_iter()
            .enumerate()
            .map(|(i, v)| cx.new(|cx| ScriptViewBody::new(format!("script-test-view-{i}"), v, None, window, cx)))
            .collect();
    }

    // ---- "Where it runs" ----

    fn view_config(&mut self) -> &mut pm_model::ViewConfig {
        self.script.view.get_or_insert_with(Default::default)
    }

    pub fn toggle_part(&mut self, part: BodyPart, cx: &mut Context<Self>) {
        scripts::toggle(&mut self.view_config().parts, part);
        cx.notify();
    }

    pub fn toggle_content_kind(&mut self, kind: pm_model::ContentKind, cx: &mut Context<Self>) {
        scripts::toggle(&mut self.view_config().kinds, kind);
        cx.notify();
    }

    /// A matcher picker or toggle (`m.method`, `m.host.kind`, …).
    pub fn choose_matcher(&mut self, key: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let before = (self.matcher.matcher.query.len(), self.matcher.matcher.headers.len());
        if edit::choose(&mut self.matcher, key, value).is_ok() {
            self.matcher_changed(before, window, cx);
        }
    }

    /// Types into a matcher field (`m.host`, `m.port`, `m.query.0.name`, …).
    pub fn type_matcher(&mut self, key: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((state, _)) = self.fields.get(key) {
            let state = state.clone();
            state.update(cx, |s, cx| s.set_value(value.to_owned(), window, cx));
        }
        self.set_matcher_text(key, value, cx);
    }

    fn set_matcher_text(&mut self, key: &str, value: &str, cx: &mut Context<Self>) {
        match edit::set_text(&mut self.matcher, key, value) {
            Ok(()) => {
                self.field_errors.remove(key);
                let matcher = self.matcher.matcher.clone();
                self.view_config().matcher = matcher;
            }
            Err(err) => {
                self.field_errors.insert(key.to_owned(), err);
            }
        }
        cx.notify();
    }

    fn matcher_rows(
        &mut self,
        add: Option<&str>,
        remove: Option<(&str, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = (self.matcher.matcher.query.len(), self.matcher.matcher.headers.len());
        if let Some(which) = add {
            edit::add_row(&mut self.matcher, which);
        }
        if let Some((which, i)) = remove {
            edit::remove_row(&mut self.matcher, which, i);
        }
        self.matcher_changed(before, window, cx);
    }

    fn matcher_changed(&mut self, before: (usize, usize), _: &mut Window, cx: &mut Context<Self>) {
        let after = (self.matcher.matcher.query.len(), self.matcher.matcher.headers.len());
        if after != before {
            // Rows moved up: their inputs are made again from the matcher.
            self.fields
                .retain(|k, _| !k.starts_with("m.query.") && !k.starts_with("m.headers."));
        }
        let matcher = self.matcher.matcher.clone();
        self.view_config().matcher = matcher;
        cx.notify();
    }

    fn field(
        &mut self,
        key: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((state, _)) = self.fields.get(key) {
            return state.clone();
        }
        let text = edit::text(&self.matcher, key).unwrap_or_default();
        let placeholder = placeholder.to_owned();
        let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(text));
        let owned = key.to_owned();
        let sub = cx.subscribe(&state, move |this, state, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                let value = state.read(cx).value().to_string();
                this.set_matcher_text(&owned, &value, cx);
            }
        });
        self.fields.insert(key.to_owned(), (state.clone(), sub));
        state
    }

    // ---- Menus ----

    /// A menu of the form by name: `console[:<seq>]`, `test:<what>`
    /// (`error`, `request-before`, …, `mocked`) (the dev remote, tests).
    pub fn menu_for(&self, name: &str, cx: &App) -> Option<crate::features::context_menu::Menu> {
        let (kind, arg) = name.split_once(':').map_or((name, None), |(k, a)| (k, Some(a)));
        match kind {
            "console" => {
                let entries = self.console_entries(cx);
                let shown = self.console_shown(&entries);
                let entry = arg
                    .and_then(|a| a.parse::<u64>().ok())
                    .and_then(|seq| entries.iter().find(|e| e.seq == seq));
                Some(menus::console(&shown, entry, None, true))
            }
            "test" => menus::test_result(self.test.result.as_ref()?, arg?),
            _ => None,
        }
    }

    pub fn console_entries(&self, cx: &App) -> Vec<ConsoleEntry> {
        cx.try_global::<keys::ScriptCaches>()
            .and_then(|c| c.console.read(cx).peek(&bridge::console_seq(cx)).cloned())
            .map(|v| (*v).clone())
            .unwrap_or_default()
    }

    fn console_shown<'a>(&self, entries: &'a [ConsoleEntry]) -> Vec<&'a ConsoleEntry> {
        let only = (self.console_only && !self.script.id.is_empty()).then_some(self.script.id.as_str());
        scripts::console_shown(entries, only)
    }

    pub fn set_console_only(&mut self, only: bool, cx: &mut Context<Self>) {
        self.console_only = only;
        cx.notify();
    }
}

// ---- Rendering ----

fn tone(on: bool, button: Button) -> Button {
    if on { button.primary() } else { button.outline() }
}

fn muted(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div()
        .text_size(px(11.))
        .text_color(t.muted_foreground.hsla())
        .child(text.into())
        .into_any_element()
}

fn heading(title: &str, hint: Option<&str>, t: &Tokens) -> AnyElement {
    div()
        .id(SharedString::from(format!("script-section-{title}")))
        .role(Role::Heading)
        .flex()
        .gap(px(8.))
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.muted_foreground.hsla())
        .child(title.to_uppercase())
        .children(hint.map(|h| div().font_weight(FontWeight::NORMAL).child(h.to_owned())))
        .into_any_element()
}

/// A bordered box with a title strip.
fn card(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    body: AnyElement,
    t: &Tokens,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let title = title.into();
    div()
        .id(id.into())
        .role(Role::Group)
        .aria_label(title.clone())
        .flex()
        .flex_col()
        .min_w_0()
        .rounded(px(6.))
        .border_1()
        .border_color(t.border.hsla())
        .child(
            div()
                .px(px(8.))
                .py(px(2.))
                .bg(t.muted.hsla().opacity(0.4))
                .border_b_1()
                .border_color(t.border.hsla())
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(body)
}

impl ScriptForm {
    fn header(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let saved = !self.script.id.is_empty();
        let kind_part: AnyElement = if saved {
            div()
                .id("script-kind-label")
                .text_size(px(12.))
                .text_color(t.muted_foreground.hsla())
                .child(format!("{} script", scripts::kind_label(self.script.kind)))
                .into_any_element()
        } else {
            div()
                .id("script-kind")
                .role(Role::Group)
                .aria_label("Kind")
                .flex()
                .gap(px(4.))
                .children(scripts::KIND_ORDER.into_iter().map(|k| {
                    let on = self.script.kind == k;
                    tone(
                        on,
                        Button::new(SharedString::from(format!("script-kind-{}", scripts::kind_id(k)))),
                    )
                    .small()
                    .h(px(24.))
                    .selected(on)
                    .label(format!("{} script", scripts::kind_label(k)))
                    .accessibility_label(SharedString::from(format!("{} script", scripts::kind_label(k))))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_kind(k, cx)))
                }))
                .into_any_element()
        };
        let enabled = self.script.enabled;
        let this = cx.weak_entity();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.border.hsla())
            .child(
                div().w(px(320.)).child(gpui_kit::Styled::h(
                    Input::new(&self.name)
                        .id("script-name")
                        .small()
                        .aria_label("Script name"),
                    px(CONTROL_H),
                )),
            )
            .child(kind_part)
            .child(
                Checkbox::new("script-form-enabled")
                    .checked(enabled)
                    .label("Enabled")
                    .on_click(move |on, _, cx| {
                        let _ = this.update(cx, |f, cx| f.set_enabled(*on, cx));
                    }),
            )
            .children(origin_badge(&self.script.origin, t))
            .when(self.is_unsaved(), |d| {
                d.child(
                    div()
                        .id("script-unsaved")
                        .text_size(px(12.))
                        .text_color(t.muted_foreground.hsla())
                        .child("Unsaved"),
                )
            })
            .into_any_element()
    }

    fn tabs(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let runs = if self.script.kind == ScriptKind::View {
            "Where it runs"
        } else {
            "Used by rules"
        };
        div()
            .id("script-tabs")
            .role(Role::TabList)
            .aria_label("Script panels")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .px(px(8.))
            .h(px(30.))
            .border_b_1()
            .border_color(t.border.hsla())
            .children(
                [(Tab::Runs, runs), (Tab::Test, "Test"), (Tab::Console, "Console")].map(|(tab, label)| {
                    let on = self.tab == tab;
                    Button::new(SharedString::from(format!("script-tab-{}", tab.id())))
                        .ghost()
                        .xsmall()
                        .selected(on)
                        .label(label)
                        .accessibility_label(SharedString::from(format!(
                            "{label} tab{}",
                            if on { ", selected" } else { "" }
                        )))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
                }),
            )
            .into_any_element()
    }

    fn footer(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let saved = !self.script.id.is_empty();
        let sid: SharedString = self.script.id.clone().into();
        let (export_id, delete_id) = (sid.clone(), sid);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .border_t_1()
            .border_color(t.border.hsla())
            .child(
                div()
                    .id("script-error")
                    .role(Role::Alert)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.s_failed.hsla())
                    .children(self.error.clone()),
            )
            .child(
                control(Button::new("copy-script-types").ghost())
                    .tooltip("Copy proxymate.d.ts")
                    .accessibility_label("Copy type definitions")
                    .child(icon_label(IconName::ClipboardCopy, "Copy type definitions", t))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(CopyScriptTypes), cx)),
            )
            .when(saved, |d| {
                d.child(
                    control(Button::new("export-script").ghost())
                        .accessibility_label("Export…")
                        .child(icon_label(IconName::FileDown, "Export…", t))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(ExportScript { id: export_id.clone() }), cx)
                        }),
                )
                .child(
                    control(Button::new("delete-script").ghost())
                        .accessibility_label("Delete")
                        .child(icon_label(IconName::Trash, "Delete", t))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(DeleteScript { id: delete_id.clone() }), cx)
                        }),
                )
            })
            .child(
                control(Button::new("save-script").primary())
                    .disabled(self.saving || !self.is_unsaved())
                    .accessibility_label(if saved { "Save" } else { "Save script" })
                    .icon(IconName::Save)
                    .label(if self.saving {
                        "Saving…"
                    } else if saved {
                        "Save"
                    } else {
                        "Save script"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .into_any_element()
    }

    fn panel(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.tab {
            Tab::Runs if self.script.kind == ScriptKind::View => self.view_settings(t, window, cx),
            Tab::Runs => self.used_by_rules(t, cx),
            Tab::Test => self.test_panel(t, window, cx),
            Tab::Console => self.console_panel(t, cx),
        }
    }

    fn view_settings(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = self.script.view.clone().unwrap_or_default();
        let this = cx.weak_entity();
        let parts = div()
            .id("view-parts")
            .role(Role::Group)
            .aria_label("Bodies")
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .children(scripts::PARTS.map(|(part, label)| {
                let this = this.clone();
                Checkbox::new(SharedString::from(format!(
                    "view-part-{}",
                    match part {
                        BodyPart::Request => "request",
                        BodyPart::Response => "response",
                    }
                )))
                .checked(view.parts.contains(&part))
                .label(label)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |f, cx| f.toggle_part(part, cx));
                })
            }));
        let kinds = div()
            .id("view-kinds")
            .role(Role::Group)
            .aria_label("Content kinds")
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .children(scripts::KINDS.map(|(kind, label)| {
                let this = this.clone();
                Checkbox::new(SharedString::from(format!("view-kind-{label}")))
                    .checked(view.kinds.contains(&kind))
                    .label(label)
                    .on_click(move |_, _, cx| {
                        let _ = this.update(cx, |f, cx| f.toggle_content_kind(kind, cx));
                    })
            }));
        let matcher = self.matcher_builder(t, window, cx);
        div()
            .id("view-settings")
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(heading("Bodies", Some("None ticked means all."), t))
            .child(parts)
            .child(kinds)
            .child(heading("Flows", None, t))
            .child(matcher)
            .into_any_element()
    }

    fn segmented(&self, key: &str, options: &[(&str, &str)], label: &str, cx: &mut Context<Self>) -> AnyElement {
        let current = edit::chosen(&self.matcher, key).unwrap_or_default();
        div()
            .id(SharedString::from(format!("view-choice-{key}")))
            .role(Role::Group)
            .aria_label(SharedString::from(label.to_owned()))
            .flex()
            .flex_none()
            .gap(px(4.))
            .children(options.iter().map(|(value, text)| {
                let (k, v) = (key.to_owned(), (*value).to_owned());
                let on = current == *value;
                control(tone(
                    on,
                    Button::new(SharedString::from(format!("view-choice-{key}-{value}"))),
                ))
                .selected(on)
                .label(*text)
                .accessibility_label(SharedString::from(format!("{label}: {text}")))
                .on_click(cx.listener(move |this, _, window, cx| this.choose_matcher(&k, &v, window, cx)))
            }))
            .into_any_element()
    }

    fn line(
        &mut self,
        key: &str,
        placeholder: &str,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.field(key, placeholder, window, cx);
        let error = self.field_errors.contains_key(key);
        let t = *cx.tokens();
        let mono = cx.theme().mono_font_family.clone();
        div()
            .flex_1()
            .min_w(px(60.))
            .font_family(mono)
            .text_size(px(12.))
            .when(error, |d| d.rounded(px(6.)).border_1().border_color(t.s_failed.hsla()))
            .child(gpui_kit::Styled::px(
                gpui_kit::Styled::h(
                    Input::new(&state)
                        .id(SharedString::from(format!("view-field-{key}")))
                        .small()
                        .aria_label(SharedString::from(label.to_owned())),
                    px(CONTROL_H),
                ),
                px(10.),
            ))
            .into_any_element()
    }

    fn pattern(
        &mut self,
        key: &str,
        placeholder: &str,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kinds: Vec<(&str, &str)> = rules::PATTERN_KINDS.iter().map(|k| (k.1, k.2)).collect();
        let kind = self.segmented(&format!("{key}.kind"), &kinds, &format!("{label} match"), cx);
        let value = self.line(key, placeholder, label, window, cx);
        let ci_key = format!("{key}.ci");
        let ci = edit::chosen(&self.matcher, &ci_key).as_deref() == Some("true");
        let t = *cx.tokens();
        let toggle = tone(ci, Button::new(SharedString::from(format!("view-toggle-{ci_key}"))))
            .small()
            .size(px(CONTROL_H))
            .selected(ci)
            .tooltip("Case-insensitive")
            .accessibility_label(SharedString::from(format!(
                "{label}: case-insensitive {}",
                if ci { "on" } else { "off" }
            )))
            .child(pm_widgets::icon(
                IconName::CaseSensitive,
                if ci { t.primary_foreground } else { t.foreground }.hsla(),
                14.,
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose_matcher(&ci_key, if ci { "false" } else { "true" }, window, cx);
            }));
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(kind)
            .child(value)
            .child(toggle)
            .into_any_element()
    }

    /// The view script's flow matcher: the rule form's fields, bound to the
    /// same `m.*` keys.
    fn matcher_builder(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        let methods = self.matcher.matcher.methods.clone();
        let method_buttons = div()
            .id("view-methods")
            .role(Role::Group)
            .aria_label("Methods")
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .children(rules::METHODS.iter().map(|m| {
                let on = methods.iter().any(|x| x == m);
                let method = (*m).to_owned();
                control(tone(on, Button::new(SharedString::from(format!("view-method-{m}")))))
                    .selected(on)
                    .label(*m)
                    .accessibility_label(SharedString::from(format!("{m} {}", if on { "on" } else { "off" })))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose_matcher("m.method", &method, window, cx)),
                    )
            }))
            .when(methods.is_empty(), |d| d.child(muted("any method", t)));
        rows.push(field_row("Methods", vec![method_buttons.into_any_element()], t));
        let scheme = self.segmented(
            "m.scheme",
            &[("any", "Any"), ("http", "http"), ("https", "https")],
            "Scheme",
            cx,
        );
        let port = self.line("m.port", "any port", "Port", window, cx);
        rows.push(field_row(
            "Scheme · port",
            vec![scheme, div().w(px(96.)).flex().child(port).into_any_element()],
            t,
        ));
        let host = self.pattern("m.host", "any host, e.g. *.example.com", "Host", window, cx);
        rows.push(field_row("Host", vec![host], t));
        let path = self.pattern("m.path", "any path, e.g. /api/*", "Path", window, cx);
        rows.push(field_row("Path", vec![path], t));
        for (which, label, add) in [("query", "Query", "Query parameter"), ("headers", "Headers", "Header")] {
            let n = if which == "query" {
                self.matcher.matcher.query.len()
            } else {
                self.matcher.matcher.headers.len()
            };
            for i in 0..n {
                let base = format!("m.{which}.{i}");
                let name = self.line(&format!("{base}.name"), "name", &format!("{label} name"), window, cx);
                let value = self.pattern(
                    &format!("{base}.value"),
                    "present",
                    &format!("{label} value"),
                    window,
                    cx,
                );
                let w = which.to_owned();
                let remove = Button::new(SharedString::from(format!("view-remove-{base}")))
                    .ghost()
                    .small()
                    .accessibility_label("Remove")
                    .child(pm_widgets::icon(IconName::X, t.muted_foreground.hsla(), 12.))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.matcher_rows(None, Some((&w, i)), window, cx)),
                    )
                    .into_any_element();
                rows.push(field_row(
                    if i == 0 { label } else { "" },
                    vec![div().w(px(128.)).flex().child(name).into_any_element(), value, remove],
                    t,
                ));
            }
            let w = which.to_owned();
            let button = Button::new(SharedString::from(format!("view-add-{which}")))
                .ghost()
                .small()
                .accessibility_label(add)
                .child(icon_label(IconName::Plus, add, t))
                .on_click(cx.listener(move |this, _, window, cx| this.matcher_rows(Some(&w), None, window, cx)))
                .into_any_element();
            rows.push(field_row(if n == 0 { label } else { "" }, vec![button], t));
        }
        let app = self.pattern("m.app", "any app, e.g. Safari", "Client app", window, cx);
        rows.push(field_row("Client app", vec![app], t));
        if self.matcher.matcher.response.is_some() {
            let status = self.line("m.status", "any, e.g. 2xx, 404, 500-599", "Response status", window, cx);
            let remove = Button::new("view-remove-response")
                .ghost()
                .small()
                .accessibility_label("Remove response matcher")
                .child(pm_widgets::icon(IconName::X, t.muted_foreground.hsla(), 12.))
                .on_click(cx.listener(|this, _, window, cx| this.choose_matcher("m.response", "false", window, cx)))
                .into_any_element();
            rows.push(field_row("Response status", vec![status, remove], t));
            if let Some(err) = self.field_errors.get("m.status").cloned() {
                rows.push(field_row(
                    "",
                    vec![
                        div()
                            .text_size(px(11.))
                            .text_color(t.s_failed.hsla())
                            .child(err)
                            .into_any_element(),
                    ],
                    t,
                ));
            }
            let ctype = self.pattern("m.ctype", "any, e.g. application/json*", "Content-Type", window, cx);
            rows.push(field_row("Content-Type", vec![ctype], t));
        } else {
            let button = Button::new("view-add-response")
                .ghost()
                .small()
                .accessibility_label("Only for some responses")
                .child(icon_label(IconName::Plus, "Only for some responses", t))
                .on_click(cx.listener(|this, _, window, cx| this.choose_matcher("m.response", "true", window, cx)))
                .into_any_element();
            rows.push(field_row("Response", vec![button], t));
        }
        div()
            .id("view-matcher")
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(rows)
            .into_any_element()
    }

    fn used_by_rules(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let saved = !self.script.id.is_empty();
        let book = bridge::rule_book(cx).read(cx).value.clone().unwrap_or_default();
        let users: Vec<Rule> = scripts::rules_using(&book.rules, &self.script.id)
            .into_iter()
            .cloned()
            .collect();
        let flow = selected_flow(cx).is_some();
        let list: AnyElement = if !saved || users.is_empty() {
            muted(scripts::used_by_empty(saved), t)
        } else {
            div()
                .id("used-by-rules-list")
                .role(Role::List)
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(users.iter().map(|r| {
                    let id: SharedString = r.id.clone().into();
                    let label = format!("{}{}", r.name, if r.enabled { "" } else { " (off)" });
                    Button::new(SharedString::from(format!("used-by-{}", r.id)))
                        .ghost()
                        .xsmall()
                        .accessibility_label(SharedString::from(format!("Open rule {label}")))
                        .child(icon_label_owned(IconName::ListChecks, label, t))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(OpenRule { id: id.clone() }), cx)
                        })
                }))
                .into_any_element()
        };
        let sid: SharedString = self.script.id.clone().into();
        div()
            .id("used-by-rules")
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(12.))
            .child(list)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("rule-for-script")
                            .outline()
                            .xsmall()
                            .disabled(!saved || !flow)
                            .accessibility_label("Create rule for selected flow")
                            .child(icon_label(IconName::Plus, "Create rule for selected flow", t))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(Box::new(RuleForScript { id: sid.clone() }), cx)
                            }),
                    )
                    .child(muted(scripts::rule_for_flow_hint(saved, flow), t)),
            )
            .into_any_element()
    }

    fn test_panel(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_test_views(window, cx);
        let flow = selected_flow(cx).map(|(_, id)| id);
        let busy = self.test.busy;
        let mut bar = div().flex().items_center().gap(px(8.)).child(
            Button::new("test-script")
                .outline()
                .xsmall()
                .disabled(flow.is_none() || busy)
                .icon(if busy {
                    IconName::LoaderCircle
                } else {
                    IconName::FlaskConical
                })
                .label("Test against selected flow")
                .accessibility_label("Test against selected flow")
                .on_click(cx.listener(|this, _, _, cx| this.run_test(None, cx))),
        );
        if self.script.kind == ScriptKind::View {
            let part = self.test_part;
            bar = bar.child(
                div()
                    .id("test-part")
                    .role(Role::Group)
                    .aria_label("Body to view")
                    .flex()
                    .gap(px(4.))
                    .children(
                        [
                            (BodyPart::Response, "Response body"),
                            (BodyPart::Request, "Request body"),
                        ]
                        .map(|(p, label)| {
                            let on = part == p;
                            tone(on, Button::new(SharedString::from(format!("test-part-{label}"))))
                                .xsmall()
                                .selected(on)
                                .label(label)
                                .accessibility_label(label)
                                .on_click(cx.listener(move |this, _, _, cx| this.set_test_part(p, cx)))
                        }),
                    ),
            );
        }
        bar = bar.child(muted(scripts::test_flow_hint(flow), t));
        let mut col = div()
            .id("script-test")
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(12.))
            .child(bar);
        if let Some(err) = &self.test.error {
            col = col.child(div().text_color(t.s_failed.hsla()).child(err.clone()));
        }
        if let Some(result) = self.test.result.clone() {
            col = col.child(self.test_result(&result, t, cx));
        }
        col.into_any_element()
    }

    fn test_result(&self, result: &ScriptTestResult, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let mut col = div().id("script-test-result").flex().flex_col().gap(px(8.));
        if let Some(err) = &result.error {
            col = col.child(
                div()
                    .id("script-test-error")
                    .role(Role::Alert)
                    .flex()
                    .gap(px(6.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.s_failed.hsla().opacity(0.4))
                    .font_family(mono.clone())
                    .text_size(px(11.))
                    .text_color(t.s_failed.hsla())
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            if let Some(m) = this.menu_for("test:error", cx) {
                                m.show(e.position, window, cx);
                            }
                        }),
                    )
                    .child(pm_widgets::icon(IconName::TriangleAlert, t.s_failed.hsla(), 12.))
                    .child(div().flex_1().min_w_0().whitespace_normal().child(err.clone()))
                    .test_support(),
            );
        }
        if !result.notes.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .text_color(t.muted_foreground.hsla())
                    .children(result.notes.iter().map(|n| format!("• {n}"))),
            );
        }
        match result.kind {
            ScriptKind::Rewrite => {
                if let (Some(before), Some(after)) = (&result.request_before, &result.request) {
                    let a =
                        scripts::message_lines(scripts::request_lines(before), result.request_body_before.as_deref());
                    let b = scripts::message_lines(scripts::request_lines(after), result.request_body.as_deref());
                    col = col.child(self.before_after("request", "Request", &a, &b, t, &mono, cx));
                }
                if let (Some(before), Some(after)) = (&result.response_before, &result.response) {
                    let a =
                        scripts::message_lines(scripts::response_lines(before), result.response_body_before.as_deref());
                    let b = scripts::message_lines(scripts::response_lines(after), result.response_body.as_deref());
                    col = col.child(self.before_after("response", "Response", &a, &b, t, &mono, cx));
                }
            }
            ScriptKind::Mock => {
                if let Some(head) = &result.response {
                    let mut text = scripts::response_lines(head).join("\n");
                    if let Some(body) = result.response_body.as_deref().filter(|b| !b.is_empty()) {
                        let cut: String = body.chars().take(scripts::TEST_BODY).collect();
                        text = format!("{text}\n\n{cut}{}", if cut.len() < body.len() { "…" } else { "" });
                    }
                    let body = div()
                        .px(px(8.))
                        .py(px(4.))
                        .font_family(mono.clone())
                        .text_size(px(11.))
                        .whitespace_normal()
                        .child(text)
                        .into_any_element();
                    col = col.child(card("script-test-mocked", "Mocked response", body, t).on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            if let Some(m) = this.menu_for("test:mocked", cx) {
                                m.show(e.position, window, cx);
                            }
                        }),
                    ));
                }
            }
            ScriptKind::View => {
                for (i, view) in result.views.iter().enumerate() {
                    let body = div()
                        .h(px(224.))
                        .children(self.test_views.get(i).cloned())
                        .into_any_element();
                    col = col.child(card(
                        SharedString::from(format!("script-test-view-card-{i}")),
                        format!("{} · {}", view.title, scripts::view_kind_label(view.kind)),
                        body,
                        t,
                    ));
                }
            }
        }
        if !result.console.is_empty() {
            let entries: Vec<&ConsoleEntry> = result.console.iter().collect();
            let lines = div()
                .flex()
                .flex_col()
                .children(entries.iter().map(|e| console_line(e, false, t, &mono)));
            col = col.child(card("script-test-console", "Console", lines.into_any_element(), t));
        }
        col.child(muted(scripts::ran_in(result.duration_ms), t))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn before_after(
        &self,
        id: &str,
        title: &str,
        before: &[String],
        after: &[String],
        t: &Tokens,
        mono: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (a, b) = scripts::changed_lines(before, after);
        let side = |which: &'static str,
                    label: String,
                    lines: &[String],
                    marks: &[bool],
                    bg: pm_theme::Rgba,
                    cx: &mut Context<Self>| {
            let menu_name = format!("test:{id}-{which}");
            let rows = div()
                .id(SharedString::from(format!("script-diff-{id}-{which}-lines")))
                .max_h(px(256.))
                .overflow_y_scroll()
                .px(px(8.))
                .py(px(4.))
                .font_family(mono.clone())
                .text_size(px(11.))
                .children(lines.iter().zip(marks).take(scripts::TEST_LINES).map(|(l, changed)| {
                    div()
                        .when(*changed, |d| d.bg(bg.hsla()))
                        .whitespace_normal()
                        .child(if l.is_empty() { " ".to_owned() } else { l.clone() })
                }));
            card(
                SharedString::from(format!("script-diff-{id}-{which}")),
                label,
                rows.into_any_element(),
                t,
            )
            .flex_1()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    if let Some(m) = this.menu_for(&menu_name, cx) {
                        m.show(e.position, window, cx);
                    }
                }),
            )
        };
        div()
            .flex()
            .gap(px(8.))
            .child(side("before", format!("{title} before"), before, &a, t.s_5xx_bg, cx))
            .child(side("after", format!("{title} after"), after, &b, t.s_2xx_bg, cx))
            .into_any_element()
    }

    fn console_panel(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let seq = bridge::console_seq(cx);
        let caches = keys::script_caches(cx);
        let loaded = caches.console.update(cx, |c, cx| c.get(&seq, cx));
        let entries: Vec<ConsoleEntry> = loaded.ready().map(|v| (**v).clone()).unwrap_or_default();
        let shown = self.console_shown(&entries);
        let saved = !self.script.id.is_empty();
        let mono = cx.theme().mono_font_family.clone();
        let this = cx.weak_entity();
        let only = self.console_only && saved;
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(4.))
            .border_b_1()
            .border_color(t.border.hsla())
            .text_size(px(12.))
            .when(saved, |d| {
                d.child(
                    Checkbox::new("console-only")
                        .checked(only)
                        .label("This script only")
                        .on_click(move |on, _, cx| {
                            let _ = this.update(cx, |f, cx| f.set_console_only(*on, cx));
                        }),
                )
            })
            .child(muted(format!("{} entries", shown.len()), t))
            .child(div().flex_1())
            .child(
                Button::new("clear-console")
                    .ghost()
                    .xsmall()
                    .accessibility_label("Clear console")
                    .child(icon_label(IconName::Eraser, "Clear", t))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ClearScriptConsole), cx)),
            );
        let body: AnyElement = if shown.is_empty() {
            div()
                .p(px(8.))
                .child(muted(scripts::CONSOLE_EMPTY, t))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .children(shown.iter().map(|e| {
                    let seq = e.seq;
                    div()
                        .id(SharedString::from(format!("console-line-{seq}")))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                let selected = crate::features::context_menu::selected_text(window, cx);
                                if let Some(m) = this.menu_for(&format!("console:{seq}"), cx) {
                                    let m = if selected.is_some() {
                                        crate::features::context_menu::Menu::new().selection(selected).append(m)
                                    } else {
                                        m
                                    };
                                    m.show(ev.position, window, cx);
                                }
                            }),
                        )
                        .child(console_line(e, !only, t, &mono))
                }))
                .into_any_element()
        };
        div()
            .id("script-console")
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .id("script-console-lines")
                    .role(Role::Log)
                    .aria_label("Script console")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            if let Some(m) = this.menu_for("console", cx) {
                                m.show(ev.position, window, cx);
                            }
                        }),
                    )
                    .child(body),
            )
            .into_any_element()
    }
}

fn icon_label_owned(icon: IconName, label: String, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(pm_widgets::icon(icon, t.foreground.hsla(), 12.))
        .child(label)
        .into_any_element()
}

fn level_colour(level: ConsoleLevel, t: &Tokens) -> pm_theme::Rgba {
    match level {
        ConsoleLevel::Debug => t.muted_foreground,
        ConsoleLevel::Log => t.foreground,
        ConsoleLevel::Info => t.s_3xx,
        ConsoleLevel::Warn => t.s_4xx,
        ConsoleLevel::Error => t.s_failed,
    }
}

/// `12:00:01  [Script]  #4  message`, the message in its level's colour.
fn console_line(e: &ConsoleEntry, show_script: bool, t: &Tokens, mono: &SharedString) -> AnyElement {
    let flow = e.flow_id;
    div()
        .flex()
        .gap(px(8.))
        .px(px(8.))
        .py(px(1.))
        .border_b_1()
        .border_color(t.border.hsla().opacity(0.5))
        .font_family(mono.clone())
        .text_size(px(11.))
        .child(
            div()
                .flex_none()
                .text_color(t.muted_foreground.hsla())
                .child(scripts::console_time(e.time_ms)),
        )
        .when(show_script, |d| {
            d.child(
                div()
                    .flex_none()
                    .max_w(px(160.))
                    .truncate()
                    .text_color(t.muted_foreground.hsla())
                    .child(e.script_name.clone()),
            )
        })
        .when_some(flow, |d, id| {
            d.child(
                div()
                    .id(SharedString::from(format!("console-flow-{}-{id}", e.seq)))
                    .role(Role::Link)
                    .aria_label(SharedString::from(format!("Select flow {}", scripts::flow_label(id))))
                    .flex_none()
                    .cursor_pointer()
                    .text_color(t.muted_foreground.hsla())
                    .hover(|s| s.underline())
                    .child(scripts::flow_label(id))
                    .on_click(move |_, window, cx| window.dispatch_action(Box::new(ShowConsoleFlow { id }), cx)),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_color(level_colour(e.level, t).hsla())
                .child(e.message.clone()),
        )
        .into_any_element()
}

impl Render for ScriptForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        let header = self.header(&t, cx);
        let tabs = self.tabs(&t, cx);
        let panel = self.panel(&t, window, cx);
        let footer = self.footer(&t, cx);
        let console = self.tab == Tab::Console;
        div()
            .id("script-form")
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(t.border.hsla())
                    .text_size(px(11.))
                    .text_color(t.muted_foreground.hsla())
                    .child(scripts::kind_help(self.script.kind)),
            )
            .child(
                div()
                    .flex_grow(3.)
                    .flex_basis(px(0.))
                    .min_h(px(160.))
                    .border_b_1()
                    .border_color(t.border.hsla())
                    .child(self.editor.clone()),
            )
            .child(
                div()
                    .flex_grow(2.)
                    .flex_basis(px(0.))
                    .min_h(px(140.))
                    .flex()
                    .flex_col()
                    .child(tabs)
                    .child(if console {
                        div().flex_1().min_h_0().child(panel).into_any_element()
                    } else {
                        div()
                            .id("script-panel")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(px(12.))
                            .child(panel)
                            .into_any_element()
                    }),
            )
            .child(footer)
    }
}
