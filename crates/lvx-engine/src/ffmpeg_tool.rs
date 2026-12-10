//! Checking FFmpeg and downloading a build when it is missing.
//!
//! Lookup order for the default names (`ffmpeg`, `ffprobe`): a copy shipped
//! next to the program, one installed into `<project>/tools/ffmpeg`, then
//! `PATH` (see [`lvx_media::process::bundled_program`]). An explicit path in
//! `liverix.toml` (`[ffmpeg] ffmpeg = "…"`) is used as it is.
//!
//! Installing takes the newest release build (GPL, static) for this
//! platform from <https://github.com/BtbN/FFmpeg-Builds>, checks it against
//! the release's `checksums.sha256` and unpacks `ffmpeg` and `ffprobe` only.
//! There are no such builds for macOS: there Homebrew is suggested.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use crate::download::tool::{TOOLS_DIR, agent, checksum_for, download_to};
use crate::jobs::JobCtl;

const RELEASE_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest";
const MAX_BYTES: u64 = 400 * 1024 * 1024;
const PROGRAMS: [&str; 2] = ["ffmpeg", "ffprobe"];

/// What the API reports about FFmpeg.
#[derive(Debug, Clone, Serialize)]
pub struct FfmpegStatus {
    pub available: bool,
    /// First line of `ffmpeg -version`.
    pub version: String,
    pub path: String,
    /// A build can be downloaded for this platform (install button).
    pub can_install: bool,
    /// The copy in `<project>/tools/ffmpeg` is ours: installing replaces it.
    pub installed_by_us: bool,
}

/// Folder of the copy installed by [`install`].
pub fn installed_dir(project_root: &Path) -> PathBuf {
    project_root.join(TOOLS_DIR).join("ffmpeg")
}

fn exe(program: &str) -> String {
    format!("{program}{}", std::env::consts::EXE_SUFFIX)
}

pub async fn status(configured: &str, project_root: &Path) -> FfmpegStatus {
    let configured = if configured.trim().is_empty() { "ffmpeg" } else { configured.trim() };
    let version = lvx_media::hw::ffmpeg_version(configured).await;
    let path = lvx_media::process::bundled_program(configured);
    let ours = installed_dir(project_root).join(exe("ffmpeg"));
    FfmpegStatus {
        available: version.is_some(),
        version: version.unwrap_or_default(),
        installed_by_us: path == ours,
        path: path.display().to_string(),
        can_install: platform(std::env::consts::OS, std::env::consts::ARCH).is_some(),
    }
}

/// BtbN platform name and archive extension for an OS / architecture.
pub fn platform(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    Some(match (os, arch) {
        ("windows", "x86_64") => ("win64", "zip"),
        ("windows", "aarch64") => ("winarm64", "zip"),
        ("linux", "x86_64") => ("linux64", "tar.xz"),
        ("linux", "aarch64") => ("linuxarm64", "tar.xz"),
        _ => return None,
    })
}

/// The newest release build in `checksums.sha256`:
/// `ffmpeg-nX.Y-latest-{plat}-gpl-X.Y.{ext}` (not `master`, not shared or
/// LGPL builds). Returns its name and checksum.
pub fn pick_asset(sums: &str, plat: &str, ext: &str) -> Option<(String, String)> {
    let mut best: Option<(Vec<u32>, String)> = None;
    for line in sums.lines() {
        let Some(name) = line.split_whitespace().nth(1).map(|n| n.trim_start_matches('*')) else { continue };
        let Some(rest) = name.strip_prefix("ffmpeg-n") else { continue };
        let Some((version, tail)) = rest.split_once("-latest-") else { continue };
        if tail != format!("{plat}-gpl-{version}.{ext}") {
            continue;
        }
        let Ok(key) = version.split('.').map(str::parse).collect::<Result<Vec<u32>, _>>() else { continue };
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((key, name.to_string()));
        }
    }
    let (_, name) = best?;
    let hash = checksum_for(sums, &name)?;
    Some((name, hash))
}

/// Job body: download the build, verify it, unpack `ffmpeg` and `ffprobe`
/// into `<project>/tools/ffmpeg` and check that they run.
pub async fn install(project_root: PathBuf, ctl: JobCtl) -> Result<Value, String> {
    let (plat, ext) = platform(std::env::consts::OS, std::env::consts::ARCH).ok_or("no FFmpeg build to download for this platform")?;
    ctl.progress(0.02, "checksums.sha256");
    let sums_url = format!("{RELEASE_URL}/checksums.sha256");
    let sums = tokio::task::spawn_blocking(move || {
        agent()
            .get(&sums_url)
            .header("User-Agent", "Liverix")
            .call()
            .map_err(|e| format!("{sums_url}: {e}"))?
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_string()
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let (asset, expected) =
        pick_asset(&sums, plat, ext).ok_or_else(|| format!("no FFmpeg release build for {plat} in checksums.sha256"))?;

    let dest = installed_dir(&project_root);
    let tools = dest.parent().map(Path::to_path_buf).ok_or("bad tools folder")?;
    std::fs::create_dir_all(&tools).map_err(|e| format!("{}: {e}", tools.display()))?;
    let archive = tools.join(format!("{asset}.download"));
    let staging = tools.join("ffmpeg.new");
    let cleanup = |e: String| {
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_dir_all(&staging);
        e
    };

    let url = format!("{RELEASE_URL}/{asset}");
    let (a, c) = (archive.clone(), ctl.clone());
    let digest =
        tokio::task::spawn_blocking(move || download_to(&url, &a, &c, MAX_BYTES)).await.map_err(|e| e.to_string())?.map_err(cleanup)?;
    if digest != expected {
        return Err(cleanup(format!("{asset}: checksum mismatch (download damaged or replaced)")));
    }

    ctl.progress(0.95, "распаковка");
    let _ = std::fs::remove_dir_all(&staging);
    let (a, s) = (archive.clone(), staging.clone());
    let zip = ext == "zip";
    tokio::task::spawn_blocking(move || if zip { unpack_zip(&a, &s) } else { unpack_tar_xz(&a, &s) })
        .await
        .map_err(|e| e.to_string())?
        .map_err(cleanup)?;
    let _ = std::fs::remove_file(&archive);

    ctl.progress(0.98, "проверка");
    let probe = staging.join(exe("ffmpeg"));
    let Some(version) = lvx_media::hw::ffmpeg_version(&probe.to_string_lossy()).await else {
        return Err(cleanup("the downloaded FFmpeg does not start".into()));
    };
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&staging, &dest).map_err(|e| cleanup(format!("{}: {e}", dest.display())))?;
    tracing::info!(version, path = %dest.display(), "FFmpeg installed");
    Ok(json!({ "version": version, "path": dest.display().to_string() }))
}

/// The program an archive entry holds when it is `<dir>/bin/ffmpeg(.exe)`
/// or `<dir>/bin/ffprobe(.exe)`.
fn wanted(entry: &str) -> Option<&'static str> {
    let mut parts = entry.trim_end_matches('/').rsplit(['/', '\\']);
    let file = parts.next()?;
    (parts.next()? == "bin").then_some(())?;
    PROGRAMS.into_iter().find(|p| file == *p || file == format!("{p}.exe"))
}

fn write_program(dir: &Path, program: &str, from: &mut impl std::io::Read) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let to = dir.join(exe(program));
    let mut file = std::fs::File::create(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    std::io::copy(from, &mut file).map_err(|e| format!("{}: {e}", to.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn check_all(dir: &Path) -> Result<(), String> {
    match PROGRAMS.into_iter().find(|p| !dir.join(exe(p)).is_file()) {
        Some(p) => Err(format!("{p} is missing in the archive")),
        None => Ok(()),
    }
}

fn unpack_zip(archive: &Path, to: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?.into_owned();
        if let Some(program) = wanted(&name) {
            write_program(to, program, &mut entry)?;
        }
    }
    check_all(to)
}

#[cfg(unix)]
fn unpack_tar_xz(archive: &Path, to: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(std::io::BufReader::new(file)));
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let name = entry.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        if let Some(program) = wanted(&name) {
            write_program(to, program, &mut entry)?;
        }
    }
    check_all(to)
}

#[cfg(not(unix))]
fn unpack_tar_xz(_archive: &Path, _to: &Path) -> Result<(), String> {
    Err("tar.xz archives are only unpacked on Linux".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMS: &str = "\
1111111111111111111111111111111111111111111111111111111111111111  ffmpeg-master-latest-win64-gpl.zip
2222222222222222222222222222222222222222222222222222222222222222  ffmpeg-n8.1-latest-win64-gpl-8.1.zip
3333333333333333333333333333333333333333333333333333333333333333  ffmpeg-n9.1-latest-win64-gpl-9.1.zip
4444444444444444444444444444444444444444444444444444444444444444  ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip
5555555555555555555555555555555555555555555555555555555555555555  ffmpeg-n9.1-latest-win64-lgpl-9.1.zip
6666666666666666666666666666666666666666666666666666666666666666  ffmpeg-n10.0-latest-linux64-gpl-10.0.tar.xz
7777777777777777777777777777777777777777777777777777777777777777  ffmpeg-n9.1-latest-linux64-gpl-9.1.tar.xz
";

    #[test]
    fn newest_release_build_is_picked() {
        assert_eq!(pick_asset(SUMS, "win64", "zip"), Some(("ffmpeg-n9.1-latest-win64-gpl-9.1.zip".into(), "3".repeat(64))));
        assert_eq!(pick_asset(SUMS, "linux64", "tar.xz"), Some(("ffmpeg-n10.0-latest-linux64-gpl-10.0.tar.xz".into(), "6".repeat(64))));
        assert_eq!(pick_asset(SUMS, "winarm64", "zip"), None);
    }

    #[test]
    fn platforms() {
        assert_eq!(platform("windows", "x86_64"), Some(("win64", "zip")));
        assert_eq!(platform("linux", "aarch64"), Some(("linuxarm64", "tar.xz")));
        assert_eq!(platform("macos", "aarch64"), None);
    }

    #[test]
    fn only_the_two_programs_are_unpacked() {
        assert_eq!(wanted("ffmpeg-n9.1-latest-win64-gpl-9.1/bin/ffmpeg.exe"), Some("ffmpeg"));
        assert_eq!(wanted("ffmpeg-n9.1-latest-linux64-gpl-9.1/bin/ffprobe"), Some("ffprobe"));
        assert_eq!(wanted("ffmpeg-n9.1-latest-win64-gpl-9.1/bin/ffplay.exe"), None);
        assert_eq!(wanted("ffmpeg-n9.1-latest-win64-gpl-9.1/doc/ffmpeg"), None);
        assert_eq!(wanted("ffmpeg.exe"), None);
    }
}
