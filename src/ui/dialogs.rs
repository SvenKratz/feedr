use super::*;
use crate::broker::Call;

impl App {
    pub(super) fn configure_discovery(&mut self, config: crate::discovery::Config) {
        self.snapshot.discovery = config.clone();
        let _ = self
            .commands
            .send(Command::Call(Call::DiscoveryConfigure(config)));
    }
    pub(super) fn retention_settings(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.retention_draft else {
            return;
        };
        let options = [
            (Retention::Forever, "Forever"),
            (Retention::Year, "1 year"),
            (Retention::SixMonths, "6 months"),
            (Retention::Days90, "90 days"),
            (Retention::Days30, "30 days"),
            (Retention::Days14, "14 days"),
        ];
        let mut open = true;
        let mut apply = false;
        egui::Window::new("Settings").open(&mut open).default_width(380.).show(ctx, |ui| {
            let mut sync = self.snapshot.clipboard_sync;
            if ui.checkbox(&mut sync.0, "Sync Herdr clipboard").changed() {
                self.snapshot.clipboard_sync = sync;
                let _ = self.commands.send(Command::Call(Call::ClipboardConfigure(sync)));
            }
            ui.label("Save text copied from Herdr panes with the Feedr bridge. Turning this off stops new captures.");
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Keep feed history");
                egui::ComboBox::from_id_salt("retention-policy")
                    .selected_text(options.iter().find(|(policy, _)| *policy == draft).unwrap().1)
                    .show_ui(ui, |ui| {
                        for (policy, label) in options { ui.selectable_value(&mut draft, policy, label); }
                    });
            });
            ui.label("Age is measured from the original post date. Pinned posts are kept.");
            if draft != self.snapshot.retention && draft != Retention::Forever {
                ui.label("Applying this setting permanently removes older unpinned posts from Feedr, including archived posts. Your files stay on disk.");
            }
            apply = ui.add_enabled(draft != self.snapshot.retention, egui::Button::new("Apply")).clicked();
        });
        if apply {
            let _ = self.commands.send(Command::Call(Call::Retention(draft)));
        }
        self.retention_draft = (open && !apply).then_some(draft);
    }
    pub(super) fn discovery_settings(&mut self, ctx: &egui::Context) {
        let colors = Palette::get(ctx);
        if !self.show_discovery {
            return;
        }
        let mut open = self.show_discovery;
        egui::Window::new("Mention discovery").open(&mut open).default_width(440.).show(ctx, |ui| {
            let mut config = self.snapshot.discovery.clone();
            let original = config.clone();
            if ui.checkbox(&mut config.enabled, "Discover mentions in all sessions").changed() {
                config.set_all_sessions(config.enabled);
            }
            ui.label("Choose which resources to surface from agent output.");
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.label(RichText::new("File types").strong());
                if ui.small_button("All").clicked() {config.file_types = crate::discovery::FileType::ALL.to_vec();}
                if ui.small_button("None").clicked() {config.file_types.clear();}
            });
            egui::Grid::new("discovery-file-types").num_columns(3).spacing([18.,9.]).show(ui, |ui| {
                for (index,kind) in crate::discovery::FileType::ALL.into_iter().enumerate() {
                    let mut selected = config.file_types.contains(&kind);
                    if ui.checkbox(&mut selected,kind.label()).on_hover_text(kind.description()).changed() {
                        config.file_types.retain(|existing| *existing != kind);
                        if selected {config.file_types.push(kind);}
                    }
                    if index % 3 == 2 {ui.end_row();}
                }
            });
            ui.add_space(8.);
            ui.label(RichText::new("Kept and pinned items stay visible. Other mentions of excluded types are hidden until re-enabled.").color(colors.muted).size(12.));
            if config.file_types.is_empty() {ui.label("Select a file type to discover mentions.");}
            ui.separator();
            let mut remove = None;
            ui.collapsing(format!("Watched logs ({})",config.logs.len()), |ui| {
                for (index, log) in config.logs.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| { ui.label(&log.path); if ui.small_button("Remove").clicked() {remove = Some(index);} });
                }
                ui.label("Add log sources with feedr discovery watch-log, or send completed messages with feedr discovery ingest.");
            });
            if let Some(index) = remove { config.logs.remove(index); }
            if let Some(error) = &self.snapshot.discovery_error { ui.separator(); ui.colored_label(colors.error, error); }
            if config != original {self.configure_discovery(config);}
        });
        self.show_discovery = open;
    }
    pub(super) fn connections_dialog(&mut self, ctx: &egui::Context) {
        if self.connections && !self.viewer.expanded_preview {
            egui::Window::new("Herdr connections")
                .open(&mut self.connections)
                .show(ctx, |ui| {
                    for c in &self.snapshot.connections {
                        ui.label(
                            RichText::new(if c.connected {
                                "Connected"
                            } else {
                                "Unavailable"
                            })
                            .strong(),
                        );
                        ui.label(&c.socket);
                        ui.label(&c.message);
                        if let Some(at) = c.last_sync_at {
                            ui.label(format!("Last synced {}", age(at).to_lowercase()));
                        }
                        ui.label(if c.subscription_active {
                            "Receiving events"
                        } else {
                            "Polling snapshots"
                        });
                        if let Some(at) = c.last_event_at {
                            ui.label(format!("Last event {}", age(at).to_lowercase()));
                        }
                        ui.label(format!("Reconnects {}", c.reconnect_count));
                        ui.separator();
                    }
                    if ui.button("Refresh feed").clicked() {
                        let _ = self.commands.send(Command::Refresh);
                    }
                });
        }
    }
}
