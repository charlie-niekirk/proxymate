//! The HTML Preview's safe copy of a page (`lib/body/htmlPreview.ts`):
//! every element that only loads or runs something is dropped, every remote
//! URL removed (links keep their place but go to `#`), event handlers and
//! `@import`s go, and a Content-Security-Policy plus a style that disables
//! links lead the head. The native preview renders this copy with no loads
//! of any kind; "Open in browser" opens it, where the CSP stops anything
//! that slipped through.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;

use html5ever::serialize::{SerializeOpts, TraversalScope, serialize};
use html5ever::tendril::TendrilSink as _;
use html5ever::{Attribute, LocalName, QualName, local_name, namespace_url, ns, parse_document};
use markup5ever_rcdom::{Handle, Node, NodeData, RcDom, SerializableHandle};
use regex::Regex;

pub const PREVIEW_CSP: &str =
    "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; media-src data:; form-action 'none'";

/// Attributes that make an element fetch (or, on links, navigate to) a URL.
const URL_ATTRS: [&str; 17] = [
    "src",
    "srcset",
    "href",
    "xlink:href",
    "poster",
    "data",
    "background",
    "action",
    "formaction",
    "ping",
    "lowsrc",
    "imagesrcset",
    "manifest",
    "codebase",
    "archive",
    "longdesc",
    "cite",
];

/// Elements that only load or run things.
const DROP: [&str; 6] = ["script", "noscript", "base", "link", "portal", "applet"];

static IMPORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)@import\b[^;]*;?").expect("a valid pattern"));

fn is_inline(url: &str) -> bool {
    let url = url.trim_start();
    url.is_empty() || url.starts_with('#') || url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
}

fn attr_name(a: &Attribute) -> String {
    match &a.name.prefix {
        Some(p) => format!("{p}:{}", a.name.local).to_ascii_lowercase(),
        None => (*a.name.local).to_ascii_lowercase(),
    }
}

/// Whether `node` only loads or runs something (it is dropped with its
/// subtree).
fn dropped(node: &Handle) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    let local: &str = &name.local;
    if DROP.contains(&local) {
        return true;
    }
    local == "meta"
        && attrs
            .borrow()
            .iter()
            .any(|a| &*a.name.local == "http-equiv" && !a.value.trim().eq_ignore_ascii_case("content-type"))
}

fn clean(node: &Handle) {
    node.children.borrow_mut().retain(|c| !dropped(c));
    if let NodeData::Element {
        name,
        attrs,
        template_contents,
        ..
    } = &node.data
    {
        let link = &*name.local == "a";
        attrs.borrow_mut().retain_mut(|a| {
            let n = attr_name(a);
            if n.starts_with("on") {
                return false;
            }
            if (URL_ATTRS.contains(&n.as_str()) || &*a.name.local == "href") && !is_inline(&a.value) {
                if link && n == "href" {
                    a.value = "#".into();
                    return true;
                }
                return false;
            }
            true
        });
        if &*name.local == "style" {
            for child in node.children.borrow().iter() {
                if let NodeData::Text { contents } = &child.data {
                    let text = contents.borrow().to_string();
                    let replaced = IMPORT.replace_all(&text, "/* @import removed */");
                    if replaced != text {
                        *contents.borrow_mut() = replaced.as_ref().into();
                    }
                }
            }
        }
        if let Some(t) = template_contents.borrow().as_ref() {
            clean(t);
        }
    }
    for child in node.children.borrow().iter() {
        clean(child);
    }
}

fn element(local: LocalName, attrs: Vec<(&str, &str)>, text: Option<&str>) -> Handle {
    let node = Node::new(NodeData::Element {
        name: QualName::new(None, ns!(html), local),
        attrs: RefCell::new(
            attrs
                .into_iter()
                .map(|(k, v)| Attribute {
                    name: QualName::new(None, ns!(), LocalName::from(k)),
                    value: v.into(),
                })
                .collect(),
        ),
        template_contents: RefCell::new(None),
        mathml_annotation_xml_integration_point: false,
    });
    if let Some(text) = text {
        node.children.borrow_mut().push(Node::new(NodeData::Text {
            contents: RefCell::new(text.into()),
        }));
    }
    node
}

fn find(node: &Handle, local: &str) -> Option<Handle> {
    node.children
        .borrow()
        .iter()
        .find(|c| matches!(&c.data, NodeData::Element { name, .. } if &*name.local == local))
        .cloned()
}

fn serialize_children(node: &Handle) -> String {
    let mut out = Vec::new();
    let opts = SerializeOpts {
        traversal_scope: TraversalScope::ChildrenOnly(None),
        ..Default::default()
    };
    let handle: SerializableHandle = Rc::clone(node).into();
    if serialize(&mut out, &handle, opts).is_err() {
        return String::new();
    }
    String::from_utf8(out).unwrap_or_default()
}

/// A page's safe copy, whole (for a browser) and its body alone (for the
/// native renderer, which would show the head's title as text).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preview {
    pub document: String,
    pub body: String,
}

/// The page with nothing that loads or runs, ready to render.
pub fn preview_document(html: &str) -> String {
    preview(html).document
}

/// [`preview_document`] and the cleaned body's contents.
pub fn preview(html: &str) -> Preview {
    let dom = parse_document(RcDom::default(), Default::default()).one(html);
    let document = dom.document.clone();
    clean(&document);
    let html_node = find(&document, "html");
    let body = html_node
        .as_ref()
        .and_then(|h| find(h, "body"))
        .map(|b| serialize_children(&b))
        .unwrap_or_default();
    if let Some(head) = html_node.and_then(|h| find(&h, "head")) {
        let meta = element(
            local_name!("meta"),
            vec![("http-equiv", "Content-Security-Policy"), ("content", PREVIEW_CSP)],
            None,
        );
        let guard = element(
            local_name!("style"),
            Vec::new(),
            Some("a, area { pointer-events: none !important; }"),
        );
        let mut children = head.children.borrow_mut();
        children.insert(0, guard);
        children.insert(0, meta);
    }
    Preview {
        document: serialize_children(&document),
        body,
    }
}

/// The `data:` image a preview may show: its media type and bytes (Base64
/// or percent-encoded).
pub fn data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.trim().strip_prefix("data:").or_else(|| {
        let t = url.trim();
        (t.len() > 5 && t[..5].eq_ignore_ascii_case("data:")).then(|| &t[5..])
    })?;
    let (meta, data) = rest.split_once(',')?;
    let base64 = meta.to_ascii_lowercase().ends_with(";base64");
    let mime = meta.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let bytes = if base64 {
        crate::copy_formats::from_base64(data)?
    } else {
        percent_decode(data)
    };
    Some((mime, bytes))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_the_csp_first_in_the_head_and_keeps_the_doctype() {
        let out = preview_document("<!DOCTYPE html><html><head><title>t</title></head><body>x</body></html>");
        assert!(
            out.starts_with(
                "<!DOCTYPE html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'"
            ),
            "{out}"
        );
        assert!(out.contains("<title>t</title>"));
    }

    #[test]
    fn keeps_quirks_mode_documents_without_a_doctype() {
        assert!(preview_document("<p>hi</p>").starts_with("<html><head><meta"));
    }

    #[test]
    fn removes_every_way_to_load_or_run_something() {
        let out = preview_document(
            r#"<head>
            <meta http-equiv="refresh" content="0; url=http://x/r"><base href="http://x/">
            <meta http-equiv="Content-Type" content="text/html">
            <link rel="stylesheet" href="http://x/s.css"><script src="http://x/a.js"></script>
            <style>@import url("http://x/i.css"); p { color: red }</style>
          </head><body onload="go()">
            <img src="http://x/i.png" srcset="http://x/2x.png 2x"><img src="data:image/png;base64,AA==">
            <iframe src="http://x/f"></iframe><video poster="http://x/p.png"></video><object data="http://x/o"></object>
            <svg><image href="http://x/svg.png"></image><use xlink:href="http://x/u.svg#a"></use></svg>
            <template><img src="http://x/t.png"></template>
            <a href="http://x/link" ping="http://x/ping">link</a><form action="http://x/f"><button formaction="http://x/b">b</button></form>
          </body>"#,
        );
        for gone in ["<script", "<link", "<base", "refresh", "onload", "http://x/"] {
            assert!(!out.contains(gone), "{gone} survived: {out}");
        }
        assert!(out.contains("data:image/png;base64,AA=="));
        assert!(out.contains("http-equiv=\"Content-Type\""));
        assert!(out.contains("<a href=\"#\">link</a>"));
        assert!(out.contains("/* @import removed */ p { color: red }"));
        assert!(out.contains("pointer-events: none"));
    }

    #[test]
    fn keeps_the_body_alone_for_the_native_renderer() {
        let p =
            preview("<html><head><title>T</title></head><body><p onclick=x()>hi <img src=http://x/a.png></p></body>");
        assert_eq!(p.body, "<p>hi <img></p>");
        assert!(p.document.contains("<title>T</title>"));
    }

    #[test]
    fn reads_data_urls() {
        assert_eq!(
            data_url("data:image/png;base64,AAE="),
            Some(("image/png".into(), vec![0, 1]))
        );
        assert_eq!(
            data_url("DATA:image/svg+xml,%3Csvg%3E"),
            Some(("image/svg+xml".into(), b"<svg>".to_vec()))
        );
        assert_eq!(data_url("http://x/a.png"), None);
    }
}
