use super::print;
use anyhow::Result;
use serde_json::json;

pub(super) fn run(resource: &std::path::Path) -> Result<()> {
    use feedr::media::{
        self,
        video::{Control, Player},
    };
    use std::{
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };
    let path = resource.canonicalize()?;
    let cancel = AtomicBool::new(false);
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
    {
        let count = media::pdf::pages(&path, &cancel)?;
        let first = media::pdf::render(&path, 1, 1000, &cancel)?;
        let last = media::pdf::render(&path, count, 1000, &cancel)?;
        return print(
            json!({"backend":"poppler", "pages":count,"first_page":first.size,"last_page":last.size}),
        );
    }
    let player = Player::new(&path, eframe::egui::Context::default());
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut first_frame = None;
    let status = loop {
        let (status, frame) = player.receive();
        if let Some(error) = status.error {
            anyhow::bail!("{error}");
        }
        if let Some(frame) = frame {
            first_frame = Some(frame.size);
        }
        if first_frame.is_some() && status.duration > 0. {
            break status;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "Video did not produce a frame and duration"
        );
        std::thread::sleep(Duration::from_millis(30));
    };
    let seek = status.duration * 0.5;
    player.control(Control::Volume(0.));
    player.control(Control::Pause(false));
    player.control(Control::Seek(seek));
    let mut advanced = false;
    while Instant::now() < deadline {
        let (state, frame) = player.receive();
        if let Some(error) = state.error {
            anyhow::bail!("{error}");
        }
        if state.position >= seek - 0.2 && frame.is_some() {
            advanced = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    anyhow::ensure!(advanced, "Video did not seek and render a new frame");
    player.control(Control::Pause(true));
    loop {
        let (state, _) = player.receive();
        if state.paused {
            break;
        }
        anyhow::ensure!(Instant::now() < deadline, "Video did not pause");
        std::thread::sleep(Duration::from_millis(30));
    }
    print(
        json!({"backend":"libmpv-software", "frame":first_frame,"duration":status.duration,"audio_track":status.audio,"seek_and_pause":advanced}),
    )
}
