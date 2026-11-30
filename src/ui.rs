use crate::{broker::Client, model::*, platform};
use anyhow::Result;
use eframe::egui::{self, RichText};
#[cfg(test)]
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

mod artifact;
mod dialogs;
mod feed_view;
mod preview;
use preview::{Preview, load_preview, opens_in_sidebar};
mod feed_columns;
use feed_columns::{Feed, Layout as ColumnLayout, Target as FeedTarget};
mod live;
#[cfg(test)]
mod live_regressions;
mod media;
mod resource_text;
mod session_color;
mod session_list;
mod session_updates;
mod setup;
mod theme;
use theme::Palette;
mod type_filters;
mod updates;
mod viewer_header;

enum Command {
    Call(crate::broker::Call),
    Query(Vec<(FeedTarget, FeedQuery)>),
    Update(UpdateInput),
    Refresh,
    Changed(live::Cursor),
}
enum Event {
    Snapshot(FeedTarget, FeedQuery, Box<Snapshot>),
    SessionSync(Box<Snapshot>),
    Batch(
        Box<crate::store::desktop::Batch>,
        Vec<(FeedTarget, FeedQuery)>,
    ),
    Error(String),
    FeedStatus(Option<String>),
}
pub fn run(client: Client) -> Result<()> {
    let icon = image::load_from_memory(include_bytes!("../packaging/feedr.png"))?.into_rgba8();
    let (width, height) = icon.dimensions();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1260., 820.])
            .with_min_inner_size([800., 560.])
            .with_app_id("dev.feedr.desktop")
            .with_icon(egui::IconData {
                rgba: icon.into_raw(),
                width,
                height,
            }),
        ..Default::default()
    };
    eframe::run_native(
        "Feedr",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, client)))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
struct App {
    setup: setup::Setup,
    updates: updates::Updates,
    artifacts: artifact::Artifacts,
    _hotkey: Option<global_hotkey::GlobalHotKeyManager>,
    snapshot: Snapshot,
    columns: ColumnLayout,
    displayed_columns: Vec<FeedTarget>,
    feeds: HashMap<FeedTarget, Feed>,
    reveal_column: Option<FeedTarget>,
    dragging_column: Option<(FeedTarget, egui::Pos2)>,
    query: FeedQuery,
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
    selected: Option<String>,
    reveal_session: Option<String>,
    reveal_artifact: bool,
    session_colors: HashMap<String, String>,
    session_view: session_list::View,
    session_updates: session_updates::Updates,
    resource: usize,
    error: Option<String>,
    feed_error: Option<String>,
    search_focus: bool,
    viewer: preview::State,
    show_help: bool,
    retention_draft: Option<Retention>,
    connections: bool,
    show_discovery: bool,
}
impl App {
    fn new(cc: &eframe::CreationContext<'_>, client: Client) -> Self {
        let setup = setup::Setup::new(client.paths.root.clone());
        crate::telemetry::start(&client.paths.root, true);
        let ctx = &cc.egui_ctx;
        egui_extras::install_image_loaders(ctx);
        let updates = updates::Updates::new(
            client.paths.root.clone(),
            cc.storage
                .and_then(|s| eframe::get_value(s, "feedr.auto_updates"))
                .unwrap_or(true),
            cc.storage
                .and_then(|s| eframe::get_value(s, "feedr.next_update_check"))
                .unwrap_or(0),
        );
        let render_markdown = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, "feedr.render_markdown"))
            .unwrap_or(true);
        let session_colors = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, "feedr.session_colors"))
            .unwrap_or_default();
        let session_view = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, "feedr.session_view"))
            .unwrap_or_default();
        let session_updates = session_updates::Updates::restore(
            cc.storage
                .and_then(|storage| eframe::get_value(storage, "feedr.session_updates"))
                .unwrap_or_default(),
        );
        let show_unavailable = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, "feedr.show_unavailable"))
            .unwrap_or(false);
        let query = FeedQuery {
            available_only: !show_unavailable,
            kinds: type_filters::restore(cc.storage),
            ..FeedQuery::default()
        };
        let mut columns: ColumnLayout = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, "feedr.columns"))
            .unwrap_or_default();
        columns.normalize();
        let feeds: HashMap<_, _> = columns
            .order
            .iter()
            .cloned()
            .map(|t| (t, Feed::default()))
            .collect();
        let subscriptions: Vec<_> = columns
            .order
            .iter()
            .map(|t| (t.clone(), feeds[t].query(&query, t)))
            .collect();
        theme::install(ctx);
        let hotkey = register_summon(ctx)
            .map_err(|e| eprintln!("Quick summon unavailable: {e:#}"))
            .ok();
        let (tx, rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let context = ctx.clone();
        let wake = tx.clone();
        thread::spawn(move || {
            live::run(client, subscriptions, wake, rx, event_tx, stopping, context)
        });
        Self {
            setup,
            updates,
            artifacts: artifact::Artifacts::new(),
            _hotkey: hotkey,
            snapshot: Snapshot::default(),
            columns,
            displayed_columns: Vec::new(),
            feeds,
            reveal_column: None,
            dragging_column: None,
            query,
            commands: tx,
            events: event_rx,
            stop,
            selected: None,
            reveal_session: None,
            reveal_artifact: false,
            session_colors,
            session_view,
            session_updates,
            resource: 0,
            error: None,
            feed_error: None,
            search_focus: false,
            viewer: preview::State::new(render_markdown),
            show_help: false,
            retention_draft: None,
            connections: false,
            show_discovery: false,
        }
    }
    fn subscribe_columns(&mut self) {
        self.feeds
            .retain(|target, _| self.columns.order.contains(target));
        let queries = self
            .columns
            .order
            .iter()
            .map(|target| {
                let feed = self.feeds.entry(target.clone()).or_default();
                (target.clone(), feed.query(&self.query, target))
            })
            .collect();
        let _ = self.commands.send(Command::Query(queries));
    }
    fn send_query(&mut self) {
        self.clear_selection_for_filter();
        self.feeds.clear();
        self.snapshot.posts.clear();
        self.subscribe_columns();
    }
    fn send_type_query(&mut self) {
        self.clear_selection_for_filter();
        for feed in self.feeds.values_mut() {
            feed.limit = 0;
            feed.filter_pending = true;
        }
        self.subscribe_columns();
    }
    fn clear_selection_for_filter(&mut self) {
        self.viewer.expanded_preview = false;
        self.selected = None;
        self.viewer.media = None;
        self.viewer.media_key.clear();
        self.reveal_session = None;
        self.reveal_artifact = false;
    }
    fn open_feed(&mut self, target: FeedTarget) {
        self.columns.open(target.clone());
        self.visit_feed(target);
    }
    fn focus_sidebar_session(&mut self, id: &str) {
        let target = FeedTarget::Session(id.to_owned());
        self.columns.open_first(target.clone());
        self.visit_feed(target);
    }
    fn visit_feed(&mut self, target: FeedTarget) {
        self.reveal_column = Some(target.clone());
        if let FeedTarget::Session(id) = &target {
            let feed = self.feeds.entry(target.clone()).or_default();
            feed.reveal_latest = true;
            self.session_updates.open(
                id,
                self.snapshot
                    .sessions
                    .iter()
                    .find(|session| &session.id == id),
                &feed.snapshot.posts,
                now(),
            );
            self.merge_posts();
        }
        self.subscribe_columns();
    }
    fn close_feed(&mut self, target: &FeedTarget) {
        self.columns.close(target);
        self.subscribe_columns();
        self.merge_posts();
    }
    fn merge_posts(&mut self) {
        let selected_target = self
            .selected
            .as_ref()
            .and_then(|id| self.snapshot.posts.iter().find(|p| &p.id == id))
            .and_then(|post| post.resources.get(self.resource))
            .map(|resource| resource.target.clone());
        let mut posts: HashMap<String, Post> = HashMap::new();
        for feed in self.feeds.values() {
            for post in &feed.snapshot.posts {
                if posts
                    .get(&post.id)
                    .is_none_or(|old| old.revision < post.revision)
                {
                    posts.insert(post.id.clone(), post.clone());
                }
            }
        }
        self.snapshot.posts = posts.into_values().collect();
        self.snapshot
            .posts
            .sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        if let Some(target) = selected_target {
            if let Some(index) = self
                .selected
                .as_ref()
                .and_then(|id| self.snapshot.posts.iter().find(|p| &p.id == id))
                .and_then(|p| p.resources.iter().position(|r| r.target == target))
            {
                self.resource = index;
            } else {
                self.selected = None;
            }
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|id| !self.snapshot.posts.iter().any(|p| &p.id == id))
        {
            self.selected = None;
        }
    }
    fn edit(&self, p: &Post, change: impl FnOnce(&mut UpdateInput)) {
        let mut u = UpdateInput {
            id: p.id.clone(),
            expected_revision: p.revision,
            title: None,
            body: None,
            resources: None,
            readiness: None,
            pinned: None,
            archived: None,
            read: None,
        };
        change(&mut u);
        if u.pinned == Some(true) {
            crate::telemetry::count("pinned");
        }
        if u.archived == Some(true) {
            crate::telemetry::count("archived");
        }
        let _ = self.commands.send(Command::Update(u));
    }
    fn active_session(&self) -> Option<&str> {
        self.selected.as_ref().and_then(|id| {
            self.snapshot
                .posts
                .iter()
                .find(|p| &p.id == id)
                .map(|p| p.session_id.as_str())
        })
    }
    fn select(&mut self, id: String) {
        self.viewer.expanded_preview = false;
        self.viewer.zoom = 1.;
        self.viewer.full_resolution = false;
        let session = self
            .snapshot
            .posts
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.session_id.clone());
        if self.active_session() != session.as_deref() {
            self.reveal_session = session;
        }
        self.selected = Some(id.clone());
        self.resource = 0;
        self.viewer.cancel();
        crate::telemetry::count("posts_viewed");
        if let Some(p) = self.snapshot.posts.iter().find(|p| p.id == id && !p.read) {
            self.edit(p, |u| u.read = Some(true));
        }
    }
    fn select_resource(&mut self, p: &Post, index: usize) {
        if self.selected.as_deref() != Some(&p.id) || self.resource != index {
            self.select(p.id.clone());
            self.resource = index;
        }
    }
    fn navigate_artifact(&mut self, down: bool) {
        let Some(posts) = self
            .columns
            .active
            .as_ref()
            .and_then(|target| self.feeds.get(target))
            .map(|feed| &feed.snapshot.posts)
        else {
            return;
        };
        let rows: Vec<_> = posts
            .iter()
            .flat_map(|post| {
                post.matching_items(&self.query)
                    .map(move |(index, _)| (post, index))
            })
            .collect();
        let selected = rows.iter().position(|(post, index)| {
            self.selected.as_deref() == Some(&post.id) && self.resource == *index
        });
        let next = if down {
            selected.map_or(0, |index| (index + 1).min(rows.len().saturating_sub(1)))
        } else {
            selected.unwrap_or(1).saturating_sub(1)
        };
        if let Some((post, index)) = rows.get(next) {
            let (post, index) = ((*post).clone(), *index);
            self.select_resource(&post, index);
            self.reveal_artifact = true;
        }
    }
    fn activate_artifact(&mut self, p: &Post, index: usize) {
        if p.clipboard.is_some() {
            self.select_resource(p, index);
            return;
        }
        let Some(resource) = p.resources.get(index) else {
            return;
        };
        if opens_in_sidebar(resource) {
            self.select_resource(p, index);
        } else {
            self.open_externally(p, resource);
        }
    }
    fn receive(&mut self) {
        let mut changed = false;
        let previous_herdr_focus = self.snapshot.herdr_focused_session.clone();
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Error(e) => self.error = Some(e),
                Event::FeedStatus(error) => self.feed_error = error,
                Event::SessionSync(snapshot) => self.receive_metadata(&snapshot),
                Event::Snapshot(target, query, snapshot) => {
                    self.receive_metadata(&snapshot);
                    changed |= self.receive_column(target, query, *snapshot);
                }
                Event::Batch(batch, queries) => {
                    self.receive_metadata(&batch.snapshot);
                    for (target, query, snapshot) in live::expand_batch(*batch, queries) {
                        changed |= self.receive_column(target, query, snapshot);
                    }
                }
            }
        }
        if changed {
            self.merge_posts();
        }
        if self.snapshot.herdr_focused_session != previous_herdr_focus
            && let Some(id) = &self.snapshot.herdr_focused_session
        {
            self.reveal_session = Some(id.clone());
            let target = FeedTarget::Session(id.clone());
            if self.columns.order.contains(&target) {
                self.reveal_column = Some(target);
            }
        }
    }
    fn receive_metadata(&mut self, snapshot: &Snapshot) {
        self.snapshot.sessions.clone_from(&snapshot.sessions);
        self.snapshot.connections.clone_from(&snapshot.connections);
        self.snapshot
            .herdr_focused_session
            .clone_from(&snapshot.herdr_focused_session);
        self.snapshot.discovery.clone_from(&snapshot.discovery);
        self.snapshot
            .discovery_error
            .clone_from(&snapshot.discovery_error);
        self.snapshot.retention = snapshot.retention;
        self.snapshot.clipboard_sync = snapshot.clipboard_sync;
    }
    fn receive_column(&mut self, target: FeedTarget, query: FeedQuery, snapshot: Snapshot) -> bool {
        let Some(feed) = self.feeds.get_mut(&target) else {
            return false;
        };
        if query != feed.query(&self.query, &target) {
            return false;
        }
        // A sidebar visit can reveal the newest batch even with a preview open.
        if let Some(id) = target.session_id() {
            self.session_updates.receive(id, &snapshot.posts);
        }
        let reviewing = target.session_id().is_some_and(|id| {
            let old_ids: HashSet<_> = feed
                .snapshot
                .posts
                .iter()
                .map(|post| post.id.as_str())
                .collect();
            snapshot.posts.iter().any(|post| {
                !old_ids.contains(post.id.as_str())
                    && post
                        .item_targets()
                        .any(|target| self.session_updates.highlighted(id, post, target))
            })
        });
        feed.reveal_latest |= reviewing;
        feed.filter_pending = false;
        feed.snapshot = snapshot;
        true
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "feedr.auto_updates", &self.updates.automatic);
        eframe::set_value(storage, "feedr.next_update_check", &self.updates.next_check);
        eframe::set_value(
            storage,
            "feedr.render_markdown",
            &self.viewer.render_markdown,
        );
        type_filters::save(storage, &self.query);
        eframe::set_value(storage, "feedr.session_colors", &self.session_colors);
        eframe::set_value(storage, "feedr.session_view", &self.session_view);
        eframe::set_value(
            storage,
            "feedr.session_updates",
            &self.session_updates.cursors,
        );
        eframe::set_value(storage, "feedr.columns", &self.columns);
        eframe::set_value(
            storage,
            "feedr.show_unavailable",
            &!self.query.available_only,
        );
    }
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.updates.poll(ctx) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        self.artifacts.receive(ctx);
        // Receive decoded images and upload textures on the GUI thread only.
        self.viewer.receive(ctx);
        self.receive();
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
            self.search_focus = true;
            self.viewer.expanded_preview = false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.dismiss_preview();
        }
        if !self.can_expand_preview() {
            self.viewer.expanded_preview = false;
        }
        if self.selected.is_none() {
            self.viewer.media = None;
            self.viewer.media_key.clear();
        }
        if !self.viewer.expanded_preview && !ctx.wants_keyboard_input() {
            let down =
                ctx.input(|i| i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::J));
            let up =
                ctx.input(|i| i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::K));
            if down || up {
                self.navigate_artifact(down);
            }
            if ctx.input(|i| i.key_pressed(egui::Key::P))
                && let Some(p) = self
                    .selected
                    .as_ref()
                    .and_then(|id| self.snapshot.posts.iter().find(|p| &p.id == id))
            {
                self.edit(p, |u| u.pinned = Some(!p.pinned));
            }
        }
        if self.viewer.expanded_preview {
            self.expanded_viewer(ctx);
        } else {
            self.header(ctx);
            self.retention_settings(ctx);
            self.discovery_settings(ctx);
            self.sidebar(ctx);
            self.detail(ctx);
            self.feed(ctx);
        }
        if !self.viewer.expanded_preview {
            self.setup.show(ctx, &mut self.show_help, &mut self.updates);
        }
        self.updates.show(ctx);
        self.connections_dialog(ctx);
        // Route document links through the same validated resource actions.
        let links = ctx.output_mut(|output| {
            let mut links = Vec::new();
            output.commands.retain(|command| match command {
                egui::OutputCommand::OpenUrl(url) => {
                    links.push(url.url.clone());
                    false
                }
                _ => true,
            });
            links
        });
        for link in links {
            if let Some(post) = self
                .selected
                .as_ref()
                .and_then(|id| self.snapshot.posts.iter().find(|p| &p.id == id))
                .cloned()
            {
                let mut context = post.context.clone();
                if let Some(resource) = post.resources.get(self.resource)
                    && let Some(parent) = Path::new(&resource.target).parent()
                {
                    context.cwd = parent.to_string_lossy().into_owned();
                }
                match Resource::resolve(
                    ResourceInput {
                        uri: link,
                        kind: None,
                    },
                    &context,
                ) {
                    Ok(resource) => self.action(&post, &resource, false),
                    Err(e) => self.error = Some(e.to_string()),
                }
            }
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        crate::telemetry::persist();
    }
}

fn register_summon(ctx: &egui::Context) -> Result<global_hotkey::GlobalHotKeyManager> {
    use global_hotkey::{
        GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
        hotkey::{Code, HotKey, Modifiers},
    };
    let manager = GlobalHotKeyManager::new()?;
    let hotkey = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyF);
    manager.register(hotkey)?;
    let ctx = ctx.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.id == hotkey.id() && event.state == HotKeyState::Pressed {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
    }));
    Ok(manager)
}
fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.into()
    } else {
        format!(
            "{}…",
            text.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}
fn age(timestamp: i64) -> String {
    relative_age(timestamp, unix_millis(), AgeFormat::Compact)
}

#[cfg(test)]
mod tests;
