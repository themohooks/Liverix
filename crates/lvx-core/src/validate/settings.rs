//! channel.toml sanity checks.

use super::Report;
use crate::planner::PlanMode;
use crate::project::ChannelData;

pub(super) fn check(ch: &ChannelData, r: &mut Report) {
    let c = &ch.config;
    let loc = "channel.toml";
    if c.video.width < 16 || c.video.height < 16 {
        r.error(loc, "video size is too small");
    }
    if !c.video.width.is_multiple_of(2) || !c.video.height.is_multiple_of(2) {
        r.error(loc, "video width and height must be even numbers");
    }
    if !(1.0..=120.0).contains(&c.video.fps) {
        r.error(loc, format!("video fps {} out of range 1..120", c.video.fps));
    }
    if ![8000, 16000, 22050, 32000, 44100, 48000, 96000].contains(&c.audio.sample_rate) {
        r.warn(loc, format!("unusual audio sample rate {}", c.audio.sample_rate));
    }
    if !(1..=8).contains(&c.audio.channels) {
        r.error(loc, "audio channels must be 1..8");
    }
    if c.outputs.iter().all(|o| !o.enabled) && !c.record.enabled {
        r.warn(loc, "no enabled outputs and recording is off — nothing will be broadcast");
    }
    for o in &c.outputs {
        if o.url.trim().is_empty() {
            r.error(loc, format!("output '{}' has an empty url", o.name));
        }
    }
    for w in &c.watch {
        if w.path.trim().is_empty() {
            r.error(loc, "a watched folder has an empty path");
        }
        if let Some(p) = &w.playlist {
            match ch.playlists.iter().find(|x| &x.id == p) {
                None => r.warn(loc, format!("watched folder '{}' adds to unknown playlist '{p}'", w.path)),
                Some(x) if x.smart.is_some() => {
                    r.warn(loc, format!("watched folder '{}': playlist '{p}' is smart, files are not added to it", w.path))
                }
                _ => {}
            }
        }
    }
    if c.encoder.gop_seconds <= 0.0 {
        r.error(loc, "encoder.gop_seconds must be positive");
    }
    if c.encoder.crf > 51 {
        r.error(loc, "encoder.crf must be 0..51");
    }
    if c.encoder.bframes.is_some_and(|b| b > 16) {
        r.error(loc, "encoder.bframes must be 0..16");
    }
    if c.encoder.threads > 64 {
        r.error(loc, "encoder.threads must be 0..64");
    }
    if c.encoder.pix_fmt.trim().is_empty() {
        r.error(loc, "encoder.pix_fmt is empty");
    }
    if let PlanMode::Sequential { playlist } = &c.planning.mode
        && ch.playlist(playlist).is_none()
    {
        r.error(loc, format!("sequential mode playlist '{playlist}' does not exist"));
    }
    if c.planning.horizon.ms() < 3_600_000 {
        r.warn(loc, "planning.horizon shorter than 1 hour");
    }
}
