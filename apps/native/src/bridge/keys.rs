//! Every [`Resource`] key, one shape of value per key (the port of
//! `lib/query.ts`'s key factories), and the caches that hold them. A phase
//! that reads new engine state adds its key and cache here.
//!
//! The caches are app-wide ([`caches`]): their fetchers call the bridge's
//! engine, and without one (tests, offscreen renders) they hold only what
//! is [`Resource::set`].

use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Entity, Global};
use pm_model::{
    BodyPart, FlowDetail, FlowId, FlowSummary, OperationMatch, SseEvent, SsePage, StoreId, ViewDelta, WsDirection,
    WsMessage, WsPage, WsQuery,
};
use pm_view::stream::LIST_PAGE;

use super::Bridge;
use super::resource::{Fetcher, Resource};

/// One flow of one store (the live capture or a document).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FlowKey {
    pub store: StoreId,
    pub id: FlowId,
}

impl FlowKey {
    pub fn new(store: StoreId, id: FlowId) -> FlowKey {
        FlowKey { store, id }
    }
}

/// One body of one flow, as captured (not decoded).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BodyKey {
    pub flow: FlowKey,
    pub part: BodyPart,
}

/// One body as the Body tab reads it: decoded, and only the first `max`
/// bytes until "Load all".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecodedKey {
    pub flow: FlowKey,
    pub part: BodyPart,
    pub max: Option<u64>,
}

/// A decoded body (`useBody`): its bytes, the encoding undone, or why it
/// couldn't be (the raw bytes are shown then).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DecodedBody {
    pub bytes: Arc<Vec<u8>>,
    pub decoded_from: Option<String>,
    pub decode_error: Option<String>,
    /// Only the first `max` bytes were read and there are more.
    pub cut: bool,
}

/// What the inspector shows of a flow: its summary and, unless it is
/// synthetic, its detail.
#[derive(Clone, Debug, PartialEq)]
pub struct Inspected {
    pub flow: FlowSummary,
    pub detail: Option<FlowDetail>,
}

/// `flowKey`: the inspected flow, `None` once the store has no such flow
/// (cleared, deleted or evicted).
pub type InspectedCache = Resource<FlowKey, Option<Arc<Inspected>>>;
/// `operationKey`: the imported OpenAPI operation a flow matches (M20).
pub type OperationCache = Resource<FlowKey, Option<OperationMatch>>;
/// `bodyKey`: a body's captured bytes (the Raw tab). Not refetched when a
/// live flow changes: the Raw tab reads a body only once it is finished.
pub type BodyCache = Resource<BodyKey, Arc<Vec<u8>>>;
/// `bodyKey` with `decoded`: the Body tab's bodies (G4). Read once a body
/// is finished, so not refetched as a live flow changes.
pub type DecodedCache = Resource<DecodedKey, Arc<DecodedBody>>;
/// `decodedKey` (G5): a gRPC, protobuf, MessagePack or CBOR body decoded
/// by the engine. A live body goes stale with its flow's deltas (and the
/// viewer's 500 ms refresh), so a stream fills in.
pub type ProtoCache = Resource<BodyKey, Arc<pm_model::DecodedBody>>;

/// A WebSocket flow's messages under a filter (`wsHeadKey`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WsListKey {
    pub flow: FlowKey,
    pub direction: Option<WsDirection>,
    pub text: String,
}

impl WsListKey {
    pub fn query(&self) -> WsQuery {
        WsQuery {
            direction: self.direction,
            text: self.text.clone(),
        }
    }
}

/// One page of a list ([`LIST_PAGE`] rows from `page * LIST_PAGE`), as of
/// `dropped` older rows gone (the per-connection limit shifts positions).
/// A full page never changes; a partial one goes stale with its flow.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PageKey<L> {
    pub list: L,
    pub page: u32,
    pub dropped: u32,
}

/// One WebSocket message's payload: as forwarded, or (`original`) as it
/// arrived before a rule edited it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WsPayloadKey {
    pub flow: FlowKey,
    pub index: u32,
    pub original: bool,
}

/// An event stream's events matching a search (`sseHeadKey`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SseListKey {
    pub flow: FlowKey,
    pub text: String,
}

/// `wsHeadKey`: the counts, open state and close of a filtered message list.
pub type WsHeadCache = Resource<WsListKey, Arc<WsPage>>;
/// `wsPagesKey`: a page of messages.
pub type WsRowsCache = Resource<PageKey<WsListKey>, Arc<Vec<WsMessage>>>;
/// `wsPayloadKey`: a payload, `None` for an original that isn't there (the
/// message wasn't edited).
pub type WsPayloadCache = Resource<WsPayloadKey, Option<Arc<Vec<u8>>>>;
/// `sseHeadKey`: the counts and open state of an event list.
pub type SseHeadCache = Resource<SseListKey, Arc<SsePage>>;
/// `ssePagesKey`: a page of events.
pub type SseRowsCache = Resource<PageKey<SseListKey>, Arc<Vec<SseEvent>>>;

#[derive(Clone)]
pub struct Caches {
    pub inspected: Entity<InspectedCache>,
    pub operation: Entity<OperationCache>,
    pub body: Entity<BodyCache>,
    pub decoded: Entity<DecodedCache>,
    pub proto: Entity<ProtoCache>,
    pub ws_head: Entity<WsHeadCache>,
    pub ws_rows: Entity<WsRowsCache>,
    pub ws_payload: Entity<WsPayloadCache>,
    pub sse_head: Entity<SseHeadCache>,
    pub sse_rows: Entity<SseRowsCache>,
}

impl Global for Caches {}

/// The app's caches, made on first use.
pub fn caches(cx: &mut App) -> Caches {
    if let Some(caches) = cx.try_global::<Caches>() {
        return caches.clone();
    }
    let engine = cx.try_global::<Bridge>().map(|b| b.engine.clone());
    let inspected: Option<Fetcher<FlowKey, Option<Arc<Inspected>>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &FlowKey| {
            let Some(flow) = engine.get_flow_in(k.store, k.id) else {
                return Ok(None);
            };
            let detail = engine.flow_detail_in(k.store, k.id).map_err(|e| e.to_string())?;
            Ok(Some(Arc::new(Inspected { flow, detail })))
        }) as Fetcher<_, _>
    });
    let operation: Option<Fetcher<FlowKey, Option<OperationMatch>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &FlowKey| engine.flow_operation_in(k.store, k.id).map_err(|e| e.to_string())) as Fetcher<_, _>
    });
    let decoded: Option<Fetcher<DecodedKey, Arc<DecodedBody>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &DecodedKey| {
            let max = k.max.map(|m| usize::try_from(m).unwrap_or(usize::MAX));
            let (store, id) = (k.flow.store, k.flow.id);
            match engine.body_head_in(store, id, k.part, true, max) {
                Ok(b) => Ok(Arc::new(DecodedBody {
                    bytes: Arc::new(b.bytes),
                    decoded_from: b.decoded_from,
                    decode_error: None,
                    cut: b.cut,
                })),
                // It didn't decode: the raw bytes, with why.
                Err(err) => {
                    let raw = engine
                        .body_head_in(store, id, k.part, false, max)
                        .map_err(|e| e.to_string())?;
                    Ok(Arc::new(DecodedBody {
                        bytes: Arc::new(raw.bytes),
                        decoded_from: None,
                        decode_error: Some(err.to_string()),
                        cut: raw.cut,
                    }))
                }
            }
        }) as Fetcher<_, _>
    });
    let proto: Option<Fetcher<BodyKey, Arc<pm_model::DecodedBody>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &BodyKey| {
            engine
                .decode_body_in(k.flow.store, k.flow.id, k.part)
                .map(Arc::new)
                .map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let body: Option<Fetcher<BodyKey, Arc<Vec<u8>>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &BodyKey| {
            engine
                .body_head_in(k.flow.store, k.flow.id, k.part, false, None)
                .map(|b| Arc::new(b.bytes))
                .map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let ws_head: Option<Fetcher<WsListKey, Arc<WsPage>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &WsListKey| {
            engine
                .websocket_messages_in(k.flow.store, k.flow.id, &k.query(), 0, 0)
                .map(Arc::new)
                .map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let ws_rows: Option<Fetcher<PageKey<WsListKey>, Arc<Vec<WsMessage>>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &PageKey<WsListKey>| {
            let f = k.list.flow;
            engine
                .websocket_messages_in(f.store, f.id, &k.list.query(), k.page * LIST_PAGE, LIST_PAGE)
                .map(|p| Arc::new(p.messages))
                .map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let ws_payload: Option<Fetcher<WsPayloadKey, Option<Arc<Vec<u8>>>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &WsPayloadKey| {
            let f = k.flow;
            let bytes = match k.original {
                true => engine.websocket_original_in(f.store, f.id, k.index),
                false => engine.websocket_payload_in(f.store, f.id, k.index).map(Some),
            };
            bytes.map(|b| b.map(Arc::new)).map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let sse_head: Option<Fetcher<SseListKey, Arc<SsePage>>> = engine.clone().map(|engine| {
        Arc::new(move |k: &SseListKey| {
            engine
                .sse_events_in(k.flow.store, k.flow.id, &k.text, 0, 0)
                .map(Arc::new)
                .map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let sse_rows: Option<Fetcher<PageKey<SseListKey>, Arc<Vec<SseEvent>>>> = engine.map(|engine| {
        Arc::new(move |k: &PageKey<SseListKey>| {
            let f = k.list.flow;
            engine
                .sse_events_in(f.store, f.id, &k.list.text, k.page * LIST_PAGE, LIST_PAGE)
                .map(|p| Arc::new(p.events))
                .map_err(|e| e.to_string())
        }) as Fetcher<_, _>
    });
    let caches = Caches {
        inspected: cx.new(|_| Resource::new(inspected)),
        operation: cx.new(|_| Resource::new(operation)),
        body: cx.new(|_| Resource::new(body)),
        decoded: cx.new(|_| Resource::new(decoded)),
        proto: cx.new(|_| Resource::new(proto)),
        ws_head: cx.new(|_| Resource::new(ws_head)),
        ws_rows: cx.new(|_| Resource::new(ws_rows)),
        ws_payload: cx.new(|_| Resource::new(ws_payload)),
        sse_head: cx.new(|_| Resource::new(sse_head)),
        sse_rows: cx.new(|_| Resource::new(sse_rows)),
    };
    cx.set_global(caches.clone());
    caches
}

/// A view's delta may have changed flows of `store`: the inspected flows it
/// names go stale; a structural one (a clear, an eviction) makes every
/// cached flow of the store stale, bodies too, since ids can come back.
/// A flow asked for before it reached the store is asked again as rows arrive.
pub fn flows_changed(store: StoreId, delta: &ViewDelta, cx: &mut App) {
    let caches = caches(cx);
    let everything = delta.structural || delta.total == 0;
    caches.inspected.update(cx, |c, cx| {
        c.invalidate(
            |k, v| {
                k.store == store
                    && (everything
                        || delta.changed.contains(&k.id)
                        || (delta.appended > 0 && v.is_some_and(Option::is_none)))
            },
            cx,
        );
    });
    streams_changed(store, |id| everything || delta.changed.contains(&id), everything, cx);
    caches.proto.update(cx, |c, cx| {
        c.invalidate(
            |k, _| k.flow.store == store && (everything || delta.changed.contains(&k.flow.id)),
            cx,
        )
    });
    if everything {
        caches
            .body
            .update(cx, |c, cx| c.invalidate(|k, _| k.flow.store == store, cx));
        caches
            .decoded
            .update(cx, |c, cx| c.invalidate(|k, _| k.flow.store == store, cx));
        caches
            .operation
            .update(cx, |c, cx| c.invalidate(|k, _| k.store == store, cx));
    }
}

/// Flows of `store` changed in a way no delta reports (pins and labels of
/// a document, which aren't in a view's `changed`).
pub fn store_changed(store: StoreId, cx: &mut App) {
    let caches = caches(cx);
    caches
        .inspected
        .update(cx, |c, cx| c.invalidate(|k, _| k.store == store, cx));
}

// ---- Rules (G7) ----

/// A script a rule's "Run script" action can name (its source stays out).
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptChoice {
    pub id: String,
    pub name: String,
    pub kind: pm_model::ScriptKind,
    pub enabled: bool,
}

/// `ruleSettingsKey`: the breakpoint timeout.
pub type RuleSettingsCache = Resource<(), pm_model::RuleSettings>;
/// `scriptsKey`, as the rule form's script picker needs it.
pub type ScriptChoicesCache = Resource<(), Vec<ScriptChoice>>;
/// `mockSourcesKey`: the mock library ServeFrom answers from.
pub type MockSourcesCache = Resource<(), Vec<pm_model::MockSource>>;

#[derive(Clone)]
pub struct RulesCaches {
    pub settings: Entity<RuleSettingsCache>,
    pub scripts: Entity<ScriptChoicesCache>,
    pub mock_sources: Entity<MockSourcesCache>,
}

impl Global for RulesCaches {}

/// The Rules window's caches, made on first use.
pub fn rules_caches(cx: &mut App) -> RulesCaches {
    if let Some(caches) = cx.try_global::<RulesCaches>() {
        return caches.clone();
    }
    let engine = settings_engine(cx);
    let settings = engine
        .clone()
        .map(|engine| Arc::new(move |_: &()| Ok(engine.rule_settings())) as Fetcher<(), pm_model::RuleSettings>);
    let scripts = engine.clone().map(|engine| {
        Arc::new(move |_: &()| {
            Ok(engine
                .scripts()
                .into_iter()
                .map(|s| ScriptChoice {
                    id: s.id,
                    name: s.name,
                    kind: s.kind,
                    enabled: s.enabled,
                })
                .collect())
        }) as Fetcher<(), Vec<ScriptChoice>>
    });
    let mock_sources = engine
        .map(|engine| Arc::new(move |_: &()| Ok(engine.mock_sources())) as Fetcher<(), Vec<pm_model::MockSource>>);
    let caches = RulesCaches {
        settings: cx.new(|_| Resource::new(settings)),
        scripts: cx.new(|_| Resource::new(scripts)),
        mock_sources: cx.new(|_| Resource::new(mock_sources)),
    };
    cx.set_global(caches.clone());
    caches
}

/// New messages or events may have arrived for the flows `changed` picks
/// (a delta names a flow whose message counts or sizes moved): their list
/// heads and partial pages go stale, so the panels refetch only the tail.
/// `everything` (a clear) drops full pages and payloads too.
pub fn streams_changed(store: StoreId, changed: impl Fn(FlowId) -> bool, everything: bool, cx: &mut App) {
    let caches = caches(cx);
    let hit = |k: &FlowKey| k.store == store && changed(k.id);
    let partial = |len: usize| len < LIST_PAGE as usize;
    caches.ws_head.update(cx, |c, cx| c.invalidate(|k, _| hit(&k.flow), cx));
    caches
        .sse_head
        .update(cx, |c, cx| c.invalidate(|k, _| hit(&k.flow), cx));
    caches.ws_rows.update(cx, |c, cx| {
        c.invalidate(
            |k, v| hit(&k.list.flow) && (everything || v.is_none_or(|v| partial(v.len()))),
            cx,
        )
    });
    caches.sse_rows.update(cx, |c, cx| {
        c.invalidate(
            |k, v| hit(&k.list.flow) && (everything || v.is_none_or(|v| partial(v.len()))),
            cx,
        )
    });
    if everything {
        caches
            .ws_payload
            .update(cx, |c, cx| c.invalidate(|k, _| hit(&k.flow), cx));
    }
}

/// A flow's WebSocket changed by our own hand (a send or a close): its
/// lists go stale at once, before the delta that follows.
pub fn websocket_changed(flow: FlowKey, cx: &mut App) {
    streams_changed(flow.store, |id| id == flow.id, false, cx);
}

// ---- macOS integration (G13) ----

/// `trustStatusKey`: the keychain's say and a real handshake through the
/// proxy (an async engine call: the fetch blocks on the bridge's runtime).
pub type TrustCache = Resource<(), pm_model::TrustStatus>;
/// `caInfoKey`: the root CA's name, dates, fingerprint and PEM path.
pub type CaInfoCache = Resource<(), pm_model::CaInfo>;
/// `systemProxyKey`: whether the OS proxy points at us (runs `networksetup`).
pub type SystemProxyCache = Resource<(), pm_model::SystemProxyStatus>;
/// `deviceAccessKey`: LAN access, the interface, the setup URL and QR code.
pub type DeviceAccessCache = Resource<(), pm_model::DeviceAccess>;
/// `simulatorKey`: booted simulators (runs `xcrun simctl`).
pub type SimulatorCache = Resource<(), pm_model::SimulatorStatus>;
/// `androidKey`: what `adb` sees.
pub type AndroidCache = Resource<(), pm_model::AndroidStatus>;
/// `interceptAppsKey`: the Intercept menu's apps and whether they're installed.
pub type InterceptAppsCache = Resource<(), Vec<pm_model::InterceptApp>>;
/// `interceptsKey`: the running intercepted launches.
pub type InterceptsCache = Resource<(), Vec<pm_model::InterceptSession>>;

#[derive(Clone)]
pub struct IntegrationCaches {
    pub trust: Entity<TrustCache>,
    pub ca: Entity<CaInfoCache>,
    pub system_proxy: Entity<SystemProxyCache>,
    pub access: Entity<DeviceAccessCache>,
    pub simulator: Entity<SimulatorCache>,
    pub android: Entity<AndroidCache>,
    pub intercept_apps: Entity<InterceptAppsCache>,
    pub intercepts: Entity<InterceptsCache>,
}

impl Global for IntegrationCaches {}

/// The integration surfaces' caches, made on first use. Their fetchers
/// only read; every change to the machine is a mutation.
pub fn integration_caches(cx: &mut App) -> IntegrationCaches {
    if let Some(caches) = cx.try_global::<IntegrationCaches>() {
        return caches.clone();
    }
    let bridge = Bridge::try_async(cx);
    fn fetcher<V: 'static>(
        bridge: &Option<(Arc<pm_core::Engine>, tokio::runtime::Handle)>,
        read: impl Fn(&Arc<pm_core::Engine>, &tokio::runtime::Handle) -> V + Send + Sync + 'static,
    ) -> Option<Fetcher<(), V>> {
        bridge
            .clone()
            .map(|(engine, runtime)| Arc::new(move |_: &()| Ok(read(&engine, &runtime))) as Fetcher<(), V>)
    }
    let trust = fetcher(&bridge, |e, rt| rt.block_on(e.trust_status()));
    let ca = fetcher(&bridge, |e, _| e.ca_info());
    let system_proxy = fetcher(&bridge, |e, _| e.system_proxy_status());
    let access = fetcher(&bridge, |e, _| e.device_access());
    let simulator = fetcher(&bridge, |e, rt| rt.block_on(e.simulator_status()));
    let android = fetcher(&bridge, |e, rt| rt.block_on(e.android_status()));
    let intercept_apps = fetcher(&bridge, |e, _| e.intercept_apps());
    let intercepts = fetcher(&bridge, |e, _| e.intercepts());
    let caches = IntegrationCaches {
        trust: cx.new(|_| Resource::new(trust)),
        ca: cx.new(|_| Resource::new(ca)),
        system_proxy: cx.new(|_| Resource::new(system_proxy)),
        access: cx.new(|_| Resource::new(access)),
        simulator: cx.new(|_| Resource::new(simulator)),
        android: cx.new(|_| Resource::new(android)),
        intercept_apps: cx.new(|_| Resource::new(intercept_apps)),
        intercepts: cx.new(|_| Resource::new(intercepts)),
    };
    cx.set_global(caches.clone());
    caches
}

// ---- Editing (G8) ----

/// `breakpointBodyKey`: a paused message's body, decoded, as the engine
/// holds it. A breakpoint's body never changes, so it is never stale.
pub type BreakpointBodyCache = Resource<pm_model::BreakpointId, Arc<Vec<u8>>>;

#[derive(Clone)]
pub struct EditingCaches {
    pub breakpoint_body: Entity<BreakpointBodyCache>,
}

impl Global for EditingCaches {}

/// The Breakpoint Editor's caches, made on first use.
pub fn editing_caches(cx: &mut App) -> EditingCaches {
    if let Some(caches) = cx.try_global::<EditingCaches>() {
        return caches.clone();
    }
    let engine = cx.try_global::<Bridge>().map(|b| b.engine.clone());
    let body = engine.map(|engine| {
        Arc::new(move |id: &pm_model::BreakpointId| {
            engine.breakpoint_body(*id).map(Arc::new).map_err(|e| e.to_string())
        }) as Fetcher<pm_model::BreakpointId, Arc<Vec<u8>>>
    });
    let caches = EditingCaches {
        breakpoint_body: cx.new(|_| Resource::new(body)),
    };
    cx.set_global(caches.clone());
    caches
}

// ---- Settings (G12) ----

/// `mcpAuditKey`: the newest `limit` calls of the audit log.
pub type McpAuditCache = Resource<u32, Arc<pm_model::McpAuditPage>>;

/// One cache per settings row or list the Settings window reads (the
/// `*SettingsKey`s of `lib/query.ts`). Each holds one value under `()`,
/// except the audit log's pages. The rule settings and the mock library
/// are G7's ([`rules_caches`]); LAN access and the system proxy are G13's
/// ([`integration_caches`]); the SSL lists are the workspace's; the
/// storage status, LAN devices and MCP status are pushes (`bridge`).
#[derive(Clone)]
pub struct SettingsCaches {
    pub proxy: Entity<Resource<(), pm_model::ProxySettings>>,
    pub network: Entity<Resource<(), pm_model::NetworkSettings>>,
    pub storage: Entity<Resource<(), pm_model::StorageSettings>>,
    pub recording: Entity<Resource<(), pm_model::RecordingSettings>>,
    pub autosave: Entity<Resource<(), pm_model::AutoSaveSettings>>,
    pub proto_schemas: Entity<Resource<(), Vec<pm_model::ProtoSchema>>>,
    pub proto_mappings: Entity<Resource<(), Vec<pm_model::ProtoMapping>>>,
    /// The message types "Decode as…" offers (G5).
    pub proto_types: Entity<Resource<(), Vec<String>>>,
    pub openapi_specs: Entity<Resource<(), Vec<pm_model::OpenApiSpec>>>,
    pub scripts: Entity<Resource<(), pm_model::ScriptSettings>>,
    pub mcp_token: Entity<Resource<(), String>>,
    pub mcp_audit: Entity<McpAuditCache>,
    pub updates: Entity<Resource<(), pm_model::UpdateSettings>>,
    pub terminal_env: Entity<Resource<(), String>>,
}

impl Global for SettingsCaches {}

/// The engine the settings caches read: the bridge's, else the
/// workspace's (tests drive the window against their own engine).
fn settings_engine(cx: &App) -> Option<Arc<pm_core::Engine>> {
    cx.try_global::<Bridge>()
        .map(|b| b.engine.clone())
        .or_else(|| crate::workspace::Workspace::global(cx).and_then(|ws| ws.read(cx).engine().cloned()))
}

/// A cache of one value read by `read`.
fn single<V: Clone + Send + 'static>(
    engine: &Option<Arc<pm_core::Engine>>,
    read: impl Fn(&pm_core::Engine) -> Result<V, String> + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Resource<(), V>> {
    let fetch = engine
        .clone()
        .map(|engine| Arc::new(move |_: &()| read(&engine)) as Fetcher<(), V>);
    cx.new(|_| Resource::new(fetch))
}

/// The Settings window's caches, made on first use.
pub fn settings_caches(cx: &mut App) -> SettingsCaches {
    if let Some(caches) = cx.try_global::<SettingsCaches>() {
        return caches.clone();
    }
    let e = settings_engine(cx);
    let audit = e.clone().map(|engine| {
        Arc::new(move |limit: &u32| engine.mcp_audit(None, *limit).map(Arc::new).map_err(|e| e.to_string()))
            as Fetcher<u32, Arc<pm_model::McpAuditPage>>
    });
    let caches = SettingsCaches {
        proxy: single(&e, |e| Ok(e.proxy_settings()), cx),
        network: single(&e, |e| Ok(e.network_settings()), cx),
        storage: single(&e, |e| Ok(e.storage_settings()), cx),
        recording: single(&e, |e| Ok(e.recording_settings()), cx),
        autosave: single(&e, |e| Ok(e.autosave_settings()), cx),
        proto_schemas: single(&e, |e| Ok(e.proto_schemas()), cx),
        proto_mappings: single(&e, |e| Ok(e.proto_mappings()), cx),
        proto_types: single(&e, |e| Ok(e.proto_message_types()), cx),
        openapi_specs: single(&e, |e| Ok(e.openapi_specs()), cx),
        scripts: single(&e, |e| Ok(e.script_settings()), cx),
        mcp_token: single(&e, |e| Ok(e.mcp_token()), cx),
        mcp_audit: cx.new(|_| Resource::new(audit)),
        updates: single(&e, |e| Ok(e.update_settings()), cx),
        terminal_env: single(&e, |e| Ok(e.terminal_env()), cx),
    };
    cx.set_global(caches.clone());
    caches
}

/// The proxy moved (a new port, LAN access on or off): what shows its
/// address goes stale.
pub fn proxy_moved(cx: &mut App) {
    let c = settings_caches(cx);
    c.terminal_env.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    let i = integration_caches(cx);
    i.access.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    i.system_proxy.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
}

// ---- Scripts (G10) ----

/// `flowViewsKey`: what the enabled view scripts made of one body. The
/// version (`pm_view::scripts::views_version`, hashed) changes whenever a
/// view script is saved, turned on or off, so its results are read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewsKey {
    pub flow: FlowKey,
    pub part: BodyPart,
    pub version: u64,
}

/// `scriptConsoleKey`: the console's entries as of a sequence number (the
/// push's newest), oldest first.
pub type ConsoleCache = Resource<u64, Arc<Vec<pm_model::ConsoleEntry>>>;
pub type ViewsCache = Resource<ViewsKey, Arc<Vec<pm_model::ViewResult>>>;

/// The console shows at most this many of the newest entries.
pub const CONSOLE_LIMIT: u32 = 500;

#[derive(Clone)]
pub struct ScriptCaches {
    pub console: Entity<ConsoleCache>,
    pub views: Entity<ViewsCache>,
}

impl Global for ScriptCaches {}

/// The Scripts window's and the Body tab's script caches, made on first
/// use. View scripts are async in the engine: the fetcher (on the
/// background executor) blocks on the bridge's runtime, or a test's.
pub fn script_caches(cx: &mut App) -> ScriptCaches {
    if let Some(caches) = cx.try_global::<ScriptCaches>() {
        return caches.clone();
    }
    let engine = settings_engine(cx);
    let runtime = Bridge::try_runtime(cx);
    let console = engine.clone().map(|engine| {
        Arc::new(move |_: &u64| Ok(Arc::new(engine.script_console(None, CONSOLE_LIMIT))))
            as Fetcher<u64, Arc<Vec<pm_model::ConsoleEntry>>>
    });
    let views = engine.zip(runtime).map(|(engine, runtime)| {
        Arc::new(move |k: &ViewsKey| {
            runtime
                .block_on(engine.run_view_scripts(k.flow.store, k.flow.id, k.part))
                .map(Arc::new)
                .map_err(|e| e.to_string())
        }) as Fetcher<ViewsKey, Arc<Vec<pm_model::ViewResult>>>
    });
    let caches = ScriptCaches {
        console: cx.new(|_| Resource::new(console)),
        views: cx.new(|_| Resource::new(views)),
    };
    cx.set_global(caches.clone());
    caches
}

/// The scripts changed: the rule form's list is stale (view results key
/// on the version, so they need nothing).
pub fn scripts_changed(cx: &mut App) {
    let c = rules_caches(cx);
    c.scripts.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
}

/// The version of a script list's enabled view scripts, as a key part
/// (`None`: no view script runs).
pub fn views_version(scripts: &[pm_model::Script]) -> Option<u64> {
    use std::hash::{Hash as _, Hasher as _};
    let version = pm_view::scripts::views_version(scripts);
    if version.is_empty() {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    version.hash(&mut h);
    Some(h.finish())
}
