//! The sidebar and expanded artifact viewer, with a bounded latest-selection loader.
use super::*;
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use std::{
    fs,
    io::Read,
    path::Path,
    sync::{Condvar, Mutex},
};

pub(super) enum Preview {
    Text(String),
    Image(egui::ColorImage),
    Unsupported(String),
    Error(String),
}

pub(super) struct State {
    pub(super) preview_key: String,
    pub(super) preview_rx: Option<mpsc::Receiver<Preview>>,
    pub(super) content: Option<Preview>,
    pub(super) texture: Option<egui::TextureHandle>,
    markdown: CommonMarkCache,
    pub(super) render_markdown: bool,
    pub(super) media: Option<media::Viewer>,
    pub(super) media_key: String,
    pub(super) zoom: f32,
    pub(super) full_resolution: bool,
    pub(super) expanded_preview: bool,
    pub(super) expanded_zoom: f32,
    worker: Worker,
}

impl State {
    pub(super) fn new(render_markdown: bool) -> Self {
        Self {
            preview_key: String::new(),
            preview_rx: None,
            content: None,
            texture: None,
            markdown: CommonMarkCache::default(),
            render_markdown,
            media: None,
            media_key: String::new(),
            zoom: 1.,
            full_resolution: false,
            expanded_preview: false,
            expanded_zoom: 1.,
            worker: Worker::default(),
        }
    }

    fn prepare(&mut self, ctx: &egui::Context, post: &Post, resource: &Resource) {
        let stamp = artifact::stamp(post, resource);
        let key = format!("{}:{}:{stamp:?}", post.context.host, resource.target);
        if key == self.preview_key {
            return;
        }
        self.preview_key = key;
        self.content = None;
        self.texture = None;
        self.markdown = CommonMarkCache::default();
        let (reply, receiver) = mpsc::channel();
        self.preview_rx = Some(receiver);
        self.worker.submit(Job {
            post: post.clone(),
            resource: resource.clone(),
            size: if self.full_resolution { 16000 } else { 2400 },
            ctx: ctx.clone(),
            reply,
            cancel: Arc::new(AtomicBool::new(false)),
        });
    }

    pub(super) fn receive(&mut self, ctx: &egui::Context) {
        if let Some(preview) = self.preview_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            if let Preview::Image(image) = &preview {
                self.texture = Some(ctx.load_texture(
                    self.preview_key.clone(),
                    image.clone(),
                    egui::TextureOptions::LINEAR,
                ));
            }
            self.content = Some(preview);
            self.preview_rx = None;
        }
    }

    pub(super) fn cancel(&mut self) {
        self.preview_rx = None;
        self.preview_key.clear();
        self.worker.cancel();
    }
}

struct Job {
    post: Post,
    resource: Resource,
    size: u32,
    ctx: egui::Context,
    reply: mpsc::Sender<Preview>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Queue {
    pending: Option<Job>,
    active_cancel: Option<Arc<AtomicBool>>,
    closed: bool,
}

#[derive(Default)]
struct Worker(Option<Arc<(Mutex<Queue>, Condvar)>>);

impl Worker {
    fn submit(&mut self, job: Job) {
        let queue = self.0.get_or_insert_with(|| {
            let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
            let worker = queue.clone();
            thread::spawn(move || {
                loop {
                    let guard = worker
                        .0
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let Ok(mut next) = worker
                        .1
                        .wait_while(guard, |q| !q.closed && q.pending.is_none())
                    else {
                        return;
                    };
                    let Some(job) = next.pending.take() else {
                        return;
                    };
                    next.active_cancel = Some(job.cancel.clone());
                    drop(next);
                    let preview =
                        load_preview_cancellable(&job.post, &job.resource, job.size, &job.cancel);
                    let mut state = worker
                        .0
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state
                        .active_cancel
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &job.cancel))
                    {
                        state.active_cancel = None;
                    }
                    drop(state);
                    if !job.cancel.load(Ordering::Relaxed) && job.reply.send(preview).is_ok() {
                        job.ctx.request_repaint();
                    }
                }
            });
            queue
        });
        let mut state = queue
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = state.active_cancel.take() {
            active.store(true, Ordering::Relaxed);
        }
        state.pending = Some(job);
        queue.1.notify_one();
    }

    fn cancel(&self) {
        if let Some(queue) = &self.0 {
            let mut state = queue
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(active) = state.active_cancel.take() {
                active.store(true, Ordering::Relaxed);
            }
            state.pending = None;
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(queue) = &self.0 {
            let mut state = queue
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            if let Some(active) = state.active_cancel.take() {
                active.store(true, Ordering::Relaxed);
            }
            state.pending = None;
            queue.1.notify_one();
        }
    }
}

impl App {
    pub(super) fn prepare_preview(
        &mut self,
        ctx: &egui::Context,
        post: &Post,
        resource: &Resource,
    ) {
        self.viewer.prepare(ctx, post, resource);
    }
    pub(super) fn can_expand_preview(&self) -> bool {
        self.selected
            .as_ref()
            .and_then(|id| self.snapshot.posts.iter().find(|post| &post.id == id))
            .and_then(|post| post.resources.get(self.resource))
            .is_some_and(|resource| matches!(resource.file_type(), "Image" | "Video"))
    }
    pub(super) fn toggle_expanded_preview(&mut self) {
        if self.viewer.expanded_preview {
            self.viewer.expanded_preview = false;
        } else if self.can_expand_preview() {
            self.viewer.expanded_zoom = 1.;
            self.viewer.expanded_preview = true;
        }
    }
    pub(super) fn dismiss_preview(&mut self) {
        if self.viewer.expanded_preview {
            self.viewer.expanded_preview = false;
        } else {
            self.selected = None;
            self.viewer.cancel();
            self.viewer.media = None;
            self.viewer.media_key.clear();
        }
        self.dragging_column = None;
        self.reveal_artifact = false;
    }
    pub(super) fn prepare_selected_viewer(
        &mut self,
        ctx: &egui::Context,
        p: &Post,
        r: &Resource,
    ) -> bool {
        let native_media = matches!(r.file_type(), "PDF" | "Video")
            && p.context.is_local()
            && Path::new(&r.target).is_absolute()
            && Path::new(&r.target).is_file();
        if native_media {
            let stamp = artifact::stamp(p, r);
            let key = format!("{}:{}:{stamp:?}", p.context.host, r.target);
            if key != self.viewer.media_key {
                self.viewer.media = None;
                self.viewer.media_key = key;
                self.viewer.media = Some(if r.file_type() == "PDF" {
                    media::Viewer::Pdf(media::Pdf::new(r.target.clone().into(), ctx.clone()))
                } else {
                    media::Viewer::Video(media::Video::new(Path::new(&r.target), ctx.clone()))
                });
            }
        } else {
            self.viewer.media = None;
            self.viewer.media_key.clear();
            self.prepare_preview(ctx, p, r);
        }
        native_media
    }
    pub(super) fn expanded_viewer(&mut self, ctx: &egui::Context) {
        let colors = Palette::get(ctx);
        let Some(post) = self
            .selected
            .as_ref()
            .and_then(|id| self.snapshot.posts.iter().find(|p| &p.id == id))
            .cloned()
        else {
            return;
        };
        let Some(resource) = post.resources.get(self.resource).cloned() else {
            return;
        };
        let native_media = self.prepare_selected_viewer(ctx, &post, &resource);
        egui::TopBottomPanel::top("expanded-preview-toolbar")
            .frame(
                egui::Frame::new()
                    .fill(colors.panel)
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .stroke(egui::Stroke::new(1.0_f32, colors.line)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .button("Back to feed")
                        .on_hover_text("Return to the sidebar preview (Esc)")
                        .clicked()
                    {
                        self.viewer.expanded_preview = false;
                    }
                    let name = resource_text::tail(ui, &resource.name, 14., ui.available_width());
                    ui.add(egui::Label::new(RichText::new(name).size(14.).strong()).truncate());
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(colors.paper).inner_margin(12))
            .show(ctx, |ui| {
                if native_media {
                    if let Some(viewer) = &mut self.viewer.media
                        && viewer.show(ui)
                    {
                        self.viewer.expanded_preview = false;
                    }
                } else {
                    match &self.viewer.content {
                        Some(Preview::Image(_)) => {
                            if let Some(texture) = &self.viewer.texture {
                                let (response, full_resolution_changed) = media::image_preview(
                                    ui,
                                    texture,
                                    &mut self.viewer.expanded_zoom,
                                    &mut self.viewer.full_resolution,
                                    (&post.id, &resource.target),
                                    true,
                                );
                                if full_resolution_changed {
                                    self.viewer.preview_key.clear();
                                }
                                if response.double_clicked() {
                                    self.viewer.expanded_preview = false;
                                }
                            }
                        }
                        Some(Preview::Error(message)) | Some(Preview::Unsupported(message)) => {
                            ui.colored_label(colors.muted, message);
                        }
                        _ => {
                            ui.spinner();
                            ui.label("Loading preview…");
                        }
                    }
                }
            });
    }
    pub(super) fn clipboard_detail(&mut self, ctx: &egui::Context, post: &Post, text: &str) {
        self.viewer.media = None;
        self.viewer.media_key.clear();
        let colors = Palette::get(ctx);
        egui::SidePanel::right("detail")
            .default_width(430.)
            .min_width(300.)
            .frame(egui::Frame::new().fill(colors.panel).inner_margin(12))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(CLIPBOARD_TYPE);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("×").on_hover_text("Close preview").clicked() {
                            self.dismiss_preview();
                        }
                        if ui.button("Copy text").clicked() {
                            ctx.copy_text(text.to_owned());
                        }
                    });
                });
                ui.label(
                    RichText::new(&post.context.label)
                        .size(11.)
                        .color(colors.muted),
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt(&post.id)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(text).monospace())
                                .wrap()
                                .selectable(true),
                        );
                    });
            });
    }
    pub(super) fn detail(&mut self, ctx: &egui::Context) {
        let colors = Palette::get(ctx);
        let Some(p) = self
            .selected
            .as_ref()
            .and_then(|id| self.snapshot.posts.iter().find(|p| &p.id == id))
            .cloned()
        else {
            return;
        };
        if let Some(text) = &p.clipboard {
            self.clipboard_detail(ctx, &p, text);
            return;
        }
        self.resource = self.resource.min(p.resources.len().saturating_sub(1));
        let Some(r) = p.resources.get(self.resource).cloned() else {
            return;
        };
        let native_media = self.prepare_selected_viewer(ctx, &p, &r);
        egui::SidePanel::right("detail")
            .default_width(430.)
            .min_width(300.)
            .resizable(true)
            .frame(
                egui::Frame::new()
                    .fill(colors.panel)
                    .inner_margin(12)
                    .stroke(egui::Stroke::new(1.0_f32, colors.line)),
            )
            .show(ctx, |ui| {
                let actions = viewer_header::Header {
                    post: &p,
                    resource: &r,
                    index: self.resource,
                    accent: session_color::resolve(&p.session_id, &self.session_colors)
                        .swatch(ctx.theme())
                        .accent,
                    render_markdown: &mut self.viewer.render_markdown,
                    source: match &self.viewer.content {
                        Some(Preview::Text(text)) => Some(text),
                        _ => None,
                    },
                }
                .show(ui);
                if actions.close {
                    self.dismiss_preview();
                    return;
                }
                if let Some(index) = actions.attachment {
                    self.select_resource(&p, index);
                    ctx.request_repaint();
                    return;
                }
                if actions.expand {
                    self.toggle_expanded_preview();
                    ctx.request_repaint();
                }
                if actions.open {
                    self.action(&p, &r, false);
                }
                if actions.reveal {
                    self.action(&p, &r, true);
                }
                if native_media {
                    if let Some(viewer) = &mut self.viewer.media
                        && viewer.show(ui)
                    {
                        self.toggle_expanded_preview();
                        ctx.request_repaint();
                    }
                    return;
                }
                if matches!(self.viewer.content, Some(Preview::Image(_))) {
                    if let Some(texture) = &self.viewer.texture {
                        let (response, full_resolution_changed) = media::image_preview(
                            ui,
                            texture,
                            &mut self.viewer.zoom,
                            &mut self.viewer.full_resolution,
                            (&p.id, &r.target),
                            false,
                        );
                        if full_resolution_changed {
                            self.viewer.preview_key.clear();
                            ctx.request_repaint();
                        }
                        if response.double_clicked() {
                            self.toggle_expanded_preview();
                            ctx.request_repaint();
                        }
                    }
                    return;
                }
                egui::ScrollArea::both()
                    .id_salt((
                        "preview_scroll",
                        &p.id,
                        &r.target,
                        self.viewer.render_markdown,
                    ))
                    .show(ui, |ui| match &self.viewer.content {
                        None => {
                            ui.spinner();
                            ui.label("Loading preview…");
                        }
                        Some(Preview::Text(text)) => {
                            if r.file_type() == "Markdown" && self.viewer.render_markdown {
                                CommonMarkViewer::new()
                                    .default_implicit_uri_scheme(media::markdown_base(&r.target))
                                    .show(ui, &mut self.viewer.markdown, text);
                            } else {
                                ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
                            }
                        }
                        Some(Preview::Image(_)) => {}
                        Some(Preview::Unsupported(message)) => {
                            ui.add_space(22.);
                            ui.label(
                                RichText::new(type_filters::label(r.file_type()))
                                    .size(30.)
                                    .strong(),
                            );
                            ui.label(message);
                        }
                        Some(Preview::Error(message)) => {
                            ui.add_space(22.);
                            ui.colored_label(colors.error, message);
                        }
                    });
            });
    }
}

pub(super) fn load_preview(p: &Post, r: &Resource, image_size: u32) -> Preview {
    load_preview_cancellable(p, r, image_size, &AtomicBool::new(false))
}

fn load_preview_cancellable(
    p: &Post,
    r: &Resource,
    image_size: u32,
    cancel: &AtomicBool,
) -> Preview {
    if cancel.load(Ordering::Relaxed) {
        return Preview::Error("Preview cancelled".into());
    }
    if r.kind == ResourceKind::Url {
        return Preview::Unsupported("Open this link in your default browser.".into());
    }
    if !p.context.is_local() {
        return Preview::Unsupported("This resource lives on another machine. Remote retrieval is not available in this build.".into());
    }
    let path = Path::new(&r.target);
    if !path.is_absolute() {
        return Preview::Error("This mention has no resolved location. Its producer must supply an absolute path or working directory.".into());
    }
    if !path.exists() {
        return Preview::Error("The resource is not available at this location. It may still be being created, have moved, or be on an unmounted drive.".into());
    }
    if path.is_dir() {
        return match fs::read_dir(path) {
            Ok(entries) => {
                let mut names: Vec<_> = entries
                    .take(200)
                    .filter_map(|e| e.ok())
                    .map(|e| {
                        format!(
                            "{}{}",
                            e.file_name().to_string_lossy(),
                            if e.path().is_dir() { "/" } else { "" }
                        )
                    })
                    .collect();
                names.sort();
                Preview::Text(names.join("\n"))
            }
            Err(e) => Preview::Error(e.to_string()),
        };
    }
    if r.file_type() == "Image" {
        let result = (|| -> Result<egui::ColorImage> {
            let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(128 * 1024 * 1024);
            limits.max_image_width = Some(16000);
            limits.max_image_height = Some(16000);
            reader.limits(limits);
            let image = reader.decode()?;
            let image = if image.width() > image_size || image.height() > image_size {
                image.thumbnail(image_size, image_size)
            } else {
                image
            }
            .to_rgba8();
            Ok(egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                image.as_raw(),
            ))
        })();
        return match result {
            Ok(i) => Preview::Image(i),
            Err(e) => Preview::Error(format!("Cannot decode image: {e}")),
        };
    }
    if matches!(r.file_type(), "PDF" | "Video") {
        let result = if r.file_type() == "PDF" {
            crate::media::pdf::render(path, 1, image_size.min(1600), cancel)
        } else {
            crate::media::poster(path, image_size.min(1280), cancel)
        };
        return match result {
            Ok(image) => Preview::Image(image),
            Err(error) => Preview::Error(format!("Preview unavailable: {error:#}")),
        };
    }
    if ["Markdown", "File", "Web"].contains(&r.file_type()) {
        let result = (|| -> Result<String> {
            let mut bytes = Vec::new();
            fs::File::open(path)?
                .take(256 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes.len() <= 256 * 1024,
                "Text preview is limited to 256 KiB; use Open for this file"
            );
            anyhow::ensure!(
                !bytes.contains(&0),
                "Binary file; use Open in its default application"
            );
            Ok(String::from_utf8(bytes)?)
        })();
        return match result {
            Ok(t) => Preview::Text(t),
            Err(e) => Preview::Unsupported(e.to_string()),
        };
    }
    Preview::Unsupported(format!(
        "Built-in {} preview is planned. Use Open to inspect this resource in its default application.",
        r.file_type()
    ))
}

pub(super) fn opens_in_sidebar(resource: &Resource) -> bool {
    matches!(resource.file_type(), "Image" | "Markdown" | "PDF" | "Video")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_preview_worker_signals_in_flight_job() {
        let worker = Worker(Some(Arc::new((
            Mutex::new(Queue {
                pending: None,
                active_cancel: None,
                closed: false,
            }),
            Condvar::new(),
        ))));
        let cancel = Arc::new(AtomicBool::new(false));
        worker.0.as_ref().unwrap().0.lock().unwrap().active_cancel = Some(cancel.clone());
        worker.cancel();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(
            worker
                .0
                .as_ref()
                .unwrap()
                .0
                .lock()
                .unwrap()
                .active_cancel
                .is_none()
        );
    }
}
