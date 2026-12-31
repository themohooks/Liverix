//! Project on disk: `liverix.toml` + `channels/<id>/…`.
//!
//! ```text
//! <root>/liverix.toml
//! <root>/channels/<id>/channel.toml
//!                      library.json
//!                      playlists/<playlist>.json
//!                      schedule.toml
//!                      rules.toml
//!                      graphics.toml
//!                      automation.json
//!                      videos.json (standalone videos, when there are any)
//!                      state/      (runtime, not edited by hand)
//!                      asrun/      (as-run logs, JSONL per day)
//! ```

pub mod files;
pub mod journal;
pub mod m3u;
pub mod paths;
pub mod proposals;
mod protection;
pub mod rebase;

use std::fs;
use std::path::{Path, PathBuf};

use crate::automation::Automation;
use crate::config::{AppConfig, ChannelConfig};
use crate::error::{CoreError, Result};
use crate::graphics::GraphicsConfig;
use crate::media::Library;
use crate::playlist::Playlist;
use crate::rules::RuleSet;
use crate::schedule::ScheduleSet;
use crate::video::VideoProject;

pub const APP_FILE: &str = "liverix.toml";
pub const CHANNELS_DIR: &str = "channels";
/// A project entry pointing at a channel stored on another disk.
pub const LOCATION_FILE: &str = "location.txt";

pub fn channel_location(entry: &Path) -> PathBuf {
    files::read_project_file(&entry.join(LOCATION_FILE))
        .ok()
        .and_then(|p| String::from_utf8(p).ok())
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| entry.to_path_buf())
}

/// Everything a channel needs for planning and playout.
#[derive(Debug, Clone)]
pub struct ChannelData {
    pub dir: PathBuf,
    pub config: ChannelConfig,
    pub library: Library,
    pub playlists: Vec<Playlist>,
    pub schedules: ScheduleSet,
    pub rules: RuleSet,
    pub graphics: GraphicsConfig,
    /// Macros, scenarios, action schedule, premieres (`automation.json`).
    pub automation: Automation,
    /// Standalone videos made of playlists (`videos.json`).
    pub videos: Vec<VideoProject>,
    /// The project's shared library as this channel loaded it.
    pub shared: Option<SharedLink>,
}

/// What a channel took from the shared library, to write its changes back.
#[derive(Debug, Clone)]
pub struct SharedLink {
    pub path: PathBuf,
    pub access: crate::media::shared::Access,
    /// The shared clips as loaded (channel form).
    pub seen: Vec<crate::media::MediaItem>,
    pub seen_folders: Vec<String>,
    /// The file's modification time when loaded: a newer file means
    /// another channel changed it.
    pub stamp: Option<std::time::SystemTime>,
}

impl SharedLink {
    pub fn changed_on_disk(&self) -> bool {
        fs::metadata(&self.path).and_then(|m| m.modified()).ok() != self.stamp
    }
}

/// The project root of a channel folder (`<root>/channels/<id>`).
pub fn project_root_of(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().skip(1).take(3).find(|a| files::exists(&a.join(APP_FILE))).map(Path::to_path_buf)
}

impl ChannelData {
    pub fn new(dir: PathBuf, config: ChannelConfig) -> Self {
        ChannelData {
            dir,
            config,
            library: Library::default(),
            playlists: vec![],
            schedules: ScheduleSet::default(),
            rules: RuleSet::default(),
            graphics: GraphicsConfig::default(),
            automation: Automation::default(),
            videos: vec![],
            shared: None,
        }
    }

    pub fn id(&self) -> &str {
        &self.config.id
    }

    pub fn state_dir(&self) -> PathBuf {
        self.dir.join("state")
    }

    pub fn asrun_dir(&self) -> PathBuf {
        self.dir.join("asrun")
    }

    pub fn playlist(&self, id: &str) -> Option<&Playlist> {
        self.playlists.iter().find(|p| p.id == id)
    }

    pub fn playlist_mut(&mut self, id: &str) -> Option<&mut Playlist> {
        self.playlists.iter_mut().find(|p| p.id == id)
    }

    pub fn video(&self, id: &str) -> Option<&VideoProject> {
        self.videos.iter().find(|v| v.id == id)
    }

    /// Load a channel directory.
    pub fn load(dir: &Path) -> Result<Self> {
        let config: ChannelConfig = files::read_toml(&dir.join("channel.toml"))?;
        let mut library: Library = files::read_json_or_default(&dir.join("library.json"))?;
        // older files may mark items shared: those are the channel's own
        for m in &mut library.items {
            m.shared = false;
        }
        let shared = Self::merge_shared(dir, &config.id, &mut library)?;
        library.reindex();
        let mut playlists = Vec::new();
        let pl_dir = dir.join("playlists");
        if pl_dir.is_dir() {
            let mut paths: Vec<PathBuf> = fs::read_dir(&pl_dir)
                .map_err(|e| CoreError::io(&pl_dir, e))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect();
            paths.sort();
            for p in paths {
                playlists.push(files::read_json::<Playlist>(&p)?);
            }
        }
        Ok(ChannelData {
            dir: dir.to_path_buf(),
            config,
            library,
            playlists,
            schedules: files::read_toml_or_default(&dir.join("schedule.toml"))?,
            rules: files::read_toml_or_default(&dir.join("rules.toml"))?,
            graphics: files::read_toml_or_default(&dir.join("graphics.toml"))?,
            automation: files::read_json_or_default(&dir.join("automation.json"))?,
            videos: files::read_json_or_default(&dir.join("videos.json"))?,
            shared,
        })
    }

    /// Add the shared clips this channel may see (its own clip with the
    /// same id wins).
    fn merge_shared(dir: &Path, channel: &str, library: &mut Library) -> Result<Option<SharedLink>> {
        use crate::media::shared::{self, SharedLibrary};
        let Some(root) = project_root_of(dir) else { return Ok(None) };
        let path = shared::path(&root);
        if !path.is_file() {
            return Ok(None);
        }
        let stamp = fs::metadata(&path).and_then(|m| m.modified()).ok();
        let lib = SharedLibrary::load(&path)?;
        let seen: Vec<_> = lib.view(channel).into_iter().filter(|m| library.get(&m.id).is_none()).collect();
        let seen_folders = if lib.access(channel) == shared::Access::None { vec![] } else { lib.view_folders() };
        library.items.extend(seen.iter().cloned());
        for f in &seen_folders {
            if !library.folders.contains(f) {
                library.folders.push(f.clone());
            }
        }
        Ok(Some(SharedLink { path, access: lib.access(channel), seen, seen_folders, stamp }))
    }

    /// Save all channel files (removing playlist files that no longer exist).
    pub fn save(&self) -> Result<()> {
        files::write_toml(&self.dir.join("channel.toml"), &self.config)?;
        self.save_library()?;
        self.save_playlists()?;
        files::write_toml(&self.dir.join("schedule.toml"), &self.schedules)?;
        files::write_toml(&self.dir.join("rules.toml"), &self.rules)?;
        files::write_toml(&self.dir.join("graphics.toml"), &self.graphics)?;
        self.save_automation()?;
        self.save_videos()
    }

    pub fn save_videos(&self) -> Result<()> {
        let path = self.dir.join("videos.json");
        // no file for a channel without videos
        if self.videos.is_empty() && !files::exists(&path) {
            return Ok(());
        }
        files::write_json(&path, &self.videos)
    }

    pub fn save_automation(&self) -> Result<()> {
        let path = self.dir.join("automation.json");
        // no file for a channel without automation
        if self.automation == Automation::default() && !files::exists(&path) {
            return Ok(());
        }
        files::write_json(&path, &self.automation)
    }

    /// The channel's own clips go to its `library.json`; changed shared clips
    /// (those in the shared folder) to the shared library, when the channel
    /// may edit it.
    pub fn save_library(&self) -> Result<()> {
        use crate::media::shared::{self, Access, SharedLibrary};
        let is_shared = |m: &crate::media::MediaItem| shared::shared_folder(&m.folder).is_some();
        let own = Library::new(
            self.library
                .items
                .iter()
                .filter(|m| !is_shared(m))
                .cloned()
                .map(|mut m| {
                    m.shared = false;
                    m
                })
                .collect(),
        );
        let mut own = own;
        own.folders = self.library.folders.iter().filter(|f| shared::shared_folder(f).is_none()).cloned().collect();
        // icons are the channel's own, shared folders included
        own.folder_icons = self.library.folder_icons.clone();
        own.categories = self.library.categories.clone();
        if let Some(link) = &self.shared {
            let now: Vec<_> = self.library.items.iter().filter(|m| is_shared(m)).collect();
            let now_folders: Vec<String> = self.library.folders.iter().filter(|f| shared::shared_folder(f).is_some()).cloned().collect();
            let ch = shared::changes(&link.seen, &now, &link.seen_folders, &now_folders);
            if !ch.is_empty() {
                if link.access != Access::Edit {
                    return Err(CoreError::Invalid(format!(
                        "общая медиатека: у канала «{}» {} — изменения в ней не сохранены ({})",
                        self.id(),
                        link.access.label(),
                        ch.ids().join(", ")
                    )));
                }
                let mut lib = SharedLibrary::load(&link.path)?;
                lib.apply(&ch);
                lib.save(&link.path)?;
            }
        } else if self.library.items.iter().any(is_shared) {
            return Err(CoreError::Invalid(format!("общей медиатеки нет: создайте её в настройках проекта (папка «{}»)", shared::FOLDER)));
        }
        files::write_json(&self.dir.join("library.json"), &own)
    }

    pub fn save_playlists(&self) -> Result<()> {
        let pl_dir = self.dir.join("playlists");
        fs::create_dir_all(&pl_dir).map_err(|e| CoreError::io(&pl_dir, e))?;
        for p in &self.playlists {
            // The id is the file name: never write outside `playlists/`.
            // (Older ids outside [`crate::playlist::valid_id`] still save as
            // long as they are a plain file name.)
            if !plain_file_stem(&p.id) {
                return Err(CoreError::Invalid(format!("playlist id '{}' is not a valid file name", p.id)));
            }
            files::write_json(&pl_dir.join(format!("{}.json", p.id)), p)?;
        }
        if let Ok(rd) = fs::read_dir(&pl_dir) {
            for e in rd.flatten() {
                let path = e.path();
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
                if path.extension().is_some_and(|x| x == "json") && !self.playlists.iter().any(|p| p.id == stem) {
                    let _ = fs::remove_file(path);
                }
            }
        }
        Ok(())
    }
}

/// `s` names one file inside a folder on every platform: no separators,
/// drive letters, `.`/`..` or characters Windows forbids.
fn plain_file_stem(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.ends_with('.')
        && !s.ends_with(' ')
        && !s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub app: AppConfig,
    pub channels: Vec<ChannelData>,
}

impl Project {
    /// Find a project even when its portable app settings need to be restored.
    pub fn exists(root: &Path) -> bool {
        files::exists(&root.join(APP_FILE))
    }

    /// Load a project from its root directory.
    pub fn load(root: &Path) -> Result<Self> {
        let app_path = root.join(APP_FILE);
        if !Self::exists(root) {
            return Err(CoreError::NotFound(format!("{} (run `liverix init`)", app_path.display())));
        }
        let app: AppConfig = files::read_toml(&app_path)?;
        let ch_root = root.join(CHANNELS_DIR);
        let ids: Vec<String> = if app.channels.is_empty() {
            let mut v: Vec<String> = fs::read_dir(&ch_root)
                .map(|rd| {
                    rd.flatten()
                        // `.import-…`: an unfinished import, not a channel
                        .filter(|e| {
                            !e.file_name().to_string_lossy().starts_with('.')
                                && files::exists(&channel_location(&e.path()).join("channel.toml"))
                        })
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            v
        } else {
            app.channels.clone()
        };
        let mut channels = Vec::new();
        for id in ids {
            channels.push(ChannelData::load(&channel_location(&ch_root.join(&id)))?);
        }
        Ok(Project { root: root.to_path_buf(), app, channels })
    }

    /// Create a new project skeleton with one channel.
    pub fn init(root: &Path, channel: &str) -> Result<Self> {
        let app_path = root.join(APP_FILE);
        if app_path.exists() || Self::exists(root) {
            return Err(CoreError::Invalid(format!("{} already exists", app_path.display())));
        }
        let app = AppConfig::default();
        files::write_toml(&app_path, &app)?;
        let ch = ChannelData::new(root.join(CHANNELS_DIR).join(channel), ChannelConfig::new(channel));
        ch.save()?;
        Ok(Project { root: root.to_path_buf(), app, channels: vec![ch] })
    }

    pub fn save_app(&self) -> Result<()> {
        files::write_toml(&self.root.join(APP_FILE), &self.app)
    }

    pub fn channel(&self, id: &str) -> Option<&ChannelData> {
        self.channels.iter().find(|c| c.id() == id)
    }

    pub fn channel_mut(&mut self, id: &str) -> Option<&mut ChannelData> {
        self.channels.iter_mut().find(|c| c.id() == id)
    }

    /// The channel with this id, or the only/first one when `id` is None.
    pub fn pick_channel(&self, id: Option<&str>) -> Result<&ChannelData> {
        match id {
            Some(id) => self.channel(id).ok_or_else(|| CoreError::NotFound(format!("channel '{id}'"))),
            None => self.channels.first().ok_or_else(|| CoreError::NotFound("no channels in project".into())),
        }
    }

    pub fn resolve(&self, stored: &str) -> PathBuf {
        paths::resolve(&self.root, stored)
    }
}
