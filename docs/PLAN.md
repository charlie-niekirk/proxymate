# Proxymate: HTTP(S) debugging proxy (Tauri 2 + Rust)

## Context
We're building a fast, modern desktop tool for debugging web traffic, in the same space as Charles Proxy and Proxyman. Requirements:
- HTTPS decryption, with a wizard for installing the certificate.
- One unified rules system that covers map local, rewrite, breakpoint, map remote, throttle and block.
- Colour-coded methods, statuses and URLs, in the style of Proxyman.
- A built-in MCP server so AI agents can inspect traffic and manage rules.
- macOS first, then Linux and Windows.

`/Users/cniekirk/Projects/proxymate` is empty, so this is a greenfield build. Installed toolchains: cargo/rustc, node and npm (no pnpm), Swift, and xcrun.

**What's in v1:**
- HTTP/1.1, HTTPS MITM, HTTP/2 and WebSockets.
- Mobile device setup wizards.
- HAR import/export, saved sessions, copy as cURL, replay and compose.

**What's out of v1:** HTTP/3, ws-over-h2 (RFC 8441), and a privileged helper. (JS scripting, first out of v1, is M14: see "Scripting (M14)".)

**MCP access:** agents get full access by default. A setting switches the server to read-only, and rules created by agents are tagged.

**Delivery:** this is a new GitHub repository. Each milestone below is built in its **own Claude session** and lands as **its own PR** (see "Delivery workflow").

Design cues from Proxyman's dashboard:
- Three panes: a sidebar grouped by Apps and Domains with counts, a dense monospace flow table, and a split Request | Response inspector.
- A row of filter chips: All/HTTP/HTTPS/WebSocket | JSON/Form/XML/JS/CSS/GraphQL/Document/Media/Other.
- Method and status pills, and a highlight on the selected row (Proxyman's is orange; ours is macOS blue).
- A toolbar status reading "Listening on IP:port", and a footer with Clear / Filter / Auto Select, the row count and throughput.

## Architecture

### Workspace layout
The Cargo workspace uses edition 2024, plus an npm workspace for the UI.
```
crates/pm-model     pure types (serde + specta + schemars): Flow*, Rule/Matcher/Action, FilterSpec, Settings
crates/pm-core      headless Engine: proxy/, tls/, store/, rules/ (compile, eval, local, breakpoints, app.sqlite), io/ (har, curl, session) — no Tauri dep
crates/pm-platform  OS traits + cfg impls: sysproxy, trust, procinfo, netif, simctl, adb (macos/ linux/ windows/)
crates/pm-mcp       rmcp server over Arc<Engine>: Streamable HTTP (axum) + stdio bridge
crates/pm-testkit   test upstreams (h1/h2 TLS, WS echo, SSE, slow/huge bodies), test CA; re-exports the synthetic flow generator (which lives in pm-core::synth so the app and CLI can seed data)
apps/desktop/src-tauri   thin Tauri adapters → Engine; also `proxymate mcp-stdio`, `--sysproxy-guardian`
apps/desktop/ui          Vite + React 19 + TS
apps/cli                 proxymate-cli serve|mcp-stdio|gen-flows|bench (headless, CI/agents)
```
- The Tauri commands and the MCP tools both call only the `Engine` facade, so the UI and agents always see the same behaviour: `start`, `set_recording`, `stores`, `rules`, `breakpoints`, `subscribe`, `send`.
- Dev profile: `[profile.dev.package."*"] opt-level = 2` so rustls and the decompressors are usable in dev builds. Release uses thin LTO.

### Data path (performance core)
1. **Per-request tasks.** Each request task emits small `FlowEvent`s (Started, ReqHead, RespHead, BodyProgress, Completed, Failed, WsMsg, ClientResolved) onto an mpsc channel. Body bytes never travel in these events.
2. **Ingest.** A single writer thread (`pm-ingest`) batches events (up to 5 ms per batch) and takes one write lock per batch. It updates the summary arena and the live views.
   - Flow ids are allocated and the Started event queued under one mutex, so events arrive in id order and the arena never reorders. Synthetic inserts use the same channel.
   - Ids are never reused. A clear empties the arena and moves its base id up; late events for cleared flows are ignored. Views index the arena by position.
3. **Publish.** A publisher ticks at 20 Hz and sends one `ViewDelta` per view over a `tauri::ipc::Channel`. Each delta carries totals, the appended count, the changed ids and a structural flag.
4. **UI fetch.** The UI pulls only the visible window with `get_rows(view, start, count)`, which returns compact tuples. Bodies come back as raw `ipc::Response` ArrayBuffers.

### Storage
- **Flow summaries.** `FlowSummary` (about 200 B) lives in an in-memory `Vec`. Hosts, apps and content types are interned.
- **Bodies.** Bodies of 8 KB or less are inlined. Larger bodies are stored still content-encoded in rotating segment files under `~/Library/Application Support/Proxymate/live/<uuid>/` (64 MB each since M10, so eviction frees disk in useful steps; 256 MB before). They are decoded only when viewed.
- **Flow detail.** `FlowDetail` is postcard-encoded into the segments, with a moka LRU in front of them. A flow still in flight is read from its live recorder instead.
- **Message logs (M6).** WebSocket messages and server-sent events live in per-flow logs beside the detail, not inside it, so a long-lived connection never makes its detail slow to load. They are paged through the engine (`websocket_messages`, `websocket_payload`, `sse_events`) with direction and text filters evaluated in Rust. WebSocket payloads are capped at 1 MB each; those over 1 KB spill to the segment files. SSE event data is capped at 1 MB per event.
- **Live directory lifetime.** Clear deletes the segment files and quit deletes the directory. Each live directory holds an exclusive file lock, so the next launch sweeps directories left behind by a crash or a signal.
- **Caps.**
  - Body capture is capped at 64 MB. Above that the recorded copy is truncated, but forwarding is never affected.
  - Flows are capped at 250k with ring eviction. Pinned flows are kept.
  - (M10) Limits are `StorageSettings` (`app.sqlite` row `storage`, Settings › Storage): flows kept (250,000; 0 = no cap), disk (4,096 MB; 0 = no cap) and WebSocket messages per connection (50,000). After every ingest batch the live store evicts the oldest flows past a limit, down to 95% of the flow cap (so eviction runs once per twentieth of the cap), keeping pinned flows and flows still in flight; the arena stays in id order, and a few kept old flows may sit before a gap (lookups count back from the newest flow, then binary-search). Views rebuild over the new positions; the sidebar counts drop the evicted flows.
  - (M10) Each segment file remembers the newest flow that wrote to it. An eviction through id N deletes every finished segment whose newest writer is at most N, except the segments kept flows (pinned or in flight, older than N) still use. The disk cap evicts through the newest writer of the oldest segments it must delete to get back under 90%.
  - (M10) A WebSocket log keeps its newest messages up to the limit; older ones are dropped but keep their indexes (`WsPage.dropped`).
  - (M10) A failed segment write (a full disk) is reported in `StorageStatus.error` and the footer until a write succeeds; forwarding never stops.
- **Sessions.** A saved session (`.proxymate`) is a single SQLite file. A `BlobBackend` trait lets the same store and view code read live segments, saved sessions and imported HARs.
  - (M14) The format is version 2: `FlowRules` (the last field of the postcard `FlowDetail`) gained `scripts`, its last field. Version 1 files still open: a v1 detail blob plus one `0x00` byte decodes as v2 (`tests/fixtures/session-v1.proxymate`). M14 also fixed postcard reading `RuleOrigin` (an internally tagged enum, which postcard can't deserialize): it now serializes by hand, the same bytes for postcard and the same tagged JSON, so flows a rule changed load from sessions and evicted live details again.
  - (M8) Tables: `meta` (format, version, saved time, app version), `flows` (the summary fields as columns, enums as their serde names; the `FlowDetail` as a postcard blob; the WebSocket message list and parsed SSE events as zstd'd postcard blobs), `bodies` (zstd, still content-encoded) and `messages` (WebSocket payloads, zstd). Flow ids are renumbered `0..n` in the order saved.
  - (M8) Saves run on a background thread with progress, into a temporary file in the target directory that replaces the target only once complete. HAR exports stream one entry per line the same way.
  - (M8) Every opened document is its own store (`StoreId`; the live capture is `LIVE_STORE` = 0): a `Store` for summaries and views, and a `SqliteBackend` for details, bodies and message logs (`SegmentBackend` is the live one). A document's view ids are `store << 24 | n`, so view calls need no store; flow calls take one (`Engine::*_in(store, …)`, and the Tauri commands' `store` argument). An imported HAR is converted into the same tables in an in-memory SQLite database.
  - (M8) `pmbody://localhost/<store>/<flow>/<part>` serves any store (`live` or a document's id).
- **App database.** `app.sqlite` (rusqlite, WAL) holds rules, settings, the SSL include/exclude lists, the LAN client allow-list and (M7) the MCP settings, bearer token and audit log (`mcp_audit` table).
  - The SSL lists (include, exclude, bypass, insecure upstream) still live in `<data_dir>/ssl.json` (M2).
  - (M9) The LAN client allow-list is a `devices` table (ip, nickname, allowed); LAN access on/off and the chosen interface are the `lan` settings row. Like the rules, they stay in memory for an engine without a data dir.

### Filtering at 100k+ rows (in Rust)
- **Views.** Each `View` holds `{CompiledFilter, SortSpec, indices: Vec<u32>}` and is maintained incrementally as flows arrive and change.
- **Refilter speed.** A full refilter is a linear scan of the summaries (rayon above 50k), with a target under 10 ms.
- **Deep filters.** Header and body predicates run as a cancellable background job that streams matching ids into the view.
  - (M10) The DSL's `header:`/`reqheader:`/`resheader:` (a substring of a `name: value` line) and `body:`/`reqbody:`/`resbody:` (a substring of the decoded body, its first 4 MB) are deep terms (`store/deep.rs`). The summary pass treats them as unknown; a view whose filter has any queues every finished flow that passes the rest as a candidate, and a `pm-deep-search` thread per view checks them 512 at a time on the rayon pool and adds the matches (appended in arrival order, else a resort). Flows still in flight are checked when they finish. A filter change or dropping the view cancels the job. `ViewDelta.deep`/`ViewInfo.deep` carry `{checked, total, matched, running}` for the footer.
  - (M10) MCP's `list_flows`/`wait_for_flow` evaluate the same terms inline, flow by flow, only until the page is full.
- **Filter DSL.** One handwritten parser (`store/query.rs`, M7) is shared by the search box and MCP. Example: `host:*.example.com method:POST status:4xx ct:json app:Safari dur>500 size>1mb -host:*.google.com body:token "text"`. (M10) `is:pinned`; the search box autocompletes keys, operators and known hosts, apps and content types (`ui/src/lib/dsl.ts`).

## Proxy engine (pm-core)

### Crates
| Purpose | Crate |
|---|---|
| Runtime | tokio |
| HTTP/1.1 + HTTP/2 | hyper 1.x + hyper-util (explicit http1/http2 builders, `preserve_header_case`) |
| TLS | rustls 0.23 + tokio-rustls with the `ring` provider |
| Upstream certificate checks | rustls-platform-verifier (uses the OS trust store, so corporate CAs work) |
| Pooled upstream client | hyper-util's pooled client for plain HTTP; must not use the system proxy, to avoid loops. Decrypted HTTPS doesn't pool: each client connection gets its own upstream TLS connection, opened during the handshake so its ALPN can be mirrored, and redialled if the upstream closes it (M2). hyper-rustls is not used |
| Cert generation | rcgen |
| Leaf cert cache | moka |
| WebSockets | tokio-tungstenite |
| Content decoding | flate2, brotli and zstd, run synchronously on stored bodies when the inspector asks, and on bodies buffered for a rewrite or breakpoint (M5; up to 32 MB, so no async-compression) |
| Rule matching | regex (with `size_limit`) and globset |
| App database | rusqlite (bundled SQLite, WAL) |
| Concurrency | arc-swap, parking_lot, rayon |
| Scripts (M14) | rquickjs `=0.14.0` (QuickJS-NG), without `parallel`, `futures`, `loader` or `bindgen`; `url` for WHATWG URLs |
| QR codes | qrcode |
| Network interfaces | if-addrs |

We build our own engine and use hudsucker only as a reading reference. Its handler model can't express editable breakpoints or ALPN mirroring.

### Connection pipeline
1. **Accept and sniff.**
   - Loopback clients and this machine's own addresses are always allowed. A new LAN IP raises an "Allow?" prompt (with a nickname field), and its connections are held for up to 30 s while the user decides, then refused (`403` for HTTP). Answers persist; pending prompts don't. An allowed device's flows are labelled `Nickname (10.0.0.23)` (or just the IP) in the Client column and the sidebar's Apps.
   - Then peek at the first bytes to choose a path: `CONNECT` goes to the tunnel, an absolute-form URI goes to the forward proxy, and an origin-form request addressed to us goes to the **onboarding server** (`/`, `/cert.pem`, `/cert.crt`, `/proxymate.mobileconfig`).
   - (M9) An absolute-form request for `proxy.mate` (any port) or for one of our own addresses on the listener's port also gets the onboarding server, which is what stops proxy loops. `CONNECT proxy.mate:443` is refused with `502`, so browsers that try https first fall back to the plain page. Onboarding requests are never recorded.
   - (M9) The `.mobileconfig` is an unsigned profile with one `com.apple.security.root` payload; its identifiers and UUIDs derive from the CA fingerprint, so reinstalling replaces it and a regenerated CA gets its own.
   - (M9) **LAN access** rebinds the listener from `127.0.0.1` to `0.0.0.0` on the same port (falling back to the old listener if that fails). The chosen interface (from `if-addrs`, Wi-Fi and Ethernet first) only decides the address the toolbar's "Listening on …", the setup URL and the QR codes show; the system proxy, the trust check and the terminal env keep using loopback.
2. **CONNECT.** Reply `200`, then decide between MITM and passthrough. The inputs are the SSL include/exclude globs, per-app exclusions and the auto-learned pinning bypass list.
   - The default is to MITM `*` except Apple, iCloud and OCSP hosts, plus a few others that pin.
   - Passthrough uses `copy_bidirectional` and records one tunnel flow.
3. **MITM handshake, upstream first.**
   - Read the client's ClientHello with `LazyConfigAcceptor` to get the SNI and ALPN.
   - Connect upstream offering the same ALPN, and see what upstream picks.
   - Finish the client handshake offering only that protocol. Three prebuilt `ServerConfig`s cover this: `[h2]`, `[http/1.1]` and `[]`.
   - If the upstream handshake fails, finish the client handshake anyway and answer every request with a readable 502 page; each request's flow fails with the reason and keeps the rejected chain for the TLS tab.
   - Plain HTTP inside a CONNECT is served as HTTP. Passthrough tunnels, and connection-level failures with no request, are recorded as one `CONNECT` flow.
   - The leaf chain sent to clients includes the CA. Upstreams are verified with `rustls-platform-verifier` plus any configured extra roots; a per-host "allow insecure upstream" list skips verification (signatures are still checked).
4. **Leaf certs.**
   - Each host gets an ECDSA P-256 leaf cert with SAN, EKU serverAuth, validity of 365 days or less (backdated 1 day) and a unique serial.
   - All leaves share one keypair, so issuing a cert takes about 50 µs.
   - The CA is ECDSA, with `CA:true` and `keyCertSign`. Its CN includes the machine name and date. The key file is mode 0600, and the user can regenerate the CA.
5. **Pinning detection.** If the client sends an `unknown_ca`, `bad_certificate` or `certificate_unknown` alert, closes during the handshake, or closes within 2 s of the handshake without sending any data, mark the flow `likely_pinned` and offer "Add to SSL bypass". The same signal appears when a client simply doesn't trust the CA yet, and the UI says so.
6. **WebSockets.**
   - Strip `Sec-WebSocket-Extensions` so frames stay uncompressed.
   - On `101`, wrap both upgraded connections and relay the frames, recording direction, opcode, size and time.
   - Payloads are capped at 1 MB.
   - Handled on every h1 path: absolute-form `ws://`, plain HTTP inside a CONNECT, and `wss://` inside the MITM (the upstream h1 connection is taken over by the upgrade; the next request redials).
   - The flow's scheme is `ws`/`wss`, its status pill reads "Active" while open, and the close (code, reason, which side) is recorded; a connection that drops without a close frame is recorded as `1006`.
7. **Streaming.** Bodies are tee'd by default, so SSE and LLM token streams stay live in the UI. A `text/event-stream` response is also parsed incrementally into events (id, event, data, retry), each timestamped as it completes.
8. **Port.** Listen on 9090. If it's taken, try 9091–9099 and show the port in use.
   - (M10) The port and the plain-HTTP pool (idle timeout, idle connections per host, connect timeout) are `ProxySettings` (`app.sqlite` row `proxy`, Settings › Proxy and Advanced); a change restarts the listener on the same interfaces and keeps the old one if the new port can't be bound. A bind failure says which app holds the port (`ProcessInfo::listener_pid`) and points at Settings.
9. **Proxied terminal.** "Copy terminal env" sets `HTTP(S)_PROXY`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE` and `CURL_CA_BUNDLE`. (M10) The last three replace a tool's roots, so they point at `<data dir>/ca/bundle.pem` (the OS roots from `rustls-native-certs`, then our CA), rewritten each time; Node's adds to its own and gets the CA alone.

### Known limitations (documented in the UI)
- The Raw tab is a reconstruction, not the exact wire bytes.
- TLS 1.0/1.1 upstreams fail, with a clear error.
- h2c is recorded but deferred.
- HTTPS in absolute form (`GET https://…` sent to the proxy) is refused with 501; clients must use CONNECT.
- WebSocket messages are reassembled and re-framed, so fragmentation on the wire may differ from what the peer sent. Pings are forwarded and also answered by the proxy, so a pinging side may see two pongs.
- (M19) A WebSocket message held by a delay or a breakpoint holds the ones behind it in its direction (up to 1,024 read ahead, then the peer is pushed back). Control frames (ping, pong, close) are never held or rewritten.
- A compressed (`Content-Encoding`) event stream is parsed once it is complete, without per-event times.
- The flow table's Status column shows `101` for a closed WebSocket; the close code and reason are in the WebSocket panel.
- Clear drops pinned flows too. (Until M17 a saved session didn't keep pins; format 4 keeps them with labels and comments.)
- A deep search reads each candidate's detail and decoded body (its first 4 MB) from disk, so on a large capture it takes seconds; rows stream in as it goes.
- HTTP/1.1 header names are forwarded with their original case, but recorded lower-cased (hyper doesn't expose its case map) and shown in Title-Case.
- LAN clients are identified by IP address: a device that gets a new address is asked about again, and renaming a device doesn't relabel its earlier flows. LAN access listens on IPv4 only.

## Rules engine
- **Data model.** A `Rule` has `{id, name, enabled, order, origin: User|Preset{preset}|Agent{client, session, created_at_ms}, group?, matcher, actions[]}` (`pm-model/src/rules.rs`, serde + specta + schemars so the M7 MCP schemas are the same types).
- **Rule groups.** A `RuleGroup{id, name, enabled, order, origin}` is a named set of rules, say the ones for one ticket, switched on and off together. A rule runs only while it and its group are enabled (`Rule::is_active`); turning a group off leaves each rule's own flag alone, so turning it back on restores exactly what ran. The list is kept in sections, ungrouped rules first and then group by group in group `order`, and `rules::arrange` renumbers `order` after every change so it alone says where a rule runs (built-in rules stay ahead and ungrouped). A rule naming a missing group is refused on save and loses the group on load. `Engine::create_rule_group`, `patch_rule_group`, `delete_rule_group{delete_rules}` (else its rules stay, ungrouped), `reorder_rule_groups` and `move_rules_to_group` change them with the rules in one `change` (validated, saved in one transaction to the `rule_groups` table, compiled, pushed as a `RuleBook{rules, groups}`). `delete_agent_rules` also removes agent groups left empty.
- **Matcher.** Matches on methods, scheme, host, port, path, query and header KV matches (each can be negated), client app, and an optional response matcher (status ranges, content-type).
  - Patterns can be Exact, Glob or Regex, each with a case-insensitive flag. Exact and globs match the whole value; regexes are unanchored. In globs `*` crosses `/`, and a host glob `*.example.com` also matches `example.com`.
- **Actions:**
  - Headers: `SetHeader`, `AddHeader` (M13: appends a value, for repeated headers), `RemoveHeader`, `ReplaceHeaderValue`.
  - Query: `SetQuery`, `RemoveQuery`.
  - Body: `ReplaceBody`, `SetBody`, `JsonSet`, `JsonRemove` (by JSON pointer; `JsonSet` creates missing members, `-` appends; M13: `JsonSet.raw` is the value as exact JSON text, and both edit the bytes in place, see "M13"), `FormSet`, `FormRemove` (M13: form-urlencoded fields).
  - Status: `SetStatus`.
  - Routing: `MapLocal` (an inline body, a file, or a directory root mapped by path suffix: the whole path is tried, then with leading segments dropped; `..` never leaves the root) and `MapRemote`.
  - Flow control: `Breakpoint{request,response}`, `Delay`, `Throttle` (token bucket, kbps down/up plus latency), `Block` (a status code or a connection reset: h1 closes the connection, h2 resets the stream).
  - (M14) Scripts: `Script{script_id}`. It names a rewrite or mock script (see "Scripting (M14)").
  - (M19) WebSocket messages: `WsMessage{direction?, filter?, op}` (see "M19").
  - (M20) Recordings: `ServeFrom{source, key, on_miss, pick}` answers from the mock library, terminal like `MapLocal` (see "M20").
  - Annotation: `Comment{text}` puts a comment on each flow the rule matches (the same note as a user's, found with `comment:`); the last variant. It applies once the whole rule matches: in the request phase (a blocked flow too), or in the response phase if the rule has a response matcher. Rule comments are added to the flow's comment after "; " (the `RuleComment` ingest event, skipping text the comment already holds, up to 10,000 characters). It changes no traffic, so it isn't recorded as an applied rule and doesn't set `edited`; the dry run notes it.
  - Header, body and delay actions carry a `phase` (request or response).
- **Compilation.** Rules compile to a `CompiledRuleSet`, which is swapped in atomically with ArcSwap.
  - Every pattern becomes a byte regex (globs via globset) built with `RegexBuilder::size_limit` (256 KB compiled, 4096 characters of source). Errors name the rule, the field and the reason ("rule "x", host: invalid regex: unclosed group").
  - A host `RegexSet` prefilters candidate rules.
  - Every rule is compiled on save, enabled or not, so a broken rule is never stored.
  - Each flow snapshots the rule set when it starts. (M19) A WebSocket's messages are matched against the current rule set, again whenever it changes, so a rule added while a connection is open applies to its next message.
- **Persistence.** `app.sqlite` (rusqlite, bundled, WAL) in the data dir holds the rules (one JSON document per row, so new action fields need no migration) and the rule settings. An engine without a data dir keeps them in memory. The SSL lists stay in `ssl.json` for now; the device allow-list joined in M9.
- **Evaluation order** (`pm-core/src/rules/eval.rs`, applied on the wire by `pm-core/src/proxy/exchange.rs`):
  1. **Request phase.** All matching rules run in `order`; this is not first-match.
     - A `Block` in any matching rule stops the flow before any rewrite.
     - Header, query and body rewrites apply in sequence.
     - If several `MapRemote` rules match, the last one wins. It is applied before the breakpoint, so the breakpoint shows the final URL. Another HTTPS origin is reached over a new HTTP/1.1 TLS connection (there is no pooled HTTPS client).
     - Request delays add up; the last `Throttle` wins.
     - `MapLocal` is terminal: the first one wins, it skips the upstream (and the request breakpoint, since nothing is sent), but response-phase actions still run on its answer. (M20) So is a `ServeFrom` hit, or its 404/502 miss: the first answer of Map Local, a mock script or a recording wins.
     - (M14) A `Script` action runs in place, in rule and action order, so it sees the edits before it: a rewrite script's `onRequest`, or a mock script's `onMock`. A mock answer is terminal like `MapLocal`: the first answer (Map Local or mock) wins, and later script actions in the request phase don't run. A script that throws, times out or returns something unusable is skipped and recorded in `FlowRules.scripts`; the flow goes on without it.
     - The request breakpoint fires **last**, so the user edits exactly what will be sent.
  2. **Response phase.** Gated by the response matcher (against the response as it arrived): rewrites run (including `onResponse` scripts, given the request as it was sent), then the response breakpoint, then response delays and the throttle's latency.
  3. **Recording.** Each flow records which rules applied (`FlowDetail.rules`: applied rules with their phase, `rewrite_skipped`, `breakpoint_timeout`, `mocked`) and sets `edited`. That drives the Edited column and the inspector badges. The recorded request and response are what was sent after rules, not the originals (keeping both is a follow-up).
  - (M19) A WebSocket handshake goes through the request phase and, on `101`, the response phase's header actions and delay; its messages run `WsMessage` actions and `onWsMessage` scripts (see "M19").
- **Breakpoints.**
  - (M10) The Breakpoint Editor edits bodies in CodeMirror, highlighted from the Content-Type.
  - `BreakpointManager` keeps a `DashMap<BpId, Pending{snapshot, oneshot::Sender<Resolution>}>`.
  - A resolution is `Continue{edits}`, `Abort` or `Respond`. Edits can change the method, URL (another origin is dialled directly), status, headers and body.
  - The timeout comes from the rule settings: 300 s by default, 0 waits forever. On timeout the flow continues unmodified and is marked `breakpoint_timeout`.
  - The UI and MCP can both resolve a breakpoint. The first to resolve wins; later ones get "already resolved".
  - Bodies up to 16 MB can be edited; above that only the head. A paused flow shows the violet Paused pill; other h2 streams on the connection keep flowing. If the client goes away while paused, the flow fails.
  - The queue is pushed to the UI on the publisher tick whenever it changes.
- **Body policy.** By default bodies stream. If any body action, script or breakpoint applies, the body is buffered up to 32 MB, decoded, transformed, and re-sent identity-encoded with a fresh Content-Length (h1 chunking is dropped). Decoding is synchronous on the stored bytes (no async-compression).
  - (M14) A buffered body that nothing changed (a script that only read it, a breakpoint continued without editing it, a body action that matched nothing) is forwarded as the original wire bytes, still content-encoded. An event stream is never buffered for a script.
  - A body over the cap is forwarded untouched (what was read, then the rest of the stream) and the flow is marked `rewrite_skipped`; so is a body that can't be decoded.
- **Presets.** "Map Local…" and "Breakpoint…" in the flow context menu create pre-filled rules (`Engine::draft_rule_in`, matching the flow's method, host and path), on live flows and (M13) saved sessions and HARs. "Rewrite…" opens the Rewrite dialog (M13); its preset drafts no actions. The rules editor has a "Test against selected flow" dry run (`Engine::test_rule_in`, any store), computed in Rust with the proxy's own evaluator.
- **Throttle.** The toolbar's network conditions are the built-in rule `builtin-throttle`: it matches everything, sits ahead of every other rule, is disabled by default and can't be deleted.

## Scripting (M14)
JavaScript on an embedded QuickJS (rquickjs 0.14, QuickJS-NG). Scripts get no network, file access, `require`, `import` of other modules or timers. `crates/pm-core/src/scripts/proxymate.d.ts` is the API's source of truth; `prelude.js` (the JS half) and `native.rs` (the Rust built-ins) implement it.

- **Kinds.** A `Script` (`pm-model/src/scripts.rs`) is `{id, name, kind: rewrite|mock|view, enabled, source, origin: RuleOrigin, view: Option<ViewConfig{matcher, parts, kinds}>, updated_at_ms}`.
  - Rewrite scripts export `onRequest(context, url, request)` and/or `onResponse(context, url, request, response)`; mock scripts `onMock(context, url, request)`, returning `{status, headers, body}` (or a string, bytes, any object as JSON, or `null` to pass). Both run only from a rule's `Action::Script{script_id}`, so one script serves many rules.
  - View scripts export `onView(context, flow)`, returning `[{title, kind: json|text|xml|html|hex|image, body}]`, and run when the inspector shows a body their `ViewConfig` matches.
- **Runtime (`pm-core/src/scripts/`).**
  - `ScriptHost` runs N = clamp(cores/2, 1, 4) worker threads (8 MB stacks), plus one for dry runs, started on first use. Each owns a `Runtime` and `Context` (a `Runtime` isn't `Send` without `parallel`). Jobs are sharded by script id with a bounded queue of 256 each (a full queue is a script error); answers come back over a tokio oneshot.
  - Each job carries an absolute deadline set when it is queued: a job still waiting when it passes fails without running, and a running one is stopped by the interrupt handler. 1000 ms for traffic and mock scripts, 3000 ms for views (`ScriptSettings`, the `scripts` settings row).
  - 256 MB of QuickJS heap and 1 MB of stack per worker. The context (and its runtime) is rebuilt after an interrupt, an out-of-memory error or a stack overflow, and after 64 modules (QuickJS never unloads one). Async entry points are supported by running the job queue until the promise settles or the deadline passes.
  - Each script is evaluated once per worker as an ES module and its namespace cached by source hash. There is no bytecode cache (loading bytecode is `unsafe` and unsound for untrusted input). `context.shared` is kept per script and source: saving a script, or a context rebuild, starts it over. Dry runs use their own worker and a fresh module each time, so they never touch traffic scripts' `shared`.
  - Saving a script evaluates it once (with the traffic timeout) to check it parses and exports its kind's entry point; a broken script is never stored.
- **Messages.** `method, url, scheme, host, port, path, query, headers, body, text, rawBody, bodyTooLarge` (and `status`). Header and query keys are lower-case (query keys as sent), a repeated name is a `string[]`. `body` is parsed lazily: JSON (with `JSON.parse` source access, integers beyond 2^53 as BigInt; written back with `JSON.rawJSON`), a form object, text, or `null` for binary. Dirty detection keeps an untouched message byte-identical: headers and query are compared with what came in, a read `body` with its canonical form when first read, `rawBody` byte for byte. Bodies over 16 MB, and event streams, reach scripts as `null` with `bodyTooLarge`.
- **Built-ins.** `atob`/`btoa` (QuickJS-NG's own), `TextEncoder`/`TextDecoder` (UTF-8, Rust-backed), `URL` (the `url` crate) and `URLSearchParams` (JS), `crypto.sha1/sha256/sha512/hmac/randomUUID` (`ring`, `uuid`), `Proxymate.base64Decode/base64DecodeText/base64DecodeJson/base64Encode` (standard and URL-safe, padded or not), `Proxymate.decompress` (the inspector's decoder), `Proxymate.parseJson/stringifyJson` (BigInt-safe) and `console.*` (the script console). `scripts/api_surface.txt` lists them; a Rust test checks it against the runtime's globals and a vitest checks it against the `.d.ts` and the editor's completions.
- **Rules.** `CompiledRuleSet::compile(rules, scripts)` resolves each `Action::Script` to the `CompiledScript` (source, exports) as it is then; each flow keeps the snapshot it started with, so editing a script never changes a flow halfway. A missing script or a view script in a rule is a compile error; deleting a script some rule runs is refused, naming the rules; a disabled script does nothing. `touches_body` is true for a script in each phase it exports. Script problems are `ScriptIssue`s in `FlowRules.scripts` (session format 2) and show as badges in the inspector.
- **View scripts.** `Engine::run_view_scripts(store, flow, part)` matches each enabled view script on the summary and detail first (its matcher through the rules compiler, plus parts and content kinds) and only then reads the bodies. It works on the live capture, saved sessions and HARs. Results for finished flows are cached in moka (64 MB, weighed by bytes) by (store, flow, part, script id, source hash); flow and store ids are never reused, so no epoch is needed. Each view is capped at 8 MB.
- **Dry runs and console.** `Engine::test_script(store, flow, {script_id | source, kind, part})` runs a saved or unsaved script against a recorded flow in any store: before and after for rewrites, the mock's answer, or the views, plus what it logged. The script console keeps the newest 2,000 entries; subscribers are told the newest sequence number on the publisher tick and fetch entries with `script_console(since, limit)`.
- **Files.** Scripts are rows of a `scripts(id, json)` table in `app.sqlite`. Export and import are `.js` files with a `/* proxymate: {"name", "kind", "enabled", "view"} */` header; a file without one imports with its kind from its exports and its name from the file name.
- **UI.**
  - The Scripts window (`ui/src/components/Scripts/`; toolbar, ⌘K, File › Scripts… ⌘⇧J): scripts grouped by kind with enable switches and agent badges; a CodeMirror JavaScript editor with completions from a hand-kept map (`lib/scripts.ts`, checked against the `.d.ts`); "Where it runs" (view scripts: a `MatcherBuilder` plus part and kind toggles) or "Used by rules" with "Create rule for selected flow"; Test (before/after, the mock answer, or the views) and Console tabs; Copy type definitions, Export, Import. Templates (`crates/pm-core/src/scripts/templates/*.js` since G10, imported raw by the UI and run by a Rust test too): decode a base64 JSON field, decode a JWT, add a header, modify a JSON field, mock JSON.
  - `BodyViewer` gets a "Scripts" group in its viewer dropdown and shows the first script view unless the user picked a built-in viewer (`pickedScriptView`/`scriptViewsOff` in `store/ui.ts`). Views render through the existing viewers; a script's error shows as a note. Script views also show for bodiless messages (a JWT in a header).
  - The flow menu has "Script ›" (new view, rewrite or mock script for that flow); `ActionListEditor` has a "Run script" action with a script picker.
- **Risks.** C build of QuickJS on every target (prebuilt bindings exist for macOS x86_64/aarch64, Linux and Windows MSVC; whichever of M12 and M14 lands second shows it building on Windows CI); CPU-heavy scripts slowing flows (timeouts, queue bounds, and a flow never waits longer than the timeout); agent-written code running in-process (no I/O, read-only mode hides every tool that saves or runs agent code, agent tagging).

## macOS integration (pm-platform)
- **CA trust.**
  - Install the CA into user-domain trust in the login keychain with `SecTrustSettingsSetTrustSettings` via security-framework (fallback: `security add-trusted-cert -r trustRoot -k login.keychain-db`). macOS shows its own password/Touch ID sheet, and no sudo is needed.
  - The wizard verifies trust with a real handshake: a `rustls-platform-verifier` client connects to our own MITM for `verify.proxymate.test`.
  - Trust is re-checked at launch, and the toolbar warns if it's missing.
  - Uninstall removes the trust setting and deletes the cert.
  - For Firefox, the wizard explains `security.enterprise_roots.enabled`.
  - (M4) The probe host `verify.proxymate.test` is answered by the proxy itself: no upstream dial, no flow. An empty user-domain trust array ("always trust") counts as trusted; security-framework's own check misreads it.
- **System proxy.**
  - Use `networksetup` per active service (an enabled service with an IPv4/IPv6 address) for web, secure web and the bypass domains `localhost 127.0.0.1 *.local 169.254/16`.
  - **Spike result (M4, macOS 27.0 26A428):** `networksetup` writes without any prompt for an admin user (it is Apple-entitled for `system.services.systemconfiguration.network`), about 20-35 ms a call. The `SCPreferencesCreateWithAuthorization` fallback is not needed and was not built. Independent reads and writes run concurrently (checked safe: no lost updates).
- **Restoring the system proxy.**
  - Before changing anything, write a backup file containing the pid, host and port.
  - Restore on quit, on SIGINT/SIGTERM and from the panic hook.
  - A detached **guardian process** (`proxymate --sysproxy-guardian <pid> --data-dir <dir>`, in its own process group) waits on kqueue `NOTE_EXIT`, so a SIGKILL or crash still restores. Measured: 0.26 s from SIGKILL to `scutil --proxy` showing the proxy off.
  - At startup, a stale backup whose pid is dead also triggers a restore.
  - A service is only restored if its setting still points at us.
- **Client app detection.**
  - For loopback peers, map the peer port to a pid with libproc (`proc_pidinfo` FD scan, cached, coalesced, and run in spawn_blocking off the hot path).
  - From the pid, find the `.app` bundle to get the name and bundle id. Helper processes map to their parent app.
  - For XPC services and framework processes (Safari's network process lives in WebKit.framework) the pid macOS holds responsible (`responsibility_get_pid_responsible_for_pid`, looked up with dlsym) names the app. Plain executables (curl, node) show their own name.
  - Icons come from `NSWorkspace.iconForFile` via objc2-app-kit and are served through a `pmicon://` URI scheme. They follow the user's icon style (clear or tinted icons stay clear or tinted).
  - Per-app SSL exclusions (`SslSettings.exclude_apps`, by bundle id or tool name): a CONNECT waits up to 500 ms for its client app when any app is excluded.
  - The sidebar's Domains group hosts under a registrable domain by a small heuristic (two labels, three under `co.uk`-style suffixes), not the Public Suffix List.
  - Remote devices show their IP plus a nickname from the allow-list.
- **iOS Simulator.**
  - `xcrun simctl list devices booted -j`, then `xcrun simctl keychain <udid> add-root-cert`. "Install to all booted" is one click.
  - The simulator uses the Mac's system proxy, so no extra proxy setup is needed. (M9) The wizard checks that the system proxy is on and offers to turn it on.
  - (M9) Simulator processes are recognised by their `CoreSimulator` paths and named `<app> (Simulator)`; the wizard's live check waits for the first decrypted HTTPS flow from one. The Android emulator's traffic arrives from its qemu process and shows as `Android Emulator`.
- **Android (M9).**
  - Phones are set up by hand (Wi-Fi proxy, the CA as a user certificate, a debug-only `network_security_config.xml` for the user's own apps); the wizard shows the steps and a QR code of the setup page.
  - Emulators are set up over `adb` (from the SDK's usual places, then `PATH`): `settings put global http_proxy 10.0.2.2:<port>`, cleared with `:0` on quit, and `adb push` of the DER to `/sdcard/Download/` for the user to install.
- **Commands (M9).** `simctl` and `adb` run behind a `command::Runner` trait in `pm-platform`, so their command lines and output parsing are tested with a fake runner.
- **Linux and Windows equivalents (M12).**
  - Linux: `pkexec update-ca-certificates`/`update-ca-trust` plus NSS `certutil`; proxy via gsettings or kwriteconfig; app detection via netlink sock_diag and `/proc`.
  - Windows: the CurrentUser ROOT store; proxy via the HKCU Internet Settings registry key and `InternetSetOption`; app detection via `GetExtendedTcpTable`; the guardian uses `WaitForSingleObject`.

## MCP server (pm-mcp, rmcp)
- **Transport.**
  - Streamable HTTP on `127.0.0.1:9095/mcp` (rmcp `=3.6.0`, mounted in axum). `PROXYMATE_MCP_PORT` overrides the port; a taken port is retried every 5 s and the reason shown in Settings.
  - Each install gets its own bearer token (32 random bytes, in `app.sqlite`; regenerable). rmcp checks `Host` (loopback names only) and `Origin` (none, or a loopback page such as the Inspector's), which blocks DNS rebinding.
  - (M7) Only the protocol versions that still have `initialize` and sessions (up to 2025-11-25) are offered: the session carries the client's name, `tools/list_changed` and resource subscriptions. The 2026-07-28 stateless lifecycle is a follow-up.
  - (M7) A session idle for 5 minutes is closed (one-shot clients rarely send `DELETE`); the client re-initializes on its next request. The toolbar counts open sessions.
  - Settings has a copy button for `claude mcp add --transport http proxymate … --header "Authorization: Bearer …"` and for the `mcpServers` JSON.
- **Stdio bridge.** `proxymate mcp-stdio` (and `proxymate-cli mcp-stdio`) reads the token from `app.sqlite` in the app's data dir and relays JSON-RPC to the HTTP endpoint (rmcp's stdio transport on one side, its HTTP client transport on the other). If nothing listens it runs `open -g -b dev.proxymate.desktop` once and retries for 10 s.
- **Headless.** `proxymate-cli serve --mcp[=PORT]` runs everything without the UI, for CI.
- **Read-only mode.** The mutating tools disappear from `tools/list`, every session gets `tools/list_changed`, and a mutating call is refused (and logged as refused).
  - Every tool carries `readOnlyHint`/`destructiveHint` annotations.
  - Every call goes into the audit log (`app.sqlite`, newest 10,000 kept) with the client name from `initialize`, the arguments (cut at 4 KB), the outcome and the time taken.
- **Tool schemas.** Built from the parameter structs' schemars derives, which embed the `pm-model` rule and breakpoint types; nullable types and bare `true` schemas are rewritten so stricter clients accept them.
- **Filter DSL (M7).** `pm-core/src/store/query.rs`: `host: path: method: scheme: status: ct: app: state: is:edited dur size reqsize id`, `-` negation, quoted phrases, bare words search the URL. MCP parses strictly (unknown keys are errors); the search box parses leniently (a term that doesn't parse is text). Autocomplete is M10.
  - Every `filter` parameter (`list_flows`, `search_flows`, `wait_for_flow`, `export_har`) describes the whole DSL in its schema (`filter_dsl!` in `pm-mcp/src/tools/flows.rs`), so agents see every key, `comment:` and `label:` included, without a failed call first. A test checks it against `pm_core::FILTER_KEYS`.
  - `create_rewrite` takes `comment`, a `Comment` action after the others.
- **Read tools:**
  - `get_status`, `list_flows{filter?, since_id?, limit, cursor, sort}`.
  - `search_flows{query, regex?, scopes, filter?}`: URL, headers and decoded bodies (first 1 MB), newest first, 2,000 flows per call, with snippets.
  - `get_flow{id, include}`, `get_flow_body{id, part, decode, format, json_pointer?, offset, max_bytes}` (64 KB by default, 1 MB at most).
  - `get_websocket_messages`, `wait_for_flow{filter, timeout_ms, after_id, include_active}`.
  - `list_rules{origin?, group?}`, `get_rule`, `list_rule_groups` (with rule counts), `list_breakpoints`, `get_breakpoint`.
  - `export_curl{id}`, `export_har{ids? | filter, limit}` (inline JSON, up to 4 MB; bigger exports go to a file from the app).
- **Script tools (M14):** `list_scripts`, `get_script`, `get_flow_views` and `get_script_console` read; `create_script` (Agent origin), `update_script`, `set_script_enabled`, `delete_script`, `delete_agent_scripts` and `test_script` (it runs agent code, so read-only mode hides it too) write. Resources `proxymate://scripts` (updated on change) and `proxymate://scripts/api` (`proxymate.d.ts`).
- **Write tools:**
  - `create_rule`, `update_rule`, `set_rule_enabled`, `delete_rule`, `delete_agent_rules`. Rules agents create get `origin: Agent{client, session, created_at_ms}`.
  - Rule groups: `create_rule_group{name, enabled, rule_ids}`, `set_rule_group_enabled`, `update_rule_group`, `move_rules_to_group{rule_ids, group?}` and `delete_rule_group{group, delete_rules}` (destructive). A group is named by id or exact name; `create_rule` and the sugar tools take `group` to create straight into one.
  - Sugar tools: `create_map_local`, `create_breakpoint`, `create_rewrite`, targeting a URL pattern (`https://api.example.com/v1/*`) or a recorded flow (`flow_id`).
  - `resolve_breakpoint{id, resolution}` (M19: a held WebSocket message is continued with `body`/`body_base64` edits or aborted, which drops it), `set_recording`, `clear_flows`.
  - (M19) `send_websocket_message{id, direction, payload, binary}` and `close_websocket{id}`; `get_websocket_messages` reports each message's `edited`, `injected` and `dropped` flags and an edited one's `original`.
  - `replay_flow{id, modify?, apply_rules, wait}`, `send_request`. Both wrap `Engine::send(RequestSpec, SendOpts) -> FlowId` (M8): `request_spec(store, id, editable)` gives the recorded request to modify, `SendOpts{apply_rules, wait, origin: User | Agent{client}}` the rest; `har_json` and `curl_command` back `export_har` and `export_curl`.
- **Resources:**
  - `proxymate://status`, `proxymate://rules` (updated when rules change).
  - `proxymate://breakpoints`, which is subscribable and notifies on every hit (hits within one 50 ms publisher tick share a notification).
  - Templates: `proxymate://flows/{id}`, `…/request/body`, `…/response/body`, `…/ws`.
- **Prompts.** `investigate_failures` and `mock_endpoint`.
- **In the UI.** Agent rules show an "AI · <client>" badge, and there's a "Remove all agent rules" button. The toolbar shows an MCP indicator with the number of connected clients. Settings › MCP has the enable and read-only switches, the copy buttons, token regeneration, connected clients and the audit log. The engine pushes rule changes (`subscribe_rules`), so the Rules Editor follows edits agents make.
- **Engine.** The breakpoint queue, the rule list and the MCP status each push to any number of subscribers (`notify.rs`), so the UI and every MCP session can watch.

## UI (apps/desktop/ui)

### Stack
- React 19, TS strict and Vite.
- `@tauri-apps/cli` as an npm devDependency.
- tauri-specta generates both the TS types and the command wrappers. Fallback: ts-rs.
- **State and data:** Zustand for UI state and TanStack Query for detail, bodies and rules.
- **Table:** TanStack Virtual over a hand-built div table with fixed 22 px rows, plus a non-reactive row cache.
- **Body viewers:** CodeMirror 6 for bodies and Raw, and a custom virtualised JSON tree that parses in a Web Worker.
- **Design system: shadcn/ui** (Radix primitives + Tailwind v4 + lucide icons). The components are copied into `ui/src/components/ui/`, so we own them and can restyle them freely.
  - **Why shadcn:** it fits the stack already chosen, it's themed entirely through CSS variables (which matches the colour-token plan), and its command palette, context menu, resizable panels, tabs, dialogs, sheets and tooltips cover most of the chrome.
  - **Customisations for a native, Proxyman-like density:**
    - A compact scale: 12–13 px text, 24–28 px controls, tighter radii.
    - The system font stack (`-apple-system`/SF Pro), and SF Mono/JetBrains Mono for data.
    - A `ui/src/styles/tokens.css` that defines both the shadcn variables (`--background`, `--primary`, …) and the app tokens (`--m-*`, `--s-*`, `--url-*`).
  - **Building blocks:**
    - `Resizable` (react-resizable-panels) for the three-pane and request/response splits.
    - `Command` (cmdk) for a ⌘K palette and the DSL autocomplete.
    - `ContextMenu` for row actions, `Sheet`/`Dialog` for the wizards, and `sonner` for toasts.
  - **Not shadcn:** the flow table is the custom virtualised div table, not shadcn's DataTable, which is TanStack Table based and too heavy for 100k rows. The JSON tree, hex view and CodeMirror viewers are also custom.
  - **Native macOS chrome:**
    - Tauri `titleBarStyle: "Overlay"` with inset traffic lights and the toolbar drawn in the title bar area.
    - A sidebar vibrancy effect via the `window-vibrancy` crate (`NSVisualEffectMaterial::Sidebar`).
    - On Linux and Windows the sidebar uses a solid fallback colour.

### Layout
- **Toolbar.** Record, Compose, Clear, "Listening on …" (click it to open device setup), Throttle, the breakpoint queue badge, the system proxy toggle, cert status, MCP status and Settings.
- **Sidebar.**
  - Favorites, Pinned and Saved sessions.
  - All, split into Apps (icon and count) and a Domains tree. The counts are aggregated in Rust.
  - A filter box.
- **Filter row.** The chips plus a DSL search box with autocomplete.
- **FlowTable.**
  - Columns: #, state dot, colourised URL, Client, Method pill, Status pill, Time, Duration, Req size, Resp size, Proto (`h2`/`1.1`), SSL (decrypted, passthrough or likely pinned), Edited, Tools.
  - Columns can be resized, reordered, hidden and sorted.
  - The context menu has copy URL/cURL, Replay, Edit & Replay, Pin, Map Local…, Breakpoint…, Rewrite…, Export HAR and Add to SSL bypass. (M15) Its first item copies the cell under the cursor ("Copy Status 200"); a Copy submenu has the host, path, headers, decoded bodies and raw messages; Filter by narrows the search to the flow's host, method, status or app. The row's "…" opens the same menu.
- **Detail pane.**
  - A URL bar with method and status pills.
  - Request | Response split, with tabs Header, Query, Cookies, Body, Raw, JSON, Form, Hex, Preview, Timing and TLS. Timing and TLS sit in the Response pane; the URL bar shows the HTTP version.
  - A WebSocket frame panel and an SSE event list.
- **Footer.** Clear, Filter, Auto Select, "n/m rows selected", ↑↓ throughput and deep-search progress.
  - (M10) Throughput is the rate of change of the body bytes the store has seen (`StorageStatus.sent_bytes`/`received_bytes`, pushed with the storage status); a disk-full write error shows as "Not recording bodies".
- **Keyboard (M10).** `ui/src/lib/commands.ts` is the one list of commands: the ⌘K palette (shadcn `Command`) lists them all, and the ones with a key run from `hooks/useShortcuts.ts`: ⌘R replay, ⌘⌫ clear (not while typing), ⌘E record, ⌘F search flows (in a body viewer CodeMirror's own search), ⌘L filter apps and domains, ⌘, settings. The table takes ↑/↓, PgUp/PgDn, Home/End and Enter (to the inspector); Escape in the inspector returns. Every focusable element has a visible ring.
- **Columns (M10).** Resize by the header's edges (double-click resets), reorder by dragging headers, hide from the header's context menu; widths, order, visibility and the sort persist in the webview's local storage (`store/prefs.ts`).
- **Replay and documents (M8).**
  - `Engine::send` runs the request through the same `proxy/exchange.rs` pipeline as proxied traffic (rules on or off), from a client that is Proxymate itself: plain HTTP on the pooled client, HTTPS over a one-off HTTP/1.1 TLS connection (no pooled HTTPS client). The flow is recorded even while recording is paused, its summary carries `sent_by` (`FlowRow`'s last field), and the URL column shows a "Replay" (or "AI") badge.
  - Replay sends the recorded bytes as they were (still content-encoded); Edit & Replay opens Compose with the body decoded and `Content-Encoding` dropped. Host, Content-Length and hop-by-hop headers are derived when sending. WebSocket flows can't be sent yet.
  - Copy as cURL (`io/curl.rs`) single-quotes everything, turns an `Accept-Encoding` curl can decode into `--compressed`, sends text bodies with `--data-raw` and binary or content-encoded ones with `--data-binary @-` from embedded base64 (or a file the user saves first, above 256 KB).
  - HAR 1.2 (`io/har.rs`, our own serde types) reads Chrome's `_webSocketMessages`, `_resourceType`, `_error`, base64 bodies and h2 pseudo-headers (dropped). Imported bodies are the decoded text the HAR holds, so they are stored without a content-encoding.
  - Opened documents show as tabs above the filter row and in the sidebar's Saved section. File → New Request…, Open…, Import HAR…, Save Session… (the active tab, all flows) and Export HAR… (what the table shows); the flow menu's Export HAR… exports that flow.
- **Settings (M10).** Proxy (port, LAN access and interface, system proxy, terminal env), SSL Proxying (decrypt, never decrypt, bypass and insecure-upstream lists, apps never decrypted), Clients (the LAN allow-list: allow, deny, rename, forget), Storage (usage and limits), Appearance (theme, reset columns), Advanced (breakpoint timeout, upstream pool) and MCP. A closed "Allow?" prompt leaves the device pending with a "device waiting" button in the toolbar; the prompt counts down to when held connections are refused (`DeviceClient.held_until_ms`).
- **Errors (M10).** A failed flow's inspector leads with what went wrong and the fixes that apply (`ui/src/lib/errors.ts`): the certificate wizard and SSL bypass for a client refusing our certificate, insecure upstream for an untrusted server certificate, SSL bypass for old TLS, the timeouts for timeouts. Regenerating the CA offers to remove the old CA's keychain trust.
- **Context menus (M15).** Everything that shows data has a right-click menu with the copy forms you'd want plus the actions its buttons already offer.
  - Name/value tables (headers, query, form, multipart part headers, TLS, certificates, SSE fields) copy a row's name, value or line (`Name: value`, URL-encoded `k=v`), the whole table or the table as JSON; header rows add cookies, the `Authorization` token and "Filter flows with this header" (`reqheader:`/`resheader:`). The URL bar copies the URL and its parts, method, status and cURL. Code views copy the selection (CodeMirror's own, which can span lines that aren't rendered) or everything shown. Every body viewer's menu ends with Copy body, Copy body as Base64 and Save body; the Body tab also has a Copy button. Hex rows, WebSocket and SSE messages (payloads fetched whole), timing, rule badges, failure banners, the toolbar address, the CA, document tabs, sidebar rows, Settings, devices, rules, scripts, console lines, paused flows and the Rewrite preview have their own.
  - Copies go through `ui/src/lib/clipboard.ts` (a short "Copied …" toast; a failure explains itself). Texts that are cut for display (dry runs, test results) copy whole. List menus are one menu per list: rows carry `data-menu-key` and `components/menus/useMenuTarget` resolves the row under the cursor.
  - Our menus replace the WebView's, which would have offered Copy, so menus on selectable text start with "Copy ⌘C" for the selection. Right-clicks no menu of ours handles keep the native menu only in text fields, editors and over selected text; elsewhere a release build shows nothing (no "Reload"). Debug builds keep the native menu for Inspect Element. Iframes (HTML preview, PDF) and native media controls keep theirs.
- **Windows.** Compose, Rules Editor (drag to reorder, collapsible rule groups with an on/off switch each, MatcherBuilder, ActionListEditor, dry run), Breakpoint Editor (queue plus editable message with Execute/Abort/Respond), Cert Wizard, Device Setup Wizard (Simulator / iPhone / Android / Android emulator, with QR codes and a live "waiting for device…" state), Settings and Session Manager.

### Body viewers and previews
Every body can be viewed as **pretty, syntax-highlighted text**, as a **structured view** or as a **visual preview**, with Raw and Hex always available as fallbacks.

- **Content detection (in Rust, `pm-core/src/io/content.rs`).**
  - Detection uses the Content-Type header first, then magic-byte sniffing (PNG, JPEG, GIF, WebP, AVIF, ICO, PDF, gzip), then a text heuristic (JSON or XML by first non-space byte).
  - The result is a `ContentKind` enum: Json, Xml, Html, FormUrlEncoded, Multipart, GraphQL, Javascript, Css, Text, Image, Svg, Video, Audio, Font, Pdf, Binary, and (M16) Grpc, Protobuf, MessagePack, Cbor. The M16 kinds have no signature, so their header beats magic-byte sniffing (a gRPC frame's length can read like an ICO header).
    - `ContentKind` stays fieldless (it is `Copy` and a plain string in `FlowRow`); the format within a kind (PNG vs WebP, MP4 vs WebM) is `BodyInfo.mime`, next to the per-body `BodyInfo.kind` (M3).
    - A binary signature beats any header, so mislabelled bodies follow their bytes. Content-encoded bodies are sniffed after decoding their first 16 KB.
  - The kind is stored in the summary, so it drives the filter chips too. The flow's kind is the request's for GraphQL operations and form posts, otherwise the response's, falling back to the request's.
  - GraphQL requests (`{query, variables, operationName}`, batches, persisted queries, GET `?query=`) are recognised in Rust, and the operation name is stored in the summary (`FlowRow`'s last field).
- **Decoding.** Bodies are decoded (gzip/br/deflate/zstd) on demand. Each inspector shows a "Decoded from br · 12.4 KB → 88.1 KB" note.
- **Viewer registry (`ui/src/components/BodyViewer/`).** One component per kind. Each pane auto-selects the best viewer and offers a dropdown to override it; the choice sticks per content kind. The viewers live in the Body tab's dropdown rather than as separate JSON/Form/Hex/Preview tabs.
  - **JSON:**
    - A Pretty mode (CodeMirror 6 + lang-json with line numbers, folding, bracket matching and in-body search). Pretty re-indents the text without parsing it into values, so number literals (`1.50`, 64-bit ids) are kept exactly.
    - A **Tree** mode: a virtualised, collapsible tree showing type-coloured values, child counts, and right-click copy for the value, key path and JSON pointer.
    - A JSONPath/pointer filter box.
    - Parsing for large bodies happens in a Web Worker.
  - **XML / HTML:** pretty-printed with highlighting (lang-xml / lang-html). HTML also gets a **Preview** tab: a sandboxed `<iframe sandbox>` with scripts disabled and a CSP that blocks network loads.
    - The previewed document is also stripped of every remote URL (DOMParser) before rendering, and the iframe carries the CSP as its `csp` attribute: Chromium's preload scanner fetches `<link>`/`<img>` URLs before a meta CSP applies, which matters for WebView2 (M12).
  - **Form URL-encoded:** a decoded key/value table (repeated keys kept in order), with a toggle to switch to raw.
  - **Multipart:** a list of parts showing each part's headers. Each part opens in the right sub-viewer, and file parts that are images render inline.
  - **GraphQL:** detects `{query, variables, operationName}`. The query is shown highlighted next to a JSON viewer for the variables. The operation name appears in the URL column. The highlighting is a small CodeMirror stream mode rather than lang-graphql, which would pull in the `graphql` package.
  - **JS / CSS:** shown highlighted, with an optional "Beautify" toggle (prettier standalone, run lazily in a worker).
  - **Images:**
    - Handles PNG, JPEG, GIF (animated), WebP, AVIF, ICO and BMP, plus SVG rendered as `<img>` so its scripts can't run.
    - Shows a checkerboard background, fit/100%/zoom controls, and pixel dimensions, format, byte size and EXIF orientation.
    - Includes Save image… and Copy image.
  - **Video / audio:** `<video>`/`<audio>` preview with metadata.
  - **PDF:** an embedded preview.
  - **Fonts:** a sample-text preview.
  - **Hex:** a virtualised offset/hex/ASCII view for anything binary.
  - **gRPC, protobuf, MessagePack, CBOR (M16):** decoded in Rust (`Engine::decode_body_in`) and shown as the JSON tree with badges (wire types, `bytes`, ext types, tags) by JSON pointer. gRPC lists its messages above the selected one's tree, then the status and trailers. See "M16".
  - **Raw:** the HTTP message with headers, highlighted with a custom CodeMirror stream mode.
- **Delivery to the webview.**
  - A `pmbody://<store>/<flow>/<part>?decoded=1` URI scheme serves the bytes with their real Content-Type. Images, media and PDFs load directly with no base64 and no IPC JSON.
  - The scheme handler sets `Content-Security-Policy` and `X-Content-Type-Options: nosniff`, answers single `Range` requests with 206 (WebKit needs this for media) and keeps the last few bodies in memory for repeated range reads. `max=N` serves only the head.
  - Text viewers still load bytes over IPC (`get_body`, which gained `max`); "Save body to file…" is a `save_body` command using tauri-plugin-dialog from Rust.
- **Large bodies.**
  - Above 2 MB, syntax highlighting falls back to plain text with a "Highlight anyway" button.
  - Above 20 MB, only the first 20 MB is loaded, with a "Load all" button and "Save body to file…".
- **Theme.** The CodeMirror and tree theme share the app's colour tokens. Keys, strings, numbers, booleans/null, tags and attributes each get a token, in both dark and light.

### Colour tokens
Tokens are CSS variables set per `[data-theme]`. Pills use a tinted background with a saturated foreground, at 4.5:1 contrast or better.
- **Methods:**
  - GET blue, POST green, PUT orange, PATCH violet, DELETE red.
  - HEAD/OPTIONS teal, CONNECT grey.
- **Status:**
  - 1xx slate, 2xx green, 3xx cyan, 4xx amber, 5xx red.
  - Active: amber with a pulse. Paused: violet. Failed: red outline. Blocked and Tunnel: grey.
- **URL parts:** scheme dim, host bright, path normal, query dim-accent. The inspector's URL bar colours the host blue (`--url-bar-host`, as Proxyman does) and the path green (`--url-bar-path`); the table keeps them grey.
- **Accent and selection:** macOS system blue (`--primary`, `--ring`, chips, code selection) and the deeper selected-content blue for the selected row, both dark enough for white text at 4.5:1. They were orange until the post-M15 colour pass.
- **Theme:** dark first, with light mode in M10. The body viewers already use tokens for both (`--syntax-*`, `--code-*`, `--checker-*`).
  - (M10) Settings › Appearance picks System, Light or Dark (stored in the webview with the column layout); the native window follows (`setTheme`), so the sidebar vibrancy and traffic lights match. `ui/src/styles/contrast.test.ts` converts every text token and the surface it is drawn on (pill tints composited over the table) from OKLCH and checks 4.5:1 in both themes. Component colours that were hard-coded (overlays, destructive buttons, preview paper, pills on the selected row) became tokens.

## Packaging, signing and updates (M11)
The details, secrets and key rotation are in `docs/RELEASING.md`.
- **Bundle.** The bundle is one universal (`universal-apple-darwin`) `Proxymate.app` and a DMG.
  - Bundle id `dev.proxymate.desktop`, category Developer Tools, minimum macOS 13.3. That is the first release with WebKit 16.4, which the Tailwind v4 CSS (`color-mix()`, `@property`) needs.
  - `bundle.macOS.signingIdentity` is `-` (ad-hoc). `APPLE_SIGNING_IDENTITY` overrides it.
- **Hardened runtime, no App Sandbox, no entitlements.** `Entitlements.plist` is deliberately empty; RELEASING.md lists each exception and why it isn't needed.
  - The bundle holds a single Mach-O, and the same binary runs as `--sysproxy-guardian` and `mcp-stdio`, so one signature covers every executable that gets launched. There are no sidecars.
  - `scripts/release/macos.sh` fails if any Mach-O in the bundle is unsigned or lacks the runtime flag.
- **Signing: ad-hoc, not notarised.** There is no paid Apple Developer account, so releases are ad-hoc signed. Users allow the app past Gatekeeper once ("Open Anyway", or `xattr -dr com.apple.quarantine`); every ad-hoc draft gets those steps from `scripts/release/install-notes-macos.md`, and the README has them. Updates then install from inside the app without the prompt.
  - **Deferred: Developer ID signing and notarisation.** Wired up but dormant until the `APPLE_*` secrets exist (RELEASING.md › "Later"). Then `APPLE_CERTIFICATE` (base64 `.p12`) is imported into a temporary keychain, `APPLE_API_KEY`/`APPLE_API_ISSUER`/`APPLE_API_KEY_PATH` drive notarytool, Tauri notarises and staples the app and signs the DMG, and `macos.sh` notarises and staples the DMG and checks both with `spctl` and `stapler validate`.
- **Updater.** `tauri-plugin-updater`, driven from Rust (`src-tauri/src/updater.rs`).
  - The feed is `releases/latest/download/latest.json` on GitHub, so drafts and prereleases never reach installs. It lists `darwin-aarch64` and `darwin-x86_64`, both pointing at the universal `.app.tar.gz`, which is minisign-signed with the Tauri updater key; the public key is in `tauri.conf.json`.
  - A quiet check runs 5 s after launch, with an opt-out: `UpdateSettings.check_at_launch`, the `updates` row in `app.sqlite`, shown in Settings › Updates.
  - "Check for Updates…" sits in the app menu (Help on Linux/Windows). Native dialogs ask before installing. The restart goes through the normal exit path, so the system proxy is restored first.
  - Update requests bypass the system proxy. Debug bundles with `PROXYMATE_UPDATE_TEST=1` check and install without asking, for end-to-end tests.
- **Release workflow** (`.github/workflows/release.yml`).
  - A `v*` tag builds on `macos-15`, then a separate job merges the `updater-<os>.json` fragments into `latest.json` and uploads everything to a **draft** release. Publishing it is the human step. M12 adds its build jobs beside the macOS one.
  - Manual runs are dry runs, with artifacts only. Pull requests that touch packaging run an ad-hoc build with a throwaway updater key.

## Delivery workflow: one Claude session and one PR per milestone
- **Repository.** M0 creates a new GitHub repository, private by default, called `proxymate`, with `gh repo create`. It's created under the user's account, and the name and visibility are confirmed when M0 starts.
  - `main` is protected: changes land only through PRs, with CI required.
  - M0 commits this plan to `docs/PLAN.md`. Every later session starts fresh and reads it as the source of truth, together with the `CLAUDE.md` that M0 also writes, covering conventions, commands and crate boundaries.
- **One session per milestone.**
  - Each milestone is its own Claude session in its own worktree, on branch `mN-<slug>` (for example `m2-https-h2`) cut from the latest `main`.
  - The session ends by opening a PR titled `MN: <title>`.
  - The PR description lists what shipped, how it was verified (commands and screenshots), any deviations from `docs/PLAN.md`, and follow-ups. If the plan changes, the session updates `docs/PLAN.md` in the same PR.
- **Done means:**
  - CI is green: `cargo fmt --check`, `clippy -D warnings`, `cargo test`, `tsc`, eslint, vitest and the Playwright smoke tests.
  - The milestone's verification steps pass.
  - The PR is open for the user's review. Sessions never merge their own PR.
- **Ordering.**
  - By default milestones run sequentially: each starts after the previous PR is merged.
  - Once M2 is merged, M3 (body viewers), M4 (macOS integration) and M6 (WebSockets) touch mostly separate areas and may run as parallel sessions if desired.
  - M5 (rules) must precede M7 (MCP write tools).
  - After M15 the order is M16, M17, M18, M19, M20, M21 (see "Post-M15 roadmap"). M12 is independent of all of them and can land at any point.
- **Kickoff prompt per session:** "Implement milestone MN from docs/PLAN.md in this repo. Branch from main as `mN-<slug>`, follow CLAUDE.md, meet the milestone's Done criteria, and open a PR."

## Milestones (each is one session and one PR, and ends with something you can demo)
| # | Branch | Scope | Demo / verify |
|---|---|---|---|
| M0 | `m0-skeleton` | New GitHub repo; Cargo and npm workspaces; pm-model; Tauri shell with the AppShell; shadcn/ui init with compact theme and tokens.css; overlay title bar and vibrancy; 100k synthetic rows through the real view → Channel → get_rows path; bindings codegen; CI (macOS and Linux); `docs/PLAN.md` and `CLAUDE.md` | `npm run tauri dev` scrolls 100k rows at 60 fps; CI green |
| M1 | `m1-http-proxy` | HTTP/1.1 forward proxy, live capture, store and segments, ingest and publish, inspector Header/Query/Raw plus a basic JSON pretty view, decoding. CONNECT is tunnelled but not recorded until M2. Synthetic seeding becomes opt-in (`PROXYMATE_SYNTH_FLOWS`) | `curl -x …` flows appear live; testkit integration tests; ingest bench |
| M2 | `m2-https-h2` | CA, leaf cache, CONNECT, ALPN-mirrored MITM, h2, passthrough lists, pinning detection, TLS and Timing tabs | curl `--http2` shows ALPN h2; tunnel and upstream-error tests |
| M3 | `m3-body-viewers` | Everything in "Body viewers and previews": content detection, `pmbody://` scheme, JSON pretty and tree, XML/HTML plus sandboxed preview, form, multipart, GraphQL, JS/CSS, images, media, PDF, hex, large-body handling | Fixture flows for every ContentKind render correctly in dark and light; detection unit tests; Playwright visual snapshots per viewer |
| M4 | `m4-macos-integration` | Cert wizard with handshake verification, system proxy with backup and guardian, app detection and icons, Apps/Domains sidebar | Safari and Chrome decrypt with icons; `kill -9` restores the proxy |
| M5 | `m5-rules` | Rules model, compiler, evaluator, body policy, editor and dry run, presets, breakpoints with editor and queue | Rules integration matrix |
| M6 | `m6-websockets-sse` | WebSocket relay and frame panel, SSE event list | WS echo and SSE tests |
| M7 | `m7-mcp` | All MCP tools and resources, auth, read-only mode, agent badges, audit log, stdio bridge | MCP Inspector; `claude mcp add` end to end |
| M8 | `m8-replay-sessions` | Compose, Replay and Edit & Replay, cURL, HAR 1.2 import/export, `.proxymate` sessions | Golden files; Chrome HAR round trip; save and reopen 100k flows |
| M9 | `m9-device-setup` | Onboarding server, QR codes, LAN IPs, client allow-list, Simulator one-click install, iPhone and Android wizards (emulator is a stretch goal) | Simulator Safari decrypts; physical iPhone decrypts (a manual checklist in the PR) |
| M10 | `m10-polish` | Light-mode pass, keyboard navigation, column persistence, eviction, deep search, DSL autocomplete, error UX | 1-hour soak; stable RSS |
| M11 | `m11-macos-release` | Universal DMG, ad-hoc signing with the hardened runtime, updater, release workflow (Developer ID signing and notarisation deferred: no paid Apple account) | CI builds the universal DMG; it launches after the one-time Gatekeeper override; the updater installs a signed update and refuses a bad signature |
| M12 | `m12-linux-windows` | pm-platform implementations for Linux and Windows, AppImage/deb/rpm, MSI/NSIS, CI matrix | Integration suite green on all three OSes |
| M13 | `m13-visual-rewrite` | Interactive rewrite: editable JSON tree plus header/query/form/GraphQL editors, with diff → actions, an exact JSON splicer, and the Rewrite dialog (see "M13" below) | Edit a captured flow, save it, replay it: only the changed paths are patched |
| M14 | `m14-scripting` | JavaScript scripts on QuickJS: view, rewrite and mock scripts, the Scripts window, script views in the inspector, MCP script tools, session format 2 | A base64 JSON field shows decoded in the inspector on live and saved flows; script errors show while flows pass; timeouts and memory limits hold |
| M15 | `m15-context-menus` | Right-click menus with copy actions on every surface that shows data (see "Context menus (M15)"), one clipboard helper with toasts, the native-menu policy | Header, URL, body, hex, flow-cell, WebSocket, MCP-token and rule-row menus copy the right text (`e2e/menus.spec.ts`); copy formats unit-tested; a release build shows no native menu on blank space |
| M16 | `m16-protobuf-grpc` | gRPC and gRPC-web framing and trailers, schema-less protobuf decoding, `.proto`/descriptor schemas, MessagePack and CBOR viewers (see "M16") | `grpcurl` through the proxy shows decoded unary and streaming calls with and without a schema, and the gRPC status; zoo snapshots for protobuf, MessagePack and CBOR |
| M17 | `m17-workflow` | Multi-select and bulk actions, delete flows, labels and comments (kept in sessions, with pins), header columns, Compare two flows, copy as code, Repeat with iterations, search highlighting in bodies (see "M17") | e2e for multi-select, labels, header columns and Compare; golden files per code language; a 1,000-iteration repeat reports the right counts |
| M18 | `m18-network` | Upstream proxies (HTTP and SOCKS5, per host, with auth), a SOCKS5 listener, reverse proxies, client certificates, DNS overrides, Settings › Network (see "M18") | curl through Proxymate chained to a testkit proxy, `curl --socks5-hostname`, a reverse proxy on a local port, an mTLS upstream and a DNS override, all as integration tests |
| M19 | `m19-websocket-rules` | Rules on WebSocket handshakes, message actions (rewrite, drop, delay), message breakpoints, sending and resending messages, `onWsMessage` scripts (see "M19") | Against the testkit echo: a rule rewrites a JSON field in text messages, a breakpoint edits one, the UI and MCP inject one, order is kept |
| M20 | `m20-offline-mocking` | Serve from a recorded session or HAR, Charles session import, OpenAPI import (operation labels and mock rules) (see "M20") | Record against the testkit upstream, stop it, "Mock from session" answers the same; the Charles fixtures import; the Petstore spec's rules answer |
| M21 | `m21-capture-targets` | Intercepted terminal and browser launchers, recording allow/block lists, No Caching and Block Cookies toggles, auto-save (see "M21") | A launched Chrome decrypts without keychain trust; node, python and curl in the launched terminal decrypt; a never-recorded host makes no flow; an auto-saved session opens |

## Post-v1 milestones: M13 visual rewrite and M14 scripting

### Context
The user asked for two features beyond v1:
1. **Scripting** (M14). The motivating case is a request that sends a JSON object base64-encoded; the user wants it decoded automatically in the inspector.
2. **Visual rewrite** (M13). "Rewrite…" on a flow shows the captured request and response as editable tables and trees, instead of making the user type JSON pointers.

**Decisions the user made:**
- Scripts are JavaScript on embedded QuickJS, with view/decoder, traffic-modifying and mock scripts, and no network or file access.
- Saving a rewrite patches **only what changed**; a "Replace whole body" toggle replaces the body instead.
- Editable types: JSON, headers, query parameters, form-urlencoded bodies and GraphQL variables. XML is not included.

**Order and parallel work.** M13 merges first and M14 rebases onto it. M13's `Action` variants sit right after `JsonRemove`; M14 appends `Script` as the last variant. M13 owns `eval.rs`'s `edit_body`, `rules/json_edit.rs` and the `*_in` dry runs; M14 only makes the phases async and adds a Script arm. `bindings.ts` is regenerated, never hand-merged. M12 is independent of both.

**Facts that shaped the designs:**
- **No serde_json feature changes.** `arbitrary_precision` breaks numeric fields inside internally tagged enums (`Action`, `RuleOrigin`, `BreakpointResolution`) and leaks into Tauri and rmcp; `preserve_order` reorders keys on remove. Exact JSON edits go through a byte splicer and `JsonSet.raw` instead.
- Re-serialising a body (the pre-M13 `JsonSet`) sorts keys and rewrites numbers; a JS object reorders integer-like keys (`parseLossless` alone isn't enough for editing).
- Saved sessions are versioned (`store/sqlite.rs`, `VERSION = 1`, strict); M13 changes no postcard layout. (Now version 8: see M14, M16 to M20 and R3.)

### M13: Visual rewrite (`m13-visual-rewrite`)

**Model (`pm-model/src/rules.rs`)**
- `JsonSet` gains `#[serde(default)] raw: Option<String>`: the value as exact JSON text, which takes precedence over `value` (validated on compile).
- After `JsonRemove`: `FormSet{phase,name,value}`, `FormRemove{phase,name}` (urlencoded bodies, like `SetQuery` on the body) and `AddHeader{phase,name,value}` (appends, so repeated headers are a `RemoveHeader` then several `AddHeader`s).
- `RuleTestResult` gains `request_body_truncated` / `response_body_truncated`.
- GraphQL variables need no new action: they are `JsonSet`/`JsonRemove` under `/variables` (`/0/variables` for a batch), or a `SetQuery` of `variables` for a GET.

**Engine**
- **JSON splicer** (`rules/json_edit.rs`), used by `eval.rs` for every `JsonSet`/`JsonRemove`:
  - The body is validated once (serde_json into `IgnoredAny`), then scanned to the value the pointer addresses and only those bytes are replaced. Key order, number text and formatting elsewhere stay byte-identical.
  - An inserted member copies its last sibling's whitespace and `:` style (in an empty container, the document's indent unit and colon). A removed member takes its comma with it. Missing parents are created as nested objects.
  - Same semantics as the old parse-and-reserialise code, including repeated keys (the last one is edited; a removal removes them all) and `-`/length appends. A differential test against that code (kept as the test reference) runs thousands of generated documents and edit sequences in compact, pretty and tab styles.
  - A run of consecutive JSON actions in a rule is applied in one back-to-front pass when the edits can't interact (no overlapping or touching splices, nothing else in an array whose length one edit changes, no failures or no-ops); otherwise one by one.
- **Store-aware dry runs:** `draft_rule_in(store, …)`, `test_rule_in(store, rule, flow, body_limit)` (the result's bodies are cut at the limit, 256 KB by default, 2 MB from the dialog; the rule runs on whole bodies) and `flows_matching_rule(store, rule, limit)` (newest first; header and response conditions checked on the detail). The live-only versions wrap them; the Tauri commands take `store`.
- The Rewrite preset drafts an empty action list.

**JSON document and editor**
- `lib/json/doc.ts`: ordered nodes `obj{entries[{id,key,v}]}`, `arr{items[{id,v}]}`, `str`, `num{raw}`, `bool`, `null`, built by a builder mode of the `parseLossless` tokenizer (in the JSON worker above 256 KB). Ids are stable through renames and array edits; edits are immutable (path copying). `align` gives a dry run's result the original's ids (members by key, items by index).
- `components/JsonEditor/`: virtualised rows, inline typed editors (numbers checked against the JSON grammar and kept as typed), change type, add, remove, rename, duplicate, reset to original, undo/redo (200 steps, `hooks/useUndoable.ts`), rows tinted against the original with the `--diff-*` tokens (contrast-tested), "replaced as a whole" and "−N removed" badges. Keys: ↑↓ ←→, ↩ edit, F2 rename, ⌘↩ add, ⌘D duplicate, ⌫ remove, ⌘Z/⇧⌘Z, Esc cancels. Bodies over 5 MB are edited as text.

**Edits → actions (`lib/rewrite/diff.ts`, `lib/rewrite/session.ts`, table-tested)**
- A changed scalar is `JsonSet{raw}` (numbers compared by text); a removed member `JsonRemove`; an added one a `JsonSet` of its subtree; a rename both (removals come first, so swaps work).
- Arrays: appended items are `JsonSet …/-`; any other insert, removal or reorder sets the whole array (badged in the tree).
- A new root type, or "Replace whole body", is `SetBody`. Above 100 actions the dialog suggests the toggle.
- Headers (case-insensitive names): `SetHeader` / `RemoveHeader`; a repeated header is `RemoveHeader` plus an `AddHeader` per value. `Content-Length`, `Content-Encoding` and `Transfer-Encoding` are read-only.
- Query and form fields: `SetQuery`/`RemoveQuery`, `FormSet`/`FormRemove`; a repeated name can be removed, not edited. Status: `SetStatus`. Other text bodies: "Replace whole body" (`SetBody`) or find & replace pairs (`ReplaceBody`, exact).

**Rewrite dialog (`components/Rewrite/`)**
- Opens from "Rewrite…" in the flow menu (live flows and documents), a Rewrite button in the inspector URL bar, "Edit visually" in the Rules Editor, and the palette.
- Request side: Headers, Query, Body. Response side: Status, Headers, Body. The Body tab is the JSON tree, the GraphQL variables tree, a form table or text.
- Matcher chips: Exact URL, Ignore query (default), Path glob (id-like segments become `*`), Any method, Advanced… (the `MatcherBuilder`).
- Live preview: a debounced `test_rule_in` on this flow, showing the status, a header key/value diff and a line diff of the body (pretty-printed in order with exact numbers), scrolled to the first change, with a note when the body was cut. An Actions tab lists what will be saved.
- Saving makes a rule with origin `Preset{Rewrite}` (or updates the rule being edited), editable in the Rules Editor.
- Reopening a saved rule: on the selected flow if it matches, else the newest from `flows_matching_rule`. Its visual actions are dry-run and the edits rebuilt from the result (`align`). Their paths are pinned, so a `JsonSet` equal to the flow's value is kept, and sets that created parents stay at their paths. Other actions (Delay, Breakpoint, ReplaceHeaderValue…), and visual ones the rebuilt edits don't account for, are kept unchanged and listed read-only.
- The Breakpoint Editor has a Text/Tree toggle for JSON bodies. `GraphQlView` shows variables through the document model (member order and numbers as sent). The Rules Editor's `JsonSet` form edits the exact `raw` text.

**MCP**
- `create_rewrite` gains `json_remove[]`, `json_set[].raw`, `set_query`/`remove_query`, `form_set`/`form_remove` and `add_request_headers`/`add_response_headers`.
- New read-only tool `test_rule{rule_id | rule, flow_id, store?}`.

**Tests:** the splicer's unit and differential tests; `FormSet`/`AddHeader`/raw compile and evaluate; an integration test where a dialog-shaped rule runs against an upstream whose other fields (and formatting, and 64-bit ids) differ, which come through byte-identical; `test_rule_in`/`flows_matching_rule` on a saved session; an rmcp test of `test_rule` and the sugar; vitest for the document, diff, matcher chips, line diff and rebuilding with pins; Playwright for the dialog on the zoo JSON flow and the Breakpoint Editor tree, in dark and light.

### M14: Scripting (`m14-scripting`)
The design as built is "Scripting (M14)" above (with the rules evaluation order, session format 2 and the MCP script tools in their sections).

## Post-M15 roadmap: M16–M21

### Context
After v0.3.0 the user asked for a feature audit against Proxyman, Charles, HTTP Toolkit, mitmproxy and Fiddler (a Proxymate mobile app is out of scope). Proxymate already leads on table and filter performance, the depth of its MCP server, lossless JSON rewrites and deep search. The gaps fell into six groups, which the user put in this order: protobuf and gRPC (M16), everyday workflow (M17), network plumbing (M18), WebSocket rules (M19), offline mocking (M20), capture targets and noise (M21). M12 (Linux and Windows) stays as planned and is independent of all six.

**Rules that apply to every milestone here:**
- New `Action` variants go after the last one (`Script`, then M19's `WsMessage`, then M20's `ServeFrom`, then `Comment`) and move CLAUDE.md's "last variant" note. (As built: `Action` isn't stored in `FlowDetail`, only `AppliedRule` is, so an action alone needs no session bump; a new `PresetKind` does, since an applied rule's origin names it. When the session `VERSION` in `store/sqlite.rs` bumps, each milestone takes the next one and every older version still opens.)
- New `ContentKind` variants go after `Binary`, for the same reason (`BodyInfo.kind` is in the detail).
- New `FlowRow` fields are appended, with `decodeRow` and its test updated.
- New settings are `app.sqlite` rows owned by `pm-core/src/settings.rs`, with a Settings section and Engine methods; adapters still call only `Engine`.

### M16: Protobuf and gRPC (`m16-protobuf-grpc`)
- **Detection (`io/content.rs`).** New kinds after `Binary`: `Grpc` (`application/grpc`, `+proto`, and `application/grpc-web`, `+proto`, `-text`), `Protobuf` (`application/x-protobuf`, `application/protobuf`, `application/vnd.google.protobuf`), `MessagePack` (`application/msgpack`, `x-msgpack`) and `Cbor` (`application/cbor`). They get filter chips under Other and DSL `ct:` names.
- **gRPC framing.** A body is split into length-prefixed messages (1-byte compressed flag, 4-byte length). Each message is decompressed according to `grpc-encoding` (identity, gzip, deflate, zstd). For gRPC-web, `-text` bodies are base64-decoded first, and the trailer frame (flag `0x80`) is parsed in place of HTTP trailers. Streaming calls are split as their bytes arrive, so server streams stay live like SSE.
- **Trailers.** HTTP/2 response trailers are recorded in `FlowDetail`, at the end, so the session `VERSION` bumps. `grpc-status`, a percent-decoded `grpc-message` and `grpc-status-details-bin` (decoded as `google.rpc.Status`) are shown. `FlowSummary.grpc_status` (an appended `FlowRow` field) lets the Status pill read `OK` or `NOT_FOUND`, and adds a DSL `grpc:` term (`grpc:!0` for failures).
- **Schema-less decoding.** The protobuf wire format is decoded to a tree of field numbers, wire types and values: varint as signed or unsigned, fixed32/64 as numbers and floats, and length-delimited fields tried as a nested message, then as UTF-8, then as bytes. Packed repeated fields are guessed.
- **Schemas.** Users import `.proto` files (compiled in Rust with `protox`, no `protoc` needed) or a `FileDescriptorSet` (`buf build -o`, `protoc --descriptor_set_out`). They live in an `app.sqlite` `proto_schemas` table. Decoding uses `prost-reflect` into proto3 JSON.
  - A gRPC path (`/pkg.Service/Method`) finds its request and response types by itself.
  - Plain protobuf over HTTP, and binary WebSocket messages, need a mapping (a `Matcher`, a part and a message type), set from the viewer's "Decode as…".
  - Server reflection (`grpc.reflection.v1`) is a follow-up.
- **Viewers.** The gRPC viewer lists the messages (index, direction, size, compressed) with each one in the read-only JSON tree, plus the trailers. A protobuf body uses the same tree, and schema-less fields show their numbers and wire types. MessagePack (`rmp-serde`) and CBOR (`ciborium`) become JSON trees, with bytes, ext types and tags badged. All decoding runs in Rust (`Engine::decode_body`), cached like view scripts, so MCP gets the same output.
- **MCP.** `get_flow_body` gains `format: "decoded"` for these kinds, and there is a read-only `list_proto_schemas`. Rewriting protobuf (re-encoding edited JSON) is a follow-up; breakpoints show the decoded form read-only and edit the bytes as hex.
- **Tests.** pm-testkit gains a tonic gRPC upstream (unary, server streaming, an error status, gzip messages, and a gRPC-web endpoint), and the zoo gains protobuf, MessagePack and CBOR fixtures. There are unit tests for framing, the schema-less decoder and `.proto` import; Playwright snapshots each viewer in dark and light.

**As built (M16).** Where it differs from the above, or adds detail:
- **Model.** `ContentKind` gains `Grpc`, `Protobuf`, `MessagePack`, `Cbor` after `Binary`; `FlowDetail.trailers: Option<Vec<Header>>` is its last field; `FlowSummary.grpc_status: Option<u8>` is `FlowRow`'s last field. Session format **3** appends `trailers` and a `grpc_status` column; versions 1 and 2 still open (a `None` is one postcard byte, appended on read; the column reads as `NULL`). New IPC types are in `pm-model/src/protobuf.rs` (`DecodedBody`, `DecodedMessage`, `Badge`, `GrpcStatus`, `ProtoSchema`, `ProtoMapping`).
- **Trailers and status.** `TeeBody` hands trailer frames to `FlowRecorder::trailers` (response side only). A trailers-only response (tonic sends errors this way) keeps its status in the response headers and has no trailers. For gRPC-web, the trailer frame of a response body up to 8 MB is read when the flow finishes and kept as the flow's trailers, so the Headers tab, the DSL and sessions see it like HTTP/2 ones. A `FlowEvent::Grpc` puts the status in the summary. The Status pill shows the name (`OK`, `NOT_FOUND`) coloured like 2xx for OK, 5xx for server faults (UNKNOWN, DEADLINE_EXCEEDED, INTERNAL, UNAVAILABLE, DATA_LOSS) and 4xx otherwise, with the HTTP status in its tooltip.
- **Framing (`io/grpc.rs`).** Splitting works on any prefix of a body: whole frames decode, the rest is `pending_bytes`. `-text` bodies are Base64 per padded chunk. Per-message decompression reuses `io/decode.rs` (gzip, deflate, zstd; capped). `application/grpc+json` messages are shown as JSON. `grpc-status-details-bin` is decoded by hand as `google.rpc.Status`, each `Any` keeping its type URL with its value schema-less.
- **Schema-less (`io/wire.rs`).** Printable UTF-8 wins over a nested-message parse (short text often parses as a message; a real message is rarely all printable), then a nested message, then Base64 bytes. Packed varints are suggested in the badge (`bytes · 3 · packed? 0, 1, 2`) rather than replacing the value; a zigzag reading is offered only for odd values up to 32 bits; fixed64/fixed32 show as doubles/floats when the value is a plausible magnitude. Groups are decoded; nesting is capped at 48. JSON text is written by `io/tree.rs`, in field order, since serde_json's map sorts keys and `preserve_order` stays off.
- **MessagePack and CBOR (`io/objects.rs`).** MessagePack uses `rmpv` (rmp's value type, which keeps ext types) rather than `rmp-serde`; CBOR uses `ciborium::Value`. Back-to-back values (a MessagePack stream, a CBOR sequence) become one message each. Ext type −1 is shown as a timestamp; well-known CBOR tags are named; non-string map keys are stringified and badged.
- **Schemas (`protos.rs`).** `proto_schemas(id, name, files, descriptor, added_at_ms)` stores each import compiled (imports included) as a `FileDescriptorSet`; all of them make one `prost-reflect` pool (shared files once; a conflicting one is refused at import). `.proto` files from disk are named relative to their common folder, with each file's folder as an include path. The mappings are a settings row (`proto_mappings`), validated against the pool and compiled through the rules compiler. "Decode as…" saves a mapping for the flow's exact host and path and that part. A protobuf `Content-Type` parameter `messageType=`/`proto=`/`type=` naming a known type also applies. A mapping beats a gRPC path. Typed messages are proto3 JSON with default fields included (64-bit integers as strings, so exact); unknown fields are counted in a badge; a payload that doesn't fit its type falls back to schema-less with the error shown.
- **Decoding cache.** `Engine::decode_body_in(store, flow, part)` works on live flows and documents. Results are cached (64 MB) by store, flow, part, bytes seen, trailers and schema generation, so a live stream re-decodes only when it has grown. The UI polls it every 500 ms while the flow is active (decoded viewers render before the body finishes, unlike the others).
- **MCP.** `get_flow_body` with `format: "decoded"` pages by message (`offset` is the first message index; messages are added up to `max_bytes` of JSON) and applies `json_pointer` inside each message; badges come back as a `{pointer: label}` map. `get_flow` includes the response's `trailers`; flow summaries include `grpc_status`. `list_proto_schemas` returns schemas and mappings.
- **UI.** Viewers `grpc` (gRPC) and `decoded` (protobuf, MessagePack, CBOR) with source `"decoded"`; the JSON tree takes badges. Trailers also show under the response headers. Settings › Protobuf imports (`.proto`, `.pb`, `.binpb`, `.desc`, `.protoset`) and removes schemas and mappings. The DSL gains `grpc:` and `ct:grpc|protobuf|msgpack|cbor` (autocompleted).
- **Testkit.** `pm-testkit/proto/shop.proto` (`shop.v1.Orders`: `GetOrder`, with `"missing"` → NOT_FOUND plus details; `ListOrders` server stream) is compiled by protox in `build.rs` and served by tonic over TLS from a test CA, h2 and gRPC-web (h1/h2) on one port, gzip and zstd when the client accepts them. `cargo run -p pm-testkit --bin upstream -- --grpc [PORT]` runs it by hand. The zoo's binary fixtures are generated by `zoo::binary_fixtures` and the engine's decoded output for each (what the UI mock serves) by `pm-core/tests/zoo.rs`; `UPDATE_ZOO=1` rewrites both.
- **grpcurl.** Go never proxies `localhost` or loopback addresses, so the manual check uses `localhost.` (`HTTPS_PROXY=http://127.0.0.1:9090 grpcurl -cacert <Proxymate CA> -import-path crates/pm-testkit/proto -proto shop.proto localhost.:<port> shop.v1.Orders/GetOrder`).
- **Not done (follow-ups).** The Breakpoint Editor still shows these bodies as text: the read-only decoded view and hex editing are left for later. Plaintext gRPC (h2c prior knowledge) through a CONNECT isn't intercepted. Server reflection and protobuf rewrites stay follow-ups, as planned.

### M17: Workflow (`m17-workflow`)
- **Multi-select.** The selection is flow ids, not positions: ⇧-click selects a range, ⌘-click toggles, and ⌘A selects the whole view. A whole-view selection is stored as `{view, except}`, so 100k rows never materialise. The inspector follows the focused row. Bulk actions take a `FlowSelection` (`ids` or `view` plus `except`): copy URLs or cURL, Export HAR, Save Session, pin, label, replay in order, and delete.
- **Delete flows.** `Engine::remove_flows_in(store, selection)` reuses eviction's gaps and segment bookkeeping (`Store::evict`, `SegmentStore::drop_through`), so disk is freed when no kept flow still uses a segment. ⌫ deletes the selection; ⌘⌫ still clears.
- **Labels and comments.** `FlowSummary.label` (six colours, `--label-*` tokens added to the contrast test) and a comment per flow. Sessions save them, and pins too, in a new `annotations` table, which bumps the session `VERSION`; this removes the "a saved session doesn't keep pins" limitation. New DSL terms: `label:red`, `is:commented`, `comment:"…"`. The Edited column becomes a Notes column that shows the label dot and a comment icon too.
- **Header columns.** "Add column" in the header's context menu takes a request or response header name (up to 8, `ColumnSettings` in prefs). Ingest copies those values into a per-store column table; existing flows are backfilled in the background, like deep search. `FlowRow` gains a trailing `extra: Vec<Option<String>>`. Header columns can be sorted and get "Filter by".
- **Compare.** "Compare" on two selected flows, from any stores, opens a window with the request line, status, headers (a key/value diff, with an option to ignore volatile headers such as `date`), bodies (the M13 line diff over pretty-printed, order-kept text) and timing.
- **Copy as code.** `io/snippets.rs` renders a `RequestSpec` as JavaScript `fetch`, Python `requests`, HTTPie, Go `net/http`, Swift `URLSession`, Kotlin OkHttp and PowerShell, with golden files beside cURL's. Snippets appear under the Copy submenu and as an MCP `export_code{id, language}`.
- **Repeat.** "Repeat…" (⌥⌘R) sets iterations (up to 10,000), concurrency (up to 64) and a delay. `Engine::repeat(spec, RepeatOpts)` sends through `Engine::send` and pushes progress. Its flows get `sent_by: Replay` and a repeat group, and a summary shows status counts and min, p50, p95 and max. MCP gets a write tool, `repeat_flow`.
- **Search highlighting.** When the filter has `body:` or bare-text terms, matches are highlighted in CodeMirror viewers and the JSON tree, with next and previous buttons.

**As built (M17).** Where it differs from the above, or adds detail:
- **Model.** `FlowSummary` gains `label: Option<FlowLabel>` (red, orange, yellow, green, blue, purple), `comment: Option<Arc<str>>` and `extra: Vec<Option<Arc<str>>>` (header column values); `FlowRow` appends `label, comment, extra`, with `extra` last. `FlowSelection::View` gains `except` (`#[serde(default)]`); `SortKey::Extra` with `SortSpec.extra` (the column index) sorts by a header column. `SentBy` gains `Repeat`. New IPC types are in `pm-model/src/workflow.rs` (`HeaderColumn`, `RepeatOpts`, `RepeatProgress`, `StatusCount`, `CodeLanguage`). `FlowSummary::url()` builds a flow's URL.
- **Delete.** `Engine::remove_flows_in` skips flows still in flight (their recorders would write them back) but deletes pinned ones. Segments now remember their oldest writer as well as their newest, so a delete frees every finished segment up to the newest deleted id that no remaining flow could have written to (`SegmentStore::in_use_through`, then `drop_through`); eviction's `kept` list would have meant reading every older flow's detail. A document's deletes change only its tab, not its file. ⌫ deletes the selection (only while the flow table has the focus); ⌘⌫ still clears.
- **Annotations.** Labels, comments and pins go through ingest for the live store (`FlowEvent::Label`, `Comment`, `Pin`) and straight into a document's store otherwise, so they work on saved sessions and HARs too (`pin_flows_in`, `label_flows_in`, `comment_flow_in`). Session format **4** adds `annotations(flow, pinned, label, comment)`; versions 1–3 still open (without annotations). HAR exports carry the comment in the entry's `comment` (over the "Sent from Proxymate" note); HAR imports read it back. DSL: `label:red,blue` (or `any`), `is:labelled`, `is:commented`, `comment:"…"`. The Notes column (replacing Edited) shows the label dot, a comment icon and the edited pencil; the inspector shows the label and comment under the URL bar. MCP flow summaries include `pinned`, `label` and `comment`.
- **Header columns.** The UI keeps them in prefs (`headerColumns`, up to 8) and hands them to `Engine::set_header_columns`, which is global (every store). Each change bumps a generation: every store's values are dropped (`FlowEvent::Columns`), recorders send new flows' values as their request and response heads arrive (`FlowEvent::Extra`, ignored if stale), and a `pm-columns` thread backfills existing flows from their details, 512 at a time, writing only headers it found so it never clears a value a recorder set meanwhile. Documents opened later are backfilled on open. Values are cut at 256 characters. Column ids are `hdr:<part>:<name>`; "Filter by" adds a `reqheader:`/`resheader:` term.
- **Compare.** A large dialog rather than a separate window (it works in the browser UI and Playwright alike). The bulk menu's Compare takes two selected flows; "Mark for Compare" then "Compare with Marked" compares flows from different tabs. Headers are compared by name (case-insensitive, repeated ones joined), with "Ignore volatile headers" (date, request ids, traces) on by default; bodies use the M13 line diff over `prettyForDiff`; timing shows each phase and the difference.
- **Copy as code.** `io/snippets.rs` renders the flow's editable `RequestSpec` (body decoded, repeated headers joined). Golden files are `tests/golden/snippets/<language>/<case>.<ext>` (four cases per language, `UPDATE_GOLDEN=1`); cURL keeps its own module and golden files. `Engine::code_snippet(store, id, language)`; MCP `export_code{id, language}` (Read).
- **Repeat.** `Engine::repeat(spec, RepeatOpts, sink)` (`repeat_as` for an agent's origin) runs N workers on the tokio runtime, each sending through `Engine::send` with `wait`, and pushes `RepeatProgress` at most every 100 ms and once at the end: counts by status (`None` for failures), min/p50/p95/max, and the first and last flow id. Its flows are `SentBy::Repeat` (a "Repeat" badge) rather than a stored repeat group. A spec that can't be sent stops it with the error; `cancel_repeat` lets in-flight requests finish. MCP `repeat_flow{id, iterations, concurrency, delay_ms, apply_rules}` (Write) waits for the end and returns the counts; cancelling the call cancels the repeat.
- **Selection.** `lib/selection.ts`: ids, or `all` with exceptions (⌘A while the table has the focus). ⇧-click and ⇧-arrows select a range from the anchor (ids fetched with `get_rows` when the rows aren't loaded; a range covering the whole view becomes `all`); Escape drops back to the focused flow; a right-click inside a multi-selection opens the bulk menu. The footer shows how many are selected.
- **Search highlighting.** `bodySearchTerms` (`lib/dsl.ts`) takes `body:`, the side's `reqbody:`/`resbody:` and bare words; the Body tab provides them to its viewers. CodeMirror viewers mark matches with a `MatchDecorator` (visible lines only) and the JSON tree marks keys and values; both have a match bar (count, previous, next) that selects and scrolls to each match, expanding the tree as needed.
- **Commands.** New ⌘K commands for every bulk action, the labels, Comment…, Compare, Repeat… (⌥⌘R), Copy as each language, Add header column…, and Show labelled / commented flows. `AppCommand` gains `alt`, `bare` (no ⌘) and `inTable`.

### M18: Network plumbing (`m18-network`)
- **One dialer.** `proxy/dial.rs` owns every upstream connection: the MITM's `dial_tcp`, the plain-HTTP pool (a custom connector replaces `HttpConnector`), `send.rs`, WebSockets and Map Remote. The trust probe and the onboarding server never dial. The dialer applies DNS overrides, then upstream-proxy routing, then client certificates (when TLS is set up). `FlowDetail` records the route it took (`via`, at the end; the session `VERSION` bumps), and the TLS and Timing tabs show it.
- **Upstream proxies.** `UpstreamSettings` holds rules in order, each a list of host globs and a proxy: `Http{host, port, auth}`, `Socks5{host, port, auth}` or `Direct`, plus a bypass list.
  - HTTP upstreams get `CONNECT` for TLS and WebSockets and absolute form for plain HTTP. SOCKS5 resolves names remotely.
  - Auth is Basic or SOCKS username/password. The secret is kept by a new `pm-platform` `SecretStore` trait (the keychain on macOS, a 0600 file elsewhere).
  - "Use the proxy that was set before Proxymate" reads the system proxy backup, which matters when Proxymate is the system proxy on a corporate network.
  - A loop guard refuses an upstream that is one of our own addresses and ports.
  - PAC files and NTLM/Kerberos are follow-ups.
- **SOCKS5 listener.** On the same port: `sniff.rs` routes a leading `0x05` byte to a SOCKS5 handshake (no auth, CONNECT only, IPv4, IPv6 and domain targets; `Engine::admit` and the LAN allow-list apply as before). The stream then goes through the CONNECT path, so the SSL policy decides between MITM and passthrough. Plain HTTP is sniffed, and anything else becomes a recorded TCP tunnel flow.
- **Reverse proxies.** Each `ReverseProxy{listen_port, target_url, preserve_host, tls}` is its own listener. With `tls`, the listener serves a leaf for `localhost` and its addresses. Its flows record the target URL, the Client column shows "Reverse :<port>", and rules apply as usual.
- **Client certificates.** `ClientCertSettings` maps host globs to a PKCS#12 file (its password in the `SecretStore`) or PEM files. The upstream `ClientConfig` uses `with_client_auth_cert`, cached per host and identity. A handshake that ends in `certificate_required` explains itself in the failure banner with a link to the setting.
- **DNS overrides.** Host globs map to IPs, applied before resolution. SNI and `Host` don't change. A DoH resolver is a follow-up.
- **UI and MCP.** Settings › Network has Upstream, SOCKS, Reverse Proxies, Client Certificates and DNS. The toolbar's "Listening on …" menu lists the extra listeners. `get_status` reports them read-only; there are no MCP write tools for network settings.
- **Tests.** pm-testkit gains an HTTP CONNECT proxy with Basic auth, a SOCKS5 server and client, and an mTLS upstream that requires a client certificate from its test CA. Integration tests cover chaining, auth failures, the loop guard, SOCKS into MITM, a reverse proxy over plain and TLS, mTLS, and DNS overrides for a name that doesn't exist.

**As built (M18).** Where it differs from the above, or adds detail:
- **Model.** `pm-model/src/network.rs`: `NetworkSettings { upstream: UpstreamSettings { rules, bypass, use_system_previous }, reverse_proxies, client_certs, dns }`, saved as one `network` settings row (owned by `settings.rs`; compiled in `pm-core/src/network.rs`). `UpstreamProxy` is `Direct | Http(ProxyServer) | Socks5(ProxyServer)`; `ClientIdentity` is `Pkcs12 { path, password } | Pem { cert_path, key_path }` (empty `key_path`: the key is in the certificate file). Passwords are write-only: a save moves them to the `SecretStore` and the row keeps `has_password` (`None` keeps the saved one, `""` deletes it); secrets a save no longer refers to are deleted. The default bypass list is `localhost`, `127.0.0.1`, `::1`, `*.local`. `FlowDetail.via: Option<Via { proxy, addr, dns_override, client_cert, reverse_port }>` is its last field: session format **5** (versions 1–4 still open; `None` is one postcard byte, appended on read). `ProxyStatus.listeners: Vec<ListenerStatus>` lists SOCKS5 and each reverse proxy, which `get_status` reports as part of `proxy`.
- **Secrets.** `pm-platform/src/secrets.rs`: `SecretStore` with `KeychainSecrets` (generic passwords, service `Proxymate`, one account per key) on macOS, `FileSecrets` (a 0600 JSON file) and `MemorySecrets`. Only the app uses the keychain (`EngineConfig::use_keychain`); other engines (the CLI, every test) use `<data dir>/secrets.json`, or memory without a data dir, so tests never touch the keychain. Passwords and PKCS#12 identities are read on first use, so launching never waits on the keychain; a save loads every identity at once to report a wrong path or password.
- **Dialer.** `proxy/dial.rs::dial(engine, host, port, Purpose)`: DNS override (by host glob, also applied to proxy host names and to what a proxy is asked for), then the hop (first enabled rule, bypass first; with `use_system_previous`, unmatched hosts use the backup's secure entry for tunnels and its web entry for plain HTTP, honouring its bypass list and never for loopback), then the loop guard on the address actually connected (`Engine::is_own_endpoint`: our main or reverse ports on any local address). `Purpose::Tunnel` gets `CONNECT` from HTTP upstreams (the response head is read a byte at a time); `Purpose::Http` (the pool) connects to the proxy and sends absolute form, with `Proxy-Authorization` added by `Exchange::send`. SOCKS5 upstreams get names, not addresses (remote resolution). A proxy's handshake counts as connect time. Errors carry a SOCKS reply code for the SOCKS listener. The connect timeout is Settings › Advanced's (it was a fixed 15 s for the MITM).
- **Pool.** The plain-HTTP client is one per engine (`Engine::pool`), built on first use with `dial::Connector` and dropped when the proxy or network settings change, so idle connections never outlive a route change. Each pooled connection hands its responses a `PoolInfo` (via `Connected::extra`): its `Via`, and its setup timing for the first flow only (plain HTTP flows now show DNS and connect times too).
- **WebSockets** in absolute form (`ws://`) no longer use the pool: each handshake dials its own connection (`mitm::open_h1`), which it then takes over, so HTTP upstreams see `CONNECT` as designed. `open_h1` + `send_once` also serve rules that send a request to another origin (`send_direct`).
- **Client certificates.** `TlsContext::client_config(alpn, insecure, identity)` sets `client_auth_cert_resolver` to the identity (`rustls::sign::CertifiedKey::from_der`, which checks the key fits); the `ClientConfig` is per connection anyway. PKCS#12 is read with `p12-keystore` (pure Rust, legacy PBES1 included). With TLS 1.3 a server's `certificate_required` alert arrives after the handshake, often as the connection task's error rather than the request's ("channel closed"); each upstream connection keeps its task's error (`mitm::Died`) so the flow says "<host> asks for a client certificate. Add one … in Settings › Network › Client Certificates." The failure banner offers "Network settings…".
- **SOCKS5 listener.** `proxy/socks.rs`, after `Engine::admit` (a refused LAN client gets "no acceptable method"). `mitm::decide` is the decision CONNECT and SOCKS share (probe, onboarding, passthrough, intercept). Passthrough dials before replying, so failures get their SOCKS reply code. Intercepted connections sniff their first bytes: TLS goes to the MITM, HTTP is served as HTTP, anything else is a recorded tunnel (`raw_tunnel`). A SOCKS client silent for 2 s is relayed raw (server-first protocols); `CONNECT` keeps its 30 s wait. The CONNECT path also tunnels non-TLS, non-HTTP bytes now instead of failing to parse them.
- **Reverse proxies.** `proxy/reverse.rs`: one loopback listener per enabled entry, started with the first main listener and restarted on every save; each flow goes through `forward` (which now takes `https://` targets and records `Via.reverse_port`), so rules and WebSockets work. The client is `PeerClient::known("Reverse :<port>")`. With `tls` the listener mirrors ALPN (h2 or HTTP/1.1) and serves a leaf for the SNI, or for the local address without one. HTTPS targets use a one-off connection per request (`send_direct`); pooling them is a follow-up. Bind failures show per listener in Settings › Network and `get_status`. Checks refuse ports below 1024, duplicates, the main port and targets that point at a Proxymate listener.
- **UI.** Settings › Network (between Proxy and SSL Proxying) edits a draft and saves the whole page at once, with errors in its sticky Save bar; passwords show only "Saved in the keychain". The toolbar's listening menu copies the SOCKS5 address and each reverse proxy, and opens Network settings. The Timing tab lists Route, Connected to, DNS override and the reverse port; the TLS tab adds Upstream proxy and Client certificate. The mock backend has the page's data and checks (`lib/mockNetwork.ts`); `e2e/network.spec.ts` covers save, refusal and reload.
- **Not done (follow-ups).** PAC files, NTLM/Kerberos, a DoH resolver, pooling HTTPS reverse-proxy targets, a file picker for certificate paths, and DNS overrides for plain HTTP through an HTTP upstream (the proxy resolves the absolute-form URL itself).

### M19: WebSocket rules (`m19-websocket-rules`)
- **Handshakes.** The upgrade request goes through `proxy/exchange.rs`'s request phase: header and query actions, Map Remote, Block and request breakpoints apply. Response-phase header actions apply to the `101`. Body actions don't apply.
- **Message actions.** A new action, after `Script`: `WsMessage{direction, filter: Option<Pattern>, op}`, where `op` is `Drop`, `Replace{find, replace}`, `JsonSet`/`JsonRemove` (the M13 splicer on text messages), `Delay{ms}` or `Breakpoint`. Rewrite scripts gain an optional `onWsMessage(context, message)` that returns the message, a replacement or `null` to drop it. The `.d.ts`, prelude, API surface and completions are updated together.
- **Message breakpoints.** A paused message holds later messages in its direction, so order is kept; the other direction keeps flowing. The Breakpoint Editor edits text, the JSON tree or hex, then Send or Drop. The rule-settings timeout applies, and MCP's `resolve_breakpoint` covers messages.
- **Sending.** `Engine::ws_send(flow, direction, payload)` injects a text or binary message into an open connection (the relay re-frames anyway). The WebSocket panel gets a composer and "Resend" on any recorded message. Replaying a WebSocket flow reconnects with the recorded handshake. MCP gets `send_websocket_message`.
- **Recording.** Messages carry `edited`, `injected` and `dropped` flags (the message types change shape, so the session `VERSION` bumps) and show as badges. The original of an edited message is kept alongside it.
- **Tests.** Against the testkit echo: a handshake header rule, a JSON field rewrite, drop, delay, a breakpoint edit and timeout, injection from the Engine and MCP, and order under load.

**As built (M19).** Where it differs from the above, or adds detail:
- **Model.** `Action::WsMessage { direction: Option<WsDirection>, filter: Option<Pattern>, op: WsOp }` is the last `Action` variant (`None` direction: both ways). `WsOp` is `Drop | Replace { pattern, replacement } | JsonSet { pointer, value, raw } | JsonRemove { pointer } | Delay { ms } | Breakpoint`, internally tagged by `kind` (`pattern`/`replacement` as `ReplaceBody` has them, rather than the plan's `find`/`replace`). The filter is a find pattern: exact text is a substring, a glob matches the whole payload, a regex anywhere. `Action` isn't stored in `FlowDetail` (only `AppliedRule` is), so the action alone wouldn't have needed a session bump; the message flags do. `WsMessage` (the recorded message) appends `edited`, `injected`, `dropped`; `BreakpointInfo` gains `message: Option<HeldMessage { direction, opcode }>`; `MessageEdits` gains `body_base64` (messages only; it wins over `body`); `ScriptPhase` gains `WsMessage` (last). `WsSend { direction, payload, binary }` is what `Engine::ws_send` takes.
- **Session format 6.** Each message in the `ws` column carries the three flags, and a new `originals(flow, idx, data)` table keeps what arrived for edited messages. Versions 1–5 still open (their `ws` column decodes with the old message layout; there is no `originals` table). HAR export leaves dropped messages out (they never went over the wire).
- **Handshakes.** `forward` and the MITM send WebSocket handshakes through `Exchange::run` with `websocket: Some(ClientSide)`. The request phase runs without body buffering; Map Local and mock answers are ignored (a handshake is answered by the upstream or not at all), Block and Respond answer the client with a non-`101`, and a Map Remote or an edited URL naming `http(s)` becomes `ws(s)`. Each handshake dials its own connection (`mitm::open_h1`) except on the MITM's own origin. On `101`, `switch_with_rules` runs the gated response phase on the head only (header actions, `onResponse` without a body, delays; no status change or breakpoint) and records the head as sent.
- **Relay (`proxy/ws.rs`).** Per direction, a reader task queues frames (1,024 ahead) and a processor relays them in order: control frames as they are, data messages through `rules::eval::ws_message_phase` (ops and `onWsMessage` in rule and action order, a drop ends the run, delays add up, the first breakpoint fires after the rewrites). The relay keeps the handshake as the client sent it and re-matches when `Engine::rule_set()` changes (an `Arc` pointer check per message). Rules with only `WsMessage` actions are skipped for plain HTTP requests, so they never send traffic down the rules path. JSON ops skip binary and non-JSON text with a `rewrite_skipped` note; a text message whose bytes stop being UTF-8 goes as binary. Messages are recorded as they are forwarded (or dropped), and `time_ms` is that time, kept non-decreasing in the log, so the list is in the order messages went out. Applied rules are recorded once per rule and direction (`Phase::Request` for sent, `Response` for received); script issues are capped at 20 per connection.
- **Breakpoints.** A held message is a `BreakpointInfo` with `message` set, `request` the handshake as sent, and the payload as the body (editable up to 16 MB). `Engine::resolve_breakpoint` refuses `Respond` and head edits for messages and checks `body_base64`; `Abort` drops the message and the connection stays open. Dropping the relay (a side closed for good) removes the pending entry.
- **Sending.** `Engine::ws_send(flow, &WsSend)` and `Engine::ws_close(flow)` go through a registry of open connections (`proxy::ws::Registry`, by live flow id); an injected message joins its direction's queue, so it keeps its place behind a held one, and skips the rules. Closing injects a 1000 close frame each way and counts as the side it speaks for. `Engine::websocket_is_open` and `websocket_original_in` round it out. Replay of a WebSocket flow (`Engine::send` with a `ws(s)://` spec; `request_spec` turns a recorded `http(s)` absolute-form URL back into `ws(s)`) sends a GET with a fresh `Sec-WebSocket-Key` and runs the relay with no client (`ClientSide::Headless`): received messages are recorded, only `sent` can be injected.
- **Scripts.** Rewrite scripts may export only `onWsMessage`. It gets `(context, message)` with `context.phase === "websocket"`; the message has `direction`, a settable `type` and the payload as `body`/`text`/`rawBody` (parsed like a body without headers). Returning the message (or nothing) keeps it with any changes, `null` drops it, a string, bytes or another object replaces it. Payloads over 16 MB pass untouched. No new globals, so `api_surface.txt` is unchanged; the `.d.ts`, prelude, `ENTRY_POINTS`, `MESSAGE_FIELDS` and a "Rewrite WebSocket messages" template are new. The dry run (`test_rule`) applies a rule's message actions to a WebSocket flow's first 50 recorded messages and notes what each would do.
- **MCP.** `send_websocket_message` (Write), `close_websocket` (Destructive); `get_breakpoint` adds `body_base64` for a binary held message; `get_websocket_messages` adds `original`.
- **UI.** The rule editor's "WebSocket message" action (direction, filter, op). The Breakpoint Editor shows a held message with Text, Tree (JSON) and Hex modes and Send or Drop. The WebSocket panel shows Edited, Injected and Dropped badges, a Forwarded/Original toggle for edited messages, and, while a live connection is open, a composer (to server or client, text or hex), Resend (row menu and detail) and Close. The flow menu's Replay reconnects a WebSocket flow. The mock backend keeps odd WebSocket flows open and `?breakpoint=ws` seeds a held message; `e2e/websocket.spec.ts` covers them.
- **Not done (follow-ups).** Running `onWsMessage` in the Scripts window's dry run (`test_script`); per-message rule badges in the panel; editing a message's opcode in the Breakpoint Editor; replaying a WebSocket's recorded client messages after reconnecting; WebSockets over HTTP/2 (extended CONNECT) remain out of scope.

### M20: Offline mocking (`m20-offline-mocking`)
- **Serve from a recording.** A new action, after `Script`: `ServeFrom{source, key, on_miss, pick}`.
  - `source` is a mock library entry: "Mock from session…" on a document tab or saved session copies the session or HAR into `<data dir>/mocks/<uuid>.proxymate`, so the rule survives the original file moving.
  - `key` is method, scheme, host, path and the query compared order-insensitively, optionally plus a body hash.
  - `on_miss` is pass through, 404 or 502. `pick` is the first, last or round-robin of the matching entries.
  - The index is built when rules compile and held in the `CompiledRuleSet`; bodies are read through `SqliteBackend`. It is terminal like `MapLocal`: the first answer (Map Local, a mock script or ServeFrom) wins, and response-phase actions still run.
  - The preset drafts one rule matching the session's hosts. MCP gets a `create_serve_from` sugar tool.
- **Charles import.** Charles JSON (`.chlsj`) and XML (`.chlsx`) sessions open as documents, like HARs. The binary `.chls` format is Java serialisation and is not supported; the import dialog says to export JSON from Charles.
- **OpenAPI import.** OpenAPI 3.0 and 3.1 (JSON or YAML) specs are stored in `app.sqlite`.
  - Flows whose method and path match an operation show its `operationId` and summary in the inspector, with a DSL `op:` term.
  - "Generate mocks" drafts one rule per operation from its examples (or a minimal instance of the response schema) as inline Map Local bodies, disabled until reviewed.
  - Validating responses against the schema is a follow-up.
- **Tests.** Record against the testkit upstream, save, stop the upstream, and check ServeFrom answers byte-identically (misses and round-robin too). Charles fixtures exported from Charles 5 round-trip, and the Petstore spec's rules answer.

**As built (M20).** Where it differs from the above, or adds detail:
- **Model.** `Action::ServeFrom { source, key: ServeKey { query, body }, on_miss: ServeMiss, pick: ServePick }` is the last `Action` variant (after M19's `WsMessage`, not `Script`). `ServeKey` defaults to `{query: true, body: false}`, `ServeMiss` is `pass_through` (default), `not_found` or `bad_gateway`, `ServePick` is `first` (default), `last` or `round_robin`. New model types: `MockSource`, `OpenApiSpec`, `OperationMatch`; `DocumentKind::Charles`; `PresetKind::ServeFrom` and `OpenApi`.
- **Session format 7.** `Action` is never stored in a session (only `AppliedRule`), so ServeFrom alone needed no bump; the new `PresetKind` variants can be named by an applied rule's origin in `FlowDetail.rules`, so `VERSION` is 7. No layout changed: version 6 files read as they are, and versions 5 to 1 as before.
- **Mock library (`mocks.rs`).** `Engine::create_mock_source(store, name)` (a document tab, or the live capture) and `create_mock_source_from_file(path, name)` (a session is copied after it is checked; HAR and Charles are converted) write `<data dir>/mocks/<uuid>.proxymate` and a row in `app.sqlite`'s `mock_sources`. `remove_mock_source` refuses while a rule serves from it. `draft_serve_from_rule(source)` is the preset: the recording's hosts (one exactly, several as a glob alternation), `pass_through`, `first`.
- **Index and evaluation.** `CompiledRule::compile` takes a `MockMap` beside the `ScriptMap`; the sources enabled rules use are opened once and cached, indexed by method, scheme, host (lower case) and path; the port isn't part of the key. Candidates are narrowed by the query as sorted decoded pairs and, with `key.body`, a hash of the decoded request body (computed lazily per recorded flow; the request body is buffered for it). Round-robin keeps its place per candidate set in the compiled action, so it restarts when rules change. A hit is read on a blocking thread (`MockIndex::response`) and goes through the response phase as if the upstream had sent it: an untouched body reaches the client byte for byte, still content-encoded, with `Content-Length` set to what was recorded. A body stored decoded (HAR, Charles `text`) drops its `Content-Encoding`. Served flows are marked `mocked`. WebSocket handshakes ignore ServeFrom. The dry run notes which recorded flow would answer, or the miss.
- **Charles (`io/charles.rs`).** Told from HAR by contents: a top-level JSON array is `.chlsj`, XML is `.chlsx` (parsed with `roxmltree`; every `transaction` element), Java serialisation or gzip is a binary `.chls`, refused with "In Charles, choose File › Export Session… and pick JSON Session File (.chlsj) or XML Session File (.chlsx)". The Open dialog lists `.chls` too, so picking one shows that message. A base64 body (`encoded`, `encoding="base64"`) is kept as the wire bytes with its content-encoding unless it says `decoded`; a `text` body is decoded. Tunnels become `CONNECT` flows (state Tunnel), failures carry Charles's error message, and timings come from `durations` (JSON) or the `*Duration` attributes (XML). **The fixtures are hand-built** from the JSON field names public importers use (`scheme`, `host`, `actualPort`, `path`, `query`, `request.header.headers`, `body.text`/`encoded`…) and Charles's XML layout as remembered; no Charles 5 export was available here, so the XML attribute names in particular are unverified.
- **OpenAPI (`openapi.rs`).** Specs are their source text in `app.sqlite`'s `openapi_specs`, parsed with `serde_json` or `serde-saphyr` (YAML) and compiled into an `OpIndex` snapshot. Swagger 2.0 and other versions are refused with a reason. Operations are matched by method and path: the template under each server's base path (variables filled from their defaults), `{param}` as one segment, a trailing `/` allowed, literal paths before templated ones; the host isn't compared. `Engine::flow_operation_in` feeds the inspector's "OpenAPI" line and MCP `get_flow`'s `operation`. `op:` takes a case-insensitive glob over the `operationId` (`op:*` is any operation) and is bound to the snapshot when parsed: `Engine::parse_query` (MCP, `find_flows`, `search_flows`) and each store's `set_operations` for view filters; a view keeps the snapshot it was filtered with. "Generate mocks" (`Engine::generate_openapi_mocks`) saves, in one change, a disabled Map Local rule per operation: the first 2xx response (else `default`), the JSON media type if there is one, its `example`, else the first of `examples`, else a minimal instance of the schema (required properties, `minItems` items, `example`/`const`/`default`/first `enum` value when given, formats like `date-time` and `uuid`, `allOf` merged, the first of `oneOf`/`anyOf`), with the matcher's path as a regex and its host when the spec's absolute servers agree on one. Only local `$ref`s are followed.
- **MCP.** `create_serve_from` (Write) takes exactly one of `path`, `store` or `source`, plus `key`, `on_miss`, `pick` and `name`, and returns the rule and the library entry; `list_mock_sources` (Read); `op:` in every filter; `get_flow` includes `operation`.
- **UI.** "Serve from recording" in the rule editor's Routing actions (recording picker, query/body key, several/none match); "Mock from session…" in a document tab's menu (the live tab too) and the ⌘K palette ("Mock from this session…", "Mock from a file…", "Import OpenAPI spec…"); Settings › Mocking lists the library ("Add from file…", remove) and the specs (Import…, Generate mocks, remove); the inspector shows the operation under the URL bar; `op:` is in the search box's completions. The browser mock serves a library entry with `?mocks` and an "Items API" spec over the mock data's `/v1/items/{n}` paths with `?openapi`; `e2e/mocking.spec.ts` covers them.
- **Not done (follow-ups).** Validating responses against the spec; serving gRPC trailers and WebSocket messages from a recording (a recorded gRPC response is served without its trailers, so only trailers-only answers carry `grpc-status`); external `$ref`s; editing a library entry's flows; reading Charles's binary `.chls`.

### M21: Capture targets and noise (`m21-capture-targets`)
- **Launchers.** An "Intercept" toolbar menu and palette commands start pre-configured targets through a new `pm-platform` `Launcher` trait (tested with a fake `command::Runner`).
  - **Terminal:** Terminal.app or iTerm, with the "Copy terminal env" variables plus `NODE_USE_ENV_PROXY`, `GIT_SSL_CAINFO`, `AWS_CA_BUNDLE`, `DENO_CERT`, `PIP_CERT`, `CARGO_HTTP_CAINFO` and `JAVA_TOOL_OPTIONS` proxy properties.
  - **Chromium browsers** (Chrome, Edge, Brave, Arc): a temporary `--user-data-dir`, `--proxy-server` and `--ignore-certificate-errors-spki-list=<CA SPKI hash>`, so they decrypt without keychain trust.
  - **Firefox:** a temporary profile whose `user.js` sets the proxy and trusts the CA.
  - Launched processes are tracked by pid tree, and their flows show as "<App> (Intercepted)". Docker and JVM attach are follow-ups.
- **Recording allow/block lists.** `RecordingSettings{only, never}` are host globs, checked with a `GlobSet` when a flow begins. Unrecorded traffic is still proxied, the SSL policy and rules still apply, and nothing is teed. The footer counts what was not recorded, and the flow table's "Never record this host" adds to the list.
- **No Caching and Block Cookies.** Toolbar toggles backed by built-in rules like `builtin-throttle`:
  - `builtin-no-cache` removes the conditional request headers and sets `Cache-Control: no-cache` and `Pragma: no-cache`; on responses it sets `no-store` and removes `ETag`, `Last-Modified` and `Expires`.
  - `builtin-no-cookies` removes `Cookie` and `Set-Cookie`.
- **Auto-save.** Settings › Storage can save the live capture every N minutes to a folder as a rotating `.proxymate` (keeping the newest K), off the ingest thread, using M8's background save.
- **Tests.** Launcher command lines are checked against the fake runner. Real launches are a manual checklist in the PR (they need the user's OK). Integration tests cover the recording lists and both built-in rules.

**As built (M21).** Where it differs from the above, or adds detail:
- **Format.** No `Action`, `PresetKind`, `ContentKind` or `FlowDetail` change, so sessions stay at format 7. New IPC types are in `pm-model/src/capture.rs` (`InterceptTarget`, `InterceptApp`, `InterceptSession`, `RecordingSettings`, `AutoSaveSettings`, `AutoSaveStatus`); `StorageStatus` gains `unrecorded` and `autosave`.
- **Launchers (`pm-platform/src/launcher.rs`).** `command::Runner` gains `spawn` (own process group, no stdio, reaped on a thread). Apps are found as bundles in `/Applications`, `~/Applications` and the Utilities folders; the menu greys out missing ones.
  - Terminals open a `.command` script with `open -a`: it writes its pid to the launch directory, exports the variables (shell-quoted), prints a one-line banner and `exec`s `$SHELL -l`, so the login shell is the tracked root. `JAVA_TOOL_OPTIONS` carries the four proxy properties only (no trust store: the JVM can't read a PEM; JVM attach stays a follow-up). Copy terminal env is unchanged.
  - Chromium browsers start from their executable with `--user-data-dir`, `--proxy-server=http://<addr>`, `--proxy-bypass-list=<-loopback>` (loopback through the proxy too), the CA's SPKI hash (Base64 SHA-256; every leaf chain carries the CA), `--no-first-run` and `--no-default-browser-check`.
  - Firefox can't be made to trust a CA from `user.js` alone. The profile's `user.js` sets the proxy (including loopback), `security.enterprise_roots.enabled` (the keychain's roots) and skips first-run screens; if NSS's `certutil` is on the PATH (Homebrew's `nss`), the CA is added to the profile's `cert9.db`, otherwise the launch's note says Firefox trusts the CA only through the keychain.
- **Tracking.** Each launch gets `<data dir>/intercept/<uuid>/`; a thread waits on the root pid (from the spawn, or the terminal's pid file within 30 s), then forgets it and removes the directory. Leftovers whose pid is gone are swept at startup. `ProcessInfo::parent_pid` (libproc `PROC_PIDTBSDINFO`) lets the client resolver walk up to 64 ancestors; a match names the client `<App> (Intercepted)`, where `<App>` is the process's own app (`curl (Intercepted)` in a terminal, `Google Chrome (Intercepted)` for its helpers). Stopping a launch from the app is a follow-up.
- **Recording lists.** Checked in `Engine::begin_flow` (live capture only: requests Proxymate sends itself are always recorded). Hosts are normalized when saved (scheme, userinfo, port and path dropped; lower case; duplicates removed); a bad glob is refused and the old lists stay. The CONNECT and the requests inside it are each counted. They live in Settings › Storage (Never record, Only record) beside the limits; the flow table's menu says "Never record <host>"; the footer shows "N not recorded" once the count is above 0.
- **No Caching, Block Cookies.** Origin `User` (no new preset, so no format bump) and hidden from the Rules Editor like the throttle; the toolbar shows two toggles, labelled while on. No Caching removes `If-None-Match`, `If-Modified-Since` and `If-Range` but keeps the write preconditions `If-Match` and `If-Unmodified-Since`.
- **Auto-save.** A separate `autosave` settings row (enabled, minutes 1–1440, folder, keep 1–1000). The publisher tick starts a save once an interval has passed, skipping a capture unchanged since the last save; files are `Proxymate Autosave <UTC time>.proxymate`, written as `.proxymate-partial` and renamed, so a failed save never rotates a good one out. "Save now" (Settings and the palette) saves at once. Rotation deletes only files named like ours.
- **Palette.** "Intercept: Launch Google Chrome" (one per target, hidden once known missing), "Toggle No Caching", "Toggle Block Cookies", "Auto-save now". MCP tools for these are a follow-up.

### Later (not scheduled)
- HTTP/3 and QUIC MITM, ws-over-h2 (RFC 8441), h2c.
- Android: the CA in the emulator's system store (writable-system or a tmpfs over `cacerts`, and the APEX store on Android 14+), and Frida unpinning.
- Per-process capture for apps that ignore the system proxy. This needs a Network Extension, which needs Developer ID signing (see "Packaging, signing and updates").
- PAC files and NTLM/Kerberos upstream auth, DoH, gRPC server reflection, protobuf rewrites, OpenAPI validation, Docker interception, saved request collections.
- (From M16) h2c prior knowledge inside a CONNECT (plaintext gRPC through the proxy): `serve_plain` speaks h1 only, so `grpcurl -plaintext` via the proxy fails. A decoded, read-only protobuf view and hex editing in the Breakpoint Editor.

## Review track: R0–R4

### Context
After M21 the user asked for an architecture, performance, UI and CI/CD review. These phases carry out its findings. They change no product scope, and run beside the milestones (M12 is still open). Each phase lands as one or more PRs on branches named `rN-<slug>`, with the delivery workflow's rules: never merged by the session that opened them, CI green, PR description as for a milestone.

### R0: CI hardening (`r0-ci`)
- Pin the Rust toolchain in `rust-toolchain.toml`. Give `ci.yml` `permissions: contents: read`, a `timeout-minutes` on every job, and `cancel-in-progress` for pull requests only.
- fmt and clippy on Ubuntu only. Tests on macOS and Linux (per-test timeouts with `cargo nextest`). Skip docs-only changes.
- Actions pinned by SHA, Dependabot for cargo, npm and Actions, `cargo-deny` (advisories, licences, duplicates) and `npm audit --omit=dev`.
- As built: one `ci` gate job is the required check (a skipped job counts as passed, so docs-only pull requests still report). Rust jobs share `.github/actions/setup-rust` (the pinned toolchain, Tauri's Linux libraries, the cargo cache). nextest kills a test after 2 minutes. cargo-deny fails on advisories, yanked crates, licences outside the allow list and unknown sources, and only warns on duplicate versions (Tauri's Windows and gtk stacks can't be unified from here). The first run fixed tokio 1.54.0 (yanked, RUSTSEC-2026-0384), zip via `tauri-plugin-updater` 2.14.1 and zstd-safe 7.4.0; the unmaintained `paste` (via specta) and `proc-macro-error` (via gtk 0.18) are ignored with reasons in `deny.toml`.

### R1: Quick fixes and safety nets (`r1-ui-fixes`, `r1-format-pins`)
- UI:
  - the Breakpoint Editor's two body queries share one key and one shape;
  - a release build outside the app shows a notice instead of the mock;
  - `useFlowView` reports a view it couldn't open, with a retry, and guards sort replies;
  - the inspector separates loading, error and flow-gone states;
  - type-aware `no-floating-promises`.
- Formats:
  - a committed version 7 session (`tests/fixtures/session-v7.proxymate`, checked by `store/sqlite/v7_fixture.rs`) that must keep decoding as written;
  - the postcard index of every enum a session stores by position, as an exhaustive list;
  - a contract test that the mock's `getFlow` matches `decodeRow` of its rows.

### R2: Hot path performance
Measure first, then fix:
- Bench and CI budget. Sorted views, eviction and deep search in `benches/ingest.rs`, and a budget job that fails CI.
- Async commands. The heavy Tauri commands (`set_filter`, `get_rows`, `get_body`, `clear_flows`, `remove_flows`, …) are async on the blocking pool, and `get_rows` is capped at 512 rows. MCP tools wrap every sync engine call the same way.
- Sorted views. Binary insertion instead of a full resort per ingest batch, resorting at the publish tick, and a structural delta only when positions moved.
- Segment writes. A writer thread fed by a bounded channel, outside the per-flow lock. The ingest channel is bounded too, or coalesces Progress events.
- Publisher. A dirty generation so clean ticks skip the store write lock, and the sidebar throttled to about 4 Hz.
- Deep search. `body:` reads only the body's prefix extents.
- UI. The filter is debounced, row fetches are coalesced per animation frame, and the table header and footer are memoised.

As built (`r2-hot-path`):
- The bench (`benches/ingest.rs`) adds sorted views, 1k flows trickled 5 per batch into 100k sorted views, a 20k flow cap, refilter and sort at 100k, and a `body:` search over 100k flows with large bodies. CI's `bench` job runs it with `PM_BENCH_QUICK=1` and `scripts/bench-budget.py` fails over `benches/budget.json`: ceilings for the runner, not the laptop targets above.
- Sorted views settle at the end of each ingest batch rather than at the publish tick. A settle is a binary insertion per touched row (O(n + k log n)), cheap enough per batch, and reads between ticks (`get_rows`, selections, MCP) then see the view in order with its length. Membership changes go through the same path instead of a full rebuild.
- Segment writes: the extent is reserved (and small appends batched to 64 KB) under a short lock; the `pm-segments` thread does the I/O. A full queue (64 jobs, about 16 MB) still makes an append wait: that is the backpressure on a slow disk. A failed write shows in the storage status; reads of what it lost fail rather than the capture being marked truncated.
- The ingest channel stays unbounded, and size updates (Progress and WebSocket message sizes) are coalesced instead: one pending update per flow behind one marker event. A bounded channel would make proxied requests wait on the ingest thread.
- The publisher's dirty generation lives in `SharedStore` (every write guard bumps it). The sidebar is sent at most every 250 ms, at once after a subscribe or a store switch.
- `Engine::flush` also waits for queued segment writes.
- Deep search: reading only a body's prefix was a small part of it. A profile showed opening the segment file for every detail read was most of its time, so reads share cached handles with positional reads (`pm_platform::fs::read_exact_at`): a `body:` search over 100k flows went from 1.18 s to 0.17 s.
- Row fetches coalesce on `requestAnimationFrame`. The perf probe showed no difference from coalescing at the end of each task, fast flings included.

### R3: Architecture tidy (no behaviour change)
- **Boundaries.** `pm-core` internals become `pub(crate)`, with a hidden door for its integration tests. The three helpers adapters reach for become `Engine` methods. The guardian spawn moves into `pm-platform`.
- **Error kinds.** A stable `ErrorKind` on failed flows (a `FlowDetail` change: session `VERSION` 8) that `ui/src/lib/errors.ts` switches on instead of matching message text. IPC errors become typed `{kind, message}`.
- **Adapters.** `commands.rs` and `tools.rs` are split by domain, with one shared blocking helper. `Engine::patch_rule` replaces MCP's read-modify-write.
- **Optional.** A store handle instead of the `*_in` twins, a `ProxyController`, and `scripts`/`protos` cargo features.

**As built (R3, `r3-architecture-tidy`).** Where it differs from the above, or adds detail:
- **Boundaries.** Every `pm-core` module is `pub(crate)`; the crate root exports only `Engine`, its config and sink types, `Error` and the recorder types. Integration tests, benches and `pm-testkit` reach the rest through `#[doc(hidden)] pm_core::test_support` (`synth`, `APP_CLIENT`, `REWRITE_BODY_CAP`). The helpers the adapters used are `Engine::read_pem_certificates` (was `tls::certs_from_pem_file`, app and CLI), `Engine::stored_mcp_token` (was `mcp::read_token`, the stdio bridge) and `Engine::seed_synthetic` / `spawn_synthetic` (was `synth::seed` / `spawn_live`, app, CLI and MCP tests). Items only unit tests used are `#[cfg(test)]` now. `pm_platform::sysproxy::spawn_guardian` (and `GUARDIAN_FLAG`) starts the guardian; `Platform` only keeps the once-only flag.
- **Error kinds.** `pm_model::ErrorKind` (16 kinds, `snake_case`) is `FlowDetail.error_kind`, the last field: session format 8. It is decided where the failure happens: `DialError` carries one (proxy failures are the proxy's whatever the socket said), the upstream TLS handshake maps rustls errors, `failure::kind_of` reads typed source chains (dial errors inside hyper-util's, rustls alerts, I/O and hyper timeouts), and the client side names its own (`client_gone`, `client_tls`, `client_rejected_cert`). `FlowRecorder::fail` takes the kind. Version 7 and older sessions, HAR and Charles files only have the text: `failure::legacy_kind` infers the kind from it the way `errors.ts` used to, so old files explain themselves as before. The committed `session-v7.proxymate` is the version 7 case, and `ErrorKind`'s postcard indices are pinned beside the other session enums. MCP's `get_flow` returns `error_kind` too.
- **`errors.ts`** switches on `error_kind` (the `likely_pinned` TLS status still comes first). Deviations from the old text matching: a client-side handshake failure (`TLS handshake with the client failed`) now says so instead of blaming the server; `upstream_tls` help no longer requires the flow to be intercepted.
- **IPC errors.** `pm_model::IpcError {kind, message}` with `IpcErrorKind`; `pm_core::Error::kind()` maps each engine error, anything else (dialogs, panics) is `internal`. Every Tauri command returns it; `lib/backend.ts` throws a `BackendError` carrying the kind, with the same message as before.
- **Adapters.** `src-tauri/src/commands.rs` is `commands/` (flows, proxy, rules, devices, documents, mcp, settings, workflow, scripts, protos, mocks, capture, dialogs); `pm-mcp/src/tools.rs` is `tools/` (flows, websocket, rules, scripts, send), with the tool list, dispatch and shared helpers in `tools/mod.rs`. `Engine::blocking` is the one blocking-pool helper both adapters use (`commands::blocking`, `tools::on_pool`, `tools::blocking` wrap it). `Engine::patch_rule(id, RulePatch)` changes the set fields in one rule change; MCP's `update_rule` uses it.
- **Optional items not done** (each is wide API churn rather than a tidy): a store handle replacing the `*_in` twins, a `ProxyController`, `scripts`/`protos` cargo features. Follow-ups.

### R4: UI quality
- **Accessibility.** The flow table gets gridcells, sortable header buttons and keyboard column resizing. Dialogs set an explicit initial focus. `@axe-core/playwright` scans the main window and dialogs, and `jsx-a11y` lints.
- **Data.** `useMutation` with invalidation, an `AbortSignal` through `Backend`, and typed keys for every query. Tests for `store/ui.ts`, `useFlowView` and the table's keys.
- **Split.** `FlowTable` and `RewriteDialog` are split up, dev-bridge registrations move into one harness, and the contrast test scans `tokens.css` for text tokens.
- **Record button.** A green Play while not recording and a red Stop while recording, from `--record-start` and `--record-stop` tokens at 3:1 non-text contrast. The command and toolbar say Start/Stop recording, and the tooltip still says traffic is forwarded.

**As built (R4 part 1, `r4-ui-quality`: record button and accessibility).** R4 lands as two stacked PRs; the data and split work (`r4-ui-data`) is part 2, below. Where part 1 differs from the above, or adds detail:
- **Record button.** ⌘E is two commands, `record-start` and `record-stop`, with only the one that applies enabled (`commandForKey` skips disabled commands sharing a key). The button drops `aria-pressed`: its name changes instead.
- **Contrast.** The test scans `tokens.css` (pulled forward from Split): every declared token is a text token with a 4.5:1 pair, a graphic with a 3:1 pair, or a surface/line matched by `NOT_TEXT`. New pairs: the sidebar foregrounds, and white on a selected row's pill. axe found that pair failing (4.0:1 dark, 3.8:1 light): `--pill-on-selection` is now a darker tint. Light `--s-3xx` is a step darker (4.48:1 as browsers blend).
- **Flow table.** Split into `Header.tsx`, `FlowRow.tsx`, `EmptyState.tsx` and a pure `keys.ts` (pulled forward from Split, with the table's key tests from Data). The grid also gets `aria-activedescendant`, `aria-colcount`, and row indices that count the header. Bare-key commands (⌫) don't fire from the header's controls.
- **Dialogs.** `initialFocus` is a required prop of `DialogContent`/`SheetContent`. Dialogs that prevented auto-focus (leaving it on the window) now focus themselves; the comment, add-column and LAN prompts focus their field; Repeat its iterations; Compare its active tab; the palette its input.
- **Lint.** `eslint-plugin-jsx-a11y` has no ESLint 10 release (peer range ≤ 9), so it is `eslint-plugin-jsx-a11y-x` (es-tooling's fork, same rules). Rows of the SSE, WebSocket, rules and scripts lists and the JSON tree are pointer shortcuts without keyboard navigation yet: each disable says so, and keyboard navigation for them is a follow-up. Media has no captions to offer.
- **axe fixes.** Labels on the Breakpoint Editor's header fields and the breakpoint timeout; CodeMirror editors and viewers are named (and the read-only viewer is focusable); long command lines and the rewrite diff are keyboard-reachable scroll regions; the breakpoint queue's selected item restyles its pills; the MCP indicator's name includes its count; document tabs put the close button beside the tab's button instead of inside it.

**As built (R4 part 2, `r4-ui-data`, stacked on part 1).** Where it differs from the above, or adds detail:
- **Typed keys.** Every query key is in `lib/query.ts`, one root per shape (`query.test.ts` checks roots and prefixes). Keys of engine data carry their type (TanStack's `DataTag`, from the `Backend` method's return type), so `useQuery`, `getQueryData` and `setQueryData` check it. Compare's bodies used the inspector's `body` root with another shape: now `compare-body`. `lib/queries.ts` holds one `queryOptions` per key, so each key has one fetcher.
- **AbortSignal.** The reads queries make (`getFlow`, `getFlowDetail`, `getBody`, the WebSocket and SSE pages and payloads, `getFlowViews`, `decodeBody`, `flowOperation`, `getBreakpointBody`, `getMcpAudit`, `getScriptConsole`) take an optional trailing signal. `lib/abort.ts` applies it once to both backends (`withSignals`): an aborted read rejects with the signal's reason, and one aborted before it starts never reaches the engine. An IPC call already sent still runs; its answer is dropped. `getRows` keeps its own staleness handling (`RowCache`).
- **Mutations.** `lib/mutations.ts` holds every write that changes cached state, with its cache effect. Components use `useMutation` (Settings pages, Decode as…, the breakpoint timeout, the simulator install, WebSocket send and close), and `lib/actions.ts` runs the same definitions with `runMutation` (a `MutationObserver`), so the palette and the UI keep the cache alike. Invalidations run whether the write succeeded or not (a port change that failed may still have moved the listener).
- **Tests.** `store/ui.test.ts`, more `useFlowView` cases (deltas, the inspected flow, store switches, a late view after unmount), `query.test.ts`, `abort.test.ts`, `mutations.test.ts`. The table's key tests landed in part 1.
- **Split.** `RewriteDialog` becomes `RewriteDialog.tsx` (the shell), `load.ts`, `RewriteEditor.tsx`, `BodyPane.tsx`, `useBody.ts`, `parts.tsx` and `pointer.ts`. The harness is `dev/harness.ts` (every dev launch hook from `main.tsx`; release builds drop it) and `useBridge` in `dev/bridge.ts` (the one way editors register buttons for the remote; nothing in release builds).

## Native (gpui) track: G0–G16

The user approved this plan on 2026-11-20: a pure-Rust desktop app on gpui and gpui-kit, built in phases G0–G16 beside the Tauri app, which G16 deletes. The plan is copied here as approved; "G0: as built", "G0 spike results" and "Plan changes from G0" at the end record what G0 found and what it changes. Phases follow the same delivery workflow as the milestones (one session and one PR each, branches `gN-<slug>`, PR titles `GN: <Title>`).

### Context
Proxymate (v0.6.0) is a Tauri 2 app. Its Rust engine (`pm-core`, `pm-model`, `pm-platform`, `pm-mcp`) has no Tauri dependency. The UI is about 35k lines of React/TS, with 145 Tauri commands, 12 push channels and 2 URI schemes (`pmbody://`, `pmicon://`).

**Goal:** a pure-Rust desktop app built on Zed's **gpui** and Longbridge's **gpui-kit**, which was renamed from gpui-component in Sep 2026. It must match today's behaviour and features. The UI can differ from today's, but it should feel native, modern and Proxyman-dense, and be faster.

The plan is phased so that an orchestrator can start each phase as its own Claude session that ends in its own PR. The existing rules in `CLAUDE.md` still apply: one session and one PR per phase, branch from latest `main`, never merge your own PR, and CI must be green.

#### Decisions already made with the user
- **Location:** a new `apps/native` crate in this workspace. It shares the engine crates. The Tauri app stays alive until the cutover phase (G16), then is deleted.
- **Rich content:** rendered natively where possible.
  - Images, SVG and fonts render in gpui.
  - PDF, video and audio use PDFKit and AVKit child NSViews through objc2, on macOS.
  - HTML Preview is a native, network-free render, plus "Open in browser". There is no webview.
- **Platforms:** macOS first. Linux must build, pass tests and render in CI. Windows waits for M12.
- **Editors:** the gpui-kit code editor (tree-sitter, folding, search). Completions come from our own `CompletionProvider`.
- **Updates:** the same `latest.json` feed, the same minisign key, the same bundle id (`dev.proxymate.desktop`) and the same data dir. Installed Tauri copies update straight into the native app.
- **Look:** the same tokens (method, status and URL colours; both themes; the contrast rules), the same three-pane layout and density, and native macOS chrome.

#### Research findings that shape the plan
- **Dependencies.** Depend on `gpui-kit = "=0.10.0"`, pinned exactly, with `Cargo.lock` committed. It re-exports a Zed snapshot (`gpui-pre`). Never add a second git `gpui`.
  - gpui-kit makes a breaking release about every week. Upgrades are their own chore PRs: "Bump gpui-kit". They are never mixed into a phase.
- **What gpui-kit provides:**
  - a virtual table, tree, lists, dock and resizable panels, tabs, sidebar and title bar;
  - dialog, sheet, popover, context menu, command palette, notifications, form controls;
  - a `diff` module, and the code editor: a rope buffer, tree-sitter 0.26 with JSON/JS/HTML/CSS/proto/TOML grammars, folding, search, and LSP-shaped providers;
  - AccessKit roles, which are new and not proven yet.
- **Gaps:** no hex view, no JSON tree, and no image/PDF/media viewers. We build those ourselves.
- **What gpui provides:**
  - `uniform_list` for fixed-height virtualisation;
  - `img()` (the `image` crate: PNG/JPEG/GIF/WebP/BMP/ICO) and `svg()` (resvg);
  - a native menu bar, file dialogs and `window.prompt`, and a clipboard for text and images;
  - transparent title bars with traffic-light placement, and multiple windows;
  - `TestAppContext` and `VisualTestContext` for tests.
  - macOS needs a full Xcode install. Linux uses wgpu.

### Architecture

#### New crates (all Rust; no npm in the native path)
```
crates/pm-app      host glue shared by both apps, taken out of src-tauri/lib.rs: binary-mode dispatch
                   (--sysproxy-guardian, mcp-stdio), start_engine (EngineConfig, env vars), exit guards
                   (panic hook, SIGINT/TERM/HUP), MCP spawn, data dir. No UI dependency.
crates/pm-theme    tokens: build.rs parses apps/desktop/ui/src/styles/tokens.css (OKLCH) into Rust, so both
                   apps share one source until G16; contrast test ported from contrast.test.ts; mapping onto
                   gpui-kit's ThemeColor.
crates/pm-view     UI logic with no gpui and no engine internals (depends on pm-model): ports of dsl.ts
                   (autocomplete), copyFormats.ts, selection.ts, keys.ts, errors.ts, commands metadata,
                   json/doc.ts (lossless, ordered), rewrite/{diff,session,lines,matcher}.ts, compare.ts,
                   body/{multipart,graphql,jsonpath,exif,htmlPreview}.ts, markup formatting, JS/CSS beautify
                   (dprint-plugin-typescript + malva in place of prettier). Each port brings its vitest table as
                   Rust tests.
crates/pm-widgets  reusable gpui widgets: FlowGrid, Pill, ColouredUrl, KvTable, HexView, JsonTree,
                   CodeView/CodeEditor wrappers over the gpui-kit editor, LineDiff, Waterfall, CopyMenu helpers.
apps/native        the app (binary `proxymate-native` until G16, then `proxymate`): bridge/, shell/, windows,
                   features (one module per area), menus, actions, dev harness (feature `dev-harness`).
```

#### Rules for the native app (added to CLAUDE.md in G0)
- **Engine facade.** Adapters call only `pm_core::Engine`, as before. File dialogs run in the app (`cx.prompt_for_paths` / `prompt_for_new_path`), and the chosen path goes to the Engine method.
- **Bridge (`apps/native/src/bridge/`).**
  - It owns one multi-thread tokio runtime and `Arc<Engine>`. Blocking engine calls go through `Engine::blocking` or `cx.background_spawn`, never on the foreground thread, except getters that are known to be O(1).
  - Every engine sink only enqueues: a `flume` or `async-channel` sender. One foreground task per stream drains it into a gpui `Entity` and calls `cx.notify()`.
  - The bridge subscribes once to each single-slot stream (sidebar, devices, each view) and fans it out to every window.
- **Server state.** A small keyed `Resource<K,V>` cache replaces TanStack Query. It keeps one shape per key and puts every key in `bridge/keys.rs`. Mutations live in `bridge/mutations.rs` together with what they invalidate, which ports the R4 discipline. Push streams invalidate what they make stale.
- **Rows** live in the non-reactive `RowCache`, ported from `lib/rowCache.ts`:
  - 128-row pages, read-ahead by one page, eviction 16 pages out;
  - fetches coalesced per frame on the background executor;
  - stale rows stay visible until they are replaced.
  - `FlowRow` decoding is done by Rust types directly; there is no tuple decoding.
- **Feature registration.** Each feature module exposes `register(cx)`, which adds its actions, keybindings, palette commands and menu items. Central files only list modules, which keeps merge conflicts between parallel phases small. `lib/commands.ts` stays the reference list of commands and keys.
- **Views render from `pm-model` snapshots** held in entities. gpui tests inject snapshots without an engine. This replaces the mock backend for states that tests can't produce, such as a LAN device prompt.
- **Theme.** All colours come from `pm-theme` tokens; components never hard-code a colour. Settings › Appearance (System, Light, Dark) follows `window.appearance()`.
- **Native chrome.**
  - The toolbar is drawn in the transparent title bar, and drag regions use gpui's window control area.
  - Sidebar vibrancy is an `NSVisualEffectView` through objc2 in `pm-platform/src/macos/window.rs`. That is one scoped `#[allow(unsafe_code)]` with a justification, and a no-op stub elsewhere.
- **Preferences** (columns, sort, header columns, appearance) persist to `<data dir>/ui-prefs.json`. WebView localStorage is not migrated; the defaults apply once, and the G16 notes say so.
- **Unsafe code / OS calls.** Anything AppKit-specific (vibrancy, PDFKit, AVKit, window capture) lives in `pm-platform` behind traits, as today.

#### Testing and verification (replacing Playwright)
- **Unit tests:** `pm-view` and `pm-theme`, with the ported vitest tables and the contrast check.
- **Interaction tests:** `#[gpui::test]` with `VisualTestContext` in `apps/native/tests/`. They dispatch keys and actions, then check state and the test clipboard. Examples: table keys, selection, menus copying the right text, palette commands.
- **Real app, dev remote.** `PROXYMATE_DEV_REMOTE=1 cargo run -p proxymate-native --features dev-harness` serves `127.0.0.1:<port>/__pm_remote`. It takes the same JSON verbs as `src/dev/remote.ts` (`select`, `requestTab`, `viewer`, `theme`, `click`/`contextMenu` by element id, and so on) plus `{"screenshot": "<path>"}`, which uses a window capture in pm-platform. Every phase extends it for its own surfaces.
- **Dev environment variables** replace `VITE_PM_*`:
  - `PROXYMATE_DEV_{AUTO_SELECT,OPEN,FILTER,RESPONSE_TAB,PERF_PROBE,REMOTE,ZOO}`.
  - `ZOO` sends `crates/pm-testkit/fixtures/zoo` through the app's own proxy, with pm-testkit as an optional dependency of `dev-harness`.
  - The `PROXYMATE_SYNTH_*` and `PROXYMATE_EXTRA_UPSTREAM_CA` variables behave as they do today.
- **Visual snapshots:** depend on a G0 spike.
  - If Linux CI can render headless through wgpu with lavapipe, there are pixel snapshots per viewer and per dialog, as Playwright has today.
  - Otherwise a macOS job uploads screenshots as artifacts without diffing them.
- **Parity ledger.** `docs/native-parity.md` is written in G0 from the UI inventory. It has one row per user-facing behaviour: every command and shortcut, menu item, viewer, dialog control and setting, each pointing at its source file in `apps/desktop/ui`. Each phase ticks its rows, with the test or screenshot that proves them. G14 audits the whole ledger.
- **Performance budgets:**
  - 100k rows scroll at 60 fps (120 on ProMotion as a stretch).
  - A filter change repaints in under 50 ms end to end.
  - An engine refilter takes under 10 ms.
  - First frame comes less than 500 ms after launch.
  - Idle CPU is about 0 with no traffic.
  - The perf probe (`PROXYMATE_DEV_PERF_PROBE`) prints `[perf-probe]` lines as today.

### Phases
Branch names are `gN-<slug>`; PR titles are `GN: <Title>`. Every phase must also leave the Tauri app's CI green.

| # | Branch | Depends on | Scope (summary) | Verify |
|---|---|---|---|---|
| G0 | `g0-native-foundation` | — | crates, bridge, window, theme, CI, dev remote, spikes, parity ledger | app opens themed with vibrancy; spikes written up; CI green on macOS and Linux |
| G1 | `g1-flow-table` | G0 | AppShell splits, FlowGrid, RowCache, columns, sort, selection, keys, prefs | 100k synthetic rows at 60 fps; key and selection tests |
| G2 | `g2-shell-chrome` | G1 | Toolbar, Sidebar, FilterBar + DSL, Footer, document tabs, palette, menus, toasts, clipboard, context-menu framework | live `curl -x` traffic; filter < 50 ms; menus copy the right text |
| G3 | `g3-inspector` | G2 | DetailPane, URL bar, Header/Query/Raw/TLS/Timing, failure UX, rule badges, flow row menu | an HTTPS flow inspected end to end; failure fixes work |
| G4 | `g4-text-viewers` | G3 | BodyViewer registry and the text-family viewers, CodeView/CodeEditor wrappers, hex, large bodies, body search | every text zoo fixture renders in both themes |
| G5 | `g5-media-viewers` | G4 | image, SVG, font, PDF, video, audio, HTML preview, gRPC/Decoded | every media and binary zoo fixture renders; grpcurl decodes |
| G6 | `g6-streams` | G3 | WebSocket panel and composer, SSE panel | ws-client and SSE testkit sessions |
| G7 | `g7-rules` | G3 | Rules window, matcher and actions, dry run, presets, throttle and noise toggles | rules matrix scenarios driven from the UI |
| G8 | `g8-editing` | G4 | JsonEditor, KvEditor, Breakpoint editor, Compose, Edit & Replay, Replay | edit a paused request and response; Compose sends |
| G9 | `g9-rewrite` | G7, G8 | Rewrite dialog with diff → actions, preview | edit a captured flow, save, replay: only changed paths are patched |
| G10 | `g10-scripts` | G7, G8 | Scripts window, completions, test, console, script views, templates moved | base64 JSON view on live and saved flows |
| G11 | `g11-workflow` | G4 | bulk actions, labels, comments, header columns, Compare, Repeat, copy as code | 1,000-iteration repeat counts; Compare diff |
| G12 | `g12-settings` | G3 | Settings window, all 11 pages, mocking and OpenAPI entry points | each page round-trips through the engine |
| G13 | `g13-macos-integration` | G2 | cert wizard and menu, system proxy, device setup, LAN prompt, Intercept, MCP indicator | Safari decrypts; Simulator install; `kill -9` restores the proxy |
| G14 | `g14-parity-polish` | G5, G6, G9–G13 | ledger audit, keyboard, accessibility, both themes, 1-hour soak, perf budgets | ledger 100% (or each gap signed off); soak RSS stable |
| G15 | `g15-release-updater` | G0 | Rust bundling xtask, Rust updater, signing compatible with the Tauri key | a Tauri 0.6.x install updates into a native debug bundle |
| G16 | `g16-cutover` | G14, G15 | delete Tauri and the UI, rename the binary, switch the release workflow, docs | release dry run produces the universal DMG and `latest.json` |

**Parallel waves** (the orchestrator starts a phase once everything it depends on is merged):
- Wave 1: G0
- Wave 2: G1
- Wave 3: G2 and G15
- Wave 4: G3
- Wave 5: G4, G6, G7, G12 and G13
- Wave 6: G5, G8 and G11
- Wave 7: G9 and G10
- Wave 8: G14
- Wave 9: G16

**Conflict hotspots:**
- the module list in `apps/native/src/features/mod.rs`, `docs/native-parity.md` and `docs/PLAN.md`.
- Within a wave, merge one PR at a time. Each later PR rebases on `main` before it asks for review.

#### G0 — Foundation and spikes (`g0-native-foundation`)
1. **Toolchain.** If gpui-kit 0.10 needs a newer Rust than `rust-toolchain.toml`, first open a separate toolchain-bump PR. This follows the R0 rule. Then add `deny.toml` licence allowances for the new dependency tree.
2. **`pm-app`.** Move `run_guardian`, `run_mcp_stdio`, `start_engine`, `install_exit_guards`, the env parsing and the MCP spawn out of `apps/desktop/src-tauri/src/lib.rs`. The Tauri app then calls `pm-app` too, with no behaviour change.
3. **`apps/native`.**
   - `main` dispatches binary modes before any gpui init.
   - It builds the tokio runtime, starts the engine and runs the bridge (sinks → channels → entities).
   - The main window is 1440×900 (minimum 960×600), with a transparent title bar and traffic lights at (16, 22).
   - It has the native menu bar skeleton.
   - Quit runs `restore_system_proxy` and then `engine.shutdown()`.
   - Single instance: a second launch focuses the running copy. This is new; today a second copy starts its own engine.
4. **`pm-theme`.** Parse tokens from CSS, map them onto gpui-kit, follow the System/Light/Dark appearance, and port the contrast test.
5. **Vibrancy.** Behind a `pm-platform` trait.
6. **Skeletons.** `pm-view` and `pm-widgets` as empty crates with CI wiring.
7. **Dev harness.** The dev remote with `theme`, `screenshot` and `click`.
8. **CI.** Native jobs: fmt, clippy and nextest on macOS and Linux. Linux needs the wgpu, xkbcommon and wayland dev packages.
9. **Spikes.** Write each up in `docs/PLAN.md`:
   - (a) the gpui-kit editor, read-only, on a 20 MB JSON body: open, scroll, search, selection and copy. If it falls short, use a custom virtualised CodeView.
   - (b) PDFKit and AVKit child NSViews: clipping, scrolling, and z-order under popovers and context menus. If that fails, use `gpui-pdf` (hayro) for PDF, and metadata plus "Open with default app" for media.
   - (c) headless Linux rendering for snapshot CI.
   - (d) whether VoiceOver reads gpui-kit's AccessKit roles.
   - (e) whether `uniform_list` with RowCache meets 100k rows at 60 fps (a quick prototype only; G1 builds it properly).
10. **Docs.**
    - A "Native (gpui) track" section in `docs/PLAN.md`: this plan, the G table and the spike results.
    - A CLAUDE.md section with the native commands and rules.
    - `docs/native-parity.md` built from the current UI.
- **Done:** `cargo run -p proxymate-native` opens a themed window with vibrancy that follows the appearance setting. `proxymate-native --sysproxy-guardian` and `mcp-stdio` behave like the Tauri binary. CI is green.

#### G1 — Flow table (`g1-flow-table`)
- **AppShell:** a resizable sidebar (220 px default, 160–360) next to the main column. The main column holds the table (58%) over an inspector placeholder.
- **FlowGrid** in `pm-widgets`:
  - `uniform_list` with 22 px rows, memoised rows, and the 14 columns from `FlowTable/columns.ts` plus up to 8 header columns;
  - pills, the coloured URL, the GraphQL/Replay/AI badges and app icons (`Engine::app_icon` bytes, cached as gpui images);
  - sort, resize (double-click resets), drag to reorder, hide and show through the header menu, and Reset columns.
- **Selection** by flow id, or a whole view with exceptions (port `lib/selection.ts`), with click, ⌘-click and ⇧-click ranges. Port the keys in `keys.ts` with their tests: arrows, PgUp/PgDn, Home/End, ⇧-extend, Enter, Escape, ⌘A, ⌫, and the column-resize keys.
- **Auto Select;** empty and error states.
- **Data:** `create_view_in`, `set_filter`, `set_sort`, `subscribe` deltas (structural resets the cache; changed ids invalidate) and `get_rows` in steps of 512 or fewer.
- **Prefs:** `ui-prefs.json`.
- **Verify:** `PROXYMATE_SYNTH_FLOWS=100000 PROXYMATE_DEV_PERF_PROBE=1` meets the scroll and filter budgets, and the gpui tests for keys and selection pass.

#### G2 — Shell chrome (`g2-shell-chrome`)
- **Toolbar:**
  - Record (⌘E), Compose (stub until G8) and Clear.
  - The "Listening on…" pill and its copy menu: address, curl example, SOCKS5, reverse proxies, terminal env, error.
  - Placeholders that later phases fill.
- **Sidebar:** Favorites placeholder, Pinned, Saved, All, Apps with icons and counts, the Domains tree, row menus, and a ⌘L filter box. It uses `subscribe_sidebar` and `set_sidebar_store`.
- **FilterBar:**
  - protocol and content chips;
  - the DSL search box with autocomplete (port `dsl.ts`: keys, aliases, value suggestions, known hosts and apps) and a 120 ms debounce;
  - the deep-search percentage.
- **Footer:** Clear, Filter, Auto Select, row and selection counts, deep-search progress, save/export status with its menu, "Not recording bodies", "N not recorded", filter timing and throughput (`subscribe_storage`).
- **Document tabs:** Open… (sessions, HAR, Charles), close, Save Session… and Export HAR… with `SaveProgress`, and each tab's menu.
- **Frameworks:**
  - the command registry (from `lib/commands.ts`) with the ⌘K palette and shortcuts;
  - the native File menu (⌘N, ⌘O, ⇧⌘O, ⌘S, ⇧⌘E, ⇧⌘J; About; Check for Updates…);
  - toasts and the clipboard helper ("Copied …");
  - context-menu helpers (CopyMenu, list menus with a row key);
  - `pm-view::copy_formats` with its tests.

#### G3 — Inspector (`g3-inspector`)
- **DetailPane:** URL bar (pills, HTTP version, duration, size, Rewrite… and Bypass SSL buttons, copy menu), notes bar, OpenAPI operation line, rule badges with their menu, and the pinned banner.
- **Panes:**
  - Request: Header, Query, Body placeholder and Raw.
  - Response: Header (with trailers), Body, Raw, TLS (connection table and chain cards) and Timing (waterfall and route).
  - The KvTable menus: name, value, line, token, cookie, all as text or JSON, and "Filter flows with this header".
- **Failure banner:** `explain_failure` (ported from `errors.ts` and keyed on `error_kind`), with its fix actions.
- **Focus:** Enter and Escape move focus between the table and the inspector.
- **Flow row menu:** every item from §5 of the inventory that needs no later dialog. Items for later phases are registered by those phases.

#### G4 — Text viewers (`g4-text-viewers`)
- **BodyViewer pane:** the `BY_KIND` registry (port `registry.ts` and its test); a viewer dropdown that remembers the choice per kind; Copy and Save…; decode notes; the 2 MB "Highlight anyway" and 20 MB "Load all" limits; and the loading, streaming and no-body states.
- **Viewers:**
  - JSON pretty: lossless re-indent, no value parse.
  - JSON Tree: virtualised, JSONPath and pointer filter, matches, and the copy and expand menus.
  - XML, HTML source, JS and CSS with Beautify (dprint/malva on the background executor), Text with Wrap, Form, Multipart (with sub-viewers), GraphQL, Raw HTTP (a custom highlighter), and Hex (with its menus).
- **Body search:** ⌘F in the viewer, plus highlighting of the filter's `body:` terms.
- **Shared widgets:** `CodeView` and `CodeEditor` over the gpui-kit editor (read-only and editable), with Escape kept inside the editor.
- **Dev:** `PROXYMATE_DEV_ZOO` and its snapshots.

#### G5 — Media and decoded viewers (`g5-media-viewers`)
- **Image:** checkerboard background, fit, actual size, 10–1600% zoom, dimensions, format, the animated flag and EXIF orientation; Save; copy as PNG.
  - AVIF works only if the `image` crate's AVIF decode is acceptable. Otherwise AVIF gets metadata and "Open externally", logged as a deviation.
- **SVG** through resvg, so scripts never run.
- **Font:** register the bytes with gpui, editable sample text at 5 sizes, and a glyph table (`skrifa`).
- **PDF, video and audio:** use the G0 spike result.
- **HTML Preview:** remote URLs stripped (port `htmlPreview.ts`), rendered with gpui-kit's HTML subset renderer, with no loads of any kind, plus "Open in browser" for the stripped copy.
- **gRPC and Decoded:** `Engine::decode_body_in`, the message list, the status pill, trailers, "Decode as…" mappings, and a 500 ms refresh while streaming.

#### G6 — Streams (`g6-streams`)
- **WebSocket panel:** a virtualised message list, the direction filter, search, and the Injected, Edited and Dropped flags.
  - Row menu: payload as text, Base64 or hex; Resend.
  - The composer (⌘↩) and Close.
  - A Forwarded/Original toggle for edited messages.
- **SSE panel:** event list, search, and the event's fields and copy items.
- **Engine calls:** `websocket_messages_in`, `websocket_payload_in`, `websocket_original_in`, `ws_send`, `ws_close`, `sse_events_in`.

#### G7 — Rules (`g7-rules`)
- **Rules window,** a separate native window: drag to reorder, enable, origin and AI badges, and "Remove all agent rules".
  - The row menu: Open, Enable/Disable, Edit visually…, Duplicate, Move to top/bottom, copy items, Delete.
  - The breakpoint timeout.
- **Rule form:**
  - MatcherBuilder: methods, scheme, port, host and path patterns, query and header rows, app, and the response matcher.
  - ActionListEditor: all 23 action types.
  - Live validation (200 ms) and the "Test against selected flow" dry run.
- **Presets** in the flow menu: Map Local… and Breakpoint… (`draft_rule_in`).
- **Toolbar:** the Throttle presets (the built-in throttle rule), the No Caching and Block Cookies toggles, and the Breakpoints badge (opens G8's editor).
- The rule badges in the inspector gain the "Open rule" and "Disable rule" actions.

#### G8 — Editing (`g8-editing`)
- **JsonEditor:** port `lib/json/doc.ts` and its tests. Inline edit, rename, change type, add, duplicate, remove, reset, undo/redo, and all of its keys.
- **KvEditor:** changed-row tints, removed rows with "Put back", and read-only framing headers.
- **Breakpoint Editor** (window):
  - The queue with countdowns and the queue menu.
  - Editing an HTTP head and body (code or tree), with Respond…, Abort and Execute.
  - WebSocket messages as Text, Tree or Hex, with Send or Drop.
  - Engine calls: `subscribe_breakpoints`, `breakpoint_body`, `resolve_breakpoint`.
- **Compose / Edit & Replay:** method, URL, headers, a body with a content-type picker, the binary note, Apply rules, Send with ⌘↩, and selecting the new flow.
- **Replay:** ⌘R and Replay in Order (the bulk menu's item landed with G11's bulk menu; see "G8: as built" and "G11: as built").

#### G9 — Rewrite (`g9-rewrite`)
- Port `lib/rewrite/{diff,session,lines,matcher}.ts` with their tables.
- **Rewrite dialog:**
  - matcher chips (and Advanced…, which opens G7's builder);
  - the Request and Response sides with their tabs;
  - JSON tree, form and find/replace body editors;
  - a debounced Preview dry run (`test_rule_in`) with header and line diffs;
  - the Actions panel, problems, and Save or Create.

#### G10 — Scripts (`g10-scripts`)
- **Templates.** Move the template files from `apps/desktop/ui/src/lib/script-templates/` to `crates/pm-core/src/scripts/templates/`. Update `scripts::tests::templates_run` and the Tauri UI's raw imports.
- **Completions.** A Rust port of `GLOBAL_COMPLETIONS`, with a Rust test that checks it against `proxymate.d.ts` and `api_surface.txt`.
- **Scripts window:**
  - the list grouped by kind, templates, Import and Export (`.js` with the header), and the row menu;
  - the editor with completions and snippets;
  - the "Where it runs" and "Used by rules" tabs, Test, and Console (`subscribe_script_console`);
  - Copy type definitions.
- **Inspector:** the BodyViewer "Scripts" group (`run_view_scripts`). The flow menu gets "Script ›", and the action editor gets its script picker.

#### G11 — Workflow (`g11-workflow`)
- **Bulk menu:** Copy URLs, Copy as cURL (up to 500), Replay in Order, Pin/Unpin, Label, Export HAR, Save Session and Delete.
- **Labels** (6 colours); the Comment… dialog; Add header column….
- **Compare:** headers with "ignore volatile", line diffs of the bodies up to 2 MB, and timing deltas; Mark for Compare.
- **Repeat…** (⌥⌘R): iterations, concurrency, delay, rules, progress and statistics, with `RepeatProgress`.
- **Copy as Code:** the 7 languages, through `code_snippet`.

#### G12 — Settings (`g12-settings`)
- A Settings window (⌘,) with eleven pages:
  - Proxy, Network (one draft, with Revert and Save), SSL Proxying, Clients, Storage (limits, recording lists, auto-save), Protobuf, Mocking (library, OpenAPI, generated mocks), Appearance, Advanced and MCP (token, copies, clients, a 2 s audit poll).
  - Updates, which calls G15's updater (`updater::check_now`, `UpdateSettings`).
- **Elsewhere:** "Mock from session…" and "Mock from a file…" in the palette and tab menus.
- Fix today's gap: add the Protobuf and Updates pages to the palette.

#### G13 — macOS integration (`g13-macos-integration`)
- **Cert wizard** (keychain and handshake checks, Install & Trust, Remove, Firefox notes) and the Certificate menu (details, Regenerate with the option to remove the old trust).
- **System proxy menu.**
- **Device setup sheet:**
  - Simulator: install to all booted devices, with a status poll.
  - iPhone and Android: QR codes and steps.
  - Emulator over adb.
  - The LAN access bar.
- **LAN prompts:** the "Allow?" prompt with a countdown, and the "N devices waiting" toolbar button.
- **Intercept menu** (Terminal, iTerm and browsers) and the MCP indicator.
- **Testing rule:** real keychain, system-proxy, simctl and adb actions need the user's OK, and tests use fakes.

#### G14 — Parity, polish, accessibility, performance (`g14-parity-polish`)
- Audit every row of `docs/native-parity.md`, checking each against the Tauri app with dev-remote screenshots side by side. Fix gaps, or list them as signed-off deviations.
- Keyboard: every action is reachable by keyboard, with visible focus rings.
- Accessibility: AccessKit roles and names where gpui-kit supports them, plus a VoiceOver checklist.
- Check both themes on every surface.
- Run the 1-hour soak (`proxymate-cli bench --proxy … --pid <native pid>`) and confirm RSS is stable.
- Measure the perf budgets and add them to CI where they can run headless.
- Compare startup time and binary size with the Tauri app.

#### G15 — Release tooling and updater (`g15-release-updater`)
- **`xtask bundle-macos`, in Rust:**
  - a universal binary with `lipo`, `Info.plist` (`dev.proxymate.desktop`, minimum macOS 13.3, Developer Tools category) and the icons;
  - an empty `Entitlements.plist` and the hardened runtime, ad-hoc `codesign`, and a DMG from `hdiutil`;
  - the `.app.tar.gz` with its `.sig`, signed by the `minisign` crate from `TAURI_SIGNING_PRIVATE_KEY` (same key and format), and the `updater-darwin.json` fragment;
  - the same unsigned and runtime-flag checks as `macos.sh`, with the Developer ID and notarisation paths still dormant.
- **Updater, in Rust (`apps/native/src/updater.rs`):**
  - reqwest with no proxy and a 30 s timeout; read `latest.json` (404 means no update); verify with `minisign-verify` against the existing public key;
  - extract next to the bundle and swap it atomically;
  - relaunch through the normal quit path, so the system proxy is restored first;
  - a check 5 s after launch, honouring `UpdateSettings`; a single-flight check; "Install and Restart"/"Later" prompts;
  - debug-only `PROXYMATE_UPDATE_TEST`.
- **Verify:** a Tauri 0.6.x install, pointed at a local test feed signed with a throwaway key, upgrades into a native debug bundle, and a bad signature is refused. Record the recipe in RELEASING.md.

#### G16 — Cutover (`g16-cutover`)
- **Removals:** `apps/desktop` (src-tauri and ui), the npm workspace and its packages, the Playwright and npm-audit jobs, the bindings drift check, the `specta`/`tauri*`/`window-vibrancy` dependencies and the specta derives in pm-model.
- **Moves and renames:**
  - `tokens.css` moves to `crates/pm-theme`.
  - The binary is renamed `proxymate`, keeping the guardian and `mcp-stdio` modes and the `open -b` launch.
  - `IpcError`'s Tauri wording is cleaned up.
- **Release:** `release.yml` runs the xtask. `install-notes-macos.md`, RELEASING.md, README, CLAUDE.md and PLAN.md are updated. The version bump touches the workspace `Cargo.toml` and the bundle `Info.plist`.
- **Verify:** a release dry run produces the universal DMG, the `.app.tar.gz` and `.sig`, and `latest.json`. The fresh install and the update-from-0.6.x paths both work. The `cargo deny` and `ci` checks are green.

### Orchestrator kickoff (per phase)
> Implement phase GN of the Native (gpui) track in docs/PLAN.md in this repo. Branch from the latest main as `gN-<slug>`. Follow CLAUDE.md, including its native rules. Meet the phase's scope and Done criteria, and tick its rows in docs/native-parity.md with evidence. Run the native and existing CI checks locally. Open a PR titled `GN: <Title>` that covers what shipped, verification (commands and dev-remote screenshots), deviations and follow-ups. Do not merge it, and do not start another phase.

**Orchestrator rules:**
- Start a phase only when every phase it depends on has merged.
- Run each wave in parallel worktrees.
- Merge PRs one at a time, then rebase the others.
- If a G0 spike's fallback changes a later phase's scope, G0 updates this plan before wave 2 starts.
- A phase that finds its scope is too large splits into `GNa` and `GNb` PRs, and records that in PLAN.md.

### Critical files
- **Read:** `docs/PLAN.md`, `CLAUDE.md`, `apps/desktop/src-tauri/src/{lib.rs,menu.rs,updater.rs,body_scheme.rs,window.rs,commands/*}`, `apps/desktop/ui/src/{lib/commands.ts,lib/backend.ts,lib/dsl.ts,lib/copyFormats.ts,lib/rowCache.ts,hooks/useFlowView.ts,components/**,styles/tokens.css}`, `crates/pm-core/src/engine.rs`, `crates/pm-core/src/notify.rs`, `scripts/release/macos.sh`, `.github/workflows/{ci,release}.yml`, `docs/RELEASING.md`.
- **Created:** `crates/{pm-app,pm-theme,pm-view,pm-widgets}`, `apps/native`, `xtask`, `docs/native-parity.md`.

### Verification (end to end, at G16)
1. `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo nextest run --workspace` are green on macOS and Linux.
2. Run `cargo run -p pm-testkit --bin upstream -- --tls` and `--zoo`, plus the ws-client, SSE and grpcurl recipes from CLAUDE.md, through the native app. Every flow, viewer and stream panel renders correctly in both themes.
3. Drive one scenario from each of the old Playwright specs through the dev remote, with screenshots attached to the G14 PR: rules, rewrite, scripts, replay, websocket, mocking, capture, network, devices, mcp, menus and workflow.
4. `PROXYMATE_SYNTH_FLOWS=100000 PROXYMATE_DEV_PERF_PROBE=1`: the scroll and filter budgets hold. The 1-hour soak shows stable RSS.
5. `claude mcp add` against the native app's MCP endpoint works; read-only mode hides the write tools.
6. Run the system proxy with `kill -9`: the guardian restores the proxy within about 0.3 s.
7. A Tauri 0.6.x install updates into the native build through the updater, and a tampered signature is refused.

### G0: as built
- **Toolchain.** gpui-kit `=0.10.0` builds on the pinned Rust 1.99.1: the highest `rust-version` in its 800-crate tree is 1.92, so no toolchain PR was needed.
- **Lockfile.** gpui-kit's `test-support` feature (the dev harness, the tests) makes Cargo lock its optional `gpui-fast` tree too, and that pins `wgpu =30.0.1`; the lock holds wgpu at 30.0.1 to resolve both. Nothing of `gpui-fast` is built. A gpui-kit bump re-checks this.
- **Crates.** `pm-app` (start-up glue, now used by both apps), `pm-theme` (tokens from `tokens.css` at build time, the contrast test ported, the gpui-kit mapping behind its `kit` feature), `pm-widgets` (starts with `Pill`), `pm-view` (empty; nothing depends on it until its first port) and `apps/native` (a library plus the `proxymate-native` binary, so `tests/` can drive views without an engine).
- **Window.** 1440×900, at least 960×600, transparent title bar, sidebar vibrancy (`pm_platform::window`, an `NSVisualEffectView` behind gpui's Metal view). gpui-kit's root paints the theme background under everything, so the main window's root is styled transparent on macOS.
- **Traffic lights.** The Tauri app's `trafficLightPosition` is (16, 22) in tao's terms, where `y` sets the button row's centre line (about 22–24 px from the top). gpui places the buttons' top edge at `y`, so the same on-screen position is (16, 17), measured from captures of both apps.
- **Appearance.** System, Light, Dark in `<data dir>/ui-prefs.json`; a forced mode sets `NSApp.appearance` (`cx.set_window_appearance`), so chrome and vibrancy follow it. View › Appearance holds the setting until Settings lands (G12).
- **Single instance.** A Unix socket, `<data dir>/native-instance.sock` (a short name in the temp dir when that path is too long for a socket). A second launch asks the first to come forward and exits; a socket nobody answers is a crash's and is taken over. Windows: every launch is the primary until M12.
- **Quit.** ⌘Q, the menu and closing the last window run `pm_app::quit` (restore the system proxy, then `Engine::shutdown`) in gpui's quit callback; signals and panics go through `pm_app::install_exit_guards` as in the Tauri app.
- **Data dir.** The Tauri app's. `PROXYMATE_DATA_DIR` moves it (for a dev instance beside the installed app); `pm_app::data_dir()`, and so `mcp-stdio`, honours it, as `proxymate-cli mcp-stdio` already did.
- **Dev remote.** `PROXYMATE_DEV_REMOTE=1` with `--features dev-harness`; `http://127.0.0.1:1430/__pm_remote` (`PROXYMATE_DEV_REMOTE_PORT`). Each POST answers inline when it has run. Verbs: `theme`, `screenshot` (the window activated, then `screencapture -l`, so vibrancy shows; it falls back to gpui's own frame, `"offscreen": true`), `click` (gpui-kit's hit-tested click by element id).
- **CI.** `native (macos-latest | ubuntu-latest)`: clippy and nextest for the native crates with all features, then `tests/render.rs`, which renders the shell offscreen in both themes and checks pane pixels against the tokens (Metal on macOS, WGPU on Mesa's lavapipe on Linux), uploading the PNGs. The other Rust jobs exclude `proxymate-native` and `pm-widgets`. `deny.toml` ignores seven unmaintained (not vulnerable) crates inside gpui-kit's tree; its licences needed no new entry.

### G0 spike results
Measured on an Apple Silicon MacBook Pro (macOS 27) with `cargo run -p proxymate-native --features spikes --example spike_bench` (optimised dependencies) and gpui's real offscreen renderer and text system; `examples/spike_native_view.rs` for (b).

- **(a) gpui-kit editor, read-only, 20 MB JSON (781,778 lines, JSON highlighting on).** It works: opening, jumping to either end, search (⌘F, 134 ms to the first match), select all and copy (all 20,971,614 bytes reached the clipboard, 30 ms). But `set_value` of 20 MB takes 2.8 s on the foreground thread, and each page-down frame takes 16.5–18.8 ms (p50 16.8 ms), at or over the 60 fps budget. **Decision:** the gpui-kit editor serves bodies up to G4's 2 MB "Highlight anyway" limit (and every editable one); above it, and for "Load all" up to 20 MB, G4 builds a custom virtualised `CodeView` (a line index built on the background executor, `uniform_list` over the lines, highlighting only the visible window). Search and copy work on the rope/bytes, not the widget.
- **(b) PDFKit and AVKit as child NSViews.** A `PDFView` added to the gpui window's content view renders, scrolls and auto-scales, and clips correctly inside a layer-backed container with `masksToBounds` (a 480×400 view in a 300×200 clip shows exactly the clip). **Z-order fails**: everything gpui draws, popovers included, is under the native view (it sits above gpui's Metal view). Context menus are unaffected when they are gpui-kit `NativeMenu`s (real NSMenus). AVKit's `AVPlayerView` is an NSView too and behaves the same. **Decision:** keep PDFKit and AVKit (the fallback is not needed) with an overlay guard: G5's native-view host tracks its element's bounds each frame, clips through a container view, and hides the native view (showing a bitmap snapshot in its place) while a gpui-drawn overlay (dialog, sheet, popover, toast, dropdown) is open in that window. Body-viewer menus use `NativeMenu`.
- **(c) Headless Linux rendering.** gpui's `HeadlessAppContext` with `current_headless_renderer` renders real frames offscreen, and `tests/render.rs` checks the shell's pixels in both themes. On macOS (Metal) it passes locally; on Linux it runs in CI on WGPU with Mesa's lavapipe (`mesa-vulkan-drivers`). **Decision:** pixel snapshots per viewer and per dialog, in both themes, as Playwright has today, run in the `native` jobs; the plan's macOS-artifacts fallback is not needed if the Linux job stays green.
- **(d) VoiceOver and AccessKit.** gpui activates its AccessKit adapter when an assistive client first asks (as VoiceOver does), then sends the tree on the next frame: gpui-kit `Button`s then appear to the macOS accessibility API as `AXButton`s with their labels ("System", "Light", "Dark"), and an `AXPress` from outside clicked one (the appearance changed). Plain `div`s (text, pills, the sidebar) expose nothing. Checked through the AX API VoiceOver uses, not with VoiceOver itself. **Decision:** use gpui-kit controls for anything interactive; custom widgets (FlowGrid rows, Pill, KvTable, JSON tree) set roles and labels themselves, which G14 audits.
- **(e) `uniform_list` with a RowCache-shaped cache, 100,000 rows of 22 px** (number, method pill, URL, status pill, size, time; 128-row pages, eviction 16 pages out). Scrolling a page per frame: p50 5.9 ms, p99 8.5 ms of CPU per frame (one outlier of 20.6 ms in 300); with the GPU render and readback, p50 6.1 ms, p99 13.2 ms. A row per frame: p50 1.1 ms. **Decision:** as planned; G1 builds FlowGrid on `uniform_list`.

### Plan changes from G0
- **G4** adds the custom virtualised `CodeView` for bodies over 2 MB (spike a), and runs `set_value` for large editable bodies off the first frame (a placeholder until the text is in).
- **G5** builds the native-view host with the overlay guard (spike b) in `pm-platform` (`window.rs` grows a `NativeChild` trait), and uses `NativeMenu` for viewer menus.
- **G1–G13** give every custom interactive element an accessibility role and label as they build it (spike d); G14 audits it.
- **Snapshots** (spike c): each phase that adds a viewer or dialog adds a case to `tests/render.rs`, or a sibling test, with its pixels checked in both themes.

### G1: as built
- **Crates.** `pm-view` holds the ports with their vitest tables as Rust tests: `selection`, `keys`, `columns` (the 14 columns, header columns and `TablePrefs`, the column half of `store/prefs.ts` with its merge), `flow` (URL parts, pill tokens, status labels, sizes, durations, local times) and `row_cache`. The cache is a plain state machine (mutations say "schedule a flush"; `take_fetches` and `land`), so it is tested without an executor. `pm-widgets` holds `flow_grid` (FlowGrid, the row and header rendering, app icons) and `Assets`, gpui-kit's icons plus the Lucide icons the table draws.
- **FlowGrid.** No engine inside: its owner hands it a `RowSource` (a blocking `get_rows`, run on the background executor) and the view's deltas. Rows are formatted once, when their page lands (`GridRow`: the native table's "memoised row"). `uniform_list` also calls the row callback for row 0 alone to measure a row; the grid ignores that call (taking it as the window evicted the real window's pages every frame). The header's menu is a gpui-kit `NativeMenu` whose items are actions on the focused grid.
- **Behaviour beyond the Tauri table.** A ⇧-key move to a row that isn't loaded yet extends the selection once the row lands (the Tauri table drops it). Reset columns keeps header columns, before Tools. The sidebar, the table/inspector split and the column edges are drawn as gpui splitters with roles and labels.
- **Waiting on later phases.** The row "…" button and right-click menus (G3, G11), Enter moving focus into the inspector (G3), the empty state's "Copy command" menu (G2), and the Auto Select footer toggle and palette command (G2): their ledger rows stay open with notes.
- **Perf probe.** `PROXYMATE_DEV_PERF_PROBE` (debug builds, or `--features dev-harness`) ports `perfProbe.ts`: it scrolls by setting the list's offset every frame and times the window's display-link ticks, then runs the nine filter changes, each timed to the paint of the first frame with its rows (a zero-size canvas painted after the rows). Release build, 100,000 synthetic flows, Apple Silicon (ProMotion): 120 fps in all three scroll runs (p95 8.4 ms, no frame over 20 ms); filters 7–30 ms end to end; engine refilters 0.55–4.55 ms. The fastest fling (200 rows a frame) shows loading rows on 68 of 120 frames, since a page lands a frame after it is asked for.
- **Tests.** gpui tests in `pm-widgets` drive the grid with clicks, drags and keystrokes over a fake view; `tests/render.rs` renders the shell with a snapshot table in both themes and checks header, row, odd-row, selection and inspector pixels.

### G2: as built
- **Ports.** `pm-view` gains `dsl` (autocomplete, deep-term detection and the body-search terms G4 highlights), `copy_formats` and `commands` (the command list of `lib/commands.ts` without handlers: ids, titles, groups, keywords, keys and their labels), each with its vitest table as Rust tests.
- **Workspace.** `apps/native/src/workspace.rs` holds the shell's shared state: the active tab, the opened documents, the filter, the background save (`SaveProgress`), the proxy's status (read again every 2 s) and the SSL lists the sidebar's menus tick, with the actions of `lib/actions.ts` that change them. The main window forwards its events to the flow table: text changes are debounced 120 ms (`FlowTable::apply_filter`), chips and scopes apply at once, and a tab switch makes a new view over that store (`FlowTable::set_store`).
- **Frameworks.** `features::commands` is the registry: features add a handler per command id in their `register`, `bind_keys` binds the keys of registered commands last, and ⌘K opens gpui-kit's command palette (no entrance animation) with what has a handler and applies now. `features::context_menu::Menu` is a menu as data, built by plain functions from state and shown as a `NativeMenu`; copy entries dispatch `CopyText`, handled app-wide by `features::clipboard`, which also owns the toasts (bottom right, one "Copied …" at a time for 1.2 s) and `report_error`.
- **Key precedence.** In this gpui a binding with no context ranks as deep as the focused element, so a global key beats a text field's own binding for the same keystroke. Clear (⌘⌫) is bound with `!Input` so text fields keep ⌘⌫; ⌘F still reaches the search box from any text field. G4's code editors bind their own ⌘F under their context.
- **Deferred window work.** App-level action handlers run while the window is still dispatching the action, so anything that needs the window (running a command, showing a toast) defers to after the dispatch.
- **Surfaces.** `shell/toolbar.rs` (Record, Compose, Clear, the listening pill and its menu; an empty `toolbar-tools` slot for G7, G10, G12 and G13), `shell/sidebar.rs` (sections, app icons from `Engine::app_icon`, the Domains tree, row menus keyed by row, ⌘L), `shell/filter_bar.rs`, `shell/footer.rs` and `shell/tabs.rs`. Targets that later phases build (Compose, Settings pages, Device setup) are actions whose G2 handlers toast "arrives in G…"; those phases replace the handlers.
- **Deviations.** Import HAR's panel can't filter by type (gpui's open panel takes no filter): the prompt names HAR and the engine refuses other files. The native app has no "no engine" screen: the engine runs in-process and starts before the first frame. The dev remote has no `reload`.
- **Verification.** `tests/shell.rs` drives the whole window from injected snapshots (menus copy the right text into the test clipboard, ⌘K, ⌘E, ⌘F and the autocomplete keys, ⌘L, ⌘⌫ in text, chips, sidebar rows and tabs); `tests/render.rs` renders the chrome and the palette in both themes. Live, release build: `curl -x` traffic through the app, Save Session and Export HAR, both files opened as tabs; with 100,000 synthetic flows the perf probe scrolls at 120 fps and its nine filter changes take 7.7–31.2 ms end to end (engine 0.4–6.3 ms), and chip, scope and typed changes through the chrome 7.9–12.5 ms.

### G15: as built
- **`cargo xtask`** (`xtask/`, alias in `.cargo/config.toml`). `bundle-macos` builds `proxymate-native` per architecture with `MACOSX_DEPLOYMENT_TARGET=13.3` (checked with `vtool`) and the version compiled in (`PROXYMATE_APP_VERSION`, so `--version` can make test bundles), `lipo`s them, and writes `Proxymate.app` with the Tauri app's `Info.plist` keys, its executable name (`Contents/MacOS/proxymate`), the icon and `apps/native/resources/macos/Entitlements.plist`. It signs (ad-hoc, hardened runtime), runs `macos.sh`'s checks (both architectures, every Mach-O signed with the runtime flag, `codesign --verify --deep --strict`, the identifier), makes the DMG with `hdiutil` (the app and an Applications link), and stages `Proxymate_<v>_<universal|aarch64|x64>.{dmg,app.tar.gz,app.tar.gz.sig}` and `updater-darwin.json` as `macos.sh` names them. The Developer ID paths are there but dormant: a temporary keychain from `APPLE_CERTIFICATE` (as Tauri's bundler imported it), `--timestamp`, notarytool and stapler for the app and the DMG, and the DMG's Developer ID, `spctl` and stapler checks. `updater-key` writes a throwaway key pair in Tauri's format.
- **Signatures.** The `minisign` crate with `TAURI_SIGNING_PRIVATE_KEY` (a key from `tauri signer generate` reads as is: `sign::tests::reads_a_tauri_cli_key`). The `.sig` is Tauri's (base64 of the signature box), and its trusted comment adds `version:<v>`, which tauri-plugin-updater 2.14 checks against the feed when present.
- **Updater** (`apps/native/src/updater.rs`, `updater/feed.rs`, `updater/install.rs`). The same feed and public key (a test keeps `feed::PUBLIC_KEY` equal to `tauri.conf.json`'s). reqwest with `rustls-no-provider` and no proxy; the feed request has a 30 s timeout, the download a 30 s connect and stall timeout rather than 30 s in all (an archive is tens of MB). Stricter than the Tauri app: a signature whose trusted comment names no version, or another one, is refused. The archive is unpacked next to the bundle (`unpack_in`, one top-level `.app`), swapped in with `pm_platform::fs::swap` (`renamex_np(RENAME_SWAP)`, one scoped `unsafe`), with two renames as the fallback and `osascript … with administrator privileges` where the folder needs an administrator (untested here). The restart is gpui's `restart`: the quit callbacks run (system proxy restored, engine shut down, single-instance lock released), and a shell waits for the pid to exit before `open`ing the bundle. Debug builds can be compiled against a local feed and key (`PROXYMATE_UPDATER_ENDPOINT`, `PROXYMATE_UPDATER_PUBKEY`); release builds ignore them. `PROXYMATE_UPDATE_TEST` (debug only) is `1` to install at launch without asking, as in the Tauri app, or `check` to run the interactive check at launch, which is how the prompts in `docs/native/g15/` were captured.
- **Verified** (recipe in RELEASING.md): a Tauri 0.6.0 debug install refused a tampered native 0.6.1 archive, then installed the real one and reopened as the native app; native 0.6.1 refused a tampered 0.6.2 and then updated itself to 0.6.2 through gpui's restart.
- **CI.** `.github/workflows/native-bundle.yml` runs the universal `cargo xtask bundle-macos` with a throwaway key on pull requests that touch the bundling (the G15 session's Homebrew Rust had no x86_64 target, so the universal build and `lipo` are exercised only there). `release.yml` and `macos.sh` are unchanged until G16.
- **Ledger.** Settings › Updates' Check Now and launch switch (SE-UP-02, SE-UP-03) move to G12, which builds the page; they call `updater::check_now` and `Engine::set_update_settings`.

### G3: as built
- **Ports.** `pm-view` gains `errors` (`explain_failure`, keyed on `FlowDetail.error_kind`, with `errors.test.ts` and a case per kind), `http` (display-cased header names, `URLSearchParams`-style query pairs, text or binary, the Raw tab's rebuilt message), `tls` (timing phases, certificate expiry at capture time, the route, the TLS tab's rows), `inspector` (the KvTable menus' items, Filter by terms, the URL bar's status, the Raw tab's body rules, which stream panel a flow gets, "Copy <column>") and `sample` (a flow, its row and detail for tests and offscreen renders).
- **Server state.** `bridge/resource.rs` is the keyed cache the plan describes: `Resource::get` answers from the cache and fetches what is missing or stale on the background executor, a stale value stays until its refetch lands, a failure waits for `retry`, and the least recently read entries go past 64. `bridge/keys.rs` holds every key (`FlowKey`, `BodyKey`) and the app's caches (`inspected`, `operation`, `body`); the flow table's deltas invalidate the inspected flows they name (`keys::flows_changed`), as `refreshInspected` did. `bridge/mutations.rs` holds the writes with what they make stale: pin, delete, never record, enable a rule, and the SSL lists (through `Workspace`, which keeps them).
- **Inspector** (`features/inspector/`). The URL bar (selectable URL, badges, pills, version, Rewrite… and Bypass SSL, its menu), the notes bar, the OpenAPI line, rule badges and notes, the pinned banner, then Request | Response (a drag handle, each at least 240 px) with their tabs; the chosen tabs stay across flows. Header, Query and the TLS tab's tables are `pm_widgets::KvTable` (selectable mono text, one menu keyed by row); the Raw tab is a virtualised list of wrapped, selectable chunks sharing one selection document (`raw.rs`), so a 1 MB body costs only the rows on screen. The failure banner's fixes call the mutations or open Settings. Menus are plain builders (`menus.rs`), and `Inspector::menu_for` names them for tests and the dev remote.
- **Focus.** ↩ in the table (`FlowTableEvent::Inspect`) and "Focus the inspector" move the keyboard into the inspector; Escape (`FocusTable` in the `Inspector` key context) and "Focus the flow table" move it back.
- **Flow row menu** (`features/flow_menu.rs`). A right-click (with the column under the pointer, `FlowGrid::column_at`) or the Tools column's "…" raises `FlowGridEvent::RowMenu`; `FlowTable::row_menu_for` builds the menu. Later phases add items at a `Slot` (`Copy`, `Filter`, `Send`, `Annotate`, `Rules`) with `flow_menu::extend`, and G11 the bulk menu with `flow_menu::set_bulk`; until then a right-click inside a multi-selection keeps it and opens nothing. `Menu` gained submenus (reached as `"Copy › Host"` by `Menu::run`), `append` and the "Copy" item for selected text.
- **Extension points for wave 5.** G4 replaces `panes.rs` `body_tab` (both Body tabs) and moves Raw onto its CodeView; G6 replaced `stream_panel` under WebSocket and SSE flows (see "G6: as built"); G7, G9, G11 and G13 replace the stub handlers in `features::chrome` (`OpenRule`, `RewriteFlow`, `OpenComment`, `OpenCertWizard`) that the inspector's buttons dispatch, and G12 the existing `OpenSettings` one the fixes use. Script failure badges (IN-15) are G10's.
- **Dev remote.** `requestTab`, `responseTab`, `focus`, `curl`, `inspector`, and `contextMenu` names for the inspector's menus and `row:<id>[:<column>]`; table verbs now combine with the inspector's in one command. `PROXYMATE_DEV_RESPONSE_TAB` opens the response pane on a tab.
- **Deviations.** The Raw tab has no syntax highlighting, Select all or Find until G4's CodeView (its text is selectable and its menu copies the selection, the lines and the whole message). The "Filter by" submenu shows each value in its label ("Host: api.example.com"), since a native menu has no right-aligned detail text. A right-click inside a multi-selection shows no menu until G11 registers the bulk menu.
- **Verification.** `tests/inspector.rs` drives the window from injected snapshots: the loading states, every menu copying the right text, Filter flows with this header, ↩/Escape, the row menu, and the failure banner's fix. `tests/render.rs` renders a decrypted flow (notes, OpenAPI line, rule badges, TLS tab) and a failed one (banner, Timing) in both themes and checks their pixels. Live, against `upstream --tls`: an HTTPS h2 flow inspected tab by tab; with the test CA left out, the untrusted-certificate banner's "Allow insecure upstream" made the retried request succeed and "Bypass SSL" tunnelled the next CONNECT; the row menu's copies, Pin, Filter by and Never record ran through the dev remote (`docs/native/g3/`).

### G4: as built
- **Ports.** `pm-view::body` holds the Body tab's logic with the vitest tables as Rust tests: `registry` (`BY_KIND`, `pick_viewer`), `content` (the Content-Type fallback and part sniffing), `json_doc` (lossless, ordered JSON: duplicates kept, numbers as written; the reading half of `lib/json/doc.ts`, which G8 extends), `json_format` (the re-indent that never parses values), `json_path`, `json_tree` (rows, expansion, matches), `markup`, `multipart`, `graphql`, `search` (the body terms and ⌘F as one case-insensitive pattern, capped at 10,000 matches), `highlight` (a stateless line lexer per language, and `layer` to lay match marks over syntax runs) and `beautify` (dprint's TypeScript plugin and malva, in place of prettier).
- **Widgets.** `pm-widgets` gains `CodeView` (rows cut on the background executor, the lines or every `NOWRAP_CHUNK` bytes, or at the width in characters when wrapping; a `uniform_list` with a gutter, selectable rows sharing one selection document, ⌘A that marks everything for copying, a find bar on ⌘F with ↩/⇧↩/⌘G, matches found off the foreground), `CodeEditor` (gpui-kit's editor, read-only or editable: Escape stays inside an editable one, a text over 128 KB is set two frames later behind a placeholder, body terms marked with decorations and stepped), `HexView` and `JsonTree` (virtualised, the filter, marked terms that reveal collapsed matches, roles and levels for assistive tools). `pm_theme::kit::highlight_theme` maps the `--syntax-*` and `--code-*` tokens onto every tree-sitter capture the editor's JSON, JavaScript, HTML and CSS grammars produce.
- **Body tab** (`features/body/`). `BodyPane` per side reads the decoded body through the `decoded` cache (`bridge/keys.rs`; a body that fails to decode comes back raw with the error), prepares the viewer's input on the background executor (`view::prepare`), then builds the widgets. Up to 2 MB, text goes to the editor (tree-sitter highlighting); above it to the CodeView, unhighlighted until "Highlight anyway", which turns on the CodeView's own lexer rather than the editor (2.8 s of `set_value` at 20 MB). The viewer choice is per kind for the session (`body::Choices`, as the Tauri UI's `viewerByKind`); `ChooseViewer`, `CopyBody`, `SaveBody`, `SelectAllInBody` and `FindInBody` are the actions its controls and menus dispatch. Media and decoded viewers (G5) show a placeholder; their kinds still offer Hex.
- **Raw tab.** `inspector/raw.rs` is a wrapped CodeView: the head highlighted as HTTP, the body by its kind, with the body terms, ⌘F and the code menu plus the start line and headers (`body::menus::raw`).
- **⌘F.** The "search" command's global binding steps aside for `CodeView`, `CodeViewFind` and the editor's input (`commands.rs` `CODE_VIEWS_KEEP`), so ⌘F searches the focused body.
- **Dev.** `PROXYMATE_DEV_ZOO=1` (with `dev-harness`) sends the zoo through the app's own proxy from a pm-testkit upstream; the remote adds `viewer`, `loadAll`, `highlightAnyway`, `body` and `contextMenu: "body:<part>"`.
- **Deviations.** gpui-kit has no XML grammar (XML uses the HTML one) and no GraphQL highlight query (GraphQL goes to the CodeView and its lexer). The CodeView highlights one line at a time, so a string or comment spanning lines is coloured on its first line only. The editor's own context menu is replaced by ours, so its Cut/Paste items are not offered (all viewers are read-only until G8). Multipart parts whose viewer is media say G5 shows them. The GraphQL panes split 58/42 without a drag handle. gpui-kit's editor has no bracket matching. The choice of viewer is not persisted (as in the Tauri UI).
- **Verification.** `tests/render.rs` renders the Body tab over 16 zoo bodies in both themes (JSON, JSON Tree, gzip, headerless, Base64 field, the 10 MB JSON in the CodeView, XML, HTML, JS and CSS beautified, text, the GraphQL response, form, multipart and GraphQL requests, hex) and checks their syntax colours. `tests/body.rs` drives the tab (viewer choice per kind, the body menu's copies, body terms in the editor and the tree, the Raw tab's ⌘F, Load all, Escape in an editable editor). `examples/viewer_bench.rs` (release, Apple Silicon): a 20 MB body re-indents in 39 ms into 2.37 M lines, its rows are ready 30–80 ms after the first frame, and scrolling a page a frame or jumping anywhere takes p99 0.9 ms of CPU a frame (1.3 ms highlighted), ⌘F finds its matches in about 60 ms. Live: the zoo through the app, screenshots in `docs/native/g4/`.

### G5: as built
- **Ports.** `pm_view::body` gains `media` (`exif.ts`'s EXIF orientation and animation sniffing, `formatLabel`, the zoom steps and fit, media times, an AVIF's size from its `ispe` box), `decoded` (`lib/proto/decoded.ts`: badges by pointer, one-line previews, the summary, which message a live stream shows, "Decode as…" mappings) and `html_preview` (`htmlPreview.ts` on html5ever 0.27, the parser gpui-kit's renderer already uses), each with its vitest table as Rust tests. `copy_formats` gains `from_base64`.
- **Native views** (`pm_platform::window`). `native_child(window, NativeContent::Pdf(bytes) | Player(path))` adds a PDFKit `PDFView` or AVKit `AVPlayerView` to the window's content view inside a layer-backed clipping container (`macos/native_view.rs`, one scoped `#[allow(unsafe_code)]`); the `NativeChild` trait places it (`frame`, `clip`, window points from the top left), hides it and snapshots it. `media_info` (AVFoundation's duration and video size, on a worker) and `pdf_pages` feed the info lines. Elsewhere it is `Unsupported`.
- **Overlay guard** (`features/body/native.rs`). The host element places its view over its bounds, clipped to the content mask, every paint. `native::frame_end()`, the main window's last child, hides each view no element painted that frame (another tab, another flow). While a gpui-kit dialog, sheet or notification (our toasts) is open, the view is hidden and a snapshot is painted instead: for a PDF, PDFKit renders the current page and it is placed where the view shows it, because caching a `PDFView`'s drawing renders its document from the wrong end.
- **Viewers.** Image (`image.rs`: PNG, JPEG, GIF, WebP, BMP and ICO through the `image` crate gpui already builds, EXIF orientation applied, every animation frame kept; SVG through resvg with only `data:` images resolved and re-rasterised up to 8192 px a side as it zooms; the checkerboard is painted only where it's on screen), Font (`font.rs`: WOFF and WOFF2 unpacked with `wuff`, registered with gpui once per font, five sample sizes, a glyph table from the `cmap` via skrifa), PDF, video and audio (`native.rs`), the HTML Preview (`html.rs`: gpui-kit's `TextView::html` over the cleaned body, `data:` images only, links inert; "Open in browser" writes the safe copy to a temp folder removed at quit) and gRPC/Decoded (`decoded.rs`: the `proto` cache over `Engine::decode_body_in`, invalidated by the flow's deltas and every 500 ms while live, "Decode as…" through `mutations::set_proto_mappings`; the settings caches gain `proto_types`). Multipart parts whose viewer is media render through these viewers (PDF, video and audio as 320 px native views). "Open externally" (`OpenExternally`) saves the decoded body to that temp folder and opens it with the system's app.
- **Deviations.** AVIF isn't decoded: the `image` crate decodes AVIF only through dav1d, a native library, so AVIF shows its size and "Open externally" (as the plan allowed). The HTML Preview is gpui-kit's HTML subset (no CSS layout, forms as text) rather than a browser's rendering; "Open in browser" is there for the real thing. Images above 200% are smoothed, not pixelated (gpui's image sampler is linear). The snapshot under an overlay of a video is AppKit's cached drawing, which can be blank for the video layer. A media body over 20 MB loads its first 20 MB like any body (Load all). Linux has no native PDF, video or audio views: they offer "Open externally". Popovers drawn by gpui (not `NativeMenu`s) don't trigger the overlay guard; the app's own menus are native.
- **Dev remote.** `imageZoom`, `fontSample`, `decodeAs`, `decodedPick` and `toast` (to see a native view give way); `body` describes each new viewer.
- **Verification.** `tests/render.rs` renders every media and binary zoo fixture in both themes (PNG, JPEG with EXIF, animated GIF, WebP, AVIF, ICO, BMP, the mislabelled PNG, SVG, MP4, MP3, PDF, WOFF2, the HTML Preview, gRPC-web request and response, protobuf, MessagePack, CBOR) and checks each viewer's state as well as its pixels. `tests/body.rs` decodes, zooms and copies an image (dimensions and PNG), falls back for AVIF and a PDF with no native view, checks the preview's safe copy, and follows a live gRPC stream until a pick. Live (`docs/native/g5/`): the zoo through the app (PDFKit, AVKit video and audio with their durations, the PDF giving way to a toast and hiding on another tab, SVG at 400%, the font, the preview); grpcurl through the app against `upstream --grpc` (GetOrder OK, a NOT_FOUND with details, a server stream of 8 messages watched live as it grew, `shop.proto` imported and "Decode as" set and cleared).

### G6: as built
- **Port.** `pm_view::stream` ports `lib/stream.ts` and the pure parts of `WebSocketPanel.tsx` and `SsePanel.tsx` (close codes, status and count lines, previews, flags, the composer's and Resend's messages, the detail lines, both rows' menus as data, an event's fields), with `stream.test.ts`'s table as Rust tests. `pm_view::sample` gains a WebSocket and an SSE flow with messages and events.
- **Server state.** `bridge/keys.rs` adds the list heads (`ws_head`, `sse_head`: the counts, open state and close, fetched with `count = 0`), their pages (`ws_rows`, `sse_rows`: 128 rows from `page * 128`, keyed by the filter and, for WebSockets, the head's `dropped`, since the per-connection limit shifts positions) and payloads (`ws_payload`, forwarded or `original`). The flow table's deltas (`keys::streams_changed`, called from `flows_changed`) make a changed flow's heads and partial pages stale; full pages stay, so a live list refetches only its tail, and nothing polls. `mutations::ws_send` (the composer: its error comes back inline), `ws_resend` (the payload fetched whole, then sent) and `ws_close` make the flow's lists stale at once.
- **Panels** (`features/inspector/streams/`). `StreamPanel` is one entity per inspected WebSocket or SSE flow, under the messages (40/60): a toolbar (title, live dot, status, count; the direction chips, the search box and Close for WebSockets), then the list (`uniform_list` of 22 px rows, following the end until scrolled up; ↑/↓/Home/End move the selection) beside the detail, with a drag handle (list ≥ 240 px, detail ≥ 200 px). The composer is a gpui-kit `Textarea` whose secondary Enter (⌘↩) sends. Row menus are `Menu`s built from `pm_view::stream`'s items: copies of a payload are `CopyWsPayload` actions that fetch it whole, Resend is `ResendWsMessage`. Rows, chips and the split have roles and labels (list box options with their direction, type, size and flags).
- **Deviations.** Payloads and event data show as Text or Hex (`streams/payload.rs`: binary opens on Hex unless it holds JSON; the bar's MIME is a small sniff), not G4's viewers; wiring those in is a follow-up once G4 lands. The live dot doesn't pulse. gpui draws no frames for a window that is hidden or fully covered, and the caches fetch on draw, so a panel catches up when its window is seen again (the dev remote's `screenshot` activates the window first).
- **Dev remote.** `streamSelect`, `streamDirection`, `streamSearch`, `streamViewer`, `wsOriginal`, `wsCompose`, `wsComposeSend`, `stream`, the Tauri remote's `wsSend` and `wsClose`, `tableShare` (room for the panel in screenshots), and `contextMenu` names `stream:<row>` and `payload`.
- **Verification.** `tests/streams.rs` drives both panels from injected caches (rows, flags, filters, search and its clear, selection and ↑, Forwarded/Original, payload and row menus' copies, Resend only while sendable, the composer's hex error); `tests/render.rs` renders an open WebSocket (badges, the selected edited message, the composer) and an event stream in both themes and checks their pixels. Live, through the app: `ws-client` against `upstream`'s echo, a composed text message to the server and hex to the client, Resend from the row menu (the injected copy and its echo), copies as hex; `/sse?count=40&interval_ms=500` growing 15 → 20 → 25 → 30 events without a reselect (`docs/native/g6/`).

### G7: as built
- **Port.** `pm_view::rules` is `lib/rules.ts` with `rules.test.ts`: the 23 action types with their defaults and labels, the WebSocket ops, summaries, origin labels, the throttle presets (`throttle_patch` is the toolbar's `RulePatch`), status ranges, and the list's ordering (`order_after_drop`, `order_to_edge`, the group moves, `duplicate`). `pm_view::rules::edit` addresses every field of a rule by key (`name`, `m.host`, `m.host.kind`, `a.0.raw`, `a.2.op`, …): `text`/`set_text` for inputs (refusing a port, status, status ranges or JSON that doesn't parse), `chosen`/`choose` for pickers and toggles, and the structural edits. The form binds each input to a key, and the dev remote drives the same keys.
- **Rules window** (`features/rules/window.rs`): a second native window (1180×760, at least 820×520, a standard title bar), one at a time; `OpenRule`, `OpenRules`, `NewRule` and the presets bring it forward. The list is the ungrouped rules, then each group (collapse, on/off, a count, double-click to rename) with drag and drop (`RuleDrag` onto rules, headers and Ungrouped; `GroupDrag` onto headers); its row and group menus are `menus.rs` builders. The rule book is a push (`bridge::rule_book`), so writes invalidate nothing: they land with the next publisher tick. A rule asked for before the book has it (just saved or duplicated), or a group to rename that was just created, waits for the book.
- **Rule form** (`form.rs`): an edited copy of the rule; on/off, order and the group follow the list unless the group picker was used (as `RuleForm` did). Small choices are segmented buttons, longer ones (Answer from, Block with, Messages, Do, scripts, recordings, Several/None match, the group, Add action) are native menus whose entries dispatch `FormChoice` or `AddAction`. Live validation runs `Engine::validate_rule` 200 ms after the last change; Save is off while it fails or a field doesn't parse. The dry run is `Engine::test_rule_in` (async, for scripts) on the bridge's runtime, against the table's focused flow.
- **Toolbar.** `shell::toolbar::add_tool(order, make)` replaces G2's empty slot: each tool is a view a phase registers at its `toolbar::order` (Toolbar.tsx's order, a separator before the trust warning). G7 registers the Rules button and the noise toggles, network conditions and breakpoints badge (`tools.rs`, over `bridge::rule_book` and `bridge::breakpoints`).
- **Windows.** App-level action handlers that update the Rules window defer (`RulesWindow::update_global`, `update_form`): the window that dispatched may be that one. Closing the main window quits even with the Rules window open (the Tauri editor was a dialog). The dev remote acts on the main window by `shell::parts`, not `cx.windows().first()`.
- **Deviations.** The throttle menu is a native menu (each preset's speeds follow its name, after "—"), and so are the pickers above (the Tauri UI's selects and popovers). Set body and Map Local's inline body are gpui-kit text areas until G4's code editor. The script picker's Edit…/Scripts… button waits for G10's Scripts window, Edit visually… (RU-11, RU-20) is G9's, and the breakpoints badge toasts until G8's editor. Map Local's Choose… is gpui's open panel. `Engine::change_rules` is private; the mutations call the public rule methods (`create_rule`, `update_rule`, `patch_rule`, `reorder_rules`, the group methods), each one change.
- **Verification.** `tests/rules.rs` drives the window against an in-memory engine (menus, drag and drop, groups, the form's validation, pickers and save, the toolbar's actions); `tests/render.rs` renders the window in both themes; `menus.rs` and `pm_view::rules` have unit tests. Live, against `upstream`: Map Local from the flow menu's preset answered `{"mocked":true}`; a JSON set on `/gzip` added a 20-digit number exactly; Block answered 451, then reset the connection; the Breakpoint preset held a request (badge 1) and the 20 s timeout let it go; drag, groups, Open rule and Disable rule from a badge (`docs/native/g7/`).

### G8: as built
- **Ports.** `pm_view::json::doc` is `lib/json/doc.ts` with `doc.test.ts`: a lossless, ordered document (repeated keys, numbers as written) whose members and items carry ids from a process-wide counter, with nodes behind `Arc`s so an edit shares what it didn't touch; it reads through G4's `body::json_doc` parser. `pm_view::json::editor` is `JsonEditor.tsx`'s logic without gpui (the rows, expansion, selection, inline edit and its validation, the edits, `useUndoable`'s 200-step history, the keys, the row menu as `MenuSpec`). `pm_view::kv` is `KvEditor.tsx` (with `READ_ONLY_HEADERS`), `pm_view::compose` is `lib/compose.ts` (plus `is_sendable`), and `pm_view::breakpoints` holds the Breakpoint Editor's logic (countdowns, which flow is shown, the queue menu as data, the HTTP form's `MessageEdits`, Respond…'s answer, and a held message's Text/Tree/Hex draft), each with its tests.
- **Widgets.** `pm_widgets::json_editor::JsonEditor` draws the model: a `uniform_list` of 20 px rows (tree items with level, expansion, selection and a label that names a row's change), one gpui-kit input reused for the row being edited, the toolbar, and keys read in `on_key_down` so the global bindings stay untouched. The input lets Escape through and the editor's wrapper takes it, so Escape cancels an edit and goes no further. Its menu entries are actions (`ChangeType`, `AddAfter`, `ResetRow`, …) the focused editor handles on its selected row. `pm_widgets::kv_editor::KvEditor` keeps an input pair per row id and emits `KvChanged`; removed rows have Put back (a button and their menu's `PutBack`).
- **Breakpoint Editor** (`features/breakpoints/`). A native window (1080×720, one at a time) over the `bridge::breakpoints` push: the queue (pills, flow #, URL, rule, a countdown ticked each second) beside the shown flow's form, kept while that flow waits. `watch_queue` opens the window when something pauses and closes it when the queue empties, as the Tauri dialog did; it runs only with an engine (tests call it themselves). The HTTP form (`form.rs`) edits the head, headers (KvEditor, tinted against the paused ones) and body (`editing::BodyEditor`: G4's code editor, highlighted for the live Content-Type, or the JsonEditor tree for JSON, written back pretty when the original was); Execute sends only what changed. The body comes from the `breakpoint_body` cache (`bridge/keys.rs` `editing_caches`), the resolution from `mutations::resolve_breakpoint`, whose error shows inline. A held WebSocket message (`message.rs`) opens as a tree when it's JSON, as hex when it's binary, and switches modes through `MessageDraft`.
- **Compose and Replay** (`features/compose.rs`, `features/replay.rs`). Compose is a native window (920×640): method (with a methods menu), URL, KvEditor headers, the body with the content-type picker (a native menu; the header changes in place) and the binary note, Apply rules, Send (⌘↩ in its key context: the editor's own ⌘↩ propagates). It replaces G2's `Compose` stub and serves File › New Request… ⌘N. Sends and replays run `Engine::send`/`replay` on the bridge's tokio runtime (`mutations::send_request`, `replay`, `replay_in_order`); the new flow is selected in the live tab (`replay::show_live_flow`). The flow menu's `Send` slot has Replay and Edit & Replay… (off for tunnels and WebSockets), and the palette has `replay` (⌘R), `edit-replay`, `replay-selection` and `compose`.
- **Dev.** `PROXYMATE_DEV_OPEN=breakpoints` or `compose`; the remote's editing verbs are in `dev/editing.rs` (listed in `dev/mod.rs`).
- **Deviations.** The Breakpoint Editor and Compose are windows, not dialogs (like G7's Rules window). The KvEditor also edits the Breakpoint Editor's and Compose's headers (the Tauri UI used plain inputs there), so changed, added and removed headers are tinted and can be put back. Compose's headers are tinted against the request it started from. The JsonEditor's selected row keeps the accent rather than its change tint (as in the Tauri UI). Bulk "Replay in Order" (FM-29) moves to G11 with the bulk menu; G8 ships its action and palette command. The method input doesn't upper-case as you type (the Tauri input did); the method is upper-cased when sent.
- **Verification.** `pm_view` tests (the `doc.test.ts` table and the editor, kv, compose and breakpoint tables), `pm_widgets` gpui tests (the JsonEditor's keys, inline edits, Escape staying inside, menu actions; the KvEditor's remove, put back and lock), `tests/editing.rs` (the forms' edits from an injected queue, the engine's error inline, the queue menu, a held message's modes, the window opening and closing with the queue, Compose sending with ⌘↩ through an in-memory engine to a pm-testkit upstream, the flow menu's items) and `tests/render.rs` `editing_renders` in both themes. Live, against `upstream`: a breakpoint rule paused a POST, whose URL and JSON body (as a tree) were edited and executed; its response was paused, given status 201 and an edited body, and the client received exactly that; a second request got headers changed, added and removed, then Respond… answered it with 418; a held `ws-client` message was edited as a tree, sent from Hex, forwarded `Edited`, and the client received the edited echo; Compose sent, Replay, ⌘R and Replay in Order each recorded and selected a new flow (`docs/native/g8/`).

### G9: as built
- **Ports.** `pm_view::rewrite` is `lib/rewrite/*.ts` with their vitest tables as Rust tests: `diff` (JSON, headers, query, form and status diffs, pins, `uncovered`, `parse_pairs`/`format_pairs` decoding and encoding like the engine), `session` (`Source`, `Edits`, `build_actions`, `rebuild`, and `Loaded` from `Rewrite/load.ts`: a new rewrite from the preset's draft, or a saved rule rebuilt from the dry run of its visual actions), `matcher` (the chips, `MatchChoice`) and `view` (tabs, counts, footer, the preview's status line, header diff and body diff). It builds on G8's `json::doc` (edits by id, `align`) and G11's `lines`. `PointerEdit` (`Rewrite/pointer.ts`) serves the dev remote. Bodies are only ever patched by the engine's byte splicer: a whole-body set happens only for "Replace whole body", a new root type, or a text replace, as in the Tauri UI.
- **Window** (`features/rewrite/`). The Rewrite dialog is a native window (1320×820, at least 900×560, one at a time) like G8's Compose: `RewriteWindow` loads the flow off the foreground thread (`rewrite::load`: summary, detail, the preset's draft, decoded bodies, and for a saved rule its dry run on the bridge's runtime), then shows a `RewriteEditor`: the URL and the rule's name, the "Applies to" chips (Advanced… embeds G7's MatcherBuilder as `RuleForm::matcher_only`, observed for its matcher), the Request and Response sides with their tabs (G8's KvEditor with the rewrite locks for headers, query and form fields; G8's JsonEditor for JSON and GraphQL variables, now with the "replaced as a whole" badge; G4's code editor or find/replace pairs for text), a draggable split, the Preview (`Engine::test_rule_in` 300 ms after the last change, skipped when the matcher and actions didn't change; its body line diffs worked out on the background executor) or the Actions panel, and the footer. Save goes through `mutations::save_rule`, toasts, shows the rule in an open Rules window and closes.
- **Entry points.** `RewriteFlow` (G3's URL bar button, the flow menu's Rewrite… at the `Rules` slot, the palette's `rewrite`) replaces `chrome`'s stub; `EditVisually` (G7's rule menu and the form header, for rules with visual rewrites or from the Rewrite preset) reopens the rule as the form holds it on the focused matching flow, else the newest.
- **Escape.** The window's key context binds Escape to Cancel; the JsonEditor's inline edit and the editable code editor keep theirs (`keepEscapeInEditor`).
- **Dev.** `dev/rewrite.rs`: `rewrite`, `rewriteEdit` (as `remote.ts`, plus `find`, `chip`, `anyMethod`, `textMode`, `name`), `rewriteScreenshot`; each waits for the preview and answers with the actions, kept ones, the preview's verdict and the saved rule.
- **Deviations.** The dialog is a window, not a sheet over the main window (as G8's Breakpoint Editor and Compose). Action summaries in the Actions panel name a kept Script action by id, not by name. Header names rebuilt from a saved rule come back as the dry run spells them (lower-case over HTTP/2), as in the Tauri UI.
- **Verification.** `pm_view` tests (the `diff.test.ts`, `session.test.ts` and `matcher.test.ts` tables plus the view helpers); `tests/rewrite.rs` (edits on both sides become patches, the whole-body toggle, the array badge, chips and Advanced…, find and replace, Escape staying in the tree's edit and then closing the window, the flow and rules menus, and end to end against an in-memory engine and a pm-testkit upstream: a captured JSON flow edited at two paths, saved, sent again, byte-identical but those paths); `tests/render.rs` `rewrite_renders` in both themes. Live, against `upstream`'s `/echo`: a body with `1.50`, a 20-digit id, `1E3` and odd spacing was edited at `/a/c` and `/user/role` with a header added, saved, replayed (⌘R's Replay, the rule badge on the new flow) and sent again with curl: only the two values changed (`docs/native/g9/`); Edit visually… rebuilt the same three actions.

### G13: as built
- **Port.** `pm_view::devices` is `lib/devices.ts` with `devices.test.ts` (progress, active devices, the Wi-Fi fields, the Android snippets, the emulator's adb commands), plus the sheet's checks, the prompt's countdown and "N devices waiting". `pm_view::integration` holds the wizard's checks and the handshake detail (`/ \(.*\)$/` stripped), the Certificate popover's fingerprint and curl line, the trust warning's rule, the system proxy texts, the MCP indicator's tone, tip and label, and the Intercept targets (`lib/capture.ts`) with the launch toast; each with its table as Rust tests.
- **Server state.** `bridge::devices` and `bridge::mcp` are single-slot pushes (`subscribe_devices`, `subscribe_mcp`), fed only with an engine. `bridge/keys.rs` adds `integration_caches`: trust, the CA, the system proxy, device access, the Simulator, Android, the Intercept apps and running launches. The engine's async reads (trust, `simctl`, `adb`) block on the bridge's runtime inside the fetcher. `Resource::is_fetching` drives the Refresh and Check again spinners.
- **Mutations.** `bridge/mutations.rs` adds every G13 write with its cache effect: Install & Trust, Remove, Regenerate (CA and trust read again either way), the system proxy, LAN access and interface, decide and forget a device, the Simulator install, the emulator's proxy and Push certificate, and Intercept (it toasts "Started <name>" or "Can't start the app"). Inline errors come back as `mutations::Failure { cancelled, message }`, where `cancelled` comes from `Error::kind()`, not the message, and gives the wizard's "Cancelled. Nothing was changed." **`mutations::Journal`**: with this global set, each of these writes is recorded in the journal and doesn't run, so a test can't touch the keychain, the system proxy, `simctl`, `adb`, LAN listening or a launch even with an engine. `tests/integration.rs` and `tests/render_integration.rs` set it.
- **Surfaces** (`features/integration/`). The wizard is a dialog on the main window, one at a time (`cert::open_wizard`; `OpenCertWizard` from the trust warning, the Certificate popover, the inspector's fixes and the palette). The toolbar's Intercept, system proxy and Certificate buttons are gpui-kit `Popover`s whose open state is the tool entity's (`integration::open_tool`). Device setup is a right-hand gpui-kit sheet, 480 px wide (`devices::open`), opened by the listening pill, its menu and the palette. The Simulator and emulator tabs invalidate their cache every 4 s while shown. The QR code is the engine's SVG drawn by gpui's `img` on `--paper`. The interface picker is a native menu (as G7's pickers are). The LAN prompt (`prompt.rs`) follows the devices push: it opens for the first pending device not dismissed, moves on or closes when a decision lands, and a dismissal by Escape, the close button or the overlay leaves the device waiting. The countdown redraws every 250 ms. Menus are builders by name (`integration::menu_for`: `ca`, `services`, `allow-title`, `device:<ip>`, `simulator:<udid>`, `emulator:<serial>`, `interface`). Custom rows, checklists, steps and the QR code set roles and labels; switches are gpui-kit `Switch`es inside a findable box (`ui::switch`).
- **Toolbar.** `add_tool` at Intercept, the trust warning, the system proxy, the Certificate button and the MCP indicator. "N devices waiting" sits just left of Intercept: the Tauri toolbar centres it beside the listening pill, a slot this toolbar doesn't have.
- **Dev.** `PROXYMATE_DEV_OPEN=cert-wizard` or `device-setup:<tab>`. The remote (`dev/integration.rs`) adds `open` (also the three popovers), `close`, `deviceTab`, `intercept` (a real launch), `neverRecord`, `injectDevices` (a waiting LAN device for screenshots), `integration` (the state) and `contextMenu: "integration:<name>"`; the shared `click` reaches the sheet's and dialogs' controls.
- **Deviations.** The pending checks' spinner icon doesn't spin. Copy fields toast "Copied …" rather than showing a tick in place (the Copy terminal env buttons do say "Copied"). The interface picker is a native menu, not a select. "N devices waiting" sits left of Intercept (above).
- **Verification.** `tests/integration.rs` (7 gpui tests over injected caches, with a Journal) drives the trust warning and the wizard (Install & Trust waits for macOS, Remove, Done), the CA menu's copies and Regenerate's confirmation, the system proxy toggle and its services copy, the sheet (Install to all booted, the simulator row's menu, LAN access, the interface menu, the emulator's Push certificate and proxy), the LAN prompt (nickname and Allow, Escape keeps it waiting, the next device, "2 devices waiting" asks again, Deny, decisions closing it), Intercept (launch, the palette hiding apps that aren't installed) and the MCP count. `tests/render_integration.rs` (CI's `native` job) renders 11 surfaces in both themes and checks their status colours. Live, with the user's OK for each real step, on a dev copy with its own data dir and CA (`docs/native/g13/`): Install & Trust through the macOS prompt turned both checks green and cleared the warning; with the system proxy on, Safari's https://example.com/ was decrypted (200, h2, client Safari); after `kill -9` of the app the guardian put the previous proxy setting (off) back in **0.156 s**; "Install to all booted" ran `simctl keychain add-root-cert` on a booted iPhone 17 Pro (iOS 26.2), and the poll then showed "Certificate installed"; LAN access showed the engine's QR code and went back to loopback; an intercepted Terminal was tracked by its shell's pid and left the Running list when it exited. The dev CA was then removed from the keychain.

### G12: as built
- **Port.** `pm_view::settings` holds the pages' logic with `mcp.test.ts` as Rust tests: the page list (`commands::SETTINGS_PAGES`, now eleven: Protobuf and Updates join the palette, closing the Tauri palette's gap), number parsing within each field's range, the list editors' add and remove, the status lines (listening, MCP serving, auto-save, a reverse proxy's listener), the clients' buttons, the storage rows, the MCP snippets (`claude mcp add`, the JSON config laid out as `JSON.stringify(…, 2)`, the masked token) and Settings › Network's draft edited by key (`network::text`, `set_text`, `chosen`, `choose`, `add`, `remove`: `up.N.host`, `rev.N.tls`, `cert.N.format`, `dns.N.ip`, …), as `rules::edit` does for the rule form.
- **Window** (`features/settings/`). A second native window (880×680, at least 720×480), one at a time, as G7's Rules window: `OpenSettings { page }` (the failure banner's fixes, the footer, the listening pill, ⌘,, the toolbar's gear, Proxymate › Settings…) opens it or brings it forward at a page; Escape or ⌘W closes it. Every input is bound to a key (`SettingsWindow::type_text`), switches and pickers to `SettingsChoice`, buttons to `SettingsPress` (`proxy.apply`, `net.save`, `list.ssl.bypass.add`, `mock.remove:<id>`), so menus, tests and the dev remote drive a page as a user does. A form's numbers are its draft until Save; Network's whole page is one draft with Revert and Save; when the engine's saved value changes, the form's fields fill again from it (the Tauri pages remounted). Pickers are native menus. Menus are `SettingsWindow::menu_for` builders by key (`listening`, `list:<id>:<item>`, `device:<ip>`, `copy:<field>`, `audit:<id>`, `picker:<key>`, …).
- **Server state.** `bridge/keys.rs` adds `settings_caches` (one `Resource` per settings row or list, and the audit log's pages by limit); the rule settings and the mock library stay G7's; the SSL lists stay the workspace's. The caches read the bridge's engine, else the workspace's, so tests drive the window against their own engine. `bridge::devices` and `bridge::mcp` are new pushes (the devices sink is single-slot: G13's prompts share it). `bridge/mutations.rs` adds every settings write with what it sets or makes stale (a new port makes the device access, the terminal env and the system proxy stale and refreshes the proxy status; schemas make decoded bodies stale; specs the operation lines); async engine writes (the port, Network, LAN access) run on the bridge's tokio runtime (`Bridge::try_runtime`, or `bridge::set_runtime` in tests). The MCP page reads the audit log again every 2 s while it shows.
- **Elsewhere.** Mock from session… and Mock from a file… in every tab's menu and the palette (they copy into the mock library, then open the engine's unsaved Serve from rule in the Rules window); Import OpenAPI spec… (then Settings › Mocking) and Auto-save now in the palette. `PROXYMATE_DEV_OPEN=settings[:<page>]`.
- **Deviations.** Settings is a window, not a dialog. SSL Proxying's "Apps never decrypted" placeholder is always `com.example.App` (the Tauri page suggested an app from the sidebar). The LAN access and system proxy switches, and Clients' Allow, Deny and Forget, run G13's writes (`mutations::set_lan_access`, `set_system_proxy`, `decide_device`, `forget_device`; journaled in tests) and read G13's `integration_caches`; they weren't toggled live (they change what the machine exposes or its proxy settings), and Clients was checked with sample devices only (a test can't make a LAN peer). `neverRecord` in the dev remote is G13's verb.
- **Verification.** `tests/settings.rs` drives the window against an in-memory engine: the port rebinds (refusing 80, then the listener moves and the page reopens on the new port), Network's draft (revert, save with a password that comes back only as "saved", a refused save keeps the draft), the SSL and recording lists, storage limits (the engine's own refusal shown inline) and auto-save, Advanced, Updates, the Protobuf and mock libraries, OpenAPI's Generate mocks, MCP's switches and token, and every menu's copies. `tests/render.rs` renders all eleven pages in both themes from sample settings and checks their pixels. Live, through the dev remote (`docs/native/g12/`): the port moved 9090 → 9391 and stayed after a restart; a never-recorded host still answered 200 through the proxy and left no flow (unrecorded 0 → 2); a DNS override answered 502 before Save and 200 after; Mock from a file, Mock from session (a tab's menu), Import OpenAPI, Generate mocks, a proto schema and an auto-save each landed in the engine.

### G11: as built
- **Ports.** `pm_view::workflow` is `lib/compare.ts` with `compare.test.ts` (headers by name, repeats joined, the 20 volatile names) plus the pure parts of `components/Workflow/*` and the bulk menu: the body diff and its notes (neither, binary, the same), the timing rows with signed B − A, the older-left order, Repeat's fields (clamped as `Math.round(Number(text))`), status chips, percentiles and outcome, the Comment and Add header column texts and the header-name check, the six labels, Copy as Code's languages (tested equal to the palette's list and the engine's spelling) and the bulk texts. `pm_view::lines` is `lib/rewrite/lines.ts` (`line_diff`, `pretty_for_diff`, with its `matcher.test.ts` cases): Compare uses it now and G9's Rewrite preview reuses it.
- **Feature** (`features/workflow/`). `register` adds the flow menu's items at `flow_menu`'s slots (Copy as Code ▸ at `Copy`; Filter by <header> on a header column's cell at `Filter`; Repeat… at `Send`; Label ▸, Mark for Compare, Compare with Marked and Comment…/Edit Comment… at `Annotate`) and the bulk menu with `flow_menu::set_bulk`: "N flows selected", Copy URLs, Copy as cURL (up to 500), Replay in Order (G8's `ReplaySelection`), Compare (exactly two), Pin, Unpin, Label ▸, Export HAR…, Save Session…, Delete N Flows. Its actions carry the grid's `FlowSelection`, resolved by the engine (`selected_ids`, `flow_urls`, `label_flows_in`, `pin_flows_in`, `remove_flows_in`), never positions. The palette's `copy-code-*`, `repeat` (⌥⌘R), `compare`, `comment`, `label-*`, `label-none` and `add-header-column` have handlers. The flow grid lets `AddHeaderColumn` through to the app (it is off at eight columns), and a delete of more than one flow toasts "Deleted N flows" from the menu and ⌫ alike.
- **Dialogs** on the main window (gpui-kit dialogs, one each, found through their module's `showing`): Comment (`comment.rs`; replaces G3's `OpenComment` stub; ⌘↩ saves; the engine's refusal shows inline), Add header column (`add_column.rs`; `FlowTable::add_header_column`), Compare (`compare.rs`; both sides read the `inspected` and `decoded` caches, bodies up to 2 MB, and the line diff is worked out on the background executor and drawn as a `uniform_list`; the view scrolls to the first change) and Repeat (`repeat.rs`; `mutations::start_repeat` runs `Engine::repeat` on the bridge's runtime, its sink only enqueues and one foreground task drains `RepeatProgress` into the dialog; closing it stops the run). `bridge/mutations.rs` adds `label_flows`, `comment_flow`, `start_repeat` and `cancel_repeat`.
- **Dev remote** (`dev/workflow.rs`, run after the table's verbs so a selection in the same command applies): the Tauri remote's `label`, `comment`, `compare`, `repeat`, `code` (answered inline) and `deleteSelection` (`selectIds`, `selectAll` and `headerColumns` were G1's), plus `commentText`, `commentSave`, `compareTab`, `compareVolatile`, `markForCompare`, `repeatStart`, `repeatWait`, `repeatStop`, `repeatShowFlows`, `addColumn`, `closeDialog` and `workflow` (the dialogs' state).
- **Deviations.** Compare's header tab counts read "(n)" in the tab label rather than a badge. The bulk menu's heading is a disabled entry (a native menu has no plain label). The row menu's Label ▸ labels its own flow (the Tauri one labelled the selection, which the right-click had just made that flow). Native menus show no shortcut text for Repeat… (as every flow menu item since G3).
- **Verification.** `pm_view` tests (`workflow`, `lines`); `tests/workflow.rs` (12 gpui tests: the bulk menu's entries and Compare, the row menu's items, label checks and Compare with Marked, Filter by <header>, Compare's header, body and timing diffs and "This flow is gone", Comment save/remove/refusal, labels, pins, Copy URLs, Copy as cURL, Copy as Code and a bulk delete through an in-memory engine, Add header column's checks, the palette's commands, and **a 1,000-iteration Repeat at concurrency 16 against a pm-testkit upstream: 1,000 / 1,000, 200 × 1,000, none failed, 1,001 live flows, each marked Repeat**, and Stop); `tests/render_workflow.rs` (CI's `native` job) renders Comment, Add header column, Compare's three kinds of tab and Repeat's summary in both themes and checks their tints. Live, through the dev remote against `upstream` (`docs/native/g11/`): the bulk menu's Copy URLs, Label › Purple and Compare of two `/echo` POSTs (the `x-trace-id` header hidden as volatile; the body diff `"name": "Ada"` → `"Grace"` and the added role); a 1,000-iteration repeat at 16 (1,000 / 1,000, 200 × 1,000; the table went from 5 to 1,005 rows); a comment saved; an `x-trace-id` request column backfilled on an existing flow; Copy as Code › Python.

### G10: as built
- **Templates.** The six template files moved to `crates/pm-core/src/scripts/templates/`; `scripts/templates.rs` lists them with their names, kinds and descriptions (`Engine::script_templates`, `script_template`, and `script_types` for `proxymate.d.ts`, all without an engine). `templates_run` reads them from that list, and a new test checks each exports its kind's entry point and that every file is listed. The Tauri UI imports the same files raw (`lib/scripts.ts`, a relative path out of the UI; Vite's dev server allows it as part of the npm workspace).
- **Port.** `pm_view::scripts` is `lib/scripts.ts` with `scripts.test.ts`: the kinds' labels and help, `GLOBALS` (the editor's completions), the entry points as snippets and the message fields, checked against `proxymate.d.ts` and `api_surface.txt` (the vitest's three cases as Rust tests); `complete` (what CodeMirror's override did: members after `name.`/`name?.`, else globals and the kind's entry points, re-indented to the line), the script views in the dropdown (`script_view_options`, `choose_view`, `script_errors`, bytes and MIME), the console's lines, the Test tab's before/after marks, `rule_for_script`, `rules_using` and the new-script helpers.
- **Completions.** `pm_widgets::completions::Completer` is gpui-kit's `CompletionProvider` over a plain function of the cursor's line. Each item is an LSP text edit over the word typed (gpui-kit's fallback range would replace the `.` that opened the menu). gpui-kit's editor has no snippet placeholders, so the completer remembers the snippets it offered and `CodeEditor::set_completer` places the cursor at `${}` on the edit that inserts one. ⌃Space asks explicitly.
- **Scripts window** (`features/scripts/`). A second native window (1180×800, one at a time, `ScriptsWindow::global`) like G7's: the list by kind (checkbox, name, origin badge; the row menu `menus::script_row`), New script (a native menu of the templates, "Name — description"), Import…, Remove agent scripts, and the empty pane's template cards; the form (`form.rs`): name, kind (buttons until saved), Enabled, origin, "Unsaved", the kind's help, G4's `CodeEditor` editable as JavaScript with the completer, then "Where it runs" (parts and kinds checkboxes, the flow matcher on `rules::edit`'s `m.*` keys over a scratch rule) or "Used by rules" (Create rule for selected flow drafts through `Engine::draft_rule_in` and opens G7's window), Test (`Engine::test_script` on the bridge's runtime; views through `body::script_view::ScriptViewBody`), Console (the `script_console` push and cache; This script only, Clear, flow links, its menu), and the footer (error, Copy type definitions, Export…, Delete, Save). Saving runs on the background executor (it evaluates the script) and shows the engine's error.
- **Server state.** `bridge::scripts` and `bridge::script_console` are pushes (`subscribe_scripts`, `subscribe_script_console`). Each script write in `bridge/mutations.rs` reads the list back in its task and sets the push (tests have no publisher), and makes the rule form's script list stale. `keys::script_caches` holds the console (by newest seq) and the view results (`ViewsKey`: flow, part and the enabled view scripts' version).
- **Elsewhere.** The Body tab runs the view scripts once a body is finished: their views join the dropdown under "Scripts" (`body::viewer_menu`; the first shows unless a built-in viewer was picked, `ChooseBuiltinViewer`/`PickScriptView`), the bar reads "<script> · mime", and failed or cut views get notes with Open script. The inspector's rule badges add script failures (IN-15) with their menu. The flow menu's Script › (at `Slot::Rules`), the toolbar's Scripts button (`order::SCRIPTS`), File › Scripts… ⇧⌘J, ⌘K "Scripts…" and the rule form's Edit…/Scripts… open the window. `PROXYMATE_DEV_OPEN=scripts`; the remote's verbs are `dev/scripts.rs`.
- **Deviations.** The Scripts window is a window, not a dialog. The New script popover is a native menu (each template "Name — description"), with the descriptions also on the empty pane's cards. The Test tab's views are fixed-height cards (224 px) as in the Tauri panel. The console shows the newest 500 entries (`keys::CONSOLE_LIMIT`). Completion matching is prefix first, then substring (CodeMirror's is fuzzy).
- **Verification.** `pm_view::scripts` tests (completions against the `.d.ts` and `api_surface.txt`, the dropdown's choice, bytes, rules, the Test tab's marks), pm-core's `templates_run` and `templates_export_their_kinds_entry_point`, `tests/scripts.rs` (6: a template saved and the row menu's Disable/Duplicate/Delete/copies against an in-memory engine, an invalid script's error, a script a rule runs refused on Delete, the completer's items and snippet cursor, the Body tab's script view and dropdown from snapshots, the failure badge's menu) and `tests/render.rs` `scripts_renders` (a rewrite's dry run and a view script's Where it runs, both themes). Live, through the dev remote against `upstream` (`docs/native/g10/`): the decode-base64-json template's Test decoded `data.payload` from an `/echo` response (the 20-digit id exact), saved, and showed as the Body tab's first view on the live flow and on the same flow in a saved, reopened session; a rewrite script tested (the added header tinted), a rule created from its row menu and saved, and `/inspect` through the proxy received `x-g10-script: rewritten`, the console logging each run; a throwing version left a failure badge on the next flow; Script › New view script… from the row menu opened a draft matching the flow's host and path.

## Critical files (to be created)
- `crates/pm-model/src/lib.rs`: the shared types that drive the TS bindings and the MCP schemas.
- `crates/pm-core/src/proxy/mitm.rs`: CONNECT, the ALPN-mirrored handshake, passthrough and pinning detection.
- `crates/pm-core/src/store/view.rs`: the summary arena, incremental views and tick deltas.
- `crates/pm-core/src/rules/eval.rs`: evaluation order, body policy and breakpoint integration.
- `crates/pm-platform/src/macos/sysproxy.rs`: system proxy backup, guardian and restore.
- `crates/pm-mcp/src/tools.rs`: the MCP tool surface.
- `apps/desktop/ui/src/components/FlowTable/`: the virtualised table and the colour tokens.
- `crates/pm-core/src/io/content.rs` and `apps/desktop/ui/src/components/BodyViewer/`: content detection and the viewer registry.
- `docs/PLAN.md` and `CLAUDE.md`: the plan and conventions that every milestone session reads.

## Verification
- **Automated (cargo test, using pm-testkit upstreams with reqwest/curl as clients):**
  - h1 status codes, chunked bodies, gzip/br, and a 50 MB passthrough with bounded memory.
  - `curl -x http://127.0.0.1:9090 --cacert ca.pem https://localhost:<port> --http2 -v` shows `ALPN: h2`; `--http1.1` also works.
  - Excluded hosts become tunnel flows, and a self-signed upstream produces a flow error.
  - Rules matrix: Map Local serving a file, JsonSet on a gzipped upstream, a breakpoint resolved programmatically, a breakpoint timeout, and an over-cap body streaming with a warning.
  - WS echo (text, binary, ping, close) and incremental SSE.
  - Golden-file tests for HAR and cURL, plus a round trip of a Chrome DevTools HAR.
  - Content-detection unit tests per ContentKind, covering header-less bodies, mislabelled Content-Types and compressed bodies.
- **Body viewers:** a pm-testkit "zoo" endpoint serves one fixture per ContentKind (JSON, nested and 10 MB JSON, XML, HTML, form, multipart with an image part, GraphQL, JS, CSS, PNG, animated GIF, WebP, SVG with an embedded script, MP4, PDF, font, random binary). Playwright snapshots each viewer in dark and light. The SVG and HTML previews must not execute scripts or make network requests.
  - The fixtures and `zoo.json` live in `crates/pm-testkit/fixtures/zoo/`. Playwright runs against the UI's mock backend serving the same fixtures (`?zoo`), in WebKit (the app's engine); the preview-safety checks also run in Chromium.
  - Snapshot baselines are committed per platform. (M10) CI runs the UI job in the Playwright Docker image (`mcr.microsoft.com/playwright:v1.64.1-noble`) with pixel comparison on; missing Linux baselines are written there and come back in the `playwright-report` artifact to be committed.
- **Performance:**
  - Criterion bench: ingest 100k flows in under 2 s, and refilter or sort in under 10 ms.
  - The UI scrolls 100k rows at 60 fps (checked in the Performance panel).
  - A 1-hour soak with `proxymate-cli bench` at 500 rps keeps RSS stable. (M10) `proxymate-cli bench --rps 500 --duration 3600` sends a mix of bodies (JSON, gzip/br, 20 KB and 300 KB binaries, POSTs, errors, the zoo) through its own engine, or through the app with `--proxy 127.0.0.1:9090 --pid <pid>`, and prints rate, latency, failures, RSS, flows and disk as CSV.
- **macOS manual checks:**
  - Safari and Chrome traffic decrypts, with app icons.
  - After `kill -9` of the app, `scutil --proxy` shows the proxy restored within 1 s.
  - Safari in the iOS Simulator decrypts.
  - A physical iPhone decrypts after installing the profile and enabling full trust.
- **MCP:**
  - Use `npx @modelcontextprotocol/inspector` against `http://127.0.0.1:9095/mcp`.
  - Toggling read-only updates the tool list live.
  - After `claude mcp add …`, an agent creates a Map Local and the UI shows the AI badge.
  - Rust tests run an rmcp client against a headless Engine.
- **UI:**
  - Playwright smoke tests with `@tauri-apps/api/mocks`. tauri-driver doesn't support macOS.
  - A manual checklist against the real app.
- **Packaging:** `spctl -a -vv` and `xcrun stapler validate` pass.
