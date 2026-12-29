//! Spawning and supervising ffmpeg processes.
//!
//! * [`decoder`] — per-item decoder producing the intermediate stream
//! * [`encoder`] — long-running encoder with stats and preview
//! * [`recorder`] — recording to files from the encoder's local feed
//! * [`stderr`] — stderr reader: logging, progress parsing, last error

pub mod decoder;
pub mod encoder;
pub mod recorder;
pub mod stderr;

pub use decoder::Decoder;
pub use encoder::Encoder;
pub use recorder::Recorder;

use tokio::process::Command;

/// A `Command` configured for background ffmpeg use: killed when dropped,
/// no console window on Windows.
pub fn command(program: &str) -> Command {
    let mut c = Command::new(bundled_program(program));
    c.kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// [`command`] for work that must not take the processor from the broadcast.
pub fn background_command(program: &str) -> Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let mut c = command(program);
        c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("nice");
        c.args(["-n", "10"]).arg(bundled_program(program)).kill_on_drop(true);
        c
    }
}

static INSTALLED_DIR: std::sync::RwLock<Option<std::path::PathBuf>> = std::sync::RwLock::new(None);

/// Folder where Liverix installed FFmpeg itself (`<project>/tools/ffmpeg`):
/// looked at after the program's own folder, before `PATH`.
pub fn set_installed_dir(dir: std::path::PathBuf) {
    *INSTALLED_DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

/// Prefer shipped media tools for default names, then the copy Liverix
/// installed; explicit paths still win.
pub fn bundled_program(program: &str) -> std::path::PathBuf {
    let shipped = std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
    let installed = INSTALLED_DIR.read().unwrap_or_else(|e| e.into_inner()).clone();
    for dir in shipped.iter().chain(installed.iter()) {
        let found = bundled_in_directory(program, dir);
        if found.as_os_str() != program {
            return found;
        }
    }
    program.into()
}

fn bundled_in_directory(program: &str, dir: &std::path::Path) -> std::path::PathBuf {
    if matches!(program, "ffmpeg" | "ffprobe" | "ffmpeg.exe" | "ffprobe.exe") {
        let name = format!("{}{}", program.trim_end_matches(".exe"), std::env::consts::EXE_SUFFIX);
        let bundled = dir.join(name);
        if bundled.is_file() {
            return bundled;
        }
    }
    program.into()
}

#[cfg(test)]
mod tests {
    use super::bundled_in_directory;
    use std::path::PathBuf;

    #[test]
    fn bundled_tools_win_but_explicit_paths_and_fallback_are_preserved() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("liverix-media-{}-{unique}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for tool in ["ffmpeg", "ffprobe"] {
            let binary = dir.join(format!("{tool}{}", std::env::consts::EXE_SUFFIX));
            assert_eq!(bundled_in_directory(tool, &dir), PathBuf::from(tool));
            std::fs::write(&binary, b"test").unwrap();
            assert_eq!(bundled_in_directory(tool, &dir), binary);
            let explicit = format!("custom/{tool}");
            assert_eq!(bundled_in_directory(&explicit, &dir), PathBuf::from(explicit));
            std::fs::remove_file(binary).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
