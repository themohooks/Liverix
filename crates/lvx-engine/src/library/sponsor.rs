//! SponsorBlock for videos already in the library: reading the segments
//! of a downloaded YouTube video (also for items downloaded before video
//! ids were kept: the id is taken from the page address). Chosen segments are cut
//! out in the video editor ([`crate::edit`]).

use lvx_core::media::web::Sponsor;
use lvx_core::media::{MediaItem, WebSource};

use crate::channel::ChannelHandle;
use crate::download::sponsorblock;

/// The item's source page, or one guessed from its `source_url`.
pub fn source_of(item: &MediaItem) -> Option<WebSource> {
    item.web.clone().or_else(|| item.meta.get("source_url").and_then(|u| WebSource::from_url(u)))
}

fn not_found(m: &str) -> crate::error::EngineError {
    crate::error::EngineError::Core(lvx_core::CoreError::NotFound(format!("media '{m}'")))
}

/// Ask SponsorBlock again and store the answer in the item (keeping the
/// marks of segments already cut). Returns the item's new source.
pub async fn refresh(h: &ChannelHandle, media: &str) -> Result<WebSource, String> {
    let item = h.read(|d| d.library.get(media).cloned()).ok_or_else(|| format!("unknown media '{media}'"))?;
    let mut web = source_of(&item).filter(WebSource::is_youtube).ok_or("this item was not downloaded from YouTube")?;
    let segments = sponsorblock::fetch(&web.id).await?;
    let now = chrono::Local::now().naive_local();
    web.sponsor = Some(match &web.sponsor {
        Some(old) => old.refreshed(now, segments),
        None => Sponsor::new(now, segments),
    });
    let stored = web.clone();
    let id = media.to_string();
    h.modify(move |d| {
        let m = d.library.get_mut(&id).ok_or_else(|| not_found(&id))?;
        m.web = Some(stored);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(web)
}
