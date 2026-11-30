use super::*;

pub(super) fn app() -> App {
    let (commands, _) = mpsc::channel();
    let (_, events) = mpsc::channel();
    App {
        setup: setup::Setup::for_test(std::env::temp_dir().join("feedr-test-unused")),
        updates: updates::Updates::new(std::env::temp_dir().join("feedr-test-unused"), false, 0),
        artifacts: artifact::Artifacts::new(),
        _hotkey: None,
        snapshot: Snapshot::default(),
        columns: ColumnLayout::default(),
        displayed_columns: Vec::new(),
        feeds: HashMap::from([(FeedTarget::All, Feed::default())]),
        reveal_column: None,
        dragging_column: None,
        query: FeedQuery::default(),
        commands,
        events,
        stop: Arc::new(AtomicBool::new(false)),
        selected: None,
        reveal_session: None,
        reveal_artifact: false,
        session_colors: HashMap::new(),
        session_view: session_list::View::default(),
        session_updates: session_updates::Updates::default(),
        resource: 0,
        error: None,
        feed_error: None,
        search_focus: false,
        viewer: preview::State::new(true),
        show_help: false,
        retention_draft: None,
        connections: false,
        show_discovery: false,
    }
}
pub(super) fn post() -> Post {
    Post {
        clipboard: None,
        discovery: None,
        id: "post-with-multiple-attachments".into(),
        session_id: "session".into(),
        title: "Deliverables".into(),
        body: String::new(),
        resources: [
            ("/missing/folder", ResourceKind::Folder),
            ("/missing/image.png", ResourceKind::File),
            ("/missing/report.md", ResourceKind::File),
            ("/missing/report.pdf", ResourceKind::File),
            ("/missing/video.mp4", ResourceKind::File),
        ]
        .into_iter()
        .map(|(target, kind)| Resource {
            original: target.into(),
            target: target.into(),
            name: target.rsplit('/').next().unwrap().into(),
            kind,
        })
        .collect(),
        context: Context::default(),
        readiness: "ready".into(),
        revision: 1,
        created_at: now(),
        updated_at: now(),
        pinned: false,
        archived: false,
        read: true,
    }
}
#[test]
fn clicking_images_and_markdown_selects_the_exact_sidebar_attachment() {
    let mut app = app();
    let post = post();
    for index in [1, 2, 3, 4] {
        app.activate_artifact(&post, index);
        assert_eq!(app.selected.as_deref(), Some(post.id.as_str()));
        assert_eq!(app.resource, index);
        // These paths do not exist: routing to the external opener would
        // produce an error instead of selecting the sidebar attachment.
        assert!(app.error.is_none());
    }
}
#[test]
fn clipboard_cards_are_keyboard_accessible_and_open_in_the_sidebar() {
    let mut app = app();
    let mut clipboard = post();
    clipboard.resources.clear();
    clipboard.clipboard = Some("  exact clipboard text\nsecond line".into());
    app.query.kinds = vec![CLIPBOARD_TYPE.into()];
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![clipboard.clone()];
    app.columns.active = Some(FeedTarget::All);
    app.merge_posts();
    app.navigate_artifact(true);
    assert_eq!(app.selected.as_deref(), Some(clipboard.id.as_str()));
    assert!(!app.can_expand_preview());
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| app.detail(ctx));
    assert!(output.shapes.iter().any(|shape| matches!(
        &shape.shape,
        egui::Shape::Text(text) if text.galley.text() == clipboard.clipboard.as_deref().unwrap()
    )));
}
#[test]
fn changing_attachments_keeps_the_markdown_source_preference() {
    let mut app = app();
    let post = post();
    app.viewer.render_markdown = false;
    app.activate_artifact(&post, 2);
    app.activate_artifact(&post, 1);
    app.activate_artifact(&post, 2);
    assert!(!app.viewer.render_markdown);
    assert_eq!(app.resource, 2);
}
#[test]
fn expanded_preview_returns_to_the_same_attachment_before_closing() {
    let mut app = app();
    let post = post();
    app.snapshot.posts = vec![post.clone()];
    for index in [1, 4] {
        app.select_resource(&post, index);
        app.viewer.zoom = 2.;
        app.viewer.media_key = "same-player-key".into();
        app.toggle_expanded_preview();
        assert!(app.viewer.expanded_preview);
        app.dismiss_preview();
        assert!(!app.viewer.expanded_preview);
        assert_eq!(app.selected.as_deref(), Some(post.id.as_str()));
        assert_eq!(app.resource, index);
        assert_eq!(app.viewer.zoom, 2.);
        assert_eq!(app.viewer.media_key, "same-player-key");
        app.dismiss_preview();
        assert!(app.selected.is_none());
        assert!(app.viewer.media_key.is_empty());
    }
    app.select_resource(&post, 2);
    app.toggle_expanded_preview();
    assert!(!app.viewer.expanded_preview);
}
#[test]
fn double_clicking_the_sidebar_image_fills_the_window_and_escape_restores_it() {
    let mut app = app();
    let post = post();
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![post.clone()];
    app.merge_posts();
    app.select_resource(&post, 1);
    let resource = &post.resources[1];
    let ctx = egui::Context::default();
    let image = egui::ColorImage::filled([64, 32], Palette::get(&ctx).accent);
    app.viewer.texture =
        Some(ctx.load_texture("test-image", image.clone(), egui::TextureOptions::LINEAR));
    let texture_id = app.viewer.texture.as_ref().unwrap().id();
    app.viewer.content = Some(Preview::Image(image));
    app.viewer.preview_key = format!(
        "{}:{}:{:?}",
        post.context.host,
        resource.target,
        artifact::stamp(&post, resource)
    );
    let frame = |app: &mut App, time, events| {
        let _ = ctx.run(
            egui::RawInput {
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400., 1000.),
                )),
                events,
                ..Default::default()
            },
            |ctx| eframe::App::update(app, ctx, &mut eframe::Frame::_new_kittest()),
        );
    };
    frame(&mut app, 0., vec![]);
    let rect = ctx.data(|data| {
        data.get_temp::<egui::Rect>(egui::Id::new(("image-preview-rect", false)))
            .unwrap()
    });
    let pos = rect.center();
    for (time, pressed) in [(0.1, true), (0.11, false), (0.2, true), (0.21, false)] {
        frame(
            &mut app,
            time,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    assert!(app.viewer.expanded_preview);
    frame(&mut app, 0.22, vec![]);
    let expanded = ctx.data(|data| {
        data.get_temp::<egui::Rect>(egui::Id::new(("image-preview-rect", true)))
            .unwrap()
    });
    assert!(expanded.width() > rect.width() * 2.);
    assert!(expanded.height() > 620.);
    assert_eq!(app.viewer.texture.as_ref().unwrap().id(), texture_id);
    frame(
        &mut app,
        0.3,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(!app.viewer.expanded_preview);
    assert_eq!(app.selected.as_deref(), Some(post.id.as_str()));
    assert_eq!(app.resource, 1);
}
#[test]
fn dense_row_clicks_open_exact_attachments_and_focus_the_clicked_feed() {
    let mut app = app();
    let post = post();
    let target = FeedTarget::Session(post.session_id.clone());
    let ctx = egui::Context::default();
    let draw = |app: &mut App, events| {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(500., 400.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.card(ui, &post, &target));
            },
        );
    };
    draw(&mut app, vec![]);
    for index in [1, 2, 3, 4, 1] {
        app.columns.active = Some(FeedTarget::All);
        let row = ctx.data(|data| {
            data.get_temp::<egui::Rect>(egui::Id::new(("dense-resource-row", &post.id, index)))
                .unwrap()
        });
        let at = row.left_center() + egui::vec2(16., 0.);
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        draw(
            &mut app,
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(app.selected.as_deref(), Some(post.id.as_str()));
        assert_eq!(app.resource, index);
        assert_eq!(app.columns.active.as_ref(), Some(&target));
        assert!(app.error.is_none());
    }
}
#[test]
fn dense_keyboard_navigation_visits_attachments_before_the_next_post() {
    let mut app = app();
    let mut first = post();
    first.resources.truncate(2);
    let mut second = post();
    second.id = "next-post".into();
    second.resources = vec![second.resources[2].clone()];
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts =
        vec![first.clone(), second.clone()];
    app.merge_posts();
    for (id, index) in [
        (first.id.as_str(), 0),
        (first.id.as_str(), 1),
        (second.id.as_str(), 0),
        (second.id.as_str(), 0),
    ] {
        app.navigate_artifact(true);
        assert_eq!(app.selected.as_deref(), Some(id));
        assert_eq!(app.resource, index);
        assert!(app.reveal_artifact);
    }
    app.navigate_artifact(false);
    assert_eq!(app.selected.as_deref(), Some(first.id.as_str()));
    assert_eq!(app.resource, 1);
}

#[test]
fn availability_changes_preserve_the_selected_resource_identity() {
    let mut app = app();
    let mut post = post();
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![post.clone()];
    app.merge_posts();
    app.select_resource(&post, 2);
    let selected = post.resources[2].target.clone();
    post.resources.remove(0);
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![post.clone()];
    app.merge_posts();
    assert_eq!(app.resource, 1);
    assert_eq!(
        app.snapshot.posts[0].resources[app.resource].target,
        selected
    );
    post.resources.remove(1);
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![post];
    app.merge_posts();
    assert!(app.selected.is_none());
}
#[test]
fn local_html_supports_source_inspection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preview.html");
    let html = "<!doctype html><title>Preview</title>";
    std::fs::write(&path, html).unwrap();
    let post = post();
    let resource = Resource::resolve(
        ResourceInput {
            uri: path.to_string_lossy().into_owned(),
            kind: None,
        },
        &post.context,
    )
    .unwrap();
    assert!(!opens_in_sidebar(&resource));
    assert!(matches!(load_preview(&post, &resource, 320), Preview::Text(source) if source == html));
}

#[test]
fn full_resolution_preserves_native_image_size_instead_of_upscaling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small.png");
    image::RgbaImage::from_pixel(64, 32, image::Rgba([20, 40, 60, 255]))
        .save(&path)
        .unwrap();
    let mut post = post();
    post.resources[1].target = path.to_string_lossy().into_owned();
    let Preview::Image(full) = load_preview(&post, &post.resources[1], 16000) else {
        panic!("Full image did not load")
    };
    assert_eq!(full.size, [64, 32]);
    let Preview::Image(thumbnail) = load_preview(&post, &post.resources[1], 16) else {
        panic!("Thumbnail did not load")
    };
    assert_eq!(thumbnail.size, [16, 8]);
}
#[test]
fn card_selection_tracks_its_session_without_changing_the_feed_filter() {
    let mut app = app();
    let first = post();
    let mut second = post();
    second.id = "another-post".into();
    second.session_id = "another-session".into();
    app.snapshot.posts = vec![first.clone(), second.clone()];

    app.activate_artifact(&first, 1);
    assert_eq!(app.active_session(), Some(first.session_id.as_str()));
    assert_eq!(app.reveal_session.take(), Some(first.session_id.clone()));
    // Changing attachments within the same session must not yank the
    // user's independently scrolled session list back into position.
    app.activate_artifact(&first, 2);
    assert!(app.reveal_session.is_none());

    app.select(second.id.clone());
    assert_eq!(app.active_session(), Some(second.session_id.as_str()));
    assert_eq!(
        app.reveal_session.as_deref(),
        Some(second.session_id.as_str())
    );
    assert!(app.query.session_id.is_none());
    assert_eq!(app.snapshot.posts.len(), 2);

    app.selected = None;
    assert!(app.active_session().is_none());
}
#[test]
fn saved_sidebar_preferences_restore_and_unknown_colors_fall_back() {
    #[derive(Default)]
    struct Storage(HashMap<String, String>);
    impl eframe::Storage for Storage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.into(), value);
        }
        fn flush(&mut self) {}
    }

    let mut app = app();
    app.session_view = session_list::View::Priority;
    app.columns.open(FeedTarget::Session("session".into()));
    app.columns.close(&FeedTarget::All);
    app.columns.newest_first = true;
    app.query.kinds = vec!["Image".into(), "PDF".into()];
    app.session_colors.insert("session".into(), "iris".into());
    app.session_colors
        .insert("other".into(), "unknown-color".into());
    let mut storage = Storage::default();
    assert!(type_filters::restore(Some(&storage)).is_empty());
    eframe::App::save(&mut app, &mut storage);
    assert_eq!(type_filters::restore(Some(&storage)), ["Image", "PDF"]);
    eframe::set_value(
        &mut storage,
        "feedr.resource_types",
        &vec!["Image", "PDF", "Web", "Image", "removed-type"],
    );
    let saved_types = type_filters::restore(Some(&storage));
    assert_eq!(saved_types, ["Image", "PDF", "Web"]);
    assert_eq!(type_filters::label(&saved_types[2]), "HTML");
    let restored: HashMap<String, String> =
        eframe::get_value(&storage, "feedr.session_colors").unwrap();
    assert!(matches!(
        eframe::get_value::<session_list::View>(&storage, "feedr.session_view"),
        Some(session_list::View::Priority)
    ));
    let columns: ColumnLayout = eframe::get_value(&storage, "feedr.columns").unwrap();
    assert_eq!(columns.order, [FeedTarget::Session("session".into())]);
    assert!(columns.newest_first);
    assert_eq!(session_color::resolve("session", &restored).id, "iris");
    assert_eq!(
        session_color::resolve("other", &restored).id,
        session_color::resolve("other", &HashMap::new()).id,
    );
    // An unrelated override cannot reshuffle another session's default.
    assert_eq!(
        session_color::resolve("untouched", &restored).id,
        session_color::resolve("untouched", &HashMap::new()).id,
    );
}

#[test]
fn session_columns_keep_independent_results_and_ignore_stale_filter_responses() {
    let mut app = app();
    let target = FeedTarget::Session("quiet-session".into());
    app.open_feed(target.clone());
    let mut quiet = post();
    quiet.id = "quiet-post".into();
    quiet.session_id = "quiet-session".into();
    let busy = post();
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![busy];
    let (tx, rx) = mpsc::channel();
    app.events = rx;
    let query = app.feeds[&target].query(&app.query, &target);
    let mut stale = query.clone();
    stale.search = "old search".into();
    tx.send(Event::Snapshot(
        target.clone(),
        query,
        Box::new(Snapshot {
            posts: vec![quiet.clone()],
            ..Snapshot::default()
        }),
    ))
    .unwrap();
    tx.send(Event::Snapshot(target.clone(), stale, Box::default()))
        .unwrap();
    app.receive();
    assert_eq!(app.feeds[&target].snapshot.posts[0].id, quiet.id);
    assert_eq!(app.snapshot.posts.len(), 2);
    app.select(quiet.id.clone());
    app.close_feed(&FeedTarget::All);
    assert_eq!(app.selected.as_deref(), Some("quiet-post"));
    assert_eq!(app.snapshot.posts.len(), 1);
    app.close_feed(&target);
    assert!(app.selected.is_none());
    assert!(app.snapshot.posts.is_empty());
}

#[test]
fn incoming_posts_update_every_column_while_preserving_the_selected_preview() {
    let mut app = app();
    let target = FeedTarget::Session("quiet-session".into());
    app.open_feed(target.clone());
    let mut quiet = post();
    quiet.id = "quiet-post".into();
    quiet.session_id = "quiet-session".into();
    app.feeds.get_mut(&target).unwrap().snapshot.posts = vec![quiet.clone()];
    app.feeds.get_mut(&FeedTarget::All).unwrap().snapshot.posts = vec![post()];
    app.merge_posts();
    app.select(quiet.id.clone());
    let mut added = quiet.clone();
    added.id = "new-quiet-post".into();
    quiet.read = true;
    quiet.revision += 1;
    let (tx, rx) = mpsc::channel();
    app.events = rx;
    tx.send(Event::Snapshot(
        target.clone(),
        app.feeds[&target].query(&app.query, &target),
        Box::new(Snapshot {
            total: 2,
            posts: vec![added.clone(), quiet.clone()],
            ..Snapshot::default()
        }),
    ))
    .unwrap();
    tx.send(Event::Snapshot(
        FeedTarget::All,
        app.feeds[&FeedTarget::All].query(&app.query, &FeedTarget::All),
        Box::new(Snapshot {
            total: 2,
            posts: vec![added.clone(), post()],
            ..Snapshot::default()
        }),
    ))
    .unwrap();
    app.receive();
    assert_eq!(app.feeds[&target].snapshot.posts.len(), 2);
    assert!(app.feeds[&target].snapshot.posts[1].read);
    assert_eq!(app.feeds[&FeedTarget::All].snapshot.posts[0].id, added.id);
    assert_eq!(app.selected.as_deref(), Some("quiet-post"));
}

#[test]
fn sidebar_visit_highlights_live_updates_without_acknowledging_the_next_run() {
    let mut app = app();
    let target = FeedTarget::Session("session".into());
    app.open_feed(target.clone());
    let mut old = post();
    old.created_at = 1;
    old.updated_at = 1;
    old.read = true;
    app.session_updates = session_updates::Updates::default();
    app.session_updates
        .open("session", None, std::slice::from_ref(&old), 10);
    let feed = app.feeds.get_mut(&target).unwrap();
    feed.snapshot.posts = vec![old.clone()];
    app.merge_posts();
    app.select(old.id.clone());
    let mut new = old.clone();
    new.id = "new-before-checkmark".into();
    new.created_at = 15;
    new.updated_at = 15;
    let (tx, rx) = mpsc::channel();
    app.events = rx;
    let snapshot = |posts: Vec<Post>| Snapshot {
        total: posts.len(),
        posts,
        ..Snapshot::default()
    };
    let query = app.feeds[&target].query(&app.query, &target);
    tx.send(Event::Snapshot(
        target.clone(),
        query.clone(),
        Box::new(snapshot(vec![new.clone(), old.clone()])),
    ))
    .unwrap();
    app.receive();
    assert_eq!(app.feeds[&target].snapshot.posts.len(), 2);

    app.open_feed(target.clone());
    assert_eq!(app.feeds[&target].snapshot.posts[0].id, new.id);
    assert!(
        app.session_updates
            .highlighted("session", &new, &new.resources[0].target)
    );
    assert!(
        !app.session_updates
            .highlighted("session", &old, &old.resources[0].target)
    );
    // Rendering may consume the scroll request before the new query arrives.
    app.feeds.get_mut(&target).unwrap().reveal_latest = false;
    tx.send(Event::Snapshot(
        target.clone(),
        query.clone(),
        Box::new(snapshot(vec![new.clone(), old.clone()])),
    ))
    .unwrap();
    app.receive();

    let mut next = new.clone();
    next.id = "next-run".into();
    next.created_at = now() + 1000;
    next.updated_at = next.created_at;
    tx.send(Event::Snapshot(
        target.clone(),
        query,
        Box::new(snapshot(vec![next.clone(), new, old])),
    ))
    .unwrap();
    app.receive();
    assert_eq!(app.feeds[&target].snapshot.posts.len(), 3);
    assert!(
        !app.session_updates
            .highlighted("session", &next, &next.resources[0].target)
    );
}

#[test]
fn only_new_attachments_in_the_session_column_receive_the_highlight_tint() {
    let mut app = app();
    let mut p = post();
    p.created_at = 1;
    p.updated_at = 1;
    app.session_updates
        .open("session", None, std::slice::from_ref(&p), 10);
    p.updated_at = 15;
    p.resources.push(Resource {
        original: "/missing/new.md".into(),
        target: "/missing/new.md".into(),
        name: "new.md".into(),
        kind: ResourceKind::File,
    });
    app.session_updates
        .open("session", None, std::slice::from_ref(&p), 20);
    let ctx = egui::Context::default();
    let color = session_color::resolve("session", &app.session_colors)
        .swatch(ctx.theme())
        .highlighted();
    for (target, expected) in [
        (FeedTarget::Session("session".into()), 1),
        (FeedTarget::All, 0),
    ] {
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600., 600.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.card(ui, &p, &target));
            },
        );
        let tinted = output
            .shapes
            .iter()
            .filter(|shape| matches!(&shape.shape,egui::Shape::Rect(rect) if rect.fill==color))
            .count();
        assert_eq!(tinted, expected, "target={target:?}");
    }
}

#[test]
fn newest_left_toggle_reorders_live_columns_and_restores_manual_layout() {
    let mut app = app();
    let a = FeedTarget::Session("a".into());
    let b = FeedTarget::Session("b".into());
    app.open_feed(a.clone());
    app.open_feed(b.clone());
    app.reveal_column = None;
    app.snapshot.sessions = [("a",100),("b",200)].map(|(id,at)| serde_json::from_value(json!({
            "id":id,"context":{},"status":"idle","online":true,"terminal_id":id,"last_activity_at":at
        })).unwrap()).into();
    let mut old = post();
    old.session_id = "a".into();
    app.feeds.get_mut(&a).unwrap().snapshot.posts = vec![old.clone()];
    app.merge_posts();
    app.select_resource(&old, 1);
    app.viewer.zoom = 2.1;
    app.columns.active = Some(a.clone());
    let ctx = egui::Context::default();
    let frame = |app: &mut App, events| {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 800.),
                )),
                events,
                ..Default::default()
            },
            |ctx| app.feed(ctx),
        );
    };
    let click = |app: &mut App| {
        let pos = ctx
            .data(|d| {
                d.get_temp::<egui::Rect>(egui::Id::new("newest-columns-toggle"))
                    .unwrap()
            })
            .center();
        for pressed in [true, false] {
            frame(
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    };
    let left = |target: &FeedTarget| {
        ctx.data(|d| {
            d.get_temp::<egui::Rect>(egui::Id::new(("feed-column-rect", target)))
                .unwrap()
        })
        .left()
    };
    frame(&mut app, vec![]);
    frame(&mut app, vec![]);
    click(&mut app);
    assert!(app.columns.newest_first);
    assert!(left(&b) < left(&a) && left(&a) < left(&FeedTarget::All));
    let (scroll_id, _) = ctx.data(|d| {
        d.get_temp::<(egui::Id, f32)>(egui::Id::new("feed-columns-scroll-state"))
            .unwrap()
    });
    let mut scroll = egui::scroll_area::State::load(&ctx, scroll_id).unwrap();
    scroll.offset.x = 120.;
    scroll.store(&ctx, scroll_id);
    frame(&mut app, vec![]);
    assert!(
        ctx.data(|d| d
            .get_temp::<(egui::Id, f32)>(egui::Id::new("feed-columns-scroll-state"))
            .unwrap()
            .1)
            > 0.
    );
    let (tx, rx) = mpsc::channel();
    app.events = rx;
    let mut sessions = app.snapshot.sessions.clone();
    sessions
        .iter_mut()
        .find(|s| s.id == "a")
        .unwrap()
        .last_activity_at = Some(300);
    tx.send(Event::Snapshot(
        a.clone(),
        app.feeds[&a].query(&app.query, &a),
        Box::new(Snapshot {
            sessions,
            posts: vec![old.clone()],
            ..Default::default()
        }),
    ))
    .unwrap();
    app.receive();
    frame(&mut app, vec![]);
    assert!(left(&a) < left(&b) && left(&b) < left(&FeedTarget::All));
    assert_eq!(
        ctx.data(|d| d
            .get_temp::<(egui::Id, f32)>(egui::Id::new("feed-columns-scroll-state"))
            .unwrap()
            .1),
        0.
    );
    assert_eq!(app.selected.as_deref(), Some(old.id.as_str()));
    assert_eq!(app.resource, 1);
    assert_eq!(app.viewer.zoom, 2.1);
    assert_eq!(app.columns.active, Some(a.clone()));
    click(&mut app);
    assert!(!app.columns.newest_first);
    assert!(left(&FeedTarget::All) < left(&a) && left(&a) < left(&b));
    assert_eq!(app.columns.order, vec![FeedTarget::All, a, b]);
}

#[test]
fn clicking_sidebar_sessions_moves_their_columns_into_view_on_the_far_left() {
    for newest_first in [false, true] {
        let mut app = app();
        let ids: Vec<_> = (0..13).map(|index| format!("session-{index}")).collect();
        app.snapshot.sessions = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                serde_json::from_value(json!({
                    "id": id, "context": {"label": id, "agent": "Codex"},
                    "status": "idle", "online": true, "terminal_id": id,
                    "pane_order": index, "last_activity_at": index
                }))
                .unwrap()
            })
            .collect();
        for id in &ids[..12] {
            app.open_feed(FeedTarget::Session(id.clone()));
        }
        app.reveal_column = None;
        app.columns.newest_first = newest_first;
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 800.));
        let frame = |app: &mut App, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    app.sidebar(ctx);
                    app.feed(ctx);
                },
            );
        };
        let rect = |id| ctx.data(|data| data.get_temp::<egui::Rect>(id).unwrap());
        let scroll_state = || {
            ctx.data(|data| {
                data.get_temp::<(egui::Id, f32)>(egui::Id::new("feed-columns-scroll-state"))
                    .unwrap()
            })
        };
        frame(&mut app, vec![]);
        let (scroll_id, _) = scroll_state();

        for index in [4, 12, 12] {
            let id = &ids[index];
            let target = FeedTarget::Session(id.clone());
            let mut expected = app.columns.order.clone();
            if newest_first {
                if !expected.contains(&target) {
                    expected.push(target.clone());
                }
            } else {
                expected.retain(|column| *column != target);
                expected.insert(0, target.clone());
            }

            let mut scroll = egui::scroll_area::State::load(&ctx, scroll_id).unwrap();
            scroll.offset.x = 950.;
            scroll.store(&ctx, scroll_id);
            frame(&mut app, vec![]);
            assert_eq!(scroll_state().1, 950.);
            let header_id = egui::Id::new(("feed-column-rect", &target));
            if index == 4 {
                assert!(rect(header_id).left() > screen.right());
            }

            let sidebar_row = rect(egui::Id::new(("session-row-rect", id)));
            let pos = sidebar_row.center();
            for pressed in [true, false] {
                frame(
                    &mut app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(app.columns.order, expected);
            assert_eq!(app.displayed_columns.first(), Some(&target));
            assert_eq!(app.displayed_columns.len(), expected.len());
            assert!(
                expected
                    .iter()
                    .all(|column| app.displayed_columns.contains(column))
            );
            assert_eq!(app.columns.active.as_ref(), Some(&target));
            assert_eq!(scroll_state().1, 0.);
            let header = rect(header_id);
            assert!(screen.contains_rect(header));
            assert!((sidebar_row.right()..sidebar_row.right() + 40.).contains(&header.left()));

            app.snapshot.sessions[3].last_activity_at = Some(100);
            frame(&mut app, vec![]);
            assert_eq!(app.displayed_columns.first(), Some(&target));
            assert_eq!(scroll_state().1, 0.);
            if newest_first {
                assert_eq!(
                    app.displayed_columns[1],
                    FeedTarget::Session(ids[3].clone())
                );
            }
        }
        assert_eq!(app.columns.newest_first, newest_first);
    }
}

#[test]
fn herdr_focus_marks_and_reveals_only_the_matching_split_column() {
    let mut app = app();
    let names = ["left", "middle", "right", "closed"];
    let sessions: Vec<Session> = names
        .iter()
        .map(|id| {
            serde_json::from_value(json!({
                "id": id,
                "context": { "agent": "Codex", "label": "Shared workspace", "pane_id": id },
                "status": "idle", "online": true, "terminal_id": id
            }))
            .unwrap()
        })
        .collect();
    app.snapshot.sessions = sessions.clone();
    for id in &names[..3] {
        app.open_feed(FeedTarget::Session((*id).into()));
    }
    let order = app.columns.order.clone();
    app.columns.active = Some(FeedTarget::All);
    app.reveal_column = None;
    let post = post();
    app.selected = Some(post.id.clone());
    app.resource = 1;
    let (tx, rx) = mpsc::channel();
    app.events = rx;
    let ctx = egui::Context::default();
    ctx.style_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 700.));
    let render = |app: &mut App| {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                app.sidebar(ctx);
                app.feed(ctx);
            },
        )
    };
    let rect = |id| ctx.data(|d| d.get_temp::<egui::Rect>(id).unwrap());
    let last_column = egui::Id::new(("feed-column-rect", FeedTarget::Session("right".into())));
    let _ = render(&mut app);
    assert!(rect(last_column).left() > screen.right());

    for id in [Some("right"), Some("left"), Some("closed"), None] {
        tx.send(Event::Snapshot(
            FeedTarget::All,
            Feed::default().query(&app.query, &FeedTarget::All),
            Box::new(Snapshot {
                sessions: sessions.clone(),
                posts: vec![post.clone()],
                herdr_focused_session: id.map(str::to_owned),
                ..Default::default()
            }),
        ))
        .unwrap();
        app.receive();
        // The scroll area commits a new offset after laying out its content.
        let _ = render(&mut app);
        let _ = render(&mut app);
        let output = render(&mut app);
        let marks: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle)
                    if circle.radius == 2.5 && circle.fill == Palette::get(&ctx).accent =>
                {
                    Some(circle.center)
                }
                _ => None,
            })
            .collect();
        if let Some(id) = id {
            assert!(
                marks
                    .iter()
                    .any(|point| rect(egui::Id::new(("session-row-rect", id))).contains(*point))
            );
            if id == "closed" {
                assert_eq!(marks.len(), 1);
            } else {
                let header = rect(egui::Id::new((
                    "feed-column-rect",
                    FeedTarget::Session(id.into()),
                )));
                assert!(
                    screen.contains_rect(header),
                    "focused column {id} must be visible: {header:?} within {screen:?}"
                );
                assert!(marks.iter().any(|point| header.contains(*point)));
                assert_eq!(marks.len(), 2);
            }
        } else {
            assert!(marks.is_empty());
        }
        assert_eq!(app.columns.order, order);
        assert_eq!(app.columns.active, Some(FeedTarget::All));
        assert_eq!(app.selected.as_deref(), Some(post.id.as_str()));
        assert_eq!(app.resource, 1);
    }
}

#[test]
fn feed_toolbar_controls_never_overlap_type_filters() {
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.set_theme(theme);
        for width in (140..=860).step_by(20).chain([1100]) {
            let mut app = app();
            let screen =
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, 800.));
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| app.feed(ctx),
            );
            ctx.data(|data| {
                let toggle = data
                    .get_temp::<egui::Rect>(egui::Id::new("newest-columns-toggle"))
                    .unwrap();
                assert!(screen.contains_rect(toggle), "{theme:?}, width={width}");
                for kind in std::iter::once("All").chain(type_filters::TYPES) {
                    let filter = data
                        .get_temp::<egui::Rect>(egui::Id::new(("resource-type-filter", kind)))
                        .unwrap();
                    assert!(
                        !filter.intersects(toggle),
                        "{theme:?}, width={width}, filter={kind}"
                    );
                }
            });
        }
    }
}

#[test]
fn dragging_the_tab_handle_reorders_the_rendered_columns() {
    for compressed in [false, true] {
        let mut app = app();
        let session = FeedTarget::Session("session".into());
        app.open_feed(session.clone());
        app.reveal_column = None;
        let ctx = egui::Context::default();
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 800.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| app.feed(ctx),
            );
        };
        frame(vec![]);
        frame(vec![]);
        let rect = |target: &FeedTarget| {
            ctx.data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new(("feed-column-rect", target)))
                    .unwrap()
            })
        };
        let from = rect(&session).center();
        let to = rect(&FeedTarget::All).left_center() + egui::vec2(70., 0.);
        let mut press = vec![
            egui::Event::PointerMoved(from),
            egui::Event::PointerButton {
                pos: from,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let release = vec![
            egui::Event::PointerMoved(to),
            egui::Event::PointerButton {
                pos: to,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        if compressed {
            press.extend(release);
            frame(press);
        } else {
            frame(press);
            frame(release);
        }
        assert_eq!(
            app.columns.order,
            [session, FeedTarget::All],
            "compressed={compressed}"
        );
    }
}
