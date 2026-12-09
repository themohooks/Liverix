//! `backup` / `restore`: project configuration archive (media excluded).
//! The archive itself is made by `lvx_engine::backup` (also used by the
//! automatic backups and the admin API).

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::ctx::Ctx;
use crate::exit::{Code, bail};

pub fn backup(ctx: &Ctx, out: Option<PathBuf>) -> Result<()> {
    ctx.project()?; // must be a valid project
    let out = out.unwrap_or_else(|| ctx.root.join(format!("backup-{}.zip", chrono::Local::now().format("%Y%m%d-%H%M%S"))));
    let n = lvx_engine::backup::write(&ctx.root, &out)?;
    println!("backup written: {} ({n} files)", out.display());
    Ok(())
}

pub fn restore(ctx: &Ctx, file: &Path, force: bool) -> Result<()> {
    let written = lvx_engine::backup::restore(&ctx.root, file, force).map_err(|e| bail(Code::Invalid, e.to_string()))?;
    println!("restored {written} files into {}", ctx.root.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_and_restore_roundtrip() {
        let src = tempfile::tempdir().unwrap();
        lvx_core::project::Project::init(src.path(), "main").unwrap();
        let ctx = Ctx { root: src.path().to_path_buf(), channel: None, token: None, json: false };
        let zipf = src.path().join("b.zip");
        backup(&ctx, Some(zipf.clone())).unwrap();
        let dst = tempfile::tempdir().unwrap();
        let ctx2 = Ctx { root: dst.path().to_path_buf(), channel: None, token: None, json: false };
        restore(&ctx2, &zipf, false).unwrap();
        assert!(lvx_core::project::Project::load(dst.path()).is_ok());
        assert!(restore(&ctx2, &zipf, false).is_err());
    }
}
