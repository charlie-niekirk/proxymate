//! Everyday workflow (G11, M17's `lib/actions.ts` half and
//! `components/Workflow/*`): the bulk menu of a right-click inside a
//! multi-selection, labels, the Comment… and Add header column… dialogs,
//! Compare (with Mark for Compare), Repeat… and Copy as Code.
//!
//! Bulk actions take the table's selection as a `FlowSelection` (ids, or a
//! whole view with exceptions) and the engine resolves it
//! (`Engine::selected_ids`), never positions. The flow menu gets its items
//! at `flow_menu`'s slots (Copy as Code at `Copy`, Filter by <header> at
//! `Filter`, Repeat… at `Send`, Label, Compare and Comment at `Annotate`),
//! and the bulk menu with `flow_menu::set_bulk`.

pub mod add_column;
pub mod comment;
pub mod compare;
pub mod repeat;

use gpui_kit::{App, AppContext as _, Global};
use pm_model::{CodeLanguage, FlowLabel, FlowSelection, StoreId};
use pm_view::compose::is_sendable;
use pm_view::workflow::{self as view, CODE_LANGUAGES, CURL_MAX};
use pm_widgets::flow_grid::AddHeaderColumn;

use crate::bridge::mutations;
use crate::features::chrome::OpenComment;
use crate::features::clipboard::{copy_later, report_error};
use crate::features::commands;
use crate::features::context_menu::Menu;
use crate::features::documents;
use crate::features::flow_menu::{self, RowContext, Slot};
use crate::features::inspector::actions::{AddFilterTerm, FlowRef};
use crate::features::integration::in_main_window;
use crate::features::replay::ReplaySelection;
use crate::workspace::{SaveKind, Workspace};

/// Copy as Code ▸ <language>.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct CopyFlowCode {
    pub flow: FlowRef,
    pub language: CodeLanguage,
}

/// Repeat… for one flow.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct OpenRepeat {
    pub flow: FlowRef,
}

/// Mark for Compare.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct MarkForCompare {
    pub flow: FlowRef,
}

/// Compare `a` (left) with `b`.
#[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
#[action(namespace = proxymate, no_json)]
pub struct CompareFlows {
    pub a: FlowRef,
    pub b: FlowRef,
}

/// The bulk menu's actions, on a selection of one store.
macro_rules! selection_action {
    ($(#[$doc:meta])* $name:ident { $($field:ident: $ty:ty),* }) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Debug, gpui_kit::Action)]
        #[action(namespace = proxymate, no_json)]
        pub struct $name {
            pub store: StoreId,
            pub selection: FlowSelection,
            $(pub $field: $ty,)*
        }
    };
}

selection_action!(
    /// Label ▸ <colour> (or No label).
    LabelFlows { label: Option<FlowLabel> }
);
selection_action!(
    /// Bulk Pin / Unpin.
    PinFlows { pinned: bool }
);
selection_action!(
    /// Bulk Copy URLs, a line each.
    CopyUrls {}
);
selection_action!(
    /// Bulk Copy as cURL (up to [`CURL_MAX`]), a blank line apart.
    CopyCurls {}
);
selection_action!(
    /// Bulk Compare (exactly two).
    CompareSelected {}
);
selection_action!(
    /// Bulk Export HAR… of the selection.
    ExportSelectionHar {}
);
selection_action!(
    /// Bulk Save Session… of the selection.
    SaveSelectionSession {}
);
selection_action!(
    /// Bulk Delete N Flows.
    DeleteFlows {}
);

gpui_kit::actions!(proxymate, [BulkHeading]);

/// The flow marked for Compare.
#[derive(Default)]
pub struct Marked(pub Option<FlowRef>);

impl Global for Marked {}

pub fn marked(cx: &App) -> Option<FlowRef> {
    cx.try_global::<Marked>().and_then(|m| m.0)
}

pub fn register(cx: &mut App) {
    cx.on_action(|a: &CopyFlowCode, cx| copy_code(a.flow, a.language, cx));
    cx.on_action(|a: &OpenRepeat, cx| {
        let flow = a.flow;
        in_main_window(cx, move |window, cx| repeat::open(flow, window, cx));
    });
    cx.on_action(|a: &MarkForCompare, cx| cx.set_global(Marked(Some(a.flow))));
    cx.on_action(|a: &CompareFlows, cx| {
        cx.set_global(Marked(None));
        let (a, b) = (a.a, a.b);
        in_main_window(cx, move |window, cx| compare::open(a, b, window, cx));
    });
    cx.on_action(|a: &OpenComment, cx| {
        comment::open(
            FlowRef {
                store: a.store,
                id: a.id,
            },
            cx,
        )
    });
    cx.on_action(|_: &AddHeaderColumn, cx| in_main_window(cx, add_column::open));
    cx.on_action(|a: &LabelFlows, cx| mutations::label_flows(a.store, a.selection.clone(), a.label, cx));
    cx.on_action(|a: &PinFlows, cx| mutations::pin_flows(a.store, a.selection.clone(), a.pinned, cx));
    cx.on_action(|a: &CopyUrls, cx| crate::features::inspector::actions::copy_urls(a.store, a.selection.clone(), cx));
    cx.on_action(|a: &CopyCurls, cx| copy_curls(a.store, a.selection.clone(), cx));
    cx.on_action(|a: &CompareSelected, cx| compare_selection(a.store, a.selection.clone(), cx));
    cx.on_action(|a: &ExportSelectionHar, cx| save_selection(SaveKind::Har, a.store, a.selection.clone(), cx));
    cx.on_action(|a: &SaveSelectionSession, cx| save_selection(SaveKind::Session, a.store, a.selection.clone(), cx));
    cx.on_action(|a: &DeleteFlows, cx| delete(a.store, a.selection.clone(), cx));
    cx.on_action(|_: &BulkHeading, _| {});

    flow_menu::extend(Slot::Copy, copy_items, cx);
    flow_menu::extend(Slot::Filter, filter_items, cx);
    flow_menu::extend(Slot::Send, send_items, cx);
    flow_menu::extend(Slot::Annotate, annotate_items, cx);
    flow_menu::set_bulk(bulk_menu, cx);
    register_commands(cx);
}

fn focused(cx: &App) -> Option<FlowRef> {
    crate::features::inspector::focused(cx).map(|(store, id)| FlowRef { store, id })
}

/// The table's store, selection and how many flows it names.
pub fn selection(cx: &App) -> Option<(StoreId, FlowSelection, usize)> {
    let table = crate::features::flow_table::first(cx)?;
    let t = table.read(cx);
    let grid = t.grid().read(cx);
    let count = grid.selection_count();
    (count > 0).then(|| (t.store(), grid.flow_selection(), count))
}

fn selected_count(cx: &App) -> usize {
    selection(cx).map_or(0, |(_, _, n)| n)
}

fn register_commands(cx: &mut App) {
    for (language, id, _) in CODE_LANGUAGES {
        commands::add(
            &format!("copy-code-{id}"),
            |cx| focused(cx).is_some(),
            move |_, cx| {
                if let Some(flow) = focused(cx) {
                    copy_code(flow, language, cx);
                }
            },
            cx,
        );
    }
    commands::add(
        "repeat",
        |cx| focused(cx).is_some(),
        |window, cx| {
            if let Some(flow) = crate::features::replay::sendable_focus(cx) {
                repeat::open(flow, window, cx);
            }
        },
        cx,
    );
    commands::add(
        "compare",
        |cx| selected_count(cx) == 2,
        |_, cx| {
            if let Some((store, selection, _)) = selection(cx) {
                compare_selection(store, selection, cx);
            }
        },
        cx,
    );
    commands::add(
        "comment",
        |cx| focused(cx).is_some(),
        |_, cx| {
            if let Some(flow) = focused(cx) {
                comment::open(flow, cx);
            }
        },
        cx,
    );
    for label in FlowLabel::ALL {
        commands::add(
            &format!("label-{}", view::label_id(label)),
            |cx| selected_count(cx) > 0,
            move |_, cx| label_selection(Some(label), cx),
            cx,
        );
    }
    commands::add(
        "label-none",
        |cx| selected_count(cx) > 0,
        |_, cx| label_selection(None, cx),
        cx,
    );
    commands::add("add-header-column", commands::always, add_column::open, cx);
}

/// Labels the table's selection (the palette's "Label selected flows …").
pub fn label_selection(label: Option<FlowLabel>, cx: &mut App) {
    if let Some((store, selection, _)) = selection(cx) {
        mutations::label_flows(store, selection, label, cx);
    }
}

/// Copy as Code: the engine renders the request in `language`.
pub fn copy_code(flow: FlowRef, language: CodeLanguage, cx: &mut App) {
    let Some(engine) = Workspace::global(cx).and_then(|w| w.read(cx).engine().cloned()) else {
        return;
    };
    copy_later(
        move || {
            engine
                .code_snippet(flow.store, flow.id, language)
                .map(Some)
                .map_err(|e| e.to_string())
        },
        view::code_what(language),
        cx,
    );
}

/// The selected requests as cURL commands, a blank line apart (at most
/// [`CURL_MAX`]; flows that can't be one are left out).
pub fn copy_curls(store: StoreId, selection: FlowSelection, cx: &mut App) {
    let Some(engine) = Workspace::global(cx).and_then(|w| w.read(cx).engine().cloned()) else {
        return;
    };
    copy_later(
        move || {
            let ids = engine.selected_ids(store, &selection).map_err(|e| e.to_string())?;
            if ids.len() > CURL_MAX {
                return Err(view::curl_too_many());
            }
            let commands: Vec<String> = ids
                .into_iter()
                .filter_map(|id| engine.curl_command(store, id).ok())
                .collect();
            Ok(Some(commands.join("\n\n")))
        },
        "cURL commands",
        cx,
    );
}

/// Compare: the two selected flows, the older on the left.
pub fn compare_selection(store: StoreId, selection: FlowSelection, cx: &mut App) {
    let Some(engine) = Workspace::global(cx).and_then(|w| w.read(cx).engine().cloned()) else {
        // No engine (tests): ids name themselves.
        if let FlowSelection::Ids { ids } = &selection {
            open_compare_of(store, ids, cx);
        }
        return;
    };
    let task = cx.background_spawn(async move { engine.selected_ids(store, &selection) });
    cx.spawn(async move |cx| {
        let ids = task.await;
        cx.update(|cx| match ids {
            Ok(ids) => open_compare_of(store, &ids, cx),
            Err(err) => report_error("Compare failed", err, cx),
        });
    })
    .detach();
}

fn open_compare_of(store: StoreId, ids: &[pm_model::FlowId], cx: &mut App) {
    match view::compare_order(ids) {
        Some((a, b)) => {
            let (a, b) = (FlowRef { store, id: a }, FlowRef { store, id: b });
            in_main_window(cx, move |window, cx| compare::open(a, b, window, cx));
        }
        None => report_error(view::CANT_COMPARE.0, view::CANT_COMPARE.1, cx),
    }
}

fn save_selection(kind: SaveKind, store: StoreId, selection: FlowSelection, cx: &mut App) {
    documents::with_workspace(cx, |w, cx| w.set_store(store, cx));
    documents::save(kind, Some(selection), cx);
}

fn delete(store: StoreId, selection: FlowSelection, cx: &mut App) {
    let table = crate::features::flow_table::first(cx).filter(|t| t.read(cx).store() == store);
    mutations::remove_flows(
        store,
        selection,
        move |n, cx| {
            if n > 0
                && let Some(table) = table
            {
                let grid = table.read(cx).grid().clone();
                grid.update(cx, |g, cx| g.select(None, cx));
            }
            if let Some(title) = view::deleted_toast(n) {
                crate::features::clipboard::success(&title, None, cx);
            }
        },
        cx,
    );
}

// ---- Menus ----

/// "Copy as Code ▸" (off for tunnels and WebSockets).
pub fn copy_items(ctx: &RowContext, _: &App) -> Menu {
    let flow = ctx.flow();
    let off = ctx.is_connect() || ctx.is_websocket();
    let languages = CODE_LANGUAGES.iter().fold(Menu::new(), |m, (language, _, label)| {
        let action = CopyFlowCode {
            flow,
            language: *language,
        };
        if off {
            m.disabled(*label, action)
        } else {
            m.item(*label, action)
        }
    });
    Menu::new().submenu("Copy as Code", languages)
}

/// "Filter by <header>" on a header column's cell with a value.
pub fn filter_items(ctx: &RowContext, _: &App) -> Menu {
    let Some(column) = &ctx.column else {
        return Menu::new();
    };
    let (pm_view::columns::ColumnId::Header(h), Some(index)) = (&column.id, column.header) else {
        return Menu::new();
    };
    let Some(Some(value)) = ctx.row.24.get(index) else {
        return Menu::new();
    };
    let key = match h.part {
        pm_model::BodyPart::Request => "reqheader",
        pm_model::BodyPart::Response => "resheader",
    };
    let term = format!("{key}:\"{}: {}\"", h.name, value.replace('"', ""));
    Menu::new().item(format!("Filter by {}", h.name), AddFilterTerm { term: term.into() })
}

/// "Repeat…" (off for tunnels and WebSockets).
pub fn send_items(ctx: &RowContext, _: &App) -> Menu {
    let flow = ctx.flow();
    if is_sendable(&ctx.row.3, ctx.row.2) {
        Menu::new().item("Repeat…", OpenRepeat { flow })
    } else {
        Menu::new().disabled("Repeat…", OpenRepeat { flow })
    }
}

/// "Label ▸" for `selection`: the six colours (✓ on `current`), No label.
pub fn label_menu(store: StoreId, selection: FlowSelection, current: Option<FlowLabel>) -> Menu {
    let menu = FlowLabel::ALL.into_iter().fold(Menu::new(), |m, label| {
        m.check(
            view::label_name(label),
            current == Some(label),
            LabelFlows {
                store,
                selection: selection.clone(),
                label: Some(label),
            },
        )
    });
    let none = LabelFlows {
        store,
        selection,
        label: None,
    };
    let menu = menu.separator();
    if current.is_some() {
        menu.item(view::NO_LABEL, none)
    } else {
        menu.disabled(view::NO_LABEL, none)
    }
}

/// Label ▸, Mark for Compare, Compare with Marked, Comment….
pub fn annotate_items(ctx: &RowContext, cx: &App) -> Menu {
    let flow = ctx.flow();
    let ids = FlowSelection::Ids { ids: vec![flow.id] };
    let mut menu = Menu::new()
        .submenu("Label", label_menu(ctx.store, ids, ctx.row.22))
        .item("Mark for Compare", MarkForCompare { flow });
    if let Some(mark) = marked(cx).filter(|m| *m != flow) {
        menu = menu.item(
            view::compare_with_title(mark.id, mark.store != flow.store),
            CompareFlows { a: mark, b: flow },
        );
    }
    menu.item(
        view::comment_item(ctx.row.23.is_some()),
        OpenComment {
            store: flow.store,
            id: flow.id,
        },
    )
}

/// The menu of a right-click inside a multi-selection: bulk actions on
/// all of it (`BulkMenu`).
pub fn bulk_menu(store: StoreId, selection: FlowSelection, count: usize, _: &App) -> Menu {
    let s = || selection.clone();
    let compare = CompareSelected { store, selection: s() };
    let menu = Menu::new()
        .disabled(view::selected_title(count), BulkHeading)
        .item("Copy URLs", CopyUrls { store, selection: s() })
        .item("Copy as cURL", CopyCurls { store, selection: s() })
        .separator()
        .item("Replay in Order", ReplaySelection);
    let menu = if count == 2 {
        menu.item("Compare", compare)
    } else {
        menu.disabled("Compare", compare)
    };
    menu.separator()
        .item(
            "Pin",
            PinFlows {
                store,
                selection: s(),
                pinned: true,
            },
        )
        .item(
            "Unpin",
            PinFlows {
                store,
                selection: s(),
                pinned: false,
            },
        )
        .submenu("Label", label_menu(store, s(), None))
        .separator()
        .item("Export HAR…", ExportSelectionHar { store, selection: s() })
        .item("Save Session…", SaveSelectionSession { store, selection: s() })
        .separator()
        .item(view::delete_title(count), DeleteFlows { store, selection: s() })
}
