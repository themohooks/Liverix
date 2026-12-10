//! Smart playlists against the channel's real play history.

use lvx_core::history::MemHistory;
use lvx_core::media::MediaItem;
use lvx_core::playlist::Playlist;
use lvx_core::project::ChannelData;
use lvx_core::smart::SmartQuery;

use crate::persist::asrun;

fn now() -> lvx_core::WallTime {
    chrono::Local::now().naive_local()
}

/// What was aired within the channel's planning history window.
pub fn history(d: &ChannelData) -> MemHistory {
    asrun::load_history(&d.asrun_dir(), now().date(), (d.config.planning.history.ms() / 86_400_000).max(1))
}

/// Media a query takes right now, in playlist order.
pub fn matching<'a>(d: &'a ChannelData, q: &SmartQuery) -> Vec<&'a MediaItem> {
    q.select(&d.library, now(), &history(d))
}

/// The playlist as the planner sees it (smart ones filled in).
pub fn expanded(d: &ChannelData, p: &Playlist) -> Playlist {
    if p.smart.is_none() {
        return p.clone();
    }
    lvx_core::smart::expand(p, &d.library, now(), &history(d))
}
