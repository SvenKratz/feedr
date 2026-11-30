use anyhow::Result;
use feedr::{broker::Client, model::*};

pub(super) fn seed(client: &Client) -> Result<()> {
    let dir = client.paths.root.join("demo");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("welcome.md"),
        "# Your resources, within reach\n\nFeedr gives agent outputs a place to land.\n\n## Try the feed\n\n- Select an image to preview it.\n- Open a URL in your browser.\n- Reveal a file in Finder or your file manager.\n- Pin a card and filter by session.\n\n```sh\nfeedr post --title 'A useful result' ./report.md\n```\n\nThese are labeled demo posts, stored locally.\n",
    )?;
    let image = image::RgbImage::from_fn(960, 540, |x, y| {
        let r = 30 + (x * 45 / 960) as u8;
        let g = 55 + (y * 55 / 540) as u8;
        let b = 95 + ((x + y) * 75 / 1500) as u8;
        if (x / 80 + y / 80) % 5 == 0 {
            image::Rgb([r + 50, g + 40, b + 20])
        } else {
            image::Rgb([r, g, b])
        }
    });
    image.save(dir.join("study.png"))?;
    let context = Context {
        agent: "Feedr demo".into(),
        label: "Welcome to Feedr".into(),
        cwd: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    for (key, title, body, uris) in [
        (
            "demo-folder",
            "The workspace behind the result",
            "Jump straight to the files behind a deliverable.",
            vec![dir.to_string_lossy().into_owned()],
        ),
        (
            "demo-web",
            "Herdr's integration reference",
            "A useful link, ready to open in your default browser.",
            vec!["https://herdr.dev/docs/socket-api/".into()],
        ),
        (
            "demo-image",
            "A visual study is ready",
            "Select the image to inspect it inside Feedr.",
            vec!["study.png".into()],
        ),
        (
            "demo-markdown",
            "Everything an agent hands you, in one feed",
            "Open this Markdown guide, then publish a resource from a herdr pane.",
            vec!["welcome.md".into()],
        ),
    ] {
        let input = PostInput {
            title: title.into(),
            body: body.into(),
            resources: uris
                .into_iter()
                .map(|uri| ResourceInput { uri, kind: None })
                .collect(),
            context: Some(context.clone()),
            session_id: None,
            idempotency_key: Some(key.into()),
            readiness: "ready".into(),
        };
        client.post(input)?;
    }
    Ok(())
}
