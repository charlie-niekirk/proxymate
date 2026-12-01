//! The flow table (G1): a [`FlowGrid`] over one engine view, ported from
//! `hooks/useFlowView.ts`. It creates the view over the store
//! (`create_view_in`), follows its 20 Hz deltas, applies filter and sort
//! changes (`set_filter`, `set_sort`: refiltered synchronously in the
//! engine, then the rows are fetched again), deletes the selection,
//! persists the column layout and pushes the header columns to the engine.
//!
//! The engine is touched only off the foreground thread; its delta sink
//! only enqueues, and one foreground task drains the queue into the grid.
//! A table can also show a fixed snapshot of rows (`FlowTable::snapshot`),
//! which is how tests render it without an engine.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, Global, SharedString, Subscription, WeakEntity, Window, canvas, div,
};
use pm_core::Engine;
use pm_model::{DeepProgress, FilterSpec, FlowRow, LIVE_STORE, SortSpec, StoreId, ViewDelta, ViewId};
use pm_widgets::flow_grid::{self, FlowGrid, FlowGridEvent, Overlay, RowSource};

use crate::bridge::{Bridge, keys, mutations};
use crate::features::context_menu::Menu;
use crate::features::flow_menu::{self, RowContext};

/// How long typing in the search box waits before refiltering
/// (`FILTER_DEBOUNCE_MS`).
pub const FILTER_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(120);

pub fn register(cx: &mut App) {
    flow_grid::bind_keys(cx);
}

/// Where the rows come from.
#[derive(Clone)]
pub enum Backend {
    Engine(Arc<Engine>),
    /// A fixed list (tests, offscreen renders); `total` flows in the store.
    Snapshot {
        rows: Arc<Vec<FlowRow>>,
        total: usize,
    },
}

/// How long the last filter change took: in the engine, and until the
/// first frame with its rows was painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilterTiming {
    pub engine_ms: f64,
    pub end_to_end_ms: f64,
    pub rows: usize,
}

struct PendingFilter {
    started: Instant,
    engine_ms: f64,
    rows: usize,
    /// The new rows (or an empty view) are in: time the next paint.
    ready: bool,
}

pub struct FlowTable {
    backend: Backend,
    store: StoreId,
    grid: Entity<FlowGrid>,
    view: Option<ViewId>,
    filter: FilterSpec,
    total: usize,
    deep: Option<DeepProgress>,
    error: Option<SharedString>,
    proxy_addr: SharedString,
    /// The header columns the engine was last given.
    header_columns: Vec<pm_model::HeaderColumn>,
    filter_seq: u64,
    /// Bumped by every debounced filter change; only the latest applies.
    debounce_seq: u64,
    sort_seq: u64,
    pending_filter: Option<PendingFilter>,
    filter_timing: Option<FilterTiming>,
    _subscriptions: Vec<Subscription>,
}

/// What the table asks of the window around it.
#[derive(Clone, Debug, PartialEq)]
pub enum FlowTableEvent {
    /// ↩: move the keyboard into the inspector.
    Inspect,
}

impl EventEmitter<FlowTableEvent> for FlowTable {}

/// The tables open now, for the dev remote and the perf probe.
#[derive(Default)]
pub struct Tables(Vec<WeakEntity<FlowTable>>);

impl Global for Tables {}

/// The first live table.
pub fn first(cx: &App) -> Option<Entity<FlowTable>> {
    cx.try_global::<Tables>()?.0.iter().find_map(WeakEntity::upgrade)
}

impl FlowTable {
    /// The live capture's table, over the bridge's engine.
    pub fn live(proxy_addr: SharedString, cx: &mut Context<Self>) -> Self {
        let engine = Bridge::engine(cx);
        Self::new(Backend::Engine(engine), proxy_addr, cx)
    }

    /// A table over fixed rows: no engine, no deltas.
    pub fn snapshot(rows: Vec<FlowRow>, total: usize, cx: &mut Context<Self>) -> Self {
        Self::new(
            Backend::Snapshot {
                rows: Arc::new(rows),
                total,
            },
            "127.0.0.1:9090".into(),
            cx,
        )
    }

    fn new(backend: Backend, proxy_addr: SharedString, cx: &mut Context<Self>) -> Self {
        let prefs = crate::prefs::get(cx).table.clone();
        let header_columns = prefs.header_columns.clone();
        let grid = cx.new(|cx| FlowGrid::new(prefs, cx));
        if let Backend::Engine(engine) = &backend {
            let engine = engine.clone();
            grid.update(cx, |g, _| {
                g.set_icon_source(Arc::new(move |name: &str| engine.app_icon(name)));
            });
        }
        let subscriptions = vec![
            cx.subscribe(&grid, Self::on_grid_event),
            cx.on_release(|this: &mut FlowTable, _| {
                if let (Backend::Engine(engine), Some(view)) = (&this.backend, this.view) {
                    engine.drop_view(view);
                }
            }),
        ];
        let weak = cx.weak_entity();
        let tables = &mut cx.default_global::<Tables>().0;
        tables.retain(|t| t.upgrade().is_some());
        tables.push(weak);
        let mut table = FlowTable {
            backend,
            store: LIVE_STORE,
            grid,
            view: None,
            filter: FilterSpec::default(),
            total: 0,
            deep: None,
            error: None,
            proxy_addr,
            header_columns: Vec::new(),
            filter_seq: 0,
            debounce_seq: 0,
            sort_seq: 0,
            pending_filter: None,
            filter_timing: None,
            _subscriptions: subscriptions,
        };
        table.push_header_columns(header_columns, cx);
        table.open_view(cx);
        if crate::dev_env::flag("PROXYMATE_DEV_AUTO_SELECT") {
            table.grid.update(cx, |g, cx| g.set_auto_select(true, cx));
        }
        table
    }

    pub fn grid(&self) -> &Entity<FlowGrid> {
        &self.grid
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn filter(&self) -> &FilterSpec {
        &self.filter
    }

    pub fn filter_timing(&self) -> Option<FilterTiming> {
        self.filter_timing
    }

    /// The engine view the table shows (Export HAR exports its rows).
    pub fn view(&self) -> Option<ViewId> {
        self.view
    }

    pub fn store(&self) -> StoreId {
        self.store
    }

    /// The deep search's progress, while the filter has header or body terms.
    pub fn deep(&self) -> Option<DeepProgress> {
        self.deep
    }

    /// Shows another store (a document tab): a new view over it with the
    /// same filter and sort.
    pub fn set_store(&mut self, store: StoreId, cx: &mut Context<Self>) {
        if store == self.store {
            return;
        }
        if let (Backend::Engine(engine), Some(view)) = (&self.backend, self.view.take()) {
            engine.drop_view(view);
        }
        self.store = store;
        self.total = 0;
        self.deep = None;
        self.error = None;
        self.filter_seq += 1;
        self.grid.update(cx, |g, cx| {
            g.select(None, cx);
            g.reset(0, cx);
        });
        self.open_view(cx);
        cx.notify();
    }

    /// The search box's filter: typing waits [`FILTER_DEBOUNCE`] for the
    /// next keystroke; chips and scopes apply at once.
    pub fn apply_filter(&mut self, filter: FilterSpec, debounce: bool, cx: &mut Context<Self>) {
        if !debounce {
            self.set_filter(filter, cx);
            return;
        }
        self.debounce_seq += 1;
        let seq = self.debounce_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILTER_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                if this.debounce_seq == seq {
                    this.set_filter(filter, cx);
                }
            });
        })
        .detach();
    }

    /// Creates the view (again, after an error) and follows its deltas.
    fn open_view(&mut self, cx: &mut Context<Self>) {
        let sort = self.grid.read(cx).prefs().sort;
        match self.backend.clone() {
            Backend::Snapshot { rows, total } => {
                self.total = total;
                let len = rows.len();
                let source: RowSource = Arc::new(move |start, count| {
                    let end = (start + count).min(rows.len());
                    Ok(rows.get(start..end).unwrap_or_default().to_vec())
                });
                self.grid.update(cx, |g, cx| g.set_source(1, source, len, cx));
                self.update_overlay(cx);
            }
            Backend::Engine(engine) => {
                let (store, filter) = (self.store, self.filter.clone());
                let created = cx.background_spawn({
                    let (engine, filter) = (engine.clone(), filter.clone());
                    async move { engine.create_view_in(store, filter, sort) }
                });
                cx.spawn(async move |this, cx| {
                    let info = created.await;
                    let _ = this.update(cx, |this, cx| match info {
                        // The tab changed while the view was being made.
                        Ok(info) if this.store != store => engine.drop_view(info.view),
                        Ok(info) => {
                            this.view_opened(engine, info, cx);
                            // The filter changed while the view was being made.
                            if this.filter != filter {
                                this.set_filter(this.filter.clone(), cx);
                            }
                        }
                        Err(err) => {
                            this.error = Some(err.to_string().into());
                            this.update_overlay(cx);
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn view_opened(&mut self, engine: Arc<Engine>, info: pm_model::ViewInfo, cx: &mut Context<Self>) {
        let view = info.view;
        self.view = Some(view);
        self.total = info.total as usize;
        self.deep = info.deep;
        let source_engine = engine.clone();
        let source: RowSource = Arc::new(move |start, count| {
            source_engine
                .get_rows(view, start as u32, count as u32)
                .map(|page| page.rows)
                .map_err(|e| e.to_string())
        });
        self.grid
            .update(cx, |g, cx| g.set_source(view, source, info.len as usize, cx));
        // The sink only enqueues; this task drains the queue into the grid.
        let (tx, rx) = async_channel::unbounded::<ViewDelta>();
        if let Err(err) = engine.subscribe(view, Box::new(move |delta| tx.try_send(delta).is_ok())) {
            self.error = Some(err.to_string().into());
        }
        engine.set_sidebar_store(self.store);
        cx.spawn(async move |this, cx| {
            while let Ok(delta) = rx.recv().await {
                let mut batch = vec![delta];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |this, cx| {
                    for delta in &batch {
                        this.on_delta(delta, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        self.update_overlay(cx);
    }

    fn on_delta(&mut self, delta: &ViewDelta, cx: &mut Context<Self>) {
        if Some(delta.view) != self.view {
            return;
        }
        self.total = delta.total as usize;
        self.deep = delta.deep;
        keys::flows_changed(self.store, delta, cx);
        if delta.total == 0 && self.grid.read(cx).selected().focused.is_some() {
            // Cleared.
            self.grid.update(cx, |g, cx| g.select(None, cx));
        }
        self.grid.update(cx, |g, cx| g.apply_delta(delta, cx));
        self.update_overlay(cx);
    }

    /// Refilters (synchronously in the engine, off this thread), then the
    /// grid fetches the new rows. Only the latest filter's answer applies.
    pub fn set_filter(&mut self, filter: FilterSpec, cx: &mut Context<Self>) {
        // A pending debounced change is overtaken by this one.
        self.debounce_seq += 1;
        self.filter = filter.clone();
        self.filter_seq += 1;
        let seq = self.filter_seq;
        let started = Instant::now();
        let (Backend::Engine(engine), Some(view)) = (self.backend.clone(), self.view) else {
            return;
        };
        let done = cx.background_spawn(async move { engine.set_filter(view, filter) });
        cx.spawn(async move |this, cx| {
            let info = done.await;
            let _ = this.update(cx, |this, cx| {
                if seq != this.filter_seq {
                    return;
                }
                match info {
                    Ok(info) => {
                        let rows = info.len as usize;
                        this.total = info.total as usize;
                        this.deep = info.deep;
                        this.pending_filter = Some(PendingFilter {
                            started,
                            engine_ms: info.elapsed_us as f64 / 1000.0,
                            rows,
                            ready: rows == 0,
                        });
                        this.grid.update(cx, |g, cx| g.reset(rows, cx));
                        this.update_overlay(cx);
                        cx.notify();
                    }
                    Err(err) => eprintln!("flow table: can't apply the filter: {err}"),
                }
            });
        })
        .detach();
    }

    fn set_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.sort_seq += 1;
        let seq = self.sort_seq;
        let (Backend::Engine(engine), Some(view)) = (self.backend.clone(), self.view) else {
            return;
        };
        let done = cx.background_spawn(async move { engine.set_sort(view, sort) });
        cx.spawn(async move |this, cx| {
            let info = done.await;
            let _ = this.update(cx, |this, cx| {
                if seq != this.sort_seq {
                    return;
                }
                match info {
                    Ok(info) => this.grid.update(cx, |g, cx| g.reset(info.len as usize, cx)),
                    Err(err) => eprintln!("flow table: can't sort the flows: {err}"),
                }
            });
        })
        .detach();
    }

    /// Header columns are global in the engine; every store fills them.
    fn push_header_columns(&mut self, columns: Vec<pm_model::HeaderColumn>, cx: &mut Context<Self>) {
        if columns == self.header_columns {
            return;
        }
        self.header_columns = columns.clone();
        let Backend::Engine(engine) = self.backend.clone() else {
            return;
        };
        cx.background_spawn(async move {
            if let Err(err) = engine.set_header_columns(columns) {
                eprintln!("flow table: header columns: {err}");
            }
        })
        .detach();
    }

    /// Sets the header columns (the dev remote; G11's dialog).
    pub fn set_header_columns(&mut self, columns: Vec<pm_model::HeaderColumn>, cx: &mut Context<Self>) {
        let mut prefs = self.grid.read(cx).prefs().clone();
        for id in prefs.header_ids().map(|(_, id)| id).collect::<Vec<_>>() {
            prefs.remove_header_column(&id);
        }
        for column in columns {
            prefs.add_header_column(column);
        }
        let sort = prefs.sort;
        self.grid.update(cx, |g, cx| g.set_prefs(prefs, cx));
        self.prefs_changed(cx);
        if sort != self.grid.read(cx).prefs().sort {
            self.set_sort(self.grid.read(cx).prefs().sort, cx);
        }
    }

    /// Add header column… (G11): false if it is there already or there
    /// are eight.
    pub fn add_header_column(&mut self, column: pm_model::HeaderColumn, cx: &mut Context<Self>) -> bool {
        let mut prefs = self.grid.read(cx).prefs().clone();
        if !prefs.add_header_column(column) {
            return false;
        }
        self.grid.update(cx, |g, cx| g.set_prefs(prefs, cx));
        self.prefs_changed(cx);
        true
    }

    fn prefs_changed(&mut self, cx: &mut Context<Self>) {
        let table = self.grid.read(cx).prefs().clone();
        let columns = table.header_columns.clone();
        crate::prefs::update(cx, |p| p.table = table);
        self.push_header_columns(columns, cx);
    }

    fn on_grid_event(&mut self, _: Entity<FlowGrid>, event: &FlowGridEvent, cx: &mut Context<Self>) {
        match event {
            FlowGridEvent::SelectionChanged => cx.notify(),
            FlowGridEvent::Inspect => cx.emit(FlowTableEvent::Inspect),
            FlowGridEvent::RowMenu { id, column, position } => {
                let menu = self.row_menu_for(*id, column.as_ref(), cx);
                let position = *position;
                let Some((menu, window)) = menu.zip(cx.active_window()) else {
                    return;
                };
                // After the click's dispatch, which holds the window.
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| menu.show(position, window, cx));
                });
            }
            FlowGridEvent::SortChanged(sort) => self.set_sort(*sort, cx),
            FlowGridEvent::PrefsChanged => self.prefs_changed(cx),
            FlowGridEvent::Delete(selection) => self.delete(selection.clone(), cx),
            FlowGridEvent::Retry => {
                self.error = None;
                self.open_view(cx);
            }
            FlowGridEvent::EmptyStateMenu(position) => {
                let position = *position;
                let Some(window) = cx.active_window() else { return };
                // After the click's dispatch, which holds the window.
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        if let Some(menu) = crate::shell::toolbar::empty_state_menu(cx) {
                            menu.show(position, window, cx);
                        }
                    });
                });
            }
            FlowGridEvent::RowsLanded => {
                if let Some(pending) = &mut self.pending_filter
                    && !pending.ready
                {
                    pending.ready = true;
                    cx.notify();
                }
            }
        }
    }

    fn delete(&mut self, selection: pm_model::FlowSelection, cx: &mut Context<Self>) {
        if !matches!(self.backend, Backend::Engine(_)) {
            return;
        }
        let grid = self.grid.downgrade();
        mutations::remove_flows(
            self.store,
            selection,
            move |n, cx| {
                if n > 0 {
                    let _ = grid.update(cx, |g, cx| g.select(None, cx));
                }
                if let Some(title) = pm_view::workflow::deleted_toast(n) {
                    crate::features::clipboard::success(&title, None, cx);
                }
            },
            cx,
        );
    }

    /// Deletes the selected flows ("Delete selected flows").
    pub fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if self.grid.read(cx).selection_count() > 0 {
            let selection = self.grid.read(cx).flow_selection();
            self.delete(selection, cx);
        }
    }

    /// The menu a right-click on flow `id` opens (in `column`): the row
    /// menu, or G11's bulk menu inside a multi-selection. `None` if the
    /// row isn't loaded.
    pub fn row_menu_for(
        &self,
        id: pm_model::FlowId,
        column: Option<&pm_view::columns::ColumnId>,
        cx: &App,
    ) -> Option<Menu> {
        let grid = self.grid.read(cx);
        let count = grid.selection_count();
        if count > 1 && grid.selected().selection.is_selected(id) {
            return flow_menu::bulk_menu(self.store, grid.flow_selection(), count, cx);
        }
        let row = (0..grid.len())
            .filter_map(|i| grid.row(i))
            .find(|r| r.id() == id)?
            .row
            .clone();
        let column = column
            .and_then(|c| grid.columns().iter().find(|p| &p.id == c))
            .map(|p| p.column.clone());
        let ctx = RowContext {
            store: self.store,
            row,
            column,
            live: self.store == LIVE_STORE,
        };
        Some(flow_menu::row_menu(&ctx, cx))
    }

    /// The empty state's `curl -x …` example, while it shows.
    pub fn waiting_command(&self) -> Option<String> {
        (self.error.is_none() && self.total == 0).then(|| self.curl_example())
    }

    fn curl_example(&self) -> String {
        format!("curl -x http://{} http://example.com/", self.proxy_addr)
    }

    /// The proxy's address changed (the toolbar's status was read again).
    pub fn set_proxy_addr(&mut self, addr: SharedString, cx: &mut Context<Self>) {
        if addr != self.proxy_addr {
            self.proxy_addr = addr;
            self.update_overlay(cx);
        }
    }

    fn update_overlay(&mut self, cx: &mut Context<Self>) {
        let len = self.grid.read(cx).len();
        let overlay = if let Some(err) = &self.error {
            Overlay::Error(err.clone())
        } else if len > 0 {
            Overlay::None
        } else if self.deep.is_some_and(|d| d.running) {
            Overlay::Searching
        } else if self.total > 0 {
            Overlay::NoMatch
        } else {
            Overlay::Waiting {
                command: self.curl_example().into(),
            }
        };
        self.grid.update(cx, |g, cx| g.set_overlay(overlay, cx));
    }

    /// The frame with the new filter's rows was painted.
    fn painted(&mut self, at: Instant, cx: &mut Context<Self>) {
        let Some(p) = self.pending_filter.take() else { return };
        let timing = FilterTiming {
            engine_ms: p.engine_ms,
            end_to_end_ms: at.duration_since(p.started).as_secs_f64() * 1000.0,
            rows: p.rows,
        };
        if crate::dev_env::enabled() {
            eprintln!(
                "filter: engine {:.2} ms, end to end {:.1} ms ({} rows)",
                timing.engine_ms, timing.end_to_end_ms, timing.rows
            );
        }
        self.filter_timing = Some(timing);
        cx.notify();
    }
}

impl Render for FlowTable {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // After a filter change, a zero-size canvas painted in the same frame
        // as the new rows (after them) times the change end to end.
        let probe = self.pending_filter.as_ref().filter(|p| p.ready).map(|_| {
            let weak = cx.weak_entity();
            let painted = Rc::new(Cell::new(false));
            canvas(
                |_, _, _| {},
                move |_, _, _, cx| {
                    if painted.replace(true) {
                        return;
                    }
                    let at = Instant::now();
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |t, cx| t.painted(at, cx));
                    });
                },
            )
            .absolute()
            .size_0()
        });
        div().size_full().relative().child(self.grid.clone()).children(probe)
    }
}
