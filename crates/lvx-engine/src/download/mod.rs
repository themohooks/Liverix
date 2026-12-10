//! Downloading videos from sites (YouTube, TikTok, VK, Rutube and the
//! many others yt-dlp supports) into a channel's media storage.
//!
//! * [`tool`] — finding, checking and installing yt-dlp
//! * [`info`] — what a link offers: title, qualities (pure, tested)
//! * [`login`] — signing in to sites (browser cookies or cookies.txt)
//! * [`job`] — reading a link and the download job
//! * [`sponsorblock`] — SponsorBlock segments of YouTube videos

pub mod info;
pub mod job;
pub mod login;
pub mod sponsorblock;
pub mod tool;
