//! Completions for the [`CodeEditor`](crate::code_editor::CodeEditor)
//! through gpui-kit's LSP-shaped `CompletionProvider` (G10: the Scripts
//! window's editor, `ScriptCodeMirror.tsx`'s `autocompletion`).
//!
//! What to offer comes from a plain function over the text before the
//! cursor on its line ([`Complete`], e.g. `pm_view::scripts::complete`),
//! so the logic is tested without gpui. Each item replaces the word being
//! typed (an LSP text edit over it: gpui-kit's own fallback would replace
//! the `.` that opened the menu). gpui-kit's editor has no snippet
//! placeholders, so a snippet goes in with its `${}` taken out and the
//! editor moves the cursor there right after (see
//! [`Completer::take_snippet`]).

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::Result;
use gpui_kit::base::input::{CompletionProvider, Rope, RopeExt as _};
use gpui_kit::{App, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, Range, TextEdit,
};
use pm_view::scripts::{CompletionKind, Completions};

/// What to complete at the end of `before` (the cursor's line up to the
/// cursor); `explicit` when asked for (⌃Space) rather than typed.
pub type Complete = Rc<dyn Fn(&str, bool) -> Option<Completions>>;
/// Whether typing `typed` opens the list.
pub type Trigger = Rc<dyn Fn(&str) -> bool>;

/// A snippet offered by the list just shown: its text, and where its
/// cursor goes (bytes into the text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snippet {
    pub text: String,
    pub cursor: usize,
}

pub struct Completer {
    complete: Complete,
    trigger: Trigger,
    /// The snippets of the last list, for the editor to place the cursor
    /// once one goes in.
    offered: RefCell<Vec<Snippet>>,
}

impl Completer {
    pub fn new(complete: Complete, trigger: Trigger) -> Completer {
        Completer {
            complete,
            trigger,
            offered: RefCell::new(Vec::new()),
        }
    }

    /// The snippets the last list offered (cleared): after an edit, the
    /// editor checks whether the text before the cursor now ends with one.
    pub fn take_snippet(&self, before: &str) -> Option<usize> {
        let offered = std::mem::take(&mut *self.offered.borrow_mut());
        offered
            .into_iter()
            .find(|s| before.ends_with(&s.text))
            .map(|s| s.text.len() - s.cursor)
    }

    /// Whether the last list offered a snippet (cheap: checked per edit).
    pub fn has_snippets(&self) -> bool {
        !self.offered.borrow().is_empty()
    }

    /// The list at `offset` of `text`, as LSP items (also for tests).
    pub fn items(&self, text: &Rope, offset: usize, explicit: bool) -> Vec<CompletionItem> {
        let point = text.offset_to_point(offset);
        let line_start = offset - point.column;
        let before = text.slice(line_start..offset).to_string();
        let Some(list) = (self.complete)(&before, explicit) else {
            self.offered.borrow_mut().clear();
            return Vec::new();
        };
        let range = Range {
            start: text.offset_to_position(line_start + list.from),
            end: text.offset_to_position(offset),
        };
        let mut snippets = Vec::new();
        let items = list
            .items
            .into_iter()
            .enumerate()
            .map(|(i, c)| {
                if let Some(cursor) = c.cursor {
                    snippets.push(Snippet {
                        text: c.insert.clone(),
                        cursor,
                    });
                }
                CompletionItem {
                    label: c.label,
                    kind: Some(match c.kind {
                        CompletionKind::Variable => CompletionItemKind::VARIABLE,
                        CompletionKind::Function => CompletionItemKind::FUNCTION,
                        CompletionKind::Property => CompletionItemKind::PROPERTY,
                        CompletionKind::Snippet => CompletionItemKind::SNIPPET,
                    }),
                    detail: Some(c.detail),
                    // Keeps the order the list chose.
                    sort_text: Some(format!("{i:04}")),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range,
                        new_text: c.insert,
                    })),
                    ..Default::default()
                }
            })
            .collect();
        *self.offered.borrow_mut() = snippets;
        items
    }
}

impl CompletionProvider for Completer {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let explicit = trigger.trigger_kind == CompletionTriggerKind::INVOKED;
        Task::ready(Ok(CompletionResponse::Array(self.items(text, offset, explicit))))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _: &mut App) -> bool {
        (self.trigger)(new_text)
    }
}
