//! The gRPC and Decoded viewers' logic (`lib/proto/decoded.ts` and
//! `BodyViewer/DecodedView.tsx`): badges by pointer, one-line message
//! previews, the summary line, which message a live stream shows, and the
//! "Decode as…" mapping a flow's part gets.

use std::collections::HashMap;

use pm_model::{Badge, BodyPart, DecodedBody, DecodedFormat, Matcher, Pattern, PatternKind, ProtoMapping};

/// A decoded message's badges, grouped by JSON pointer for the tree.
pub fn badge_map(badges: &[Badge]) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for b in badges {
        map.entry(b.pointer.clone()).or_default().push(b.label.clone());
    }
    map
}

/// One line of a message for the list: its JSON squashed, cut at `max`
/// characters.
pub fn preview(json: &str, max: usize) -> String {
    let mut flat = String::with_capacity(json.len().min(max * 2));
    let mut lines = json.split('\n');
    if let Some(first) = lines.next() {
        flat.push_str(first.trim_end());
    }
    for line in lines {
        flat.push(' ');
        flat.push_str(line.trim());
    }
    if flat.chars().count() > max {
        let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

pub fn format_label(format: DecodedFormat) -> &'static str {
    match format {
        DecodedFormat::Grpc => "gRPC",
        DecodedFormat::GrpcWeb => "gRPC-web",
        DecodedFormat::Protobuf => "Protobuf",
        DecodedFormat::MessagePack => "MessagePack",
        DecodedFormat::Cbor => "CBOR",
    }
}

/// "gRPC · 3 messages · shop.v1.Order" (or "· no schema").
pub fn summary(body: &DecodedBody, shown: Option<usize>) -> String {
    let n = body.messages.len();
    let mut s = format!(
        "{} · {n} message{}",
        format_label(body.format),
        if n == 1 { "" } else { "s" }
    );
    if let Some(t) = &body.message_type {
        s.push_str(" · ");
        s.push_str(t);
    } else if shown.and_then(|i| body.messages.get(i)).is_some_and(|m| m.schema_less) {
        s.push_str(" · no schema");
    }
    s
}

/// The message to show: the one picked, else the first of a finished body
/// or the newest of a live one (a stream is followed until a pick).
pub fn shown_index(picked: Option<usize>, count: usize, finished: bool) -> usize {
    match picked {
        Some(p) if p < count => p,
        _ if finished => 0,
        _ => count.saturating_sub(1),
    }
}

/// Whether the message list shows (gRPC, or more than one message).
pub fn lists_messages(grpc: bool, count: usize) -> bool {
    grpc || count > 1
}

/// The host and path of a URL as `new URL(url)` reads them.
fn host_and_path(url: &str) -> Option<(String, String)> {
    let rest = url.split_once("://")?.1;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let host = if authority.starts_with('[') {
        authority.find(']').map_or(authority, |i| &authority[..=i])
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    let tail = &rest[end..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path = match &tail[..path_end] {
        "" => "/",
        p => p,
    };
    Some((host.to_ascii_lowercase(), path.to_owned()))
}

/// The matcher "Decode as…" saves: this flow's host and path, exactly.
pub fn flow_matcher(url: &str) -> Option<Matcher> {
    let (host, path) = host_and_path(url)?;
    Some(Matcher {
        host: Some(Pattern {
            kind: PatternKind::Exact,
            value: host,
            case_insensitive: true,
        }),
        path: Some(Pattern {
            kind: PatternKind::Exact,
            value: path,
            case_insensitive: false,
        }),
        ..Matcher::default()
    })
}

/// The mapping that applies to this flow's part, as "Decode as…" set it.
pub fn mapping_for<'a>(mappings: &'a [ProtoMapping], url: &str, part: BodyPart) -> Option<&'a ProtoMapping> {
    let m = flow_matcher(url)?;
    let value = |p: &Option<Pattern>| p.as_ref().map(|p| p.value.clone());
    mappings.iter().find(|x| {
        x.part == Some(part) && value(&x.matcher.host) == value(&m.host) && value(&x.matcher.path) == value(&m.path)
    })
}

/// `mappings` with this flow's part decoding as `message_type` (or as its
/// default, with `None`). A new mapping takes `id`.
pub fn with_mapping(
    mappings: &[ProtoMapping],
    url: &str,
    part: BodyPart,
    message_type: Option<&str>,
    id: &str,
) -> Vec<ProtoMapping> {
    let current = mapping_for(mappings, url, part);
    let mut rest: Vec<ProtoMapping> = mappings
        .iter()
        .filter(|m| !current.is_some_and(|c| std::ptr::eq(*m, c)))
        .cloned()
        .collect();
    if let (Some(t), Some(matcher)) = (message_type, flow_matcher(url)) {
        rest.push(ProtoMapping {
            id: current.map_or_else(|| id.to_owned(), |c| c.id.clone()),
            matcher,
            part: Some(part),
            message_type: t.to_owned(),
        });
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_badges_by_pointer() {
        let badge = |p: &str, l: &str| Badge {
            pointer: p.into(),
            label: l.into(),
        };
        let map = badge_map(&[
            badge("/7", "key: int"),
            badge("/7", "ext 5"),
            badge("", "1 unknown field"),
        ]);
        assert_eq!(map["/7"], ["key: int", "ext 5"]);
        assert_eq!(map[""], ["1 unknown field"]);
    }

    #[test]
    fn previews_messages_on_one_line() {
        assert_eq!(
            preview("{\n  \"a\": 1,\n  \"b\": [\n    2\n  ]\n}", 120),
            "{ \"a\": 1, \"b\": [ 2 ] }"
        );
        assert_eq!(preview(&"x".repeat(200), 10).chars().count(), 10);
    }

    #[test]
    fn sets_replaces_and_clears_a_flows_mapping() {
        let url = "https://api.example.com/v1/orders?x=1";
        let list = with_mapping(&[], url, BodyPart::Response, Some("shop.v1.Order"), "m1");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].matcher.host.as_ref().unwrap().value, "api.example.com");
        assert_eq!(list[0].matcher.path.as_ref().unwrap().value, "/v1/orders");
        let list = with_mapping(&list, url, BodyPart::Response, Some("shop.v1.LineItem"), "m2");
        let ids: Vec<_> = list.iter().map(|m| (m.id.as_str(), m.message_type.as_str())).collect();
        assert_eq!(ids, [("m1", "shop.v1.LineItem")]);
        assert!(mapping_for(&list, url, BodyPart::Request).is_none());
        assert!(with_mapping(&list, url, BodyPart::Response, None, "m3").is_empty());
    }

    #[test]
    fn reads_hosts_and_paths_like_url() {
        assert_eq!(
            host_and_path("https://u:p@API.example.com:8443"),
            Some(("api.example.com".into(), "/".into()))
        );
        assert_eq!(
            host_and_path("http://[::1]:9/a/b#c"),
            Some(("[::1]".into(), "/a/b".into()))
        );
        assert_eq!(host_and_path("nonsense"), None);
    }

    #[test]
    fn follows_a_live_stream_until_a_pick() {
        assert_eq!(shown_index(None, 3, true), 0);
        assert_eq!(shown_index(None, 3, false), 2);
        assert_eq!(shown_index(Some(1), 3, false), 1);
        assert_eq!(shown_index(Some(5), 3, true), 0);
        assert_eq!(shown_index(None, 0, false), 0);
        assert!(lists_messages(true, 1));
        assert!(!lists_messages(false, 1));
    }
}
