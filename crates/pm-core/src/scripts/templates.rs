//! The Scripts window's templates: plain `.js` files in `templates/`, so
//! the engine's tests run them (`tests::templates_run`), the native app
//! embeds them, and the Tauri UI imports the same files raw
//! (`ui/src/lib/scripts.ts` keeps their names and descriptions for itself).

use pm_model::ScriptKind;

use crate::Engine;

/// A starting point for a new script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ScriptKind,
    pub description: &'static str,
    pub source: &'static str,
}

/// Every template, view scripts first, then rewrites, then mocks (the
/// Tauri UI's `TEMPLATES`, in its order).
pub const TEMPLATES: &[ScriptTemplate] = &[
    ScriptTemplate {
        id: "decode-base64-json",
        name: "Decode base64 JSON field",
        kind: ScriptKind::View,
        description: "Finds string fields that hold base64-encoded JSON and shows them decoded.",
        source: include_str!("templates/decode-base64-json.js"),
    },
    ScriptTemplate {
        id: "decode-jwt",
        name: "Decode JWT",
        kind: ScriptKind::View,
        description: "Decodes JSON Web Tokens in the Authorization header and in body fields.",
        source: include_str!("templates/decode-jwt.js"),
    },
    ScriptTemplate {
        id: "add-header",
        name: "Add a header",
        kind: ScriptKind::Rewrite,
        description: "Adds a request header (and shows how to change the response).",
        source: include_str!("templates/add-header.js"),
    },
    ScriptTemplate {
        id: "modify-json",
        name: "Modify a JSON field",
        kind: ScriptKind::Rewrite,
        description: "Changes a field of a JSON response.",
        source: include_str!("templates/modify-json.js"),
    },
    ScriptTemplate {
        id: "websocket-messages",
        name: "Rewrite WebSocket messages",
        kind: ScriptKind::Rewrite,
        description: "Changes JSON messages from the server and drops the client's heartbeats.",
        source: include_str!("templates/websocket-messages.js"),
    },
    ScriptTemplate {
        id: "mock-json",
        name: "Mock JSON",
        kind: ScriptKind::Mock,
        description: "Answers with JSON built from the request.",
        source: include_str!("templates/mock-json.js"),
    },
];

impl Engine {
    /// The script templates (no engine needed: views render them in tests).
    pub fn script_templates() -> &'static [ScriptTemplate] {
        TEMPLATES
    }

    /// `proxymate.d.ts`, the script API (Copy type definitions), without an
    /// engine.
    pub fn script_types() -> &'static str {
        super::TYPE_DEFINITIONS
    }

    /// A template by id.
    pub fn script_template(id: &str) -> Option<&'static ScriptTemplate> {
        TEMPLATES.iter().find(|t| t.id == id)
    }
}
