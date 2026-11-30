use super::*;
use crate::broker::{Call, Mention};

impl App {
    pub(super) fn header(&mut self, ctx: &egui::Context) {
        let colors = Palette::get(ctx);
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(colors.panel)
                    .inner_margin(egui::Margin::symmetric(14, 7))
                    .stroke(egui::Stroke::new(1.0_f32, colors.line)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().button_padding = egui::vec2(8., 3.);
                    ui.menu_button(
                        RichText::new("feedr")
                            .size(22.)
                            .strong()
                            .color(colors.accent),
                        |ui| {
                            if ui.button("Settings…").clicked() {
                                self.retention_draft = Some(self.snapshot.retention);
                                ui.close();
                            }
                            if ui.button("Agent setup…").clicked() {
                                self.show_help = true;
                                ui.close();
                            }
                            if ui.button("Install CLI…").clicked() {
                                self.setup.cli_open = true;
                                ui.close();
                            }
                        },
                    );
                    self.updates.button(ui);
                    let search_width = (ui.available_width() - 420.).clamp(120., 360.);
                    let search = ui.add(
                        egui::TextEdit::singleline(&mut self.query.search)
                            .hint_text("Search all feed columns…")
                            .desired_width(search_width)
                            .margin(egui::Margin::symmetric(8, 4)),
                    );
                    if self.search_focus {
                        search.request_focus();
                        self.search_focus = false;
                    }
                    if search.changed() {
                        self.send_query();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("?")
                            .on_hover_text("Agent publishing setup and MCP configuration")
                            .clicked()
                        {
                            self.show_help = !self.show_help;
                        }
                        if ui
                            .button(if self.snapshot.discovery.enabled {
                                "Discovery on"
                            } else {
                                "Discovery off"
                            })
                            .clicked()
                        {
                            self.show_discovery = !self.show_discovery;
                        }
                        let connected = self
                            .snapshot
                            .connections
                            .iter()
                            .filter(|s| s.connected)
                            .count();
                        if ui
                            .button(
                                RichText::new(if connected > 0 {
                                    format!("Herdr connected ({connected})")
                                } else {
                                    "Standalone".into()
                                })
                                .color(if connected > 0 {
                                    colors.success
                                } else {
                                    colors.muted
                                }),
                            )
                            .clicked()
                        {
                            self.connections = !self.connections;
                        }
                    });
                });
            });
    }
    pub(super) fn sidebar(&mut self, ctx: &egui::Context) {
        let colors = Palette::get(ctx);
        let active_session = self.active_session().map(str::to_owned);
        egui::SidePanel::left("sessions")
            .exact_width(224.)
            .frame(
                egui::Frame::new()
                    .fill(colors.panel)
                    .inner_margin(egui::Margin {
                        left: 10,
                        right: 10,
                        top: 12,
                        bottom: 12,
                    }),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Agent sessions")
                        .color(colors.muted)
                        .size(12.),
                );
                ui.add_space(4.);
                let previous_view = self.session_view;
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut self.session_view,
                        session_list::View::Priority,
                        RichText::new("Priority").size(12.),
                    )
                    .on_hover_text("Blocked, done, working, idle; newest state changes first");
                    ui.selectable_value(
                        &mut self.session_view,
                        session_list::View::Grouped,
                        RichText::new("Grouped").size(12.),
                    )
                    .on_hover_text("Herdr workspace and pane order");
                });
                if previous_view != self.session_view {
                    self.reveal_session = active_session.clone();
                }
                let mut sessions: Vec<_> = self
                    .snapshot
                    .sessions
                    .iter()
                    .filter(|s| session_list::visible(s))
                    .cloned()
                    .collect();
                session_list::sort(&mut sessions, self.session_view);
                egui::ScrollArea::vertical()
                    .id_salt(("session_scroll", self.session_view))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        let mut previous_group = None;
                        for session in &sessions {
                            let group = session_list::group(session);
                            if self.session_view == session_list::View::Grouped
                                && previous_group != Some(group)
                            {
                                if previous_group.is_some() {
                                    ui.add_space(5.);
                                }
                                if group == session_list::Group::Saved {
                                    ui.label(
                                        RichText::new(session_list::group_label(session))
                                            .size(11.)
                                            .color(colors.muted),
                                    );
                                }
                                previous_group = Some(group);
                            }
                            ui.push_id(&session.id, |ui| {
                                let active = active_session.as_deref() == Some(&session.id);
                                let filtered = self.columns.active.as_ref()
                                    == Some(&FeedTarget::Session(session.id.clone()));
                                let highlighted = active || filtered;
                                let herdr_focused = self.snapshot.herdr_focused_session.as_deref()
                                    == Some(session.id.as_str());
                                let color =
                                    session_color::resolve(&session.id, &self.session_colors);
                                let response = session_list::row(
                                    ui,
                                    session,
                                    color,
                                    highlighted,
                                    herdr_focused,
                                    now(),
                                );
                                #[cfg(test)]
                                ctx.data_mut(|data| {
                                    data.insert_temp(
                                        egui::Id::new(("session-row-rect", &session.id)),
                                        response.rect,
                                    )
                                });
                                if self.reveal_session.as_deref() == Some(&session.id) {
                                    response.scroll_to_me(Some(egui::Align::Center));
                                    self.reveal_session = None;
                                }
                                response.context_menu(|ui| {
                                    if ui.button("Add Feed Column").clicked() {
                                        self.open_feed(FeedTarget::Session(session.id.clone()));
                                        ui.close();
                                    }
                                    ui.separator();
                                    ui.label(
                                        RichText::new("Session color")
                                            .color(colors.muted)
                                            .size(12.),
                                    );
                                    for choice in session_color::PALETTE {
                                        if ui
                                            .selectable_label(
                                                color.id == choice.id,
                                                RichText::new(format!("●  {}", choice.name))
                                                    .color(choice.swatch(ctx.theme()).accent),
                                            )
                                            .clicked()
                                        {
                                            self.session_colors
                                                .insert(session.id.clone(), choice.id.into());
                                            ui.close();
                                        }
                                    }
                                    ui.separator();
                                    if ui
                                        .add_enabled(
                                            self.session_colors.contains_key(&session.id),
                                            egui::Button::new("Use automatic color"),
                                        )
                                        .clicked()
                                    {
                                        self.session_colors.remove(&session.id);
                                        ui.close();
                                    }
                                });
                                if response
                                    .on_hover_ui(|ui| {
                                        ui.set_max_width(320.);
                                        ui.label(
                                            RichText::new(session_list::name(session)).strong(),
                                        );
                                        if session.context.label != session_list::name(session) {
                                            ui.add(egui::Label::new(&session.context.label).wrap());
                                        }
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&session.context.cwd)
                                                    .small()
                                                    .color(colors.muted),
                                            )
                                            .wrap(),
                                        );
                                        ui.label(format!(
                                            "{} · {}",
                                            session_list::status_label(session),
                                            session_list::agent(session)
                                        ));
                                        if herdr_focused {
                                            ui.label(
                                                RichText::new("Focused in herdr")
                                                    .small()
                                                    .color(colors.accent),
                                            );
                                        }
                                        ui.label(
                                            RichText::new(if session.last_activity_at.is_some() {
                                                format!(
                                                    "Last observed activity {}",
                                                    session_list::recency(
                                                        session.last_activity_at,
                                                        now()
                                                    )
                                                )
                                            } else {
                                                "No activity timestamp observed yet".into()
                                            })
                                            .small()
                                            .color(colors.muted),
                                        );
                                    })
                                    .clicked()
                                {
                                    self.focus_sidebar_session(&session.id);
                                }
                            });
                        }
                    });
            });
    }
    pub(super) fn add_feed_button(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("+", |ui| {
            ui.set_max_width(420.);
            if ui.button("All sessions").clicked() {
                self.open_feed(FeedTarget::All);
                ui.close();
            }
            ui.separator();
            let mut sessions = self.snapshot.sessions.clone();
            session_list::sort(&mut sessions, self.session_view);
            egui::ScrollArea::vertical()
                .max_height(400.)
                .show(ui, |ui| {
                    for session in sessions {
                        if session.context.agent == "Shell" {
                            continue;
                        }
                        let target = FeedTarget::Session(session.id.clone());
                        let open = self.columns.order.contains(&target);
                        if ui
                            .add(
                                egui::Button::new(target.title(&self.snapshot.sessions))
                                    .selected(open)
                                    .truncate(),
                            )
                            .on_hover_text(&session.context.label)
                            .clicked()
                        {
                            self.open_feed(target);
                            ui.close();
                        }
                    }
                });
        })
        .response
        .on_hover_text("Add feed column");
    }
    pub(super) fn feed(&mut self, ctx: &egui::Context) {
        let colors = Palette::get(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(colors.paper).inner_margin(8))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for kind in std::iter::once("All").chain(type_filters::TYPES) {
                        let selected = type_filters::selected(&self.query, kind);
                        let response = ui.selectable_label(selected, type_filters::label(kind)).on_hover_text(match kind {
                            "All" => "Clear type filters and show all resources",
                            "Web" => "Local HTML files and web links",
                            _ => "Toggle this type; select several to combine them",
                        });
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("resource-type-filter", kind)), response.rect));
                        if response.clicked() {
                            type_filters::toggle(&mut self.query, kind);
                            self.send_type_query();
                        }
                    }
                    // The right-aligned controls form one group. Move it to
                    // the next row before it can overlap the last type filter.
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let labels_width: f32 = ui.fonts_mut(|fonts| {
                        ["Newest left", "View", "+"]
                            .into_iter()
                            .map(|label| fonts.layout_no_wrap(label.into(), font.clone(), colors.ink).size().x)
                            .sum()
                    });
                    let controls_width = labels_width
                        + 6. * ui.spacing().button_padding.x
                        + 2. * ui.spacing().item_spacing.x;
                    if ui.available_size_before_wrap().x < controls_width {
                        ui.end_row();
                    }
                    let controls = egui::Layout::right_to_left(egui::Align::Center)
                        .with_main_wrap(true);
                    ui.with_layout(controls, |ui| {
                        self.add_feed_button(ui);
                        ui.menu_button("View", |ui| {
                            let mut show = !self.query.available_only;
                            if ui.checkbox(&mut show, "Show unavailable files").changed() {
                                self.query.available_only = !show;
                                self.send_query();
                            }
                        });
                        let toggle = ui.selectable_label(self.columns.newest_first, "Newest left")
                            .on_hover_text("Order columns by recent activity, keeping the session selected from the sidebar first. Turn this off to restore your manual order.");
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("newest-columns-toggle"), toggle.rect));
                        if toggle.clicked() {
                            self.columns.toggle_newest_first();
                            self.reveal_column = self.columns.display_order(&self.snapshot.sessions).first().cloned();
                        }
                    });
                });
                if let Some(error) = self.error.clone().or_else(|| self.feed_error.clone()) {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(colors.error, error);
                        if ui.small_button("Dismiss").clicked() {
                            self.error = None;
                            self.feed_error = None;
                        }
                    });
                }
                ui.add_space(6.);
                if self.columns.order.is_empty() {
                    ui.add_space(60.);
                    ui.heading("Choose a feed to keep within reach.");
                    ui.label("Use + above or right-click a session to add a feed column.");
                    if ui.button("Add All sessions feed").clicked() {
                        self.open_feed(FeedTarget::All);
                    }
                    return;
                }
                // Keep drop targets still under the pointer during a drag.
                let order = if self.dragging_column.is_some()
                    && self.displayed_columns.len() == self.columns.order.len()
                    && self.displayed_columns.iter().all(|t| self.columns.order.contains(t))
                {
                    self.displayed_columns.clone()
                } else {
                    self.columns.display_order(&self.snapshot.sessions)
                };
                let follow_latest = self.columns.newest_first
                    && self.displayed_columns.first() != order.first()
                    && self.dragging_column.is_none()
                    && self.reveal_column.is_none();
                self.displayed_columns = order.clone();
                // Fit two or three readable columns; overflow horizontally at narrow widths.
                let gap = 8.;
                let width = ((ui.available_width() - gap * (order.len() - 1) as f32)
                    / order.len() as f32)
                    .max(340.);
                let height = ui.available_height() - 14.;
                let reveal_first = self.reveal_column.is_some()
                    && self.reveal_column.as_ref() == order.first();
                if follow_latest || reveal_first {
                    // Reset any pending horizontal animation or momentum as well as the offset.
                    let id = ui.make_persistent_id(egui::Id::new("feed_columns_scroll"));
                    egui::scroll_area::State::default().store(ctx, id);
                }
                if reveal_first {
                    self.reveal_column = None;
                }
                let scroll = egui::ScrollArea::horizontal()
                    .id_salt("feed_columns_scroll")
                    .auto_shrink([false, false]);
                let _columns_scroll = scroll.show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.horizontal_top(|ui| {
                            let mut moved = None;
                            let mut closed = None;
                            let mut drop_targets = Vec::new();
                            for target in &order {
                                ui.push_id(target, |ui| {
                                    let (rect, close) =
                                        self.feed_column(ui, target, width, height);
                                    drop_targets.push((target.clone(), rect));
                                    if close {
                                        closed = Some(target.clone());
                                    }
                                });
                            }
                            // Track the press origin as well as release: fast drags can
                            // finish before egui reports a separate drag-start frame.
                            if ui.input(|input| input.pointer.primary_released()) {
                                if let Some((source, origin)) = self.dragging_column.take()
                                    && let Some(pointer) = ui.ctx().pointer_interact_pos()
                                    && pointer.distance(origin) > 6.
                                    && let Some((destination, rect)) = drop_targets
                                        .into_iter()
                                        .find(|(_, rect)| rect.contains(pointer))
                                {
                                    moved =
                                        Some((source, destination, pointer.x > rect.center().x));
                                }
                            } else if !ui.input(|input| input.pointer.primary_down()) {
                                self.dragging_column = None;
                            }
                            if let Some((source, destination, after)) = moved {
                                self.columns.drag_to(&order, &source, &destination, after);
                            }
                            if let Some(target) = closed {
                                self.close_feed(&target);
                            }
                        });
                    });
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("feed-columns-scroll-state"),
                    (_columns_scroll.id, _columns_scroll.state.offset.x)));
            });
    }
    pub(super) fn feed_column(
        &mut self,
        ui: &mut egui::Ui,
        target: &FeedTarget,
        width: f32,
        height: f32,
    ) -> (egui::Rect, bool) {
        let colors = Palette::get(ui.ctx());
        let mut closed = false;
        let column = ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let color = target
                    .session_id()
                    .map(|id| session_color::resolve(id, &self.session_colors).swatch(ui.ctx().theme()));
                let accent = color.map_or(colors.muted, |c| c.accent);
                let background = color.map_or(colors.panel, |c| c.background);
                let active = self.columns.active.as_ref() == Some(target);
                let herdr_focused = target.session_id().is_some_and(|id| {
                    self.snapshot.herdr_focused_session.as_deref() == Some(id)
                });
                let (header_fill, header_stroke) = if herdr_focused {
                    (color.map_or(colors.hover, |c| c.highlighted()), colors.accent)
                } else {
                    (background, if active { accent } else { background })
                };
                let (total, unread, filter_pending) = self
                    .feeds
                    .get(target)
                    .map(|feed| (feed.snapshot.total, feed.snapshot.unread, feed.filter_pending))
                    .unwrap_or_default();
                egui::Frame::new()
                    .fill(background)
                    .corner_radius(3)
                    .inner_margin(egui::Margin::symmetric(4, 0))
                    .show(ui, |ui| {
                        ui.set_width(width - 8.);
                        ui.set_min_height(height);
                        ui.spacing_mut().item_spacing = egui::vec2(4., 2.);
                        let header = egui::Frame::new()
                            .fill(header_fill)
                            .stroke(egui::Stroke::new(1.0_f32, header_stroke))
                            .corner_radius(4)
                            .inner_margin(egui::Margin::symmetric(3, 1))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 4.;
                                ui.spacing_mut().button_padding.y = 2.;
                                ui.horizontal(|ui| {
                                    let label = target.title(&self.snapshot.sessions);
                                    let compact = target.compact_title(
                                        &self.snapshot.sessions,
                                        ((ui.available_width() - 110.) / 8.).max(12.) as usize,
                                    );
                                    let count = if filter_pending { "…".into() } else { total.to_string() };
                                    let count_width = count.len() as f32 * 7. + 6.;
                                    let focus_width = if herdr_focused { 12. } else { 0. };
                                    let handle = line_action(
                                        ui,
                                        RichText::new(&compact).color(accent).size(13.),
                                        ui.available_width() - 34. - count_width - focus_width,
                                        22.,
                                        24.,
                                        egui::Sense::click_and_drag(),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::Grab)
                                    .on_hover_text(format!(
                                        "{label}{}\nDrag to rearrange feed columns and use manual ordering",
                                        if herdr_focused { "\nFocused in herdr" } else { "" }
                                    ));
                                    for x in [8., 12.] {
                                        for y in [-4., 0., 4.] {
                                            ui.painter().circle_filled(
                                                egui::pos2(
                                                    handle.rect.left() + x,
                                                    handle.rect.center().y + y,
                                                ),
                                                1.,
                                                accent,
                                            );
                                        }
                                    }
                                    handle.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Button,
                                            true,
                                            if herdr_focused { format!("{label} · Focused in herdr") } else { label.clone() },
                                        )
                                    });
                                    // Inspect the press event's position, even if a fast native
                                    // gesture delivers press, movement and release together.
                                    let press = ui.input(|input| {
                                        input.events.iter().find_map(|event| match event {
                                            egui::Event::PointerButton {
                                                pos,
                                                button: egui::PointerButton::Primary,
                                                pressed: true,
                                                ..
                                            } => Some(*pos),
                                            _ => None,
                                        })
                                    });
                                    if let Some(origin) = press
                                        && handle.rect.contains(origin)
                                        && ui.clip_rect().contains(origin)
                                        && ui.ctx().layer_id_at(origin) == Some(ui.layer_id())
                                    {
                                        self.dragging_column = Some((target.clone(), origin));
                                        self.columns.active = Some(target.clone());
                                    }
                                    if handle.clicked() {
                                        self.columns.active = Some(target.clone());
                                    }
                                    if herdr_focused {
                                        let (rect, response) = ui.allocate_exact_size(
                                            egui::vec2(8., 22.), egui::Sense::hover(),
                                        );
                                        ui.painter().circle_filled(rect.center(), 2.5, colors.accent);
                                        response.on_hover_text("Focused in herdr");
                                    }
                                    ui.label(RichText::new(count).size(11.).color(colors.muted))
                                        .on_hover_text(if filter_pending { "Updating filter".into() } else { format!("{total} posts / {unread} unread") });
                                    if ui
                                        .add_sized([25., 22.], egui::Button::new("×").frame(false))
                                        .on_hover_text(format!("Close {label} feed column"))
                                        .clicked()
                                    {
                                        closed = true;
                                    }
                                });
                            });
                        if self.reveal_column.as_ref() == Some(target) {
                            header.response.scroll_to_me(Some(egui::Align::Center));
                            self.reveal_column = None;
                        }
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(
                                egui::Id::new(("feed-column-rect", &target)),
                                header.response.rect,
                            )
                        });
                        if let Some((source, origin)) = &self.dragging_column
                            && let Some(pointer) = ui.ctx().pointer_interact_pos()
                            && pointer.distance(*origin) > 6.
                        {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                            if source != target && header.response.rect.contains(pointer) {
                                let x = if pointer.x > header.response.rect.center().x {
                                    header.response.rect.right()
                                } else {
                                    header.response.rect.left()
                                };
                                ui.painter().vline(
                                    x,
                                    header.response.rect.y_range(),
                                    egui::Stroke::new(3.0_f32, accent),
                                );
                            }
                        }
                        let reveal_latest = self
                            .feeds
                            .get_mut(target)
                            .is_some_and(|feed| std::mem::take(&mut feed.reveal_latest));
                        let mut scroll = egui::ScrollArea::vertical()
                            .id_salt("posts")
                            .auto_shrink([false, false])
                            .max_height(ui.available_height());
                        if reveal_latest {
                            scroll = scroll.vertical_scroll_offset(0.);
                        }
                        scroll.show(ui, |ui| {
                            ui.set_width(width - 8.);
                            let Some(feed) = self.feeds.get(target) else {
                                return;
                            };
                            let remaining = feed.snapshot.total.saturating_sub(feed.snapshot.posts.len());
                            let filter_pending = feed.filter_pending;
                            let posts: Vec<_> = feed.snapshot.posts.iter().filter(|post| {
                                !filter_pending || post.matching_items(&self.query).next().is_some()
                            }).cloned().collect();
                            if posts.is_empty() {
                                ui.add_space(24.);
                                ui.label(if filter_pending {
                                    "Updating filter…"
                                } else if self.query.search.is_empty() {
                                    "No resources in this feed yet."
                                } else {
                                    "No matching resources."
                                });
                                if !filter_pending && ui.button("Connect an agent").clicked() {
                                    self.show_help = true;
                                }
                            }
                            for post in posts {
                                self.card(ui, &post, target);
                            }
                            if !filter_pending && remaining > 0
                                && ui
                                    .button(format!("Load more ({remaining} remaining)"))
                                    .clicked()
                            {
                                let feed = self.feeds.get_mut(target).unwrap();
                                feed.limit = (feed.limit.max(200) + 200).min(2000);
                                self.subscribe_columns();
                            }
                        });
                        header.response.rect
                    })
                    .inner
            },
        );
        (column.inner, closed)
    }
    pub(super) fn card(&mut self, ui: &mut egui::Ui, p: &Post, target: &FeedTarget) {
        let colors = Palette::get(ui.ctx());
        for (index, resource) in p.items() {
            if !self
                .query
                .matches_type(resource.map_or(CLIPBOARD_TYPE, Resource::file_type))
            {
                continue;
            }
            let name = resource.map_or(CLIPBOARD_TYPE, |resource| resource.name.as_str());
            let item = resource.map_or(CLIPBOARD_TYPE, |resource| resource.target.as_str());
            ui.push_id((&p.id, index), |ui| {
                let fresh = target
                    .session_id()
                    .is_some_and(|id| self.session_updates.highlighted(id, p, item));
                let color = session_color::resolve(&p.session_id, &self.session_colors)
                    .swatch(ui.ctx().theme());
                let row = egui::Frame::new()
                    .fill(if fresh {
                        color.highlighted()
                    } else {
                        colors.panel
                    })
                    .stroke(if fresh {
                        egui::Stroke::new(1.0_f32, color.accent)
                    } else {
                        egui::Stroke::NONE
                    })
                    .inner_margin(egui::Margin::symmetric(3, 0))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.;
                        ui.spacing_mut().button_padding = egui::vec2(3., 2.);
                        ui.horizontal(|ui| {
                            let options = artifact::RowOptions {
                                width: ui.available_width() - 32.,
                                selected: self.selected.as_deref() == Some(&p.id)
                                    && self.resource == index,
                                render_markdown: self.viewer.render_markdown,
                            };
                            let response = self.artifacts.show(ui, p, resource, index, options);
                            if options.selected
                                && self.reveal_artifact
                                && self.columns.active.as_ref() == Some(target)
                            {
                                response.scroll_to_me(None);
                                self.reveal_artifact = false;
                            }
                            if response.clicked() {
                                self.columns.active = Some(target.clone());
                                self.activate_artifact(p, index);
                                ui.ctx().request_repaint();
                            }
                            if response.secondary_clicked() {
                                self.columns.active = Some(target.clone());
                            }
                            response.context_menu(|ui| self.resource_menu(ui, p, index));
                            let menu = ui.menu_button(
                                RichText::new("···").size(11.).color(colors.muted),
                                |ui| self.resource_menu(ui, p, index),
                            );
                            menu.response.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    true,
                                    format!("Actions for {name}"),
                                )
                            });
                            if menu.response.clicked() {
                                self.columns.active = Some(target.clone());
                            }
                        });
                    });
                if fresh {
                    ui.painter().vline(
                        row.response.rect.left() + 1.,
                        row.response.rect.y_range(),
                        egui::Stroke::new(3.0_f32, color.accent),
                    );
                    row.response.on_hover_text("New in this session update");
                }
            });
        }
    }
    pub(super) fn resource_menu(&mut self, ui: &mut egui::Ui, post: &Post, index: usize) {
        let colors = Palette::get(ui.ctx());
        if let Some(text) = &post.clipboard {
            if ui.button("Open in sidebar").clicked() {
                self.select_resource(post, index);
                ui.close();
            }
            if ui.button("Copy text").clicked() {
                ui.ctx().copy_text(text.clone());
                ui.close();
            }
            self.post_menu(ui, post);
            return;
        }
        let resource = &post.resources[index];
        ui.label(RichText::new(&post.title).size(12.).strong());
        if post.resources.len() > 1 {
            ui.label(
                RichText::new(format!(
                    "Attachment {} of {}",
                    index + 1,
                    post.resources.len()
                ))
                .size(11.)
                .color(colors.muted),
            );
        }
        ui.separator();
        if ui
            .button(if opens_in_sidebar(resource) {
                "Open in sidebar"
            } else {
                "Inspect"
            })
            .clicked()
        {
            self.select_resource(post, index);
            ui.close();
        }
        if ui.button("Open externally").clicked() {
            self.open_externally(post, resource);
            ui.close();
        }
        if resource.kind != ResourceKind::Url && ui.button("Show in folder").clicked() {
            self.action(post, resource, true);
            ui.close();
        }
        if ui.button("Copy location").clicked() {
            ui.ctx().copy_text(resource.target.clone());
            ui.close();
        }
        self.post_menu(ui, post);
    }
    pub(super) fn post_menu(&mut self, ui: &mut egui::Ui, post: &Post) {
        ui.separator();
        if post
            .discovery
            .as_ref()
            .is_some_and(|origin| !origin.accepted)
            && ui.button("Keep mention").clicked()
        {
            let _ = self
                .commands
                .send(Command::Call(Call::DiscoveryKeep(Mention {
                    id: post.id.clone(),
                    expected_revision: post.revision,
                })));
            ui.close();
        }
        if ui
            .button(if post.pinned {
                "Unpin post"
            } else {
                "Pin post"
            })
            .clicked()
        {
            self.edit(post, |u| u.pinned = Some(!post.pinned));
            ui.close();
        }
        let archive = if post.archived {
            "Restore post"
        } else if post
            .discovery
            .as_ref()
            .is_some_and(|origin| !origin.accepted)
        {
            "Dismiss mention"
        } else {
            "Archive post"
        };
        if ui.button(archive).clicked() {
            self.edit(post, |u| u.archived = Some(!post.archived));
            ui.close();
        }
    }
    pub(super) fn open_externally(&mut self, p: &Post, r: &Resource) {
        crate::telemetry::count("opened_externally");
        self.action(p, r, false);
        if !p.read {
            self.edit(p, |u| u.read = Some(true));
        }
    }
    pub(super) fn action(&mut self, p: &Post, r: &Resource, reveal: bool) {
        let result = if reveal {
            crate::telemetry::count("revealed_in_folder");
            platform::reveal(p, r)
        } else {
            platform::open_resource(p, r)
        };
        if let Err(e) = result {
            self.error = Some(e.to_string());
        }
    }
}

fn line_action(
    ui: &mut egui::Ui,
    text: RichText,
    width: f32,
    height: f32,
    inset: f32,
    sense: egui::Sense,
) -> egui::Response {
    let colors = Palette::get(ui.ctx());
    let text: egui::WidgetText = text.into();
    let label = text.text().to_owned();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width.max(0.), height), sense);
    let galley = text.into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        (width - inset).max(0.),
        egui::TextStyle::Button,
    );
    let position = egui::pos2(rect.left() + inset, rect.center().y - galley.size().y / 2.);
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(position, galley, colors.ink);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            3.,
            egui::Stroke::new(1.0_f32, colors.accent),
            egui::StrokeKind::Inside,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &label)
    });
    response
}
