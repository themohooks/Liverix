//! Playing one item: run its decoder and pump the output into the encoder.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex, mpsc, watch};

use lvx_media::process::Decoder;

/// Encoder stdin shared between consecutive items.
pub type SharedStdin = Arc<Mutex<Option<ChildStdin>>>;

/// MPEG-TS packet size: interruptions are aligned to it so the encoder
/// never receives a truncated packet.
const TS_PACKET: u64 = 188;

#[derive(Debug, Clone, PartialEq)]
pub enum PlayOutcome {
    /// Decoder finished normally.
    Completed,
    /// Decoder failed; `bytes` tells whether anything aired.
    Failed { error: String, bytes: u64 },
    /// The encoder went away while feeding.
    EncoderGone,
    /// Stopped on request (skip, interrupt).
    Stopped,
}

/// Handle to a running play task.
#[derive(Clone)]
pub struct PlayHandle {
    stop: Arc<watch::Sender<bool>>,
}

impl PlayHandle {
    /// Ask the task to stop at the next packet boundary (kills the decoder).
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

impl std::fmt::Debug for PlayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlayHandle")
    }
}

/// Spawn the decoder and feed its output to the shared encoder stdin. The
/// outcome is sent to `done` tagged with `generation`. With `stall` set (a
/// live stream), a decoder that sends nothing for that long fails; the
/// first data gets more time, as opening a stream takes a while.
pub fn spawn(
    ffmpeg: String,
    args: Vec<String>,
    label: String,
    sink: SharedStdin,
    generation: u64,
    stall: Option<Duration>,
    done: mpsc::Sender<(u64, PlayOutcome)>,
) -> PlayHandle {
    let (stop, stop_rx) = watch::channel(false);
    tokio::spawn(async move {
        let outcome = feed(&ffmpeg, &args, &label, &sink, stall, stop_rx).await;
        let _ = done.send((generation, outcome)).await;
    });
    PlayHandle { stop: Arc::new(stop) }
}

/// Time allowed for the first data of a stream.
fn first_data(stall: Duration) -> Duration {
    (stall * 3).max(Duration::from_secs(15))
}

async fn feed(
    ffmpeg: &str,
    args: &[String],
    label: &str,
    sink: &SharedStdin,
    stall: Option<Duration>,
    mut stop: watch::Receiver<bool>,
) -> PlayOutcome {
    let mut dec = match Decoder::spawn(ffmpeg, args, label) {
        Ok(d) => d,
        Err(e) => return PlayOutcome::Failed { error: e.to_string(), bytes: 0 },
    };
    let mut guard = sink.lock().await;
    let Some(stdin) = guard.as_mut() else {
        dec.kill().await;
        return PlayOutcome::EncoderGone;
    };
    let packet = TS_PACKET as usize;
    let mut buf = vec![0u8; packet * 1024];
    // bytes of an incomplete packet kept at the start of `buf`: only
    // whole packets go to the encoder, so a stalled or stopped source
    // never leaves half a packet behind
    let mut carry = 0usize;
    let mut total: u64 = 0;
    loop {
        let wait = match stall {
            Some(s) if total == 0 => first_data(s),
            Some(s) => s,
            // tokio clamps a deadline too far ahead
            None => Duration::MAX,
        };
        let n = tokio::select! {
            r = tokio::time::timeout(wait, dec.stdout.read(&mut buf[carry..])) => match r {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return PlayOutcome::Failed { error: e.to_string(), bytes: total },
                Err(_) => {
                    let _ = stdin.flush().await;
                    dec.kill().await;
                    return PlayOutcome::Failed { error: format!("no data for {} s", wait.as_secs()), bytes: total };
                }
            },
            _ = stop.changed() => {
                // complete the current TS packet, then stop
                if carry > 0 {
                    let read = tokio::time::timeout(Duration::from_millis(500), dec.stdout.read_exact(&mut buf[carry..packet])).await;
                    if matches!(read, Ok(Ok(_))) {
                        let _ = stdin.write_all(&buf[..packet]).await;
                    }
                }
                let _ = stdin.flush().await;
                dec.kill().await;
                return PlayOutcome::Stopped;
            }
        };
        let have = carry + n;
        let whole = have - have % packet;
        if whole > 0 && stdin.write_all(&buf[..whole]).await.is_err() {
            dec.kill().await;
            *guard = None;
            return PlayOutcome::EncoderGone;
        }
        buf.copy_within(whole..have, 0);
        carry = have - whole;
        total += n as u64;
    }
    let _ = stdin.flush().await;
    match dec.wait_code().await {
        Ok(0) if total > 0 => PlayOutcome::Completed,
        status => {
            let code = status.map(|c| c.to_string()).unwrap_or_else(|e| e.to_string());
            let detail = dec.error_text().map(|e| format!(": {e}")).unwrap_or_default();
            PlayOutcome::Failed { error: format!("decoder exited with code {code} after {total} bytes{detail}"), bytes: total }
        }
    }
}
