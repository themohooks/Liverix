//! Screen graphics of an exported video. Every frame is drawn for its own
//! moment of the video, so the result does not depend on how fast the
//! computer is; the encoder takes frames as it needs them.

use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use lvx_core::graphics::GraphicsConfig;
use lvx_core::rundown::Origin;
use lvx_core::{WallTime, add_ms};
use lvx_gfx::Compositor;

use super::{Assembly, Source, frames_ms};
use crate::channel::gfx::{GfxState, SharedGfx, render_frame, write_frame};
use crate::channel::runtime::program::ProgramLog;
use crate::channel::vars;

/// Videos of plates and web pages are waited for this long.
const PREPARE: Duration = Duration::from_secs(60);

/// Draws the frames of an [`Assembly`] in order.
pub struct Painter {
    a: Arc<Assembly>,
    frames: Vec<u64>,
    state: SharedGfx,
    comp: Compositor,
    version: u64,
    /// The piece the state is set up for.
    piece: Option<usize>,
    pub warnings: Vec<String>,
}

impl Painter {
    pub fn new(a: Arc<Assembly>) -> Self {
        let v = &a.data.config.video;
        Painter {
            frames: a.frames(),
            state: Arc::new(Mutex::new(GfxState::default())),
            comp: Compositor::new(v.width, v.height, GraphicsConfig::default(), &a.root),
            version: 0,
            piece: None,
            warnings: vec![],
            a,
        }
    }

    /// Nothing is drawn anywhere: no need to send frames at all.
    pub fn idle(a: &Assembly) -> bool {
        !a.pieces.iter().any(|p| match p.source {
            Source::Item { index, .. } => {
                let c = config_for(a, index);
                c.rules.iter().any(|r| r.enabled)
            }
            Source::Recorded { .. } => false,
        })
    }

    /// Frame `n` of piece `piece`: straight RGBA.
    pub fn frame(&mut self, piece: usize, n: u64) -> &[u8] {
        let p = &self.a.pieces[piece];
        let Source::Item { index, offset_ms } = p.source else {
            // the recording has its graphics already; what was on screen
            // before it does not come back afterwards
            self.piece = None;
            return self.comp.clear();
        };
        let at = add_ms(p.start, frames_ms(n, self.a.data.config.video.fps));
        if self.piece != Some(piece) {
            let resumed = piece > 0 && self.piece.is_none();
            let began = add_ms(p.start, -offset_ms);
            self.enter(index, began, resumed);
            self.piece = Some(piece);
        }
        render_frame(&self.state, &mut self.comp, &mut self.version, at);
        self.comp.last_frame()
    }

    /// `items[index]` goes on air, as the channel does it.
    fn enter(&mut self, index: usize, began: WallTime, fresh: bool) {
        let a = self.a.clone();
        let data = &a.data;
        if fresh {
            let v = &data.config.video;
            self.comp = Compositor::new(v.width, v.height, GraphicsConfig::default(), &a.root);
            self.version = u64::MAX;
        }
        let item = &a.items[index];
        let upcoming = &a.items[index + 1..];
        let next_program =
            upcoming.iter().find(|i| i.origin == Origin::Main && (item.block_key.is_none() || i.block_key != item.block_key));
        let mut v = vars::build(data, Some(item), upcoming.first(), next_program, &HashMap::new());
        let ahead: Vec<_> = upcoming.iter().take(200).collect();
        vars::rule_next(data, &data.graphics.rules, Some(item), &ahead, &mut v);
        let mut log = ProgramLog::default();
        for i in &a.items[..index] {
            log.aired(i, i.duration_ms);
        }
        let cfg = config_for(&a, index);
        let changed = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.program = Some(log.clock(item, upcoming));
            g.on_air = Some((item.clone(), began));
            g.next_program_start = next_program.map(|p| p.start);
            g.vars = v;
            g.profile = data.config.graphics.profile.clone();
            let changed = g.cfg != cfg || fresh;
            if changed {
                self.comp.set_config(cfg.clone());
                g.cfg = cfg;
                g.cfg_version += 1;
                self.version = g.cfg_version;
            }
            changed
        };
        if changed {
            if self.comp.prepare_video(PREPARE) {
                self.warn("a video of the graphics took too long to read and may be missing");
            }
            if lvx_gfx::preview::has_web(&self.state.lock().unwrap_or_else(|e| e.into_inner()).cfg) {
                self.warn("web elements run in real time: their animation may be off and their sound is not included");
            }
            if let Err(e) = self.comp.prepare_web(Duration::from_secs(20)) {
                self.warn(&format!("web graphics: {e}"));
            }
        }
    }

    /// The last frame.
    pub fn png(&self) -> Option<Vec<u8>> {
        self.comp.png()
    }

    fn warn(&mut self, w: &str) {
        if !self.warnings.iter().any(|x| x == w) {
            self.warnings.push(w.to_string());
        }
    }
}

/// Graphics over `items[index]`: a scene brings its own.
fn config_for(a: &Assembly, index: usize) -> GraphicsConfig {
    let g = &a.data.graphics;
    let media = a.data.library.get(&a.items[index].media);
    match media.and_then(|m| Some((m.id.as_str(), m.scene.as_ref()?))) {
        Some((id, s)) if a.data.config.graphics.enabled => g.with_scene(id, &s.graphics, s.channel_graphics),
        _ => g.clone(),
    }
}

/// Sends the frames to the encoder from a thread of its own.
pub struct Feed {
    pub port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Vec<String>>>,
}

impl Feed {
    pub fn spawn(a: Arc<Assembly>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let handle = std::thread::Builder::new().name("export-gfx".into()).spawn(move || {
            let mut painter = Painter::new(a);
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        serve(&mut painter, stream, &stopped);
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
            painter.warnings
        })?;
        Ok(Feed { port, stop, handle: Some(handle) })
    }

    /// Ends the thread; what went wrong with the graphics.
    pub fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Relaxed);
        match self.handle.take().map(|h| h.join()) {
            Some(Ok(w)) => w,
            Some(Err(_)) => vec!["the graphics broke off".into()],
            None => vec![],
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve(painter: &mut Painter, mut stream: TcpStream, stop: &AtomicBool) {
    // an accepted socket may inherit the listener's mode
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
    for piece in 0..painter.frames.len() {
        for n in 0..painter.frames[piece] {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let frame = painter.frame(piece, n);
            if write_frame(&mut stream, frame, stop).is_err() {
                return;
            }
        }
    }
}
