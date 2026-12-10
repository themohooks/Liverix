//! `epg`: programme guide (XMLTV / JSON) from the as-run log and the plan.

use anyhow::Result;

use lvx_core::config::EpgMode;

use crate::cli::{EpgArgs, EpgFormat, EpgModeArg};
use crate::ctx::Ctx;

pub fn run(ctx: &Ctx, a: &EpgArgs) -> Result<()> {
    let (_, ch) = ctx.channel_data()?;
    let now = chrono::Local::now().naive_local();
    let mode = a.mode.map(|m| match m {
        EpgModeArg::Auto => EpgMode::Auto,
        EpgModeArg::Blocks => EpgMode::Blocks,
        EpgModeArg::Items => EpgMode::Items,
    });
    let progs = lvx_engine::epg::build(&ch, now, a.days.unwrap_or(ch.config.epg.days), mode);
    let json = ctx.json || a.format == EpgFormat::Json;
    let body = lvx_engine::epg::render(&ch, &progs, json);
    match &a.out {
        Some(p) => {
            lvx_core::project::files::write_atomic(p, &body)?;
            eprintln!("{} programmes -> {}", progs.len(), p.display());
        }
        None => {
            use std::io::Write;
            std::io::stdout().write_all(&body)?;
        }
    }
    Ok(())
}
