//! Rendering a saved video.

use std::sync::Arc;

use serde_json::Value;

use lvx_core::project::ChannelData;
use lvx_core::video::VideoProject;

use super::{Assembly, Piece, Request, Source, Work};
use crate::channel::ChannelHandle;
use crate::jobs::JobCtl;

/// What `project` is made of, as the channel is now.
pub fn assembly(data: &ChannelData, root: &std::path::Path, project: &VideoProject) -> Result<Assembly, String> {
    project.check().map_err(|e| e.to_string())?;
    let start = project.start_at(chrono::Local::now().naive_local());
    let plan = project.plan(data, start).map_err(|e| e.to_string())?;
    let mut snap = data.clone();
    snap.graphics = project.graphics(&data.graphics);
    // the video has its own say in what is drawn
    snap.config.graphics.enabled = true;
    if !data.config.graphics.enabled {
        let hidden: Vec<String> = data.graphics.rules.iter().map(|r| r.id.clone()).collect();
        snap.graphics.rules.retain(|r| !hidden.contains(&r.id));
    }
    if project.profile.is_some() {
        snap.config.graphics.profile = project.profile.clone();
    }
    let pieces = plan
        .items
        .iter()
        .enumerate()
        .map(|(index, i)| Piece { source: Source::Item { index, offset_ms: 0 }, start: i.start, duration_ms: i.duration_ms })
        .collect();
    Ok(Assembly {
        data: Arc::new(Assembly::snapshot(&snap, &project.format)),
        root: root.to_path_buf(),
        format: project.format.clone(),
        items: plan.items,
        pieces,
        warnings: plan.warnings.into_iter().map(|w| w.message).collect(),
    })
}

/// Job body.
pub async fn run(h: ChannelHandle, project: VideoProject, ctl: JobCtl) -> Result<Value, String> {
    let root = h.shared.root.clone();
    let a = h.read(|d| assembly(d, &root, &project))?;
    let title = if project.name.trim().is_empty() { project.id.clone() } else { project.name.clone() };
    super::run(h, Request { stem: project.id, title, to_library: project.to_library, work: Work::Render(a) }, ctl).await
}

/// The picture of `project` at `at_ms` with its graphics: a JPEG `width`
/// pixels wide.
pub async fn frame(h: &ChannelHandle, project: &VideoProject, at_ms: i64, width: u32) -> Result<Vec<u8>, String> {
    // a slider asks for many of these: the last one waits for the others
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS.acquire().await.map_err(|e| e.to_string())?;
    let root = h.shared.root.clone();
    let a = h.read(|d| assembly(d, &root, project))?;
    let ff = h.shared.app.ffmpeg.clone();
    let b = a.clone();
    let (piece, offset, png) =
        tokio::task::spawn_blocking(move || overlay(b, at_ms)).await.map_err(|e| format!("graphics: {e}"))?.ok_or("nothing to show")?;
    super::render::still(&a, piece, offset, &png, width, &ff.ffmpeg, &ff.loglevel).await
}

/// The graphics of `project` at `at_ms`, for a preview: PNG with a
/// transparent background. Draws up to that moment like the video itself,
/// from a little before, so that plates are where they will be.
pub fn overlay(a: Assembly, at_ms: i64) -> Option<(usize, i64, Vec<u8>)> {
    let fps = a.data.config.video.fps;
    let frames = a.frames();
    let mut n = ((at_ms.max(0) as f64) * fps / 1000.0) as u64;
    let mut piece = 0;
    while piece + 1 < frames.len() && n >= frames[piece] {
        n -= frames[piece];
        piece += 1;
    }
    n = n.min(frames.get(piece)?.saturating_sub(1));
    let mut p = super::graphics::Painter::new(Arc::new(a));
    let from = n.saturating_sub((fps * 3.0) as u64);
    for k in from..n {
        p.frame(piece, k);
    }
    p.frame(piece, n);
    Some((piece, super::frames_ms(n, fps), p.png()?))
}
