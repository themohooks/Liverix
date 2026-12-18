//! Multi-channel engine: loads a project and runs one actor per channel.
//!
//! * [`manage`] — rename, duplicate and delete channels

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use lvx_core::config::ChannelConfig;
use lvx_core::project::{APP_FILE, CHANNELS_DIR, ChannelData, Project, files};

use crate::channel::ChannelHandle;
use crate::error::{EngineError, Result};

pub mod manage;

pub struct Engine {
    pub project_root: std::path::PathBuf,
    pub app: lvx_core::config::AppConfig,
    /// Channels can be added while running (see [`Engine::create_channel`]).
    channels: Arc<RwLock<BTreeMap<String, ChannelHandle>>>,
    /// Long operations (copying media, export / import) with progress.
    pub jobs: crate::jobs::Jobs,
    /// Automatic backup settings (changed through the admin API).
    pub backup: crate::backup::Shared,
    /// How long service files are kept (changed through the admin API).
    pub retention: crate::storage::Shared,
    /// The local language model (`[llm]`), started on demand or with the
    /// program (`autostart`).
    pub llm: Arc<lvx_llm::Llm>,
}

impl Engine {
    /// Load the project and spawn all enabled channels (must be called
    /// inside a tokio runtime). Channels with `autostart` begin airing.
    pub fn start(root: &Path) -> Result<Self> {
        let project = Project::load(root)?;
        // an FFmpeg Liverix downloaded itself (crate::ffmpeg_tool)
        lvx_media::process::set_installed_dir(crate::ffmpeg_tool::installed_dir(&project.root));
        // plates over transparent video are decoded by the same FFmpeg
        lvx_gfx::video::set_tools(&project.app.ffmpeg.ffmpeg, &project.app.ffmpeg.ffprobe, lvx_media::process::bundled_program);
        let mut channels = BTreeMap::new();
        for ch in project.channels {
            if !ch.config.enabled {
                tracing::info!(channel = %ch.id(), "channel disabled, not loaded");
                continue;
            }
            let id = ch.id().to_string();
            channels.insert(id, ChannelHandle::spawn(project.app.clone(), project.root.clone(), ch));
        }
        let backup: crate::backup::Shared = Arc::new(RwLock::new(project.app.backup.clone()));
        crate::backup::spawn(project.root.clone(), backup.clone());
        let channels = Arc::new(RwLock::new(channels));
        crate::night::spawn(channels.clone());
        let retention: crate::storage::Shared = Arc::new(RwLock::new(project.app.retention.clone()));
        {
            let (root, app, backup, channels) = (project.root.clone(), project.app.clone(), backup.clone(), channels.clone());
            crate::storage::spawn(retention.clone(), move || {
                let list: Vec<ChannelHandle> = channels.read().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
                places(&root, &app, &backup.read().unwrap_or_else(|e| e.into_inner()), &list)
            });
        }
        let llm = Arc::new(lvx_llm::Llm::new(project.app.llm.clone(), project.root.clone()));
        if project.app.llm.enabled && project.app.llm.autostart {
            let llm = llm.clone();
            tokio::spawn(async move {
                if let Err(e) = llm.start().await {
                    tracing::warn!("LLM autostart failed: {e}");
                }
            });
        }
        Ok(Engine { project_root: project.root, app: project.app, channels, jobs: Default::default(), backup, retention, llm })
    }

    fn map(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, ChannelHandle>> {
        self.channels.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn channels(&self) -> Vec<ChannelHandle> {
        self.map().values().cloned().collect()
    }

    pub fn channel(&self, id: &str) -> Result<ChannelHandle> {
        self.map().get(id).cloned().ok_or_else(|| EngineError::UnknownChannel(id.to_string()))
    }

    /// `id`, or the single/first channel when `None`.
    pub fn pick(&self, id: Option<&str>) -> Result<ChannelHandle> {
        match id {
            Some(id) => self.channel(id),
            None => self.map().values().next().cloned().ok_or_else(|| EngineError::UnknownChannel("<none>".into())),
        }
    }

    /// Create a channel directory and start its actor (must be called
    /// inside a tokio runtime). Settings are copied from `template` when
    /// given, without its outputs (they may hold stream keys of another
    /// channel). New channels do not start airing on their own.
    pub fn create_channel(&self, id: &str, name: &str, template: Option<&str>) -> Result<ChannelHandle> {
        self.create_channel_at(id, name, template, None)
    }

    pub fn create_channel_at(&self, id: &str, name: &str, template: Option<&str>, directory: Option<&Path>) -> Result<ChannelHandle> {
        let dir = self.new_channel_dir(id, directory)?;
        let mut config = match template {
            Some(t) => self.channel(t)?.read(|d| d.config.clone()),
            None => ChannelConfig::new(id),
        };
        config.id = id.to_string();
        config.name = if name.trim().is_empty() { id.to_string() } else { name.trim().to_string() };
        config.enabled = true;
        config.autostart = false;
        config.outputs.clear();
        config.local_hls.enabled = false;
        // its own LAN port, so that turning the sharing on just works
        config.local_hls.port = self.free_hls_port(config.local_hls.port);
        let data = ChannelData::new(dir, config);
        data.save()?;
        self.save_channel_location(id, &data.dir)?;
        self.edit_channel_list(|l| {
            if !l.iter().any(|c| c == id) {
                l.push(id.to_string());
            }
        })?;
        let handle = self.register(data);
        tracing::info!(channel = %id, "channel created");
        Ok(handle)
    }

    /// `wanted`, or the next port no other channel has for LAN sharing.
    fn free_hls_port(&self, wanted: u16) -> u16 {
        let used: Vec<u16> = self.channels().iter().map(|c| c.read(|d| d.config.local_hls.port)).collect();
        (wanted.max(1024)..=u16::MAX).find(|p| !used.contains(p)).unwrap_or(wanted)
    }

    /// The selected directory is a parent; each channel gets its own folder.
    pub(crate) fn new_channel_dir(&self, id: &str, directory: Option<&Path>) -> Result<std::path::PathBuf> {
        let default = self.check_new_id(id)?;
        let Some(parent) = directory else { return Ok(default) };
        if !parent.is_absolute() || !parent.is_dir() {
            return Err(EngineError::InvalidConfig("channel directory must be an existing absolute directory".into()));
        }
        let target = parent.join(id);
        if target.exists() {
            return Err(EngineError::InvalidConfig(format!("{} already exists", target.display())));
        }
        Ok(target)
    }

    pub(crate) fn save_channel_location(&self, id: &str, dir: &Path) -> Result<()> {
        let entry = self.project_root.join(CHANNELS_DIR).join(id);
        let same = entry == dir || std::fs::canonicalize(&entry).ok().zip(std::fs::canonicalize(dir).ok()).is_some_and(|(a, b)| a == b);
        if !same {
            std::fs::create_dir_all(&entry)?;
            files::replace_project_file(&entry.join(lvx_core::project::LOCATION_FILE), Some(dir.to_string_lossy().as_bytes()))?;
        }
        Ok(())
    }

    /// A valid, unused channel id; returns its future directory.
    pub(crate) fn check_new_id(&self, id: &str) -> Result<std::path::PathBuf> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(EngineError::InvalidConfig(format!("channel id '{id}': use latin letters, digits, '-' and '_'")));
        }
        if self.map().contains_key(id) {
            return Err(EngineError::InvalidConfig(format!("channel '{id}' already exists")));
        }
        let dir = self.project_root.join(CHANNELS_DIR).join(id);
        if dir.exists() {
            return Err(EngineError::InvalidConfig(format!("{} already exists (channel disabled?)", dir.display())));
        }
        Ok(dir)
    }

    /// Start an actor for loaded channel data and list it.
    pub(crate) fn register(&self, data: ChannelData) -> ChannelHandle {
        let id = data.id().to_string();
        let handle = ChannelHandle::spawn(self.app.clone(), self.project_root.clone(), data);
        self.channels.write().unwrap_or_else(|e| e.into_inner()).insert(id, handle.clone());
        handle
    }

    /// An explicit channel list in liverix.toml must follow channels
    /// being added, renamed or removed (an empty list means "all folders").
    pub(crate) fn edit_channel_list(&self, f: impl FnOnce(&mut Vec<String>)) -> Result<()> {
        let path = self.project_root.join(APP_FILE);
        let mut app: lvx_core::config::AppConfig = files::read_toml(&path)?;
        if app.channels.is_empty() {
            return Ok(());
        }
        f(&mut app.channels);
        files::write_toml(&path, &app)?;
        Ok(())
    }

    /// Current automatic backup settings.
    pub fn backup_config(&self) -> lvx_core::config::BackupConfig {
        self.backup.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Change the automatic backup settings: checked, written to
    /// `liverix.toml` and in effect at once.
    pub fn set_backup_config(&self, cfg: lvx_core::config::BackupConfig) -> Result<()> {
        cfg.check().map_err(EngineError::InvalidConfig)?;
        let path = self.project_root.join(APP_FILE);
        let mut app: lvx_core::config::AppConfig = files::read_toml(&path)?;
        app.backup = cfg.clone();
        files::write_toml(&path, &app)?;
        *self.backup.write().unwrap_or_else(|e| e.into_inner()) = cfg;
        Ok(())
    }

    /// Current retention of service files.
    pub fn retention_config(&self) -> lvx_core::config::RetentionConfig {
        self.retention.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Change the retention: checked, written to `liverix.toml` and in
    /// effect from the next hourly clean-up.
    pub fn set_retention_config(&self, cfg: lvx_core::config::RetentionConfig) -> Result<()> {
        cfg.check().map_err(EngineError::InvalidConfig)?;
        let path = self.project_root.join(APP_FILE);
        let mut app: lvx_core::config::AppConfig = files::read_toml(&path)?;
        app.retention = cfg.clone();
        files::write_toml(&path, &app)?;
        *self.retention.write().unwrap_or_else(|e| e.into_inner()) = cfg;
        Ok(())
    }

    /// Change the local model settings: checked, written to `liverix.toml`
    /// and applied (a running server Liverix started is restarted).
    pub async fn set_llm_config(&self, cfg: lvx_core::config::LlmConfig) -> Result<()> {
        cfg.check().map_err(EngineError::InvalidConfig)?;
        let path = self.project_root.join(APP_FILE);
        let mut app: lvx_core::config::AppConfig = files::read_toml(&path)?;
        app.llm = cfg.clone();
        files::write_toml(&path, &app)?;
        self.llm.reconfigure(cfg).await.map_err(|e| EngineError::Other(e.to_string()))
    }

    /// Where the service files of the project are.
    pub fn storage_places(&self) -> crate::storage::Places {
        places(&self.project_root, &self.app, &self.backup_config(), &self.channels())
    }

    /// Clean up old service files now (as the hourly task does).
    pub fn sweep_storage(&self) -> crate::storage::Removed {
        crate::storage::sweep(&self.storage_places(), &self.retention_config(), std::time::SystemTime::now())
    }

    /// Stop every channel gracefully.
    pub async fn shutdown(&self) {
        for ch in self.channels() {
            if let Err(e) = ch.send(crate::channel::Command::Shutdown).await {
                tracing::warn!(channel = %ch.id(), "stop failed: {e}");
            }
        }
        let _ = tokio::task::spawn_blocking(lvx_gfx::web::shutdown_all).await;
        self.llm.stop().await;
    }
}

fn places(
    root: &Path,
    app: &lvx_core::config::AppConfig,
    backup: &lvx_core::config::BackupConfig,
    channels: &[ChannelHandle],
) -> crate::storage::Places {
    crate::storage::Places {
        asrun: channels.iter().map(|c| c.read(|d| d.asrun_dir())).collect(),
        logs: lvx_core::project::paths::resolve(root, &app.log.dir),
        cache: root.join(crate::storage::CACHE_DIR),
        backups: crate::backup::dir(root, backup),
    }
}
