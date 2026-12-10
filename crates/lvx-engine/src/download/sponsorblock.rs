//! SponsorBlock segments of a YouTube video
//! (<https://wiki.sponsor.ajay.app/w/API_Docs>).
//!
//! The video is looked up by the first characters of the SHA-256 of its id
//! (`/api/skipSegments/:prefix`), so the server does not learn which video
//! is asked for; "404" means nothing is marked in it.

use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use lvx_core::media::web::{SPONSOR_CATEGORIES, SponsorSegment, is_youtube_id};

const API: &str = "https://sponsor.ajay.app/api/skipSegments/";
const ACTIONS: &str = r#"["skip","mute","full","poi"]"#;

#[derive(Deserialize)]
struct Video {
    #[serde(rename = "videoID")]
    video_id: String,
    #[serde(default)]
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
struct Segment {
    segment: [f64; 2],
    #[serde(rename = "UUID", default)]
    uuid: String,
    category: String,
    #[serde(rename = "actionType", default)]
    action: String,
}

fn agent() -> ureq::Agent {
    let cfg = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build();
    ureq::Agent::new_with_config(cfg)
}

fn categories() -> String {
    let list: Vec<String> = SPONSOR_CATEGORIES.iter().map(|(c, _)| format!("\"{c}\"")).collect();
    format!("[{}]", list.join(","))
}

/// The answer for one video out of a hash-prefix reply.
fn parse(body: &str, video: &str) -> Result<Vec<SponsorSegment>, String> {
    let all: Vec<Video> = serde_json::from_str(body).map_err(|e| format!("SponsorBlock: {e}"))?;
    let mut out: Vec<SponsorSegment> = all
        .into_iter()
        .filter(|v| v.video_id == video)
        .flat_map(|v| v.segments)
        .map(|s| SponsorSegment {
            uuid: s.uuid,
            category: s.category,
            action: if s.action.is_empty() { "skip".into() } else { s.action },
            start_ms: (s.segment[0] * 1000.0).round() as i64,
            end_ms: (s.segment[1] * 1000.0).round() as i64,
            removed: false,
        })
        .collect();
    out.sort_by_key(|s| s.start_ms);
    Ok(out)
}

/// Segments of YouTube video `video` (blocking: call off the async runtime).
pub fn fetch_blocking(video: &str) -> Result<Vec<SponsorSegment>, String> {
    if !is_youtube_id(video) {
        return Err("not a YouTube video id".into());
    }
    let hash = Sha256::digest(video.as_bytes());
    let prefix: String = hash.iter().take(2).map(|b| format!("{b:02x}")).collect();
    let res = agent()
        .get(format!("{API}{prefix}"))
        .query("categories", categories())
        .query("actionTypes", ACTIONS)
        .header("User-Agent", "Liverix")
        .call();
    match res {
        Ok(mut r) => {
            let body = r.body_mut().with_config().limit(4 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
            lvx_core::traffic::received(lvx_core::traffic::DOWNLOADS, body.len() as u64);
            parse(&body, video)
        }
        Err(ureq::Error::StatusCode(404)) => Ok(Vec::new()),
        Err(ureq::Error::StatusCode(c)) => Err(format!("SponsorBlock answered {c}")),
        Err(e) => Err(format!("SponsorBlock: {e}")),
    }
}

/// [`fetch_blocking`] on a worker thread.
pub async fn fetch(video: &str) -> Result<Vec<SponsorSegment>, String> {
    let v = video.to_string();
    tokio::task::spawn_blocking(move || fetch_blocking(&v)).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_prefix_reply() {
        let body = r#"[
            {"videoID":"other123456","hash":"x","segments":[{"segment":[1,2],"UUID":"o","category":"sponsor","actionType":"skip"}]},
            {"videoID":"dQw4w9WgXcQ","hash":"y","segments":[
                {"segment":[60.5,90.25],"UUID":"b","category":"selfpromo","actionType":"skip","votes":3},
                {"segment":[0,12],"UUID":"a","category":"intro","actionType":"skip"},
                {"segment":[30,30],"UUID":"p","category":"poi_highlight","actionType":"poi"}
            ]}
        ]"#;
        let s = parse(body, "dQw4w9WgXcQ").unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!((s[0].uuid.as_str(), s[0].start_ms, s[0].end_ms), ("a", 0, 12_000));
        assert_eq!((s[2].start_ms, s[2].end_ms), (60_500, 90_250));
        assert!(s[0].cuttable() && !s[1].cuttable());
        assert!(categories().starts_with(r#"["sponsor","#));
    }
}
