//! Scripts (G10; `components/Scripts/*`): the Scripts window, a separate
//! native window with the scripts grouped by kind beside the selected one's
//! form (name, kind, the editor with completions, "Where it runs" or "Used
//! by rules", Test, Console); the toolbar's Scripts button, File › Scripts…
//! ⇧⌘J and ⌘K "Scripts…"; the flow menu's "Script ›"; and what other areas
//! open it with (the inspector's script failure badges, the Body tab's
//! failed views, the rule form's script picker).
//!
//! Scripts run in the engine's QuickJS with no network or file access; the
//! API is `proxymate.d.ts` (Copy type definitions). The list is a push
//! (`bridge::scripts`); writes go through `bridge::mutations`, off the
//! foreground (saving evaluates a script).

pub mod form;
pub mod menus;
pub mod window;

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyView, App, Context, PathPromptOptions, SharedString, Window};
use pm_core::Engine;
use pm_model::{FlowId, Script, ScriptKind};
use pm_theme::kit::TokensExt as _;
use pm_view::scripts;

use crate::bridge::{self, mutations};
use crate::features::clipboard::{self, report_error};
use crate::features::commands;
use crate::features::flow_menu::{self, Slot};
use crate::features::inspector::actions::FlowRef;
use crate::shell::toolbar;

pub use window::{ScriptsWindow, Target};

/// The Scripts window on a saved script (badges, Open script, Edit…).
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct OpenScript {
    pub id: SharedString,
}

/// A new script from a template, unsaved.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct NewScriptFromTemplate {
    pub template: SharedString,
}

/// The flow menu's Script › New <kind> script….
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct NewScriptForFlow {
    pub flow: FlowRef,
    pub kind: ScriptKind,
}

#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct SetScriptEnabled {
    pub id: SharedString,
    pub enabled: bool,
}

#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct DuplicateScript {
    pub id: SharedString,
}

#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct DeleteScript {
    pub id: SharedString,
}

#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct ExportScript {
    pub id: SharedString,
}

/// "Create rule for selected flow…": a rule running the script, drafted
/// from the table's selected flow and opened unsaved in the Rules window.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct RuleForScript {
    pub id: SharedString,
}

/// A console line's flow link: selects that live flow.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct ShowConsoleFlow {
    pub id: FlowId,
}

gpui_kit::actions!(
    proxymate,
    [
        /// The Scripts window as it was (toolbar, ⌘K, File › Scripts…).
        OpenScripts,
        ImportScript,
        RemoveAgentScripts,
        CopyScriptTypes,
        ClearScriptConsole
    ]
);

pub fn register(cx: &mut App) {
    cx.on_action(|_: &OpenScripts, cx| open(Target::Keep, cx));
    cx.on_action(|_: &crate::menus::Scripts, cx| open(Target::Keep, cx));
    cx.on_action(|a: &OpenScript, cx| open(Target::Script(a.id.to_string()), cx));
    cx.on_action(|a: &NewScriptFromTemplate, cx| {
        if let Some(t) = Engine::script_template(&a.template) {
            open(Target::Draft(Box::new(from_template(t))), cx);
        }
    });
    cx.on_action(|a: &NewScriptForFlow, cx| new_for_flow(a.flow, a.kind, cx));
    cx.on_action(|a: &SetScriptEnabled, cx| mutations::set_script_enabled(a.id.to_string(), a.enabled, cx));
    cx.on_action(|a: &DuplicateScript, cx| {
        let Some(script) = find(&a.id, cx) else { return };
        mutations::save_script(
            scripts::duplicate(&script),
            |copy, cx| open(Target::Script(copy.id), cx),
            |err, cx| report_error("Couldn't duplicate the script", err, cx),
            cx,
        );
    });
    cx.on_action(|a: &DeleteScript, cx| {
        let id = a.id.to_string();
        let shown = id.clone();
        mutations::delete_script(
            id,
            move |cx| ScriptsWindow::update_global(cx, move |w, window, cx| w.forget(&shown, window, cx)),
            |err, cx| {
                // The open form shows why (a rule runs it); a toast too, for
                // the list's menu.
                let err2 = err.clone();
                ScriptsWindow::update_form(cx, move |f, _, cx| f.set_error(Some(err2), cx));
                report_error("Couldn't delete the script", err, cx);
            },
            cx,
        );
    });
    cx.on_action(|a: &ExportScript, cx| export(a.id.to_string(), cx));
    cx.on_action(|_: &ImportScript, cx| import(cx));
    cx.on_action(|a: &RuleForScript, cx| rule_for_script(&a.id, cx));
    cx.on_action(|_: &RemoveAgentScripts, cx| mutations::delete_agent_scripts(cx));
    cx.on_action(|_: &CopyScriptTypes, cx| {
        clipboard::copy(Engine::script_types(), Some("proxymate.d.ts"), cx);
    });
    cx.on_action(|_: &ClearScriptConsole, cx| mutations::clear_script_console(cx));
    cx.on_action(|a: &ShowConsoleFlow, cx| crate::features::replay::show_live_flow(a.id, cx));

    commands::add("scripts", commands::always, |_, cx| open(Target::Keep, cx), cx);
    flow_menu::extend(Slot::Rules, menus::flow_scripts, cx);
    toolbar::add_tool(toolbar::order::SCRIPTS, scripts_button, cx);
}

/// `PROXYMATE_DEV_OPEN=scripts` opens the Scripts window at launch (dev only).
pub fn open_from_env(cx: &mut App) {
    if crate::dev_env::value("PROXYMATE_DEV_OPEN").as_deref() == Some("scripts") {
        open(Target::Keep, cx);
    }
}

/// Opens the Scripts window (or brings it forward) on `target`. Deferred:
/// the action that asked is still being dispatched by its window.
pub fn open(target: Target, cx: &mut App) {
    cx.defer(move |cx| window::open_or_focus(target, cx));
}

/// A template's unsaved script, named after the template.
pub fn from_template(t: &pm_core::ScriptTemplate) -> Script {
    scripts::new_script(t.kind, Some(t.name), t.source)
}

/// The kind's first template's source (a new script of that kind).
pub fn kind_source(kind: ScriptKind) -> &'static str {
    Engine::script_templates()
        .iter()
        .find(|t| t.kind == kind)
        .map_or("", |t| t.source)
}

/// The scripts as last pushed.
pub fn list(cx: &mut App) -> Vec<Script> {
    bridge::scripts(cx).read(cx).value.clone().unwrap_or_default()
}

fn find(id: &str, cx: &mut App) -> Option<Script> {
    list(cx).into_iter().find(|s| s.id == id)
}

fn new_for_flow(flow: FlowRef, kind: ScriptKind, cx: &mut App) {
    let Some(engine) = crate::workspace::Workspace::global(cx).and_then(|ws| ws.read(cx).engine().cloned()) else {
        return;
    };
    let task = cx.background_spawn(async move { engine.get_flow_in(flow.store, flow.id) });
    cx.spawn(async move |cx| {
        let summary = task.await;
        cx.update(|cx| {
            let source = kind_source(kind);
            let script = match summary {
                Some(f) => scripts::script_for_flow(kind, source, &f.host, &f.path),
                None => scripts::new_script(kind, None, source),
            };
            open(Target::Draft(Box::new(script)), cx);
        });
    })
    .detach();
}

fn rule_for_script(id: &str, cx: &mut App) {
    let Some(script) = find(id, cx) else { return };
    let Some((store, flow)) = crate::features::rules::form::selected_flow(cx) else {
        clipboard::info(
            "Select a flow first",
            Some("The rule matches its method, host and path.".into()),
            cx,
        );
        return;
    };
    mutations::draft_rule_for_script(
        store,
        flow,
        script,
        |rule, cx| crate::features::rules::open(crate::features::rules::Target::Draft(Box::new(rule)), cx),
        cx,
    );
}

fn export(id: String, cx: &mut App) {
    let Some(script) = find(&id, cx) else { return };
    let name = scripts::file_name(&script.name);
    let directory = std::env::var_os("HOME").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let picked = cx.prompt_for_new_path(&directory, Some(&name));
    cx.spawn(async move |cx| match picked.await {
        Ok(Ok(Some(path))) => cx.update(|cx| mutations::export_script(id, path, cx)),
        Ok(Err(err)) => cx.update(|cx| report_error("Couldn't show the save panel", err, cx)),
        _ => {}
    })
    .detach();
}

fn import(cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Import".into()),
    });
    cx.spawn(async move |cx| match picked.await {
        Ok(Ok(Some(paths))) => {
            if let Some(path) = paths.into_iter().next() {
                cx.update(|cx| mutations::import_script(path, |s, cx| open(Target::Script(s.id), cx), cx));
            }
        }
        Ok(Err(err)) => cx.update(|cx| report_error("Couldn't show the open panel", err, cx)),
        _ => {}
    })
    .detach();
}

/// The toolbar's Scripts button.
pub fn scripts_button(_: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| ScriptsButton).into()
}

pub struct ScriptsButton;

impl Render for ScriptsButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.tokens();
        Button::new("scripts-button")
            .ghost()
            .small()
            .accessibility_label("Scripts")
            .tooltip(scripts::TOOLBAR_TIP)
            .child(pm_widgets::icon(IconName::FileCode, t.foreground.hsla(), 15.))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenScripts), cx))
    }
}
