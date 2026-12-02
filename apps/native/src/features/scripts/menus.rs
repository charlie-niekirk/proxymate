//! The Scripts window's menus, built from state (one builder per list):
//! a script row's, "New script"'s templates, the console's and the Test
//! tab's copies; the flow menu's "Script ›"; and a script failure badge's.
//! Entries dispatch the actions in [`super`] or copy.

use gpui_kit::SharedString;
use pm_core::Engine;
use pm_model::{ConsoleEntry, Script, ScriptIssue, ScriptKind, ScriptTestResult};
use pm_view::scripts;

use super::{
    ClearScriptConsole, DeleteScript, DuplicateScript, ExportScript, NewScriptForFlow, NewScriptFromTemplate,
    OpenScript, RuleForScript, SetScriptEnabled, ShowConsoleFlow,
};
use crate::features::context_menu::Menu;
use crate::features::flow_menu::RowContext;

fn id(s: &str) -> SharedString {
    s.to_owned().into()
}

/// The flow menu's "Script ›" (`FlowContextMenu.tsx`): a new script of a
/// kind, named after the flow. Off for tunnels.
pub fn flow_scripts(ctx: &RowContext, _: &gpui_kit::App) -> Menu {
    let flow = ctx.flow();
    if ctx.is_connect() {
        // A tunnel has nothing to script: the submenu shows, off.
        return Menu::new().disabled(
            "Script",
            NewScriptForFlow {
                flow,
                kind: ScriptKind::View,
            },
        );
    }
    let sub = [
        ("New view script…", ScriptKind::View),
        ("New rewrite script…", ScriptKind::Rewrite),
        ("New mock script…", ScriptKind::Mock),
    ]
    .into_iter()
    .fold(Menu::new(), |m, (label, kind)| {
        m.item(label, NewScriptForFlow { flow, kind })
    });
    Menu::new().submenu("Script", sub)
}

/// "New script": the templates by kind, each "Name — description".
pub fn templates() -> Menu {
    let mut menu = Menu::new();
    for (i, kind) in scripts::KIND_ORDER.into_iter().enumerate() {
        if i > 0 {
            menu = menu.separator();
        }
        menu = menu.disabled(
            scripts::kind_label(kind),
            NewScriptFromTemplate {
                template: SharedString::default(),
            },
        );
        for t in Engine::script_templates().iter().filter(|t| t.kind == kind) {
            menu = menu.item(
                format!("{} — {}", t.name, t.description),
                NewScriptFromTemplate { template: id(t.id) },
            );
        }
    }
    menu
}

/// A script row's menu: what the form's buttons do, plus copies.
/// `flow`: a flow is selected in the table (Create rule needs one).
pub fn script_row(script: &Script, flow: bool) -> Menu {
    let sid = id(&script.id);
    let menu = Menu::new()
        .item("Open", OpenScript { id: sid.clone() })
        .item(
            if script.enabled { "Disable" } else { "Enable" },
            SetScriptEnabled {
                id: sid.clone(),
                enabled: !script.enabled,
            },
        )
        .item("Duplicate", DuplicateScript { id: sid.clone() });
    let menu = if script.kind == ScriptKind::View {
        menu
    } else if flow {
        menu.item("Create rule for selected flow…", RuleForScript { id: sid.clone() })
    } else {
        menu.disabled("Create rule for selected flow…", RuleForScript { id: sid.clone() })
    };
    menu.item("Export…", ExportScript { id: sid.clone() })
        .separator()
        .copy("Copy name", script.name.clone(), "script name")
        .copy("Copy source", script.source.clone(), "source")
        .separator()
        .item("Delete", DeleteScript { id: sid })
}

/// Right-click on the console: the line under the pointer (copy its
/// message or line, show its flow), then copy all and clear.
pub fn console(entries: &[&ConsoleEntry], entry: Option<&ConsoleEntry>, selected: Option<String>, clear: bool) -> Menu {
    let mut menu = Menu::new().selection(selected);
    if let Some(e) = entry {
        menu =
            menu.copy("Copy message", e.message.clone(), "message")
                .copy("Copy line", scripts::console_line(e), "line");
        if let Some(flow) = e.flow_id {
            menu = menu.item(
                format!("Show flow {}", scripts::flow_label(flow)),
                ShowConsoleFlow { id: flow },
            );
        }
        menu = menu.separator();
    }
    let all: Vec<String> = entries.iter().map(|e| scripts::console_line(e)).collect();
    menu = if all.is_empty() {
        menu.disabled(
            "Copy all",
            crate::features::clipboard::CopyText {
                text: SharedString::default(),
                what: "console".into(),
            },
        )
    } else {
        menu.copy("Copy all", all.join("\n"), "console")
    };
    if clear {
        menu = menu.item("Clear console", ClearScriptConsole);
    }
    menu
}

/// The Test tab's copies: a side's lines (`before`/`after`), the mocked
/// message and its body, the error.
pub fn test_result(result: &ScriptTestResult, what: &str) -> Option<Menu> {
    let lines = |head: Vec<String>, body: Option<&str>| scripts::message_lines(head, body).join("\n");
    Some(match what {
        "error" => Menu::new().copy("Copy error", result.error.clone()?, "error"),
        "request-before" => {
            let text = lines(
                scripts::request_lines(result.request_before.as_ref()?),
                result.request_body_before.as_deref(),
            );
            Menu::new().copy("Copy request before", text, "request before")
        }
        "request-after" => {
            let text = lines(
                scripts::request_lines(result.request.as_ref()?),
                result.request_body.as_deref(),
            );
            Menu::new().copy("Copy request after", text, "request after")
        }
        "response-before" => {
            let text = lines(
                scripts::response_lines(result.response_before.as_ref()?),
                result.response_body_before.as_deref(),
            );
            Menu::new().copy("Copy response before", text, "response before")
        }
        "response-after" => {
            let text = lines(
                scripts::response_lines(result.response.as_ref()?),
                result.response_body.as_deref(),
            );
            Menu::new().copy("Copy response after", text, "response after")
        }
        "mocked" => {
            let head = scripts::response_lines(result.response.as_ref()?).join("\n");
            let body = result.response_body.clone();
            let whole = match &body {
                Some(b) if !b.is_empty() => format!("{head}\n\n{b}"),
                _ => head,
            };
            let menu = Menu::new().copy("Copy mocked response", whole, "mocked response");
            match body {
                Some(b) => menu.copy("Copy body", b, "body"),
                None => menu,
            }
        }
        _ => return None,
    })
}

/// A script failure badge's menu (`RuleBadges.tsx`): the error, the
/// script's name, Open script.
pub fn issue(issue: &ScriptIssue) -> Menu {
    Menu::new()
        .copy("Copy error", issue.message.clone(), "error")
        .copy("Copy script name", issue.script_name.clone(), "script name")
        .separator()
        .item(
            "Open script",
            OpenScript {
                id: id(&issue.script_id),
            },
        )
}
