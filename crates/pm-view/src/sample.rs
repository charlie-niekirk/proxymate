//! A sample flow, its row and its detail, and a WebSocket and an SSE
//! flow with their messages and events (G6): fixtures for tests and offscreen
//! renders, which build the inspector without an engine. Tests change the
//! fields they care about.

use std::sync::Arc;

use pm_model::{
    BodyInfo, CertSummary, ContentKind, FlowDetail, FlowRow, FlowRules, FlowState, FlowSummary, Header, HttpVersion,
    RequestHead, ResponseHead, Scheme, SseEvent, SsePage, Timing, TlsInfo, TlsStatus, Via, WsDirection, WsMessage,
    WsOpcode, WsPage,
};

pub fn header(name: &str, value: &str) -> Header {
    Header {
        name: name.into(),
        value: value.into(),
    }
}

/// `GET https://api.example.com/v1/users?page=2&q=a+b`, 200 OK over h2 from Safari.
pub fn summary() -> FlowSummary {
    FlowSummary {
        id: 3,
        state: FlowState::Completed,
        scheme: Scheme::Https,
        method: Arc::from("GET"),
        host: Arc::from("api.example.com"),
        port: 443,
        path: "/v1/users".into(),
        query: "page=2&q=a+b".into(),
        status: Some(200),
        content_kind: ContentKind::Json,
        client: Some(Arc::from("Safari")),
        started_at_ms: 1_767_225_600_000.0,
        duration_ms: Some(184),
        req_size: 0,
        resp_size: 1536,
        edited: false,
        http_version: HttpVersion::Http2,
        tls: TlsStatus::Intercepted,
        graphql_op: None,
        sent_by: None,
        pinned: false,
        grpc_status: None,
        label: None,
        comment: None,
        extra: Vec::new(),
    }
}

/// The table row of [`summary`].
pub fn row() -> FlowRow {
    row_of(&summary())
}

/// The table row of a summary.
pub fn row_of(f: &FlowSummary) -> FlowRow {
    FlowRow(
        f.id,
        f.state,
        f.scheme,
        f.method.clone(),
        f.host.clone(),
        f.port,
        f.path.clone(),
        f.query.clone(),
        f.status,
        f.content_kind,
        f.client.clone(),
        f.started_at_ms,
        f.duration_ms,
        f.req_size,
        f.resp_size,
        f.edited,
        f.http_version,
        f.tls,
        f.graphql_op.clone(),
        f.sent_by,
        f.pinned,
        f.grpc_status,
        f.label,
        f.comment.clone(),
        f.extra.clone(),
    )
}

fn body(size: u64, kind: ContentKind) -> BodyInfo {
    BodyInfo {
        size,
        captured: size,
        truncated: false,
        encoding: None,
        complete: true,
        kind,
        mime: None,
    }
}

/// The detail of [`summary`]: request and response heads, a TLS leg with a
/// two-certificate chain, timings and a direct route.
pub fn detail() -> FlowDetail {
    FlowDetail {
        id: 3,
        request: RequestHead {
            method: "GET".into(),
            url: "https://api.example.com/v1/users?page=2&q=a+b".into(),
            version: HttpVersion::Http2,
            headers: vec![
                header(":authority", "api.example.com"),
                header("accept", "application/json"),
                header("authorization", "Bearer eyJhbGciOi.payload.sig"),
                header("cookie", "session=abc123; theme=dark"),
                header("user-agent", "Safari/605.1.15"),
            ],
        },
        response: Some(ResponseHead {
            status: 200,
            reason: "OK".into(),
            version: HttpVersion::Http2,
            headers: vec![
                header("content-type", "application/json; charset=utf-8"),
                header("set-cookie", "session=xyz789; Path=/; HttpOnly"),
                header("x-request-id", "req-42"),
            ],
        }),
        request_body: body(0, ContentKind::None),
        response_body: body(1536, ContentKind::Json),
        error: None,
        tls: Some(TlsInfo {
            sni: Some("api.example.com".into()),
            client_alpn: vec!["h2".into(), "http/1.1".into()],
            alpn: Some("h2".into()),
            version: "TLSv1.3".into(),
            cipher: "TLS13_AES_128_GCM_SHA256".into(),
            upstream_verified: true,
            chain: vec![
                CertSummary {
                    subject: "CN=api.example.com".into(),
                    issuer: "CN=Example Issuing CA".into(),
                    serial: "0A:1B:2C".into(),
                    not_before: "2025-06-01T00:00:00Z".into(),
                    not_after: "2026-06-01T00:00:00Z".into(),
                    san: vec!["api.example.com".into(), "*.example.com".into()],
                    sha256: "AB:CD:EF:01".into(),
                },
                CertSummary {
                    subject: "CN=Example Issuing CA".into(),
                    issuer: "CN=Example Root".into(),
                    serial: "05".into(),
                    not_before: "2020-01-01T00:00:00Z".into(),
                    not_after: "2030-01-01T00:00:00Z".into(),
                    san: vec![],
                    sha256: "12:34:56:78".into(),
                },
            ],
        }),
        timing: Timing {
            dns_ms: Some(3.2),
            connect_ms: Some(11.0),
            tls_ms: Some(24.5),
            ttfb_ms: Some(120.0),
            transfer_ms: Some(25.3),
            reused_connection: false,
        },
        rules: FlowRules::default(),
        trailers: None,
        via: Some(Via {
            addr: Some("93.184.215.14:443".into()),
            ..Default::default()
        }),
        error_kind: None,
    }
}

/// A live `wss://api.example.com/socket` flow that switched (101), id 6.
pub fn ws_summary() -> FlowSummary {
    let mut f = summary();
    f.id = 6;
    f.scheme = Scheme::Wss;
    f.path = "/socket".into();
    f.query = String::new();
    f.status = Some(101);
    f.state = FlowState::Active;
    f
}

/// The WebSocket flow's detail: the upgrade and its 101.
pub fn ws_detail() -> FlowDetail {
    let mut d = detail();
    d.id = 6;
    d.request.url = "wss://api.example.com/socket".into();
    d.request.version = HttpVersion::Http11;
    d.request.headers = vec![header("upgrade", "websocket"), header("connection", "Upgrade")];
    d.response = Some(ResponseHead {
        status: 101,
        reason: "Switching Protocols".into(),
        version: HttpVersion::Http11,
        headers: vec![header("upgrade", "websocket")],
    });
    d.response_body = body(0, ContentKind::None);
    d
}

/// Messages of every kind: text both ways, an injected one, an edited
/// one, a dropped one, binary, a ping and a close.
pub fn ws_messages() -> Vec<WsMessage> {
    let m = |index: u32, direction, opcode, preview: &str, len: u64| WsMessage {
        index,
        direction,
        opcode,
        len,
        time_ms: 1_700_000_000_000.0 + f64::from(index) * 250.0,
        truncated: false,
        close_code: None,
        preview: preview.into(),
        edited: false,
        injected: false,
        dropped: false,
    };
    let (sent, received) = (WsDirection::Sent, WsDirection::Received);
    let mut out = vec![
        m(
            0,
            sent,
            WsOpcode::Text,
            r#"{"type":"subscribe","channel":"prices"}"#,
            41,
        ),
        m(1, received, WsOpcode::Text, r#"{"type":"subscribed"}"#, 21),
        m(2, received, WsOpcode::Text, r#"{"price":101.5}"#, 15),
        m(3, sent, WsOpcode::Text, "hello from the composer", 23),
        m(4, received, WsOpcode::Text, r#"{"price":999}"#, 13),
        m(5, sent, WsOpcode::Text, "spam", 4),
        m(6, received, WsOpcode::Binary, "", 6),
        m(7, sent, WsOpcode::Ping, "", 0),
        m(8, received, WsOpcode::Close, "bye", 5),
    ];
    out[3].injected = true;
    out[4].edited = true;
    out[5].dropped = true;
    out[8].close_code = Some(1000);
    out
}

/// What a page answers with `messages` (all of them, unfiltered).
pub fn ws_page(messages: &[WsMessage], open: bool) -> WsPage {
    let n = messages.len() as u32;
    WsPage {
        total: n,
        len: n,
        start: 0,
        messages: Vec::new(),
        open,
        close: None,
        dropped: 0,
    }
}

/// A `text/event-stream` response, id 7.
pub fn sse_summary() -> FlowSummary {
    let mut f = summary();
    f.id = 7;
    f.path = "/events".into();
    f.query = String::new();
    f.state = FlowState::Active;
    f
}

pub fn sse_detail() -> FlowDetail {
    let mut d = detail();
    d.id = 7;
    d.request.url = "https://api.example.com/events".into();
    if let Some(r) = &mut d.response {
        r.headers = vec![header("content-type", "text/event-stream; charset=utf-8")];
    }
    d
}

/// Events: the default type, named ones, ids and a retry.
pub fn sse_events() -> Vec<SseEvent> {
    (0..6u32)
        .map(|index| SseEvent {
            index,
            time_ms: Some(1_700_000_000_000.0 + f64::from(index) * 500.0),
            id: (index % 2 == 0).then(|| format!("evt-{index}")),
            event: (index % 3 == 1).then(|| "tick".into()),
            data: format!("{{\"n\":{index},\"msg\":\"update {index}\"}}"),
            retry: (index == 0).then_some(3000),
            truncated: false,
        })
        .collect()
}

pub fn sse_page(events: &[SseEvent], open: bool) -> SsePage {
    let n = events.len() as u32;
    SsePage {
        total: n,
        len: n,
        start: 0,
        events: Vec::new(),
        open,
    }
}

/// A flow paused at a breakpoint (G8): a JSON POST in the request phase,
/// or its 200 response in the response phase.
pub fn breakpoint(id: pm_model::BreakpointId, phase: pm_model::Phase) -> pm_model::BreakpointInfo {
    let response = (phase == pm_model::Phase::Response).then(|| pm_model::ResponseHead {
        status: 200,
        reason: "OK".into(),
        version: pm_model::HttpVersion::Http11,
        headers: vec![
            header("content-type", "application/json"),
            header("content-length", "27"),
        ],
    });
    pm_model::BreakpointInfo {
        id,
        flow_id: Some(id + 2),
        phase,
        rule_id: "rule-bp".into(),
        rule_name: "Pause orders".into(),
        paused_at_ms: 1_700_000_000_000.,
        deadline_ms: Some(1_700_000_000_000. + 300_000.),
        request: pm_model::RequestHead {
            method: "POST".into(),
            url: "https://api.example.com/v1/orders?limit=2".into(),
            version: pm_model::HttpVersion::Http11,
            headers: vec![
                header("host", "api.example.com"),
                header("content-type", "application/json"),
                header("accept", "*/*"),
            ],
        },
        response,
        body: pm_model::BreakpointBody {
            size: 27,
            editable: true,
            note: None,
        },
        message: None,
    }
}

/// The body held by [`breakpoint`].
pub const BREAKPOINT_BODY: &str = r#"{"id":"o1","total":12.50,"items":[1,2]}"#;

/// The response body of [`rewrite`]: numbers as written, keys in order.
pub const REWRITE_BODY: &str = "{\n  \"id\": 12345678901234567890,\n  \"name\": \"Ana\",\n  \"total\": 12.50,\n  \"tags\": [\"a\", \"b\"],\n  \"role\": \"user\"\n}";

/// The Rewrite window's model for `POST https://api.example.com/v1/orders?page=2`
/// (a form request, a JSON response; G9).
pub fn rewrite() -> crate::rewrite::session::Loaded {
    use crate::rewrite::diff::parse_pairs;
    use crate::rewrite::matcher::FlowTarget;
    use crate::rewrite::session::{Loaded, RequestSource, ResponseSource, Source, body_source, header_rows};
    use pm_model::{Matcher, Phase, PresetKind, Rule, RuleOrigin};

    let form = "application/x-www-form-urlencoded";
    let json = "application/json";
    let query = parse_pairs("page=2");
    let source = Source {
        store: 0,
        flow: 3,
        target: FlowTarget {
            method: "POST".into(),
            scheme: Scheme::Https,
            host: "api.example.com".into(),
            port: 443,
            path: "/v1/orders".into(),
            query: vec![("page".into(), "2".into())],
        },
        url: "https://api.example.com/v1/orders?page=2".into(),
        request: RequestSource {
            headers: header_rows(&[
                header("content-type", form),
                header("accept", "*/*"),
                header("content-length", "17"),
            ]),
            body: body_source(
                b"item=42&qty=1&q=a",
                Some(form),
                ContentKind::FormUrlEncoded,
                Phase::Request,
                &query,
                None,
            ),
            query,
            content_type: Some(form.into()),
        },
        response: Some(ResponseSource {
            status: 200,
            headers: header_rows(&[header("content-type", json), header("cache-control", "no-store")]),
            body: body_source(
                REWRITE_BODY.as_bytes(),
                Some(json),
                ContentKind::Json,
                Phase::Response,
                &[],
                None,
            ),
            content_type: Some(json.into()),
        }),
    };
    let draft = Rule {
        id: String::new(),
        name: "Rewrite · POST api.example.com/v1/orders".into(),
        enabled: true,
        order: 0,
        origin: RuleOrigin::Preset {
            preset: PresetKind::Rewrite,
        },
        group: None,
        matcher: Matcher::default(),
        actions: vec![],
    };
    Loaded::new_rewrite(source, draft)
}
