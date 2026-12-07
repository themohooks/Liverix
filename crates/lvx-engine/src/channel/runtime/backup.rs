//! Keeping a live stream's slot on air when the stream fails: its backup
//! addresses in turn, then the fallback playlist, then the slate, with a
//! periodic check whether the main address is back.

use std::time::{Duration, Instant};

use lvx_core::project::ChannelData;
use lvx_core::rundown::{Origin, RundownItem};
use lvx_core::{Ms, WallTime, add_ms, diff_ms};

use super::super::events::{EventKind, Level};
use super::{OnAir, Runtime, now};

/// A stream that ends this close to the end of its slot simply finished.
const SLOT_END_MS: Ms = 2_000;
/// Time allowed for checking the main address.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// The slot of a failed stream, filled from the fallback playlist (or the
/// slate) until it ends or the stream is back.
#[derive(Debug)]
pub(super) struct Rescue {
    /// The stream whose slot is being filled.
    pub item: RundownItem,
    /// End of the slot.
    pub ends: WallTime,
    /// Next playlist entry.
    pos: usize,
    /// Playlist entries that failed in a row.
    misses: usize,
}

/// Failover state of the channel.
#[derive(Debug, Default)]
pub(super) struct Backup {
    pub rescue: Option<Rescue>,
    /// Check of the main address in progress.
    probe: Option<tokio::task::JoinHandle<bool>>,
    /// When to check the main address next.
    next_check: Option<Instant>,
}

impl Backup {
    fn degraded_since_now(&mut self, retry_secs: u32) {
        if self.next_check.is_none() {
            self.next_check = Some(Instant::now() + Duration::from_secs(u64::from(retry_secs.max(5))));
        }
    }

    fn clear(&mut self) {
        self.rescue = None;
        self.next_check = None;
        if let Some(p) = self.probe.take() {
            p.abort();
        }
    }
}

/// Whether `item` is a live stream (the failover applies to it).
pub(super) fn is_stream(data: &ChannelData, item: &RundownItem) -> bool {
    data.library.get(&item.media).is_some_and(|m| m.scene.is_none() && (m.is_url() || m.kind == lvx_core::media::MediaKind::Stream))
}

/// Item of the fallback playlist to air at `t` (`None` = its entries are
/// all unusable): the next enabled entry, cut to the end of the slot.
fn playlist_item(data: &ChannelData, rescue: &mut Rescue, template: RundownItem, t: WallTime) -> Option<RundownItem> {
    let id = data.config.fallback.playlist.as_deref()?;
    let pl = data.playlist(id).or_else(|| data.playlists.iter().find(|p| p.name == id))?;
    let entries: Vec<_> = pl
        .entries
        .iter()
        .filter(|e| !e.disabled)
        .filter_map(|e| data.library.get(&e.media))
        .filter(|m| m.enabled && m.id != rescue.item.media)
        .collect();
    if entries.is_empty() || rescue.misses >= entries.len() {
        return None;
    }
    let m = entries[rescue.pos % entries.len()];
    rescue.pos += 1;
    let left = diff_ms(rescue.ends, t);
    let length = if m.play_duration() > 0 { m.play_duration().min(left) } else { left };
    Some(RundownItem {
        uid: format!("rescue-{}", template.uid),
        media: m.id.clone(),
        title: m.title.clone(),
        kind: m.kind,
        origin: Origin::Filler,
        duration_ms: length.max(500),
        ..template
    })
}

impl Runtime {
    /// Whether `cur`, stopped `played` ms after it started, is a live
    /// stream whose slot is still running: it is then failed over instead
    /// of the rundown moving on.
    pub(super) fn needs_fail_over(&self, cur: &OnAir, played: Ms) -> bool {
        if !(self.running && self.output.running()) || cur.item.uid.starts_with("rescue-") {
            return false;
        }
        let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
        is_stream(&data, &cur.item) && cur.offset_ms + played < cur.item.duration_ms - SLOT_END_MS
    }

    /// Fail over the stream `cur` (see [`Self::needs_fail_over`]): its
    /// next address, else the fallback playlist or the slate for the rest
    /// of its slot.
    pub(super) async fn fail_over(&mut self, cur: &OnAir, played: Ms, error: &str) {
        let (backups, retry) = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let backups = data.library.get(&cur.item.media).map(|m| m.backup_urls.len()).unwrap_or(0);
            (backups, data.config.fallback.retry_primary_secs)
        };
        let pos = cur.offset_ms + played;
        self.backup.degraded_since_now(retry);
        let mut source = cur.source + 1;
        while source <= backups {
            self.emit(
                Level::Warning,
                EventKind::Message { text: format!("'{}' failed ({error}); switching to backup address {source}", cur.item.title) },
            );
            if self.start_item_from(cur.item.clone(), pos, source).await {
                return;
            }
            source += 1;
        }
        let ends = add_ms(now(), cur.item.duration_ms - pos);
        self.emit(
            Level::Warning,
            EventKind::Message { text: format!("'{}' failed ({error}); airing the fallback until it is back", cur.item.title) },
        );
        self.backup.rescue = Some(Rescue { item: cur.item.clone(), ends, pos: 0, misses: 0 });
        self.start_next().await;
    }

    /// Item to fill the slot of a failed stream at `t`, if one is being
    /// filled: the fallback playlist, else the slate.
    pub(super) fn rescue_item(&mut self, t: WallTime) -> Option<RundownItem> {
        let ends = self.backup.rescue.as_ref()?.ends;
        let left = diff_ms(ends, t);
        if left < 500 {
            self.backup.clear();
            return None;
        }
        let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
        let template = self.sched.standby_item(&data, t, left);
        let rescue = self.backup.rescue.as_mut()?;
        Some(playlist_item(&data, rescue, template.clone(), t).unwrap_or(template))
    }

    /// An item filling a failed stream's slot failed.
    pub(super) fn rescue_missed(&mut self, item: &RundownItem) {
        if let Some(r) = &mut self.backup.rescue
            && item.uid.starts_with("rescue-")
        {
            r.misses += 1;
        }
    }

    /// While a stream plays from a backup address or its slot is being
    /// filled: check its main address now and then, and switch back to it
    /// once it answers.
    pub(super) async fn check_primary(&mut self) {
        let on_backup = self.on_air.as_ref().is_some_and(|o| o.source > 0);
        if !on_backup && self.backup.rescue.is_none() {
            self.backup.clear();
            return;
        }
        if let Some(p) = &self.backup.probe {
            if !p.is_finished() {
                return;
            }
            let ok = match self.backup.probe.take() {
                Some(p) => p.await.unwrap_or(false),
                None => false,
            };
            if ok {
                self.back_to_primary().await;
            }
            return;
        }
        let retry = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            data.config.fallback.retry_primary_secs
        };
        self.backup.degraded_since_now(retry);
        if self.backup.next_check.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.backup.next_check = Some(Instant::now() + Duration::from_secs(u64::from(retry.max(5))));
        let media = match (&self.backup.rescue, &self.on_air) {
            (Some(r), _) => r.item.media.clone(),
            (None, Some(o)) => o.item.media.clone(),
            _ => return,
        };
        let url = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            data.library.get(&media).map(|m| lvx_core::project::paths::resolve_str(&self.shared.root, &m.path))
        };
        let Some(url) = url else { return };
        let ffprobe = self.shared.app.ffmpeg.ffprobe.clone();
        self.backup.probe = Some(tokio::spawn(async move {
            matches!(tokio::time::timeout(PROBE_TIMEOUT, lvx_media::probe::probe(&ffprobe, &url)).await, Ok(Ok(p)) if p.info.video.is_some() || p.info.has_audio)
        }));
    }

    async fn back_to_primary(&mut self) {
        let t = now();
        let (item, pos) = match (&self.backup.rescue, &self.on_air) {
            (Some(r), _) => (r.item.clone(), r.item.duration_ms - diff_ms(r.ends, t)),
            (None, Some(o)) if o.source > 0 => (o.item.clone(), o.offset_ms + diff_ms(t, o.started)),
            _ => return,
        };
        self.backup.clear();
        if pos >= item.duration_ms - SLOT_END_MS {
            return;
        }
        self.emit(Level::Info, EventKind::Message { text: format!("'{}' is back on its main address", item.title) });
        self.interrupt_current("main source is back");
        if !self.start_item_from(item, pos, 0).await {
            self.start_next().await;
        }
    }
}
