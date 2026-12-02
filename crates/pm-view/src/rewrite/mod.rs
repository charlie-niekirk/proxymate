//! The visual rewrite (G9, `lib/rewrite/*.ts`): [`diff`] turns edits into
//! rule actions that patch only what changed, [`session`] is the dialog's
//! model (what a flow offers, the edits, rebuilding a saved rule from its
//! dry run), [`matcher`] the "Applies to" chips, and [`view`] what the
//! dialog shows. The line diff is [`crate::lines`] (shared with G11's
//! Compare).

pub mod diff;
pub mod matcher;
pub mod session;
pub mod view;
