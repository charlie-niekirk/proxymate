//! One side's body in the Rewrite window (`Rewrite/BodyPane.tsx`,
//! `useBody.ts`): a JSON tree (G8's JsonEditor, tinted against the flow's
//! body, with GraphQL variables shown as their own tree), form fields
//! (G8's KvEditor), or text (replace it with G4's code editor, or find and
//! replace pairs). JSON and form bodies offer "Replace whole body", which
//! sends one body instead of patches.

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{App, AppContext as _, Context, Entity, Subscription, Window};
use pm_model::Phase;
use pm_view::json::doc::{Id, Node};
use pm_view::json::editor::JsonEditorModel;
use pm_view::kv::KvOptions;
use pm_view::rewrite::session::{BodyEdit, BodySource, FindPair, TextMode, Via};
use pm_widgets::json_editor::{self, JsonEditor};
use pm_widgets::kv_editor::{KvChanged, KvEditor};

use super::window::RewriteEditor;
use crate::features::editing::{BodyChanged, BodyEditor, BodyInit, menus};

/// A find/replace row's inputs.
pub struct PairRow {
    pub find: Entity<InputState>,
    pub replace: Entity<InputState>,
}

pub enum SideBody {
    None {
        note: Option<String>,
    },
    /// JSON, or GraphQL variables (`graphql`: where they were found).
    Tree {
        editor: Entity<JsonEditor>,
        whole: bool,
        graphql: Option<Via>,
    },
    Form {
        rows: Entity<KvEditor>,
        whole: bool,
    },
    Text {
        note: Option<String>,
        mode: TextMode,
        replace: Entity<BodyEditor>,
        pairs: Vec<PairRow>,
    },
}

fn pair_row(
    side: Phase,
    pair: &FindPair,
    id: usize,
    subs: &mut Vec<Subscription>,
    window: &mut Window,
    cx: &mut Context<RewriteEditor>,
) -> PairRow {
    let input = |value: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<RewriteEditor>| {
        cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(value.to_owned())
        })
    };
    let find = input(&pair.find, "find", window, cx);
    let replace = input(&pair.replace, "replace with", window, cx);
    for state in [&find, &replace] {
        subs.push(
            cx.subscribe_in(state, window, move |this, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::Change) {
                    this.pairs_changed(side, id, window, cx);
                }
            }),
        );
    }
    PairRow { find, replace }
}

/// A blank find/replace row (after the last one was filled).
pub(super) fn blank_pair_row(
    side: Phase,
    id: usize,
    subs: &mut Vec<Subscription>,
    window: &mut Window,
    cx: &mut Context<RewriteEditor>,
) -> PairRow {
    pair_row(side, &FindPair::default(), id, subs, window, cx)
}

impl SideBody {
    /// The editor for `source`, starting from `edit` (a saved rule's edits,
    /// or none).
    pub fn new(
        side: Phase,
        source: &BodySource,
        edit: &BodyEdit,
        content_type: Option<&str>,
        subs: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<RewriteEditor>,
    ) -> SideBody {
        let prefix = format!("rewrite-{}", pm_view::rules::phase_id(side));
        let prefix = prefix.as_str();
        let tree = |root: &Arc<Node>,
                    original: &Arc<Node>,
                    label: &str,
                    subs: &mut Vec<Subscription>,
                    window: &mut Window,
                    cx: &mut Context<RewriteEditor>| {
            let model = JsonEditorModel::new(root.clone(), Some(original.clone()));
            let id = format!("{prefix}-tree");
            let label = label.to_owned();
            let editor = cx.new(|cx| {
                JsonEditor::new(id, label, model, window, cx)
                    .on_menu(|req, window, cx| menus::json_row(&req.spec).show(req.position, window, cx))
            });
            subs.push(
                cx.subscribe_in(&editor, window, |this, _, _: &json_editor::Changed, _, cx| {
                    this.changed(cx)
                }),
            );
            editor
        };
        match (source, edit) {
            (BodySource::Json { doc, .. }, BodyEdit::Json { doc: root, whole }) => SideBody::Tree {
                editor: tree(root, doc, "Body", subs, window, cx),
                whole: *whole,
                graphql: None,
            },
            (BodySource::GraphQl { vars, via, .. }, BodyEdit::GraphQl { vars: root, whole }) => SideBody::Tree {
                editor: tree(root, vars, "GraphQL variables", subs, window, cx),
                whole: *whole,
                graphql: Some(*via),
            },
            (BodySource::Form { rows: original, .. }, BodyEdit::Form { rows, whole }) => {
                let (rows, original) = (rows.clone(), original.clone());
                let id = format!("{prefix}-form");
                let editor = cx.new(|cx| {
                    KvEditor::new(
                        id,
                        rows,
                        original,
                        KvOptions {
                            repeated_read_only: true,
                            names_locked: true,
                            ..Default::default()
                        },
                        cx,
                    )
                    .add_label("Field")
                    .on_menu(|req, window, cx| menus::removed_row(&req.row).show(req.position, window, cx))
                });
                subs.push(cx.subscribe_in(&editor, window, |this, _, _: &KvChanged, _, cx| this.changed(cx)));
                SideBody::Form {
                    rows: editor,
                    whole: *whole,
                }
            }
            (BodySource::Text { note, .. }, BodyEdit::Text { text, mode, pairs }) => {
                let init = BodyInit {
                    text: text.clone(),
                    original: None,
                    language: pm_view::compose::language_for(content_type),
                    read_only: false,
                };
                let id = format!("{prefix}-text");
                let replace = cx.new(|cx| BodyEditor::new(id, "Body", init, window, cx));
                subs.push(cx.subscribe_in(&replace, window, |this, _, _: &BodyChanged, _, cx| this.changed(cx)));
                let mut rows: Vec<PairRow> = pairs
                    .iter()
                    .enumerate()
                    .map(|(i, p)| pair_row(side, p, i, subs, window, cx))
                    .collect();
                rows.push(pair_row(side, &FindPair::default(), rows.len(), subs, window, cx));
                SideBody::Text {
                    note: note.clone(),
                    mode: *mode,
                    replace,
                    pairs: rows,
                }
            }
            (BodySource::None { note }, _) => SideBody::None { note: note.clone() },
            // A source and an edit of different kinds can't come from one
            // load; show nothing to edit rather than lose the source.
            _ => SideBody::None { note: None },
        }
    }

    /// The edit this body adds up to.
    pub fn edit(&self, cx: &App) -> BodyEdit {
        match self {
            SideBody::None { .. } => BodyEdit::None,
            SideBody::Tree {
                editor,
                whole,
                graphql: None,
            } => BodyEdit::Json {
                doc: editor.read(cx).root().clone(),
                whole: *whole,
            },
            SideBody::Tree { editor, whole, .. } => BodyEdit::GraphQl {
                vars: editor.read(cx).root().clone(),
                whole: *whole,
            },
            SideBody::Form { rows, whole } => BodyEdit::Form {
                rows: rows.read(cx).rows().to_vec(),
                whole: *whole,
            },
            SideBody::Text {
                mode, replace, pairs, ..
            } => BodyEdit::Text {
                text: replace.read(cx).text().to_owned(),
                mode: *mode,
                pairs: pairs
                    .iter()
                    .map(|p| FindPair {
                        find: p.find.read(cx).value().to_string(),
                        replace: p.replace.read(cx).value().to_string(),
                    })
                    .filter(|p| !p.find.is_empty() || !p.replace.is_empty())
                    .collect(),
            },
        }
    }

    /// "Replace whole body" (JSON, variables in a body, and forms).
    pub fn whole(&self) -> Option<bool> {
        match self {
            SideBody::Tree {
                whole,
                graphql: None | Some(Via::Body),
                ..
            }
            | SideBody::Form { whole, .. } => Some(*whole),
            _ => None,
        }
    }

    pub fn set_whole(&mut self, on: bool) -> bool {
        match self {
            SideBody::Tree {
                whole,
                graphql: None | Some(Via::Body),
                ..
            }
            | SideBody::Form { whole, .. } => {
                let changed = *whole != on;
                *whole = on;
                changed
            }
            _ => false,
        }
    }

    pub fn tree(&self) -> Option<&Entity<JsonEditor>> {
        match self {
            SideBody::Tree { editor, .. } => Some(editor),
            _ => None,
        }
    }

    pub fn form(&self) -> Option<&Entity<KvEditor>> {
        match self {
            SideBody::Form { rows, .. } => Some(rows),
            _ => None,
        }
    }

    /// Badges the tree's arrays a save sets as a whole.
    pub fn set_replaced(&self, ids: &HashSet<Id>, cx: &mut App) {
        if let SideBody::Tree { editor, .. } = self {
            editor.update(cx, |e, cx| e.set_replaced(ids.clone(), cx));
        }
    }

    /// The kind, for the dev remote's answers.
    pub fn kind(&self) -> &'static str {
        match self {
            SideBody::None { .. } => "none",
            SideBody::Tree { graphql: None, .. } => "json",
            SideBody::Tree { .. } => "graphql",
            SideBody::Form { .. } => "form",
            SideBody::Text { .. } => "text",
        }
    }
}
