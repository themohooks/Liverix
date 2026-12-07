//! Listening to the air: the encoder sends a copy of the final audio
//! (after mixing and volume, as it goes out) as raw PCM to a local port.
//! [`Monitor`] reads it all the time and hands it to whoever listens
//! (`GET /channels/{id}/monitor.pcm`).
//!
//! The encoder side is queued and drops data rather than wait
//! (`lvx_media::args::encoder`), and this side reads even when nobody
//! listens: a slow or absent listener never holds the broadcast up.

use std::sync::Arc;

use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

/// PCM format of the monitor stream: signed 16-bit little-endian,
/// interleaved stereo.
pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
/// Bytes per sample frame (all channels).
pub const FRAME: usize = 2 * CHANNELS as usize;
/// One chunk: 50 ms.
pub const CHUNK: usize = RATE as usize / 20 * FRAME;
/// Chunks a listener may fall behind before it skips ahead (≈ 2 s).
const BACKLOG: usize = 40;

pub type Chunk = Arc<[u8]>;

pub struct Monitor {
    port: u16,
    tx: broadcast::Sender<Chunk>,
}

impl Monitor {
    /// Listen on a free local port for the life of the channel. Must be
    /// called inside a tokio runtime. `None` when no port could be taken
    /// (the air goes on without monitoring).
    pub fn start(channel: &str) -> Option<Monitor> {
        let std = match std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.set_nonblocking(true).map(|_| l)) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(channel, "air monitor unavailable: {e}");
                return None;
            }
        };
        let port = std.local_addr().ok()?.port();
        let listener = TcpListener::from_std(std).ok()?;
        let (tx, _) = broadcast::channel(BACKLOG);
        tokio::spawn(feed(listener, tx.clone(), channel.to_string()));
        Some(Monitor { port, tx })
    }

    /// Local port the encoder sends to.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Chunks from now on: whole sample frames, [`CHUNK`] bytes each.
    pub fn subscribe(&self) -> broadcast::Receiver<Chunk> {
        self.tx.subscribe()
    }

    pub fn listeners(&self) -> usize {
        self.tx.receiver_count()
    }
}

/// Accept the encoder (again after each restart) and pass its audio on.
async fn feed(listener: TcpListener, tx: broadcast::Sender<Chunk>, channel: String) {
    loop {
        let (mut sock, _) = match listener.accept().await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(channel, "air monitor: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        // one encoder at a time: the next one (a restart) waits in the backlog
        let mut buf = vec![0u8; CHUNK];
        let mut filled = 0;
        loop {
            match sock.read(&mut buf[filled..]).await {
                Ok(0) | Err(_) => break,
                Ok(n) => filled += n,
            }
            if filled == CHUNK {
                // nobody listening: the data is simply dropped
                if tx.receiver_count() > 0 {
                    let _ = tx.send(Arc::from(&buf[..]));
                }
                filled = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn pcm_is_passed_on_in_whole_chunks() {
        let m = Monitor::start("t").unwrap();
        let mut rx = m.subscribe();
        assert_eq!(m.listeners(), 1);
        let mut enc = tokio::net::TcpStream::connect(("127.0.0.1", m.port())).await.unwrap();
        let data: Vec<u8> = (0..CHUNK * 2 + 10).map(|i| i as u8).collect();
        // written in odd pieces, read back in whole chunks
        for part in data.chunks(777) {
            enc.write_all(part).await.unwrap();
        }
        let a = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        let b = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert_eq!(a.len(), CHUNK);
        assert_eq!(&a[..], &data[..CHUNK]);
        assert_eq!(&b[..], &data[CHUNK..CHUNK * 2]);
        assert_eq!(CHUNK % FRAME, 0);
    }

    #[tokio::test]
    async fn the_encoder_may_come_back() {
        let m = Monitor::start("t").unwrap();
        let mut rx = m.subscribe();
        for round in 0..2u8 {
            let mut enc = tokio::net::TcpStream::connect(("127.0.0.1", m.port())).await.unwrap();
            enc.write_all(&vec![round; CHUNK]).await.unwrap();
            let c = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            assert!(c.iter().all(|&x| x == round));
        }
    }
}
