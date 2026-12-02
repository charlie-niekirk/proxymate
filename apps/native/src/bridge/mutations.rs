//! Engine writes and what each makes stale (the port of `lib/mutations.ts`,
//! R4's rule): a write runs on the background executor, then invalidates
//! the caches it changed, or reports its failure as a toast. Views call
//! these, never the engine's write methods directly, so a cache can't be
//! forgotten. Phases add their writes here.
//!
//! The SSL lists are the workspace's state (the sidebar's menus tick them),
//! so their writes go through [`Workspace`], which stores the engine's
//! answer.

use std::sync::Arc;

use gpui_kit::{App, AppContext as _};
use pm_core::Engine;
use pm_model::{
    FlowSelection, LIVE_STORE, Rule, RuleGroupPatch, RuleOrigin, RulePatch, RuleSettings, StoreId, WsDirection,
    WsOpcode,
};
use pm_view::rules::{self, ThrottlePreset};

use super::keys;
use crate::features::clipboard::{self, report_error};
use crate::workspace::Workspace;

fn engine(cx: &App) -> Option<Arc<Engine>> {
    Workspace::global(cx).and_then(|ws| ws.read(cx).engine().cloned())
}

/// Runs `write` off the foreground thread, then `done` with its answer, or
/// reports `what` failed.
fn run<T: Send + 'static>(
    what: &'static str,
    write: impl FnOnce(&Engine) -> Result<T, pm_core::Error> + Send + 'static,
    done: impl FnOnce(T, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else { return };
    let task = cx.background_spawn(async move { write(&engine) });
    cx.spawn(async move |cx| {
        let answer = task.await;
        cx.update(|cx| match answer {
            Ok(answer) => done(answer, cx),
            Err(err) => report_error(what, err, cx),
        });
    })
    .detach();
}

/// Pins or unpins flows: pinned live flows are kept when old flows are
/// evicted. A live pin reaches the view as a changed row; a document's
/// doesn't, so its cached flows are refetched.
pub fn pin_flows(store: StoreId, selection: FlowSelection, pinned: bool, cx: &mut App) {
    run(
        if pinned { "Pin failed" } else { "Unpin failed" },
        move |e| e.pin_flows_in(store, &selection, pinned),
        move |_, cx| keys::store_changed(store, cx),
        cx,
    );
}

/// Deletes flows; the view's structural delta drops them from the table
/// and the caches.
pub fn remove_flows(
    store: StoreId,
    selection: FlowSelection,
    done: impl FnOnce(u32, &mut App) + 'static,
    cx: &mut App,
) {
    run(
        "Delete failed",
        move |e| e.remove_flows_in(store, &selection),
        move |n, cx| {
            if store != LIVE_STORE {
                keys::store_changed(store, cx);
            }
            done(n, cx);
        },
        cx,
    );
}

/// Stops recording `host` (its traffic is still proxied), then says so.
pub fn never_record(host: String, cx: &mut App) {
    let shown = host.clone();
    run(
        "Can't change the recording lists",
        move |e| e.never_record(&host),
        move |saved, cx| {
            let c = keys::settings_caches(cx);
            c.recording.update(cx, |c, cx| c.set((), saved, cx));
            clipboard::success_with_action(
                &format!("Not recording {shown}"),
                "Its traffic is still proxied. Settings › Storage lists the hosts that aren't recorded.",
                "Settings",
                Box::new(crate::features::chrome::OpenSettings { page: "storage".into() }),
                cx,
            );
        },
        cx,
    );
}

/// Turns a rule on or off (its checkbox, a rule badge's "Disable rule").
/// The rule book reaches the Rules window as a push (`bridge::rule_book`),
/// so rule writes have no cache to invalidate.
pub fn set_rule_enabled(id: String, enabled: bool, cx: &mut App) {
    run(
        if enabled {
            "Couldn't enable the rule"
        } else {
            "Couldn't disable the rule"
        },
        move |e| e.set_rule_enabled(&id, enabled),
        |_, _| {},
        cx,
    );
}

// ---- Rules (G7) ----

/// Saves a rule: new without an id (it gets one), else replacing the rule
/// with its id. `done` gets the rule as saved; a failure goes to `failed`
/// (the form shows it) rather than a toast.
pub fn save_rule(
    rule: Rule,
    done: impl FnOnce(Rule, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else { return };
    let task = cx.background_spawn(async move {
        if rule.id.is_empty() {
            engine.create_rule(rule)
        } else {
            engine.update_rule(rule)
        }
    });
    cx.spawn(async move |cx| {
        let answer = task.await;
        cx.update(|cx| match answer {
            Ok(rule) => done(rule, cx),
            Err(err) => failed(err.to_string(), cx),
        });
    })
    .detach();
}

/// Changes some of a rule's fields in one step (the throttle presets).
pub fn patch_rule(id: String, patch: RulePatch, what: &'static str, cx: &mut App) {
    run(what, move |e| e.patch_rule(&id, patch), |_, _| {}, cx);
}

/// The toolbar's network conditions: the built-in throttle rule set to a
/// preset, or off.
pub fn set_throttle(preset: Option<ThrottlePreset>, cx: &mut App) {
    patch_rule(
        rules::THROTTLE_RULE_ID.into(),
        rules::throttle_patch(preset.as_ref()),
        "Couldn't change the network conditions",
        cx,
    );
}

pub fn delete_rule(id: String, done: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    run(
        "Couldn't delete the rule",
        move |e| e.delete_rule(&id),
        move |(), cx| done(cx),
        cx,
    );
}

/// Deletes every rule an agent made, then says how many.
pub fn delete_agent_rules(cx: &mut App) {
    run(
        "Couldn't remove the agent rules",
        |e| e.delete_agent_rules(),
        |n, cx| {
            clipboard::info(
                &format!("Removed {n} agent rule{}", if n == 1 { "" } else { "s" }),
                None,
                cx,
            );
        },
        cx,
    );
}

/// Puts the listed rules first, in that order (each stays in its section).
pub fn reorder_rules(ids: Vec<String>, cx: &mut App) {
    run("Couldn't move the rule", move |e| e.reorder_rules(&ids), |_, _| {}, cx);
}

/// Moves rules to the end of a group, or out of any (`None`).
pub fn move_rules_to_group(ids: Vec<String>, group: Option<String>, cx: &mut App) {
    run(
        "Couldn't move the rule",
        move |e| e.move_rules_to_group(&ids, group.as_deref()),
        |_, _| {},
        cx,
    );
}

/// Drops `moving` on another rule: into that rule's group first, then into
/// its place (`dropOnRule`).
pub fn drop_rule(moving: Rule, target_group: Option<String>, order: Vec<String>, cx: &mut App) {
    run(
        "Couldn't move the rule",
        move |e| {
            if moving.group != target_group {
                e.move_rules_to_group(std::slice::from_ref(&moving.id), target_group.as_deref())?;
            }
            e.reorder_rules(&order)
        },
        |_, _| {},
        cx,
    );
}

/// A new group, then `rules` moved into it; `done` gets its id.
pub fn create_rule_group(rules: Vec<String>, done: impl FnOnce(String, &mut App) + 'static, cx: &mut App) {
    run(
        "Couldn't create the group",
        move |e| {
            let group = e.create_rule_group("New group", true, RuleOrigin::User)?;
            if !rules.is_empty() {
                e.move_rules_to_group(&rules, Some(&group.id))?;
            }
            Ok(group.id)
        },
        done,
        cx,
    );
}

/// Renames a group or turns it on or off.
pub fn patch_rule_group(id: String, patch: RuleGroupPatch, cx: &mut App) {
    run(
        "Couldn't change the group",
        move |e| e.patch_rule_group(&id, patch),
        |_, _| {},
        cx,
    );
}

/// Deletes a group, and its rules with `delete_rules` (else they stay,
/// ungrouped).
pub fn delete_rule_group(id: String, delete_rules: bool, cx: &mut App) {
    run(
        "Couldn't delete the group",
        move |e| e.delete_rule_group(&id, delete_rules),
        |_, _| {},
        cx,
    );
}

pub fn reorder_rule_groups(ids: Vec<String>, cx: &mut App) {
    run(
        "Couldn't move the group",
        move |e| e.reorder_rule_groups(&ids),
        |_, _| {},
        cx,
    );
}

/// The breakpoint timeout (0 waits forever); the settings cache takes the
/// engine's answer.
pub fn set_rule_settings(settings: RuleSettings, cx: &mut App) {
    run(
        "Couldn't set the timeout",
        move |e| e.set_rule_settings(settings),
        |saved, cx| {
            let caches = keys::rules_caches(cx);
            caches.settings.update(cx, |c, cx| c.set((), saved, cx));
        },
        cx,
    );
}

/// Stops decrypting `host`; its next CONNECTs are tunnelled.
pub fn add_ssl_bypass(host: String, cx: &mut App) {
    if let Some(ws) = Workspace::global(cx) {
        ws.update(cx, |w, cx| w.add_ssl_bypass(host, cx));
    }
}

/// Accepts (or stops accepting) `host`'s upstream certificate unverified.
pub fn set_insecure_upstream(host: String, allow: bool, cx: &mut App) {
    if let Some(ws) = Workspace::global(cx) {
        ws.update(cx, |w, cx| w.set_insecure_upstream(host, allow, cx));
    }
}

/// Sends a message into an open WebSocket of the live capture (the
/// composer): `done` gets the engine's answer, so the composer can show an
/// error inline. The flow's lists go stale either way.
pub fn ws_send(
    flow: keys::FlowKey,
    message: pm_model::WsSend,
    done: impl FnOnce(Result<(), String>, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else {
        // After the caller's update, which `done` may want to update again.
        cx.defer(move |cx| done(Err("No engine".into()), cx));
        return;
    };
    let task = cx.background_spawn(async move { engine.ws_send(flow.id, &message) });
    cx.spawn(async move |cx| {
        let answer = task.await.map_err(|e| e.to_string());
        cx.update(|cx| {
            keys::websocket_changed(flow, cx);
            done(answer, cx);
        });
    })
    .detach();
}

/// Resend: message `index` again, its payload as it was forwarded, in its
/// direction. Failures toast.
pub fn ws_resend(flow: keys::FlowKey, index: u32, direction: WsDirection, opcode: WsOpcode, cx: &mut App) {
    run(
        "Couldn't resend the message",
        move |e| {
            let payload = e.websocket_payload_in(flow.store, flow.id, index)?;
            e.ws_send(flow.id, &pm_view::stream::resend_of(direction, opcode, &payload))
        },
        move |_, cx| keys::websocket_changed(flow, cx),
        cx,
    );
}

/// Closes an open WebSocket of the live capture: a normal close frame to
/// each side.
pub fn ws_close(flow: keys::FlowKey, cx: &mut App) {
    run(
        "Couldn't close the connection",
        move |e| e.ws_close(flow.id),
        move |_, cx| keys::websocket_changed(flow, cx),
        cx,
    );
}

// ---- Editing (G8): breakpoints, Replay, Compose ----

/// Lets a paused flow go on (Execute, Abort, Respond, Send, Drop). The
/// first resolution wins, from here or an agent; `done` gets the engine's
/// answer so the form can show an error inline. The queue's next push
/// drops the flow from the editor.
pub fn resolve_breakpoint(
    id: pm_model::BreakpointId,
    resolution: pm_model::BreakpointResolution,
    done: impl FnOnce(Result<(), String>, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else {
        cx.defer(move |cx| done(Err("No engine".into()), cx));
        return;
    };
    let task = cx.background_spawn(async move { engine.resolve_breakpoint(id, resolution) });
    cx.spawn(async move |cx| {
        let answer = task.await.map_err(|e| e.to_string());
        cx.update(|cx| done(answer, cx));
    })
    .detach();
}

/// The tokio runtime async engine calls run on: the bridge's, else the
/// caller's (tests enter one).
fn runtime(cx: &App) -> Option<tokio::runtime::Handle> {
    cx.try_global::<super::Bridge>()
        .map(|_| super::Bridge::runtime(cx))
        .or_else(|| tokio::runtime::Handle::try_current().ok())
}

/// Runs an async engine call on the runtime, then `done` with its answer.
fn run_async<T: Send + 'static, F>(
    call: impl FnOnce(Arc<Engine>) -> F,
    done: impl FnOnce(Result<T, String>, &mut App) + 'static,
    cx: &mut App,
) where
    F: std::future::Future<Output = Result<T, String>> + Send + 'static,
{
    let (Some(engine), Some(runtime)) = (engine(cx), runtime(cx)) else {
        cx.defer(move |cx| done(Err("No engine".into()), cx));
        return;
    };
    let task = runtime.spawn(call(engine));
    cx.spawn(async move |cx| {
        let answer = task.await.unwrap_or_else(|e| Err(e.to_string()));
        cx.update(|cx| done(answer, cx));
    })
    .detach();
}

fn user_send(apply_rules: bool) -> pm_model::SendOpts {
    pm_model::SendOpts {
        apply_rules,
        wait: false,
        origin: pm_model::SendOrigin::User,
    }
}

/// Compose's Send: records the request as a new live flow (marked as sent
/// by the user). The new flow reaches the table with the next delta.
pub fn send_request(
    spec: pm_model::RequestSpec,
    apply_rules: bool,
    done: impl FnOnce(Result<pm_model::FlowId, String>, &mut App) + 'static,
    cx: &mut App,
) {
    run_async(
        move |engine| async move {
            engine
                .send(spec, user_send(apply_rules))
                .await
                .map_err(|e| e.to_string())
        },
        done,
        cx,
    );
}

/// Replay: sends a recorded request again, as it was sent, through the
/// rules.
pub fn replay(
    store: StoreId,
    id: pm_model::FlowId,
    done: impl FnOnce(Result<pm_model::FlowId, String>, &mut App) + 'static,
    cx: &mut App,
) {
    run_async(
        move |engine| async move {
            engine
                .replay(store, id, user_send(true))
                .await
                .map_err(|e| e.to_string())
        },
        done,
        cx,
    );
}

/// Replay in Order: the selected requests again, one after the other, in
/// arrival order; tunnels and WebSockets are skipped. `done` gets the last
/// new flow and how many failed of how many tried.
pub fn replay_in_order(
    store: StoreId,
    selection: FlowSelection,
    done: impl FnOnce(Result<(Option<pm_model::FlowId>, usize, usize), String>, &mut App) + 'static,
    cx: &mut App,
) {
    run_async(
        move |engine| async move {
            let ids = {
                let engine = engine.clone();
                tokio::task::spawn_blocking(move || engine.selected_ids(store, &selection))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?
            };
            let (mut last, mut failed) = (None, 0);
            for &id in &ids {
                let Some(flow) = engine.get_flow_in(store, id) else {
                    continue;
                };
                if !pm_view::compose::is_sendable(&flow.method, flow.scheme) {
                    continue;
                }
                match engine.replay(store, id, user_send(true)).await {
                    Ok(new) => last = Some(new),
                    Err(_) => failed += 1,
                }
            }
            Ok((last, failed, ids.len()))
        },
        done,
        cx,
    );
}

// ---- macOS integration (G13) ----

/// Writes that change the machine or the device allow-list: keychain
/// trust, the CA, the system proxy, LAN listening, `simctl`, `adb` and
/// intercepted launches. With a `Journal` set (tests), each is written
/// down here instead of run, and its `done` never comes: a test can't
/// change the machine even with an engine (`CLAUDE.md`, M4/M9/M21).
#[derive(Default)]
pub struct Journal(pub Vec<String>);

impl gpui_kit::Global for Journal {}

/// Writes `entry` to the journal if there is one; true if it did (then
/// the write doesn't run).
fn journaled(entry: impl FnOnce() -> String, cx: &mut App) -> bool {
    if !cx.has_global::<Journal>() {
        return false;
    }
    let entry = entry();
    cx.global_mut::<Journal>().0.push(entry);
    true
}

/// Why a G13 write failed, for the line under the button that ran it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The user cancelled the macOS prompt: nothing changed.
    pub cancelled: bool,
    pub message: String,
}

impl Failure {
    fn of(err: pm_core::Error) -> Failure {
        Failure {
            cancelled: err.kind() == pm_model::IpcErrorKind::Cancelled,
            message: err.to_string(),
        }
    }

    fn other(message: impl Into<String>) -> Failure {
        Failure {
            cancelled: false,
            message: message.into(),
        }
    }
}

type Done<T> = Box<dyn FnOnce(Result<T, Failure>, &mut App)>;

/// Runs one of the engine's async writes on the bridge's runtime, then
/// `done` with its answer on the foreground.
fn write_async<T, F>(write: impl FnOnce(Arc<Engine>) -> F + 'static, done: Done<T>, cx: &mut App)
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, pm_core::Error>> + Send + 'static,
{
    let Some((engine, runtime)) = super::Bridge::try_async(cx) else {
        return done(Err(Failure::other("the engine isn't running")), cx);
    };
    let task = runtime.spawn(write(engine));
    cx.spawn(async move |cx| {
        let answer = match task.await {
            Ok(answer) => answer.map_err(Failure::of),
            Err(err) => Err(Failure::other(err.to_string())),
        };
        cx.update(|cx| done(answer, cx));
    })
    .detach();
}

/// Runs a blocking engine write off the foreground, then `done`.
fn write_blocking<T: Send + 'static>(
    write: impl FnOnce(&Arc<Engine>) -> Result<T, pm_core::Error> + Send + 'static,
    done: Done<T>,
    cx: &mut App,
) {
    let Some((engine, _)) = super::Bridge::try_async(cx) else {
        return done(Err(Failure::other("the engine isn't running")), cx);
    };
    let task = cx.background_spawn(async move { write(&engine).map_err(Failure::of) });
    cx.spawn(async move |cx| {
        let answer = task.await;
        cx.update(|cx| done(answer, cx));
    })
    .detach();
}

fn set_trust(status: &pm_model::TrustStatus, cx: &mut App) {
    let caches = keys::integration_caches(cx);
    let status = status.clone();
    caches.trust.update(cx, |c, cx| c.set((), status, cx));
}

/// Install & Trust: adds the CA to the login keychain as a trusted root
/// (macOS asks for a password or Touch ID), then checks it again.
pub fn install_ca_trust(done: impl FnOnce(Result<(), Failure>, &mut App) + 'static, cx: &mut App) {
    if journaled(|| "install_ca_trust".into(), cx) {
        return;
    }
    write_async(
        |e| async move { e.install_ca_trust().await },
        Box::new(move |answer, cx| {
            if let Ok(status) = &answer {
                set_trust(status, cx);
            }
            done(answer.map(drop), cx);
        }),
        cx,
    );
}

/// Remove from keychain (macOS asks).
pub fn uninstall_ca_trust(done: impl FnOnce(Result<(), Failure>, &mut App) + 'static, cx: &mut App) {
    if journaled(|| "uninstall_ca_trust".into(), cx) {
        return;
    }
    write_async(
        |e| async move { e.uninstall_ca_trust().await },
        Box::new(move |answer, cx| {
            if let Ok(status) = &answer {
                set_trust(status, cx);
            }
            done(answer.map(drop), cx);
        }),
        cx,
    );
}

/// Replaces the root CA, optionally removing the old one's trust (macOS
/// asks). The CA and the trust state are read again either way: a failure
/// to untrust still leaves the new CA in place.
pub fn regenerate_ca(remove_old_trust: bool, done: impl FnOnce(Result<(), Failure>, &mut App) + 'static, cx: &mut App) {
    if journaled(|| format!("regenerate_ca remove_old_trust={remove_old_trust}"), cx) {
        return;
    }
    write_async(
        move |e| async move { e.regenerate_ca_and_untrust(remove_old_trust).await },
        Box::new(move |answer: Result<pm_model::CaInfo, Failure>, cx| {
            let caches = keys::integration_caches(cx);
            match &answer {
                Ok(info) => {
                    let info = info.clone();
                    caches.ca.update(cx, |c, cx| c.set((), info, cx));
                }
                Err(_) => {
                    caches.ca.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
                }
            }
            caches.trust.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
            done(answer.map(drop), cx);
        }),
        cx,
    );
}

/// Turns the system proxy on or off (every active network service; the
/// guardian puts the old settings back after a crash). The status says
/// whether it worked.
pub fn set_system_proxy(on: bool, done: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    if journaled(|| format!("set_system_proxy {on}"), cx) {
        return;
    }
    write_blocking(
        move |e| Ok(e.set_system_proxy(on)),
        Box::new(move |answer, cx| {
            if let Ok(status) = answer {
                let caches = keys::integration_caches(cx);
                caches.system_proxy.update(cx, |c, cx| c.set((), status, cx));
            }
            done(cx);
        }),
        cx,
    );
}

fn access_changed(answer: Result<pm_model::DeviceAccess, Failure>, what: &'static str, cx: &mut App) {
    match answer {
        Ok(access) => {
            let caches = keys::integration_caches(cx);
            caches.access.update(cx, |c, cx| c.set((), access, cx));
        }
        Err(err) => report_error(what, err.message, cx),
    }
    // The listener moved (0.0.0.0 or back): the pill's address follows.
    if let Some(ws) = Workspace::global(cx) {
        ws.update(cx, |w, cx| w.refresh_proxy(cx));
    }
}

/// "Allow devices on your network": listens on every interface (or
/// loopback only again). A failure comes back in the access's `error`.
pub fn set_lan_access(on: bool, done: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    if journaled(|| format!("set_lan_access {on}"), cx) {
        return;
    }
    write_async(
        move |e| async move { Ok(e.set_lan_access(on).await) },
        Box::new(move |answer, cx| {
            access_changed(answer, "Can't change LAN access", cx);
            done(cx);
        }),
        cx,
    );
}

/// The interface the setup URL, QR code and toolbar use.
pub fn set_lan_interface(name: String, cx: &mut App) {
    if journaled(|| format!("set_lan_interface {name}"), cx) {
        return;
    }
    write_blocking(
        move |e| e.set_lan_interface(&name),
        Box::new(|answer, cx| access_changed(answer, "Can't change the interface", cx)),
        cx,
    );
}

fn devices_changed(snapshot: pm_model::DevicesSnapshot, cx: &mut App) {
    let devices = super::devices(cx);
    devices.update(cx, |d, cx| {
        d.value = Some(snapshot);
        cx.notify();
    });
}

/// Allows or denies a LAN client (its held connections go on or are
/// refused), with a nickname for the Client column.
pub fn decide_device(
    ip: String,
    allow: bool,
    nickname: Option<String>,
    done: impl FnOnce(Result<(), Failure>, &mut App) + 'static,
    cx: &mut App,
) {
    if journaled(
        || {
            format!(
                "decide_device {ip} allow={allow} nickname={}",
                nickname.as_deref().unwrap_or("")
            )
        },
        cx,
    ) {
        return;
    }
    write_blocking(
        move |e| e.decide_device(&ip, allow, nickname),
        Box::new(move |answer, cx| {
            let answer = answer.map(|snapshot| devices_changed(snapshot, cx));
            done(answer, cx);
        }),
        cx,
    );
}

/// Forgets a LAN client: its next connection asks again.
pub fn forget_device(ip: String, done: impl FnOnce(Result<(), Failure>, &mut App) + 'static, cx: &mut App) {
    if journaled(|| format!("forget_device {ip}"), cx) {
        return;
    }
    write_blocking(
        move |e| e.forget_device(&ip),
        Box::new(move |answer, cx| {
            let answer = answer.map(|snapshot| devices_changed(snapshot, cx));
            done(answer, cx);
        }),
        cx,
    );
}

/// Adds the CA to the booted simulators `udids` (every booted one when
/// empty) with `simctl keychain add-root-cert`. The simulators are read
/// again, installed or not.
pub fn install_simulator_cert(
    udids: Vec<String>,
    done: impl FnOnce(Result<Vec<pm_model::SimInstallResult>, Failure>, &mut App) + 'static,
    cx: &mut App,
) {
    if journaled(|| format!("install_simulator_cert [{}]", udids.join(",")), cx) {
        return;
    }
    write_async(
        move |e| async move { e.install_simulator_cert(udids).await },
        Box::new(move |answer, cx| {
            let caches = keys::integration_caches(cx);
            caches.simulator.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
            done(answer, cx);
        }),
        cx,
    );
}

/// Points an emulator's global proxy at us over adb, or clears it.
pub fn set_android_proxy(
    serial: String,
    on: bool,
    done: impl FnOnce(Result<(), Failure>, &mut App) + 'static,
    cx: &mut App,
) {
    if journaled(|| format!("set_android_proxy {serial} {on}"), cx) {
        return;
    }
    write_async(
        move |e| async move { e.set_android_proxy(&serial, on).await },
        Box::new(move |answer: Result<pm_model::AndroidStatus, Failure>, cx| {
            let caches = keys::integration_caches(cx);
            match &answer {
                Ok(status) => {
                    let status = status.clone();
                    caches.android.update(cx, |c, cx| c.set((), status, cx));
                }
                Err(_) => {
                    caches.android.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
                }
            }
            done(answer.map(drop), cx);
        }),
        cx,
    );
}

/// Copies the CA to the device's Downloads; `done` gets its path there.
pub fn push_android_cert(serial: String, done: impl FnOnce(Result<String, Failure>, &mut App) + 'static, cx: &mut App) {
    if journaled(|| format!("push_android_cert {serial}"), cx) {
        return;
    }
    write_async(
        move |e| async move { e.push_android_cert(&serial).await },
        Box::new(done),
        cx,
    );
}

/// Starts a terminal or browser already pointed at the proxy and trusting
/// its CA, then says so (or why it couldn't).
pub fn intercept(target: pm_model::InterceptTarget, cx: &mut App) {
    if journaled(|| format!("intercept {target:?}"), cx) {
        return;
    }
    write_blocking(
        move |e| e.intercept(target),
        Box::new(|answer, cx| {
            let caches = keys::integration_caches(cx);
            caches.intercepts.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
            match answer {
                Ok(session) => {
                    let (title, description) = pm_view::integration::intercept_started(&session);
                    clipboard::success(&title, Some(description), cx);
                }
                Err(err) => report_error("Can't start the app", err.message, cx),
            }
        }),
        cx,
    );
}

// ---- Settings (G12) ----
//
// Each setter stores the engine's answer in its cache (what the engine
// kept, so a page shows the saved value); the rest invalidate what they
// made stale. A page that shows its own error inline passes `failed`;
// otherwise a failure is a toast. Settings › Proxy and Clients use G13's
// LAN, system proxy and device writes.

/// Runs an async engine write on the bridge's tokio runtime, where the
/// proxy's listeners live (or a test's, `bridge::set_runtime`), then
/// `done` or `failed` on the foreground. LAN access and the system proxy
/// are G13's writes above (journaled in tests).
fn run_async_or<T: Send + 'static, F>(
    write: impl FnOnce(Arc<Engine>) -> F + Send + 'static,
    done: impl FnOnce(T, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) where
    F: std::future::Future<Output = Result<T, pm_core::Error>> + Send + 'static,
{
    let (Some(engine), Some(runtime)) = (engine(cx), super::Bridge::try_runtime(cx)) else {
        return;
    };
    let task = runtime.spawn(async move { write(engine).await });
    cx.spawn(async move |cx| {
        let answer = match task.await {
            Ok(answer) => answer.map_err(|e| e.to_string()),
            Err(err) => Err(err.to_string()),
        };
        cx.update(|cx| match answer {
            Ok(answer) => done(answer, cx),
            Err(err) => failed(err, cx),
        });
    })
    .detach();
}

/// [`run`] with the failure handed to `failed` instead of a toast.
fn run_inline<T: Send + 'static>(
    write: impl FnOnce(&Engine) -> Result<T, pm_core::Error> + Send + 'static,
    done: impl FnOnce(T, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else { return };
    let task = cx.background_spawn(async move { write(&engine) });
    cx.spawn(async move |cx| {
        let answer = task.await;
        cx.update(|cx| match answer {
            Ok(answer) => done(answer, cx),
            Err(err) => failed(err.to_string(), cx),
        });
    })
    .detach();
}

fn refresh_proxy_status(cx: &mut App) {
    if let Some(ws) = Workspace::global(cx) {
        ws.update(cx, |w, cx| w.refresh_proxy(cx));
    }
}

/// The port (restarting the listener: "Restarting…") or the upstream pool.
/// What shows the proxy's address goes stale.
pub fn set_proxy_settings(
    settings: pm_model::ProxySettings,
    done: impl FnOnce(&mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_async_or(
        move |e| async move { e.set_proxy_settings(settings).await },
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.proxy.update(cx, |c, cx| c.set((), saved, cx));
            keys::proxy_moved(cx);
            refresh_proxy_status(cx);
            done(cx);
        },
        move |err, cx| {
            refresh_proxy_status(cx);
            failed(err, cx);
        },
        cx,
    );
}

/// Settings › Network's Save: the whole page at once. The engine answers
/// with passwords gone (only `has_password`), and the listeners it started.
pub fn set_network_settings(
    settings: pm_model::NetworkSettings,
    done: impl FnOnce(&mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_async_or(
        move |e| async move { e.set_network_settings(settings).await },
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.network.update(cx, |c, cx| c.set((), saved, cx));
            refresh_proxy_status(cx);
            done(cx);
        },
        failed,
        cx,
    );
}

/// Replaces the SSL lists (the workspace keeps them; the sidebar's ticks
/// read them there).
pub fn set_ssl_settings(
    settings: pm_model::SslSettings,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_ssl_settings(settings),
        |saved, cx| {
            if let Some(ws) = Workspace::global(cx) {
                ws.update(cx, |w, cx| w.set_ssl(saved, cx));
            }
        },
        failed,
        cx,
    );
}

/// The storage limits; the engine trims the capture to them at once.
pub fn set_storage_settings(
    settings: pm_model::StorageSettings,
    done: impl FnOnce(&mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_storage_settings(settings),
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.storage.update(cx, |c, cx| c.set((), saved, cx));
            done(cx);
        },
        failed,
        cx,
    );
}

/// Never record / Only record (M21).
pub fn set_recording_settings(
    settings: pm_model::RecordingSettings,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_recording_settings(settings),
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.recording.update(cx, |c, cx| c.set((), saved, cx));
        },
        failed,
        cx,
    );
}

/// Auto-save's switch and form (M21).
pub fn set_autosave_settings(
    settings: pm_model::AutoSaveSettings,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_autosave_settings(settings),
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.autosave.update(cx, |c, cx| c.set((), saved, cx));
        },
        failed,
        cx,
    );
}

/// Save now (and the palette's "Auto-save now"): the storage status says
/// when it is done.
pub fn autosave_now(cx: &mut App) {
    let Some(engine) = engine(cx) else { return };
    let task = cx.background_spawn(async move { engine.autosave_now() });
    cx.spawn(async move |cx| {
        if let Err(err) = task.await {
            cx.update(|cx| report_error("Can't auto-save", err, cx));
        }
    })
    .detach();
}

/// A protobuf schema from `.proto` files or a descriptor set (M16).
/// Schemas change how bodies decode: the decoded bodies go stale.
pub fn import_proto(
    paths: Vec<std::path::PathBuf>,
    done: impl FnOnce(pm_model::ProtoSchema, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.import_proto_files(&paths),
        |schema, cx| {
            protos_changed(cx);
            done(schema, cx);
        },
        failed,
        cx,
    );
}

pub fn remove_proto(id: u32, failed: impl FnOnce(String, &mut App) + 'static, cx: &mut App) {
    run_inline(
        move |e| e.remove_proto_schema(id),
        |_, cx| protos_changed(cx),
        failed,
        cx,
    );
}

/// The "Decode as" mappings, replaced whole (Remove mapping).
pub fn set_proto_mappings(
    mappings: Vec<pm_model::ProtoMapping>,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_proto_mappings(mappings),
        |_, cx| protos_changed(cx),
        failed,
        cx,
    );
}

fn protos_changed(cx: &mut App) {
    let c = keys::settings_caches(cx);
    c.proto_schemas.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    c.proto_mappings.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    c.proto_types.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    let caches = keys::caches(cx);
    caches.decoded.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    caches.proto.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
}

fn mocks_changed(cx: &mut App) {
    let c = keys::rules_caches(cx);
    c.mock_sources.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
}

/// "Mock from session…" (a tab's menu, the palette) and "Mock from a
/// file…": copies the flows into the mock library, then `done` gets the
/// engine's unsaved Serve from rule for it (the Rules window opens on it).
pub fn create_mock_source(
    from: MockFrom,
    done: impl FnOnce(Rule, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| {
            let source = match from {
                MockFrom::Store(store) => e.create_mock_source(store, None)?,
                MockFrom::File(path) => e.create_mock_source_from_file(&path, None)?,
            };
            e.draft_serve_from_rule(&source.id)
        },
        |rule, cx| {
            mocks_changed(cx);
            done(rule, cx);
        },
        failed,
        cx,
    );
}

/// Where a recording comes from.
#[derive(Clone, Debug)]
pub enum MockFrom {
    Store(StoreId),
    File(std::path::PathBuf),
}

/// Removes a recording (refused while a rule serves from it).
pub fn remove_mock_source(id: String, failed: impl FnOnce(String, &mut App) + 'static, cx: &mut App) {
    run_inline(
        move |e| e.remove_mock_source(&id),
        |_, cx| mocks_changed(cx),
        failed,
        cx,
    );
}

/// Imports an OpenAPI spec (M20): flows gain their operation, so the
/// inspector's operation lines go stale.
pub fn import_openapi(
    path: std::path::PathBuf,
    done: impl FnOnce(pm_model::OpenApiSpec, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.import_openapi_file(&path),
        |spec, cx| {
            openapi_changed(cx);
            done(spec, cx);
        },
        failed,
        cx,
    );
}

pub fn remove_openapi(id: u32, failed: impl FnOnce(String, &mut App) + 'static, cx: &mut App) {
    run_inline(
        move |e| e.remove_openapi_spec(id),
        |_, cx| openapi_changed(cx),
        failed,
        cx,
    );
}

fn openapi_changed(cx: &mut App) {
    let c = keys::settings_caches(cx);
    c.openapi_specs.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
    keys::caches(cx)
        .operation
        .update(cx, |c, cx| c.invalidate(|_, _| true, cx));
}

/// Generate mocks: one disabled Map Local rule per operation; the rule
/// book reaches the Rules window as a push. `done` gets them.
pub fn generate_openapi_mocks(
    id: u32,
    done: impl FnOnce(Vec<Rule>, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(move |e| e.generate_openapi_mocks(id), done, failed, cx);
}

/// Script time limits (M14).
pub fn set_script_settings(
    settings: pm_model::ScriptSettings,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_script_settings(settings),
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.scripts.update(cx, |c, cx| c.set((), saved, cx));
        },
        failed,
        cx,
    );
}

/// The breakpoint timeout with its error shown inline (the Rules window's
/// field toasts through [`set_rule_settings`]).
pub fn save_rule_settings(settings: RuleSettings, failed: impl FnOnce(String, &mut App) + 'static, cx: &mut App) {
    run_inline(
        move |e| e.set_rule_settings(settings),
        |saved, cx| {
            let caches = keys::rules_caches(cx);
            caches.settings.update(cx, |c, cx| c.set((), saved, cx));
        },
        failed,
        cx,
    );
}

/// The MCP server's switches: the status push brings the change.
pub fn set_mcp_settings(
    settings: pm_model::McpSettings,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(move |e| e.set_mcp_settings(settings), |_, _| {}, failed, cx);
}

/// A new bearer token: connected agents need it.
pub fn regenerate_mcp_token(cx: &mut App) {
    run(
        "Couldn't regenerate the token",
        |e| e.regenerate_mcp_token(),
        |token, cx| {
            let c = keys::settings_caches(cx);
            c.mcp_token.update(cx, |c, cx| c.set((), token, cx));
        },
        cx,
    );
}

pub fn clear_mcp_audit(cx: &mut App) {
    run(
        "Couldn't clear the audit log",
        |e| e.clear_mcp_audit(),
        |_, cx| {
            let c = keys::settings_caches(cx);
            c.mcp_audit.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
        },
        cx,
    );
}

/// Check for updates at launch (G15's launch check reads it).
pub fn set_update_settings(
    settings: pm_model::UpdateSettings,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    run_inline(
        move |e| e.set_update_settings(settings),
        |saved, cx| {
            let c = keys::settings_caches(cx);
            c.updates.update(cx, |c, cx| c.set((), saved, cx));
        },
        failed,
        cx,
    );
}

// ---- Workflow (G11) ----

/// Puts a colour label on flows (`None` takes it off). A live label reaches
/// the view as a changed row; a document's cached flows are refetched.
pub fn label_flows(store: StoreId, selection: FlowSelection, label: Option<pm_model::FlowLabel>, cx: &mut App) {
    run(
        "Label failed",
        move |e| e.label_flows_in(store, &selection, label),
        move |_, cx| keys::store_changed(store, cx),
        cx,
    );
}

/// Sets a flow's note (empty removes it); the engine's refusal (too long,
/// the flow is gone) comes back to `done`.
pub fn comment_flow(
    store: StoreId,
    id: pm_model::FlowId,
    comment: String,
    done: impl FnOnce(Result<(), String>, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else {
        cx.defer(move |cx| done(Err("No engine".into()), cx));
        return;
    };
    let task = cx.background_spawn(async move { engine.comment_flow_in(store, id, &comment) });
    cx.spawn(async move |cx| {
        let answer = task.await.map_err(|e| e.to_string());
        cx.update(|cx| {
            if answer.is_ok() {
                keys::store_changed(store, cx);
            }
            done(answer, cx);
        });
    })
    .detach();
}

/// Repeat…: sends a recorded request again and again (each a new live
/// flow marked as repeated). `progress` hears the counts as they go, from
/// the engine's threads; `done` gets the repeat's id or why it couldn't
/// start.
pub fn start_repeat(
    store: StoreId,
    id: pm_model::FlowId,
    opts: pm_model::RepeatOpts,
    progress: pm_core::RepeatSink,
    done: impl FnOnce(Result<pm_model::RepeatId, String>, &mut App) + 'static,
    cx: &mut App,
) {
    run_async(
        move |engine| async move {
            let spec = {
                let engine = engine.clone();
                tokio::task::spawn_blocking(move || engine.request_spec(store, id, false))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?
            };
            engine.repeat(spec, opts, progress).map_err(|e| e.to_string())
        },
        done,
        cx,
    );
}

/// Stops a running repeat (requests in flight finish).
pub fn cancel_repeat(id: pm_model::RepeatId, cx: &mut App) {
    if let Some(engine) = engine(cx) {
        engine.cancel_repeat(id);
    }
}

// ---- Scripts (G10) ----
//
// Saving evaluates a script (its top-level code runs, with the traffic
// timeout), so every write runs on the background executor, never on the
// tokio threads. Each write reads the list back in the same task and sets
// the scripts push with it (no publisher tick needed, and tests without a
// bridge see it); the rule form's script list goes stale.

/// Runs a script write, then sets the list as the engine now holds it.
fn script_write<T: Send + 'static>(
    write: impl FnOnce(&Engine) -> Result<T, pm_core::Error> + Send + 'static,
    done: impl FnOnce(T, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(engine) = engine(cx) else {
        cx.defer(move |cx| failed("No engine".into(), cx));
        return;
    };
    let task = cx.background_spawn(async move {
        let answer = write(&engine);
        (answer, engine.scripts())
    });
    cx.spawn(async move |cx| {
        let (answer, list) = task.await;
        cx.update(|cx| {
            super::set_scripts(list, cx);
            match answer {
                Ok(answer) => done(answer, cx),
                Err(err) => failed(err.to_string(), cx),
            }
        });
    })
    .detach();
}

/// Saves a script: new without an id (it gets one), else replacing the
/// one with its id. Evaluating it may fail: `failed` shows why inline.
pub fn save_script(
    script: pm_model::Script,
    done: impl FnOnce(pm_model::Script, &mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    script_write(
        move |e| {
            if script.id.is_empty() {
                e.create_script(script)
            } else {
                e.update_script(script)
            }
        },
        done,
        failed,
        cx,
    );
}

pub fn set_script_enabled(id: String, enabled: bool, cx: &mut App) {
    script_write(
        move |e| e.set_script_enabled(&id, enabled),
        |_, _| {},
        |err, cx| report_error("Couldn't change the script", err, cx),
        cx,
    );
}

/// Deletes a script; one a rule runs is refused, naming the rules.
pub fn delete_script(
    id: String,
    done: impl FnOnce(&mut App) + 'static,
    failed: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    script_write(move |e| e.delete_script(&id), |(), cx| done(cx), failed, cx);
}

/// "Remove agent scripts": every script an agent made that no rule runs.
pub fn delete_agent_scripts(cx: &mut App) {
    script_write(
        |e| e.delete_agent_scripts(),
        |n, cx| {
            clipboard::success(
                &format!("Removed {n} agent script{}", if n == 1 { "" } else { "s" }),
                None,
                cx,
            )
        },
        |err, cx| report_error("Couldn't delete agent scripts", err, cx),
        cx,
    );
}

/// Import…: a `.js` file (with Proxymate's header, or a plain module whose
/// kind comes from its exports) saved as a new user script.
pub fn import_script(path: std::path::PathBuf, done: impl FnOnce(pm_model::Script, &mut App) + 'static, cx: &mut App) {
    script_write(
        move |e| {
            let text = std::fs::read_to_string(&path)
                .map_err(|err| pm_core::Error::Invalid(format!("{}: {err}", path.display())))?;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            e.import_script(&text, name.as_deref(), RuleOrigin::User)
        },
        done,
        |err, cx| report_error("Couldn't import the script", err, cx),
        cx,
    );
}

/// Export…: the script as a `.js` file with its metadata header.
pub fn export_script(id: String, path: std::path::PathBuf, cx: &mut App) {
    let shown = path.display().to_string();
    run(
        "Couldn't export the script",
        move |e| {
            let text = e.export_script(&id)?;
            std::fs::write(&path, text).map_err(|err| pm_core::Error::Invalid(format!("{}: {err}", path.display())))
        },
        move |(), cx| clipboard::success("Script exported", Some(shown), cx),
        cx,
    );
}

/// Test: the engine's dry run against a recorded flow, on the tokio
/// runtime (it awaits a script worker). Nothing is sent or saved.
pub fn test_script(
    store: StoreId,
    flow: pm_model::FlowId,
    spec: pm_model::ScriptTestSpec,
    done: impl FnOnce(Result<pm_model::ScriptTestResult, String>, &mut App) + 'static,
    cx: &mut App,
) {
    run_async(
        move |engine| async move { engine.test_script(store, flow, spec).await.map_err(|e| e.to_string()) },
        done,
        cx,
    );
}

/// Clears the script console; the push brings the (empty) list back.
pub fn clear_script_console(cx: &mut App) {
    run(
        "Couldn't clear the console",
        |e| {
            e.clear_script_console();
            Ok(())
        },
        |(), cx| {
            let c = keys::script_caches(cx);
            c.console.update(cx, |c, cx| c.invalidate(|_, _| true, cx));
        },
        cx,
    );
}

/// "Create rule for selected flow": the engine drafts a Rewrite (or, for a
/// mock script, Map Local) rule from the flow; `done` gets it to open
/// unsaved, running only the script.
pub fn draft_rule_for_script(
    store: StoreId,
    flow: pm_model::FlowId,
    script: pm_model::Script,
    done: impl FnOnce(Rule, &mut App) + 'static,
    cx: &mut App,
) {
    let preset = if script.kind == pm_model::ScriptKind::Mock {
        pm_model::PresetKind::MapLocal
    } else {
        pm_model::PresetKind::Rewrite
    };
    run(
        "Couldn't draft the rule",
        move |e| e.draft_rule_in(store, flow, preset),
        move |draft, cx| done(pm_view::scripts::rule_for_script(draft, &script), cx),
        cx,
    );
}
