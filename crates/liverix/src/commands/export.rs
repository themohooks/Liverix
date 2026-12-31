//! `video` and `export`: finished video files made by a running instance
//! (background jobs of the engine), followed here to the end.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use lvx_core::fmt_ms;
use lvx_core::video::{Device, ExportFormat};

use crate::api_client::Client;
use crate::cli::{AirArgs, ExportCmd, VideoCmd};
use crate::ctx::Ctx;
use crate::exit::{Code, bail};
use crate::table::{Table, clip};

const POLL: Duration = Duration::from_millis(500);

pub fn video(ctx: &Ctx, cmd: VideoCmd) -> Result<()> {
    let (c, base) = connect(ctx)?;
    match cmd {
        VideoCmd::List => {
            let v = c.get_json(&format!("{base}/videos"))?;
            if ctx.print_json(&v)? {
                return Ok(());
            }
            let mut t = Table::new(&["id", "name", "playlist"]);
            for v in v.as_array().into_iter().flatten() {
                t.row(vec![text(&v["id"]), clip(&text(&v["name"]), 40), text(&v["playlist"])]);
            }
            t.print();
            Ok(())
        }
        VideoCmd::Render { id, no_wait } => {
            // the id becomes a part of the address
            if !lvx_core::playlist::valid_id(&id) {
                return Err(bail(Code::Invalid, format!("video id '{id}': use latin letters, digits, '-' and '_'")));
            }
            let r = c.post_json(&format!("{base}/videos/{id}/render"), &json!({}))?;
            follow(ctx, &c, &r, no_wait)
        }
    }
}

pub fn export(ctx: &Ctx, cmd: ExportCmd) -> Result<()> {
    let (c, base) = connect(ctx)?;
    let ExportCmd::Air(a) = cmd;
    let body = air_body(&a)?;
    if a.preview {
        let p = c.post_json(&format!("{base}/export/air/preview"), &body)?;
        if !ctx.print_json(&p)? {
            print_preview(&p);
        }
        return Ok(());
    }
    let r = c.post_json(&format!("{base}/export/air"), &body)?;
    follow(ctx, &c, &r, a.no_wait)
}

fn connect(ctx: &Ctx) -> Result<(Client, String)> {
    let p = ctx.project()?;
    let id = ctx.channel_id(&p)?;
    Ok((Client::for_project(&p, ctx.token.as_deref()), format!("/channels/{id}")))
}

fn air_body(a: &AirArgs) -> Result<Value> {
    if a.to <= a.from {
        return Err(bail(Code::Invalid, "--to must be later than --from"));
    }
    let device = if a.gpu { Device::Gpu } else { Device::Cpu };
    Ok(json!({
        "from": a.from, "to": a.to, "fast": a.fast, "title": a.title.as_deref().unwrap_or(""), "to_library": a.to_library,
        "format": ExportFormat { device, ..Default::default() },
    }))
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn print_preview(p: &Value) {
    let ms = |k: &str| fmt_ms(p[k].as_i64().unwrap_or(0));
    println!("video     {}", ms("duration_ms"));
    println!("recorded  {}", ms("recorded_ms"));
    println!("rebuilt   {}", ms("rebuilt_ms"));
    println!("planned   {}", ms("planned_ms"));
    println!("skipped   {}", ms("missing_ms"));
    warnings(p);
}

fn warnings(v: &Value) {
    for w in v["warnings"].as_array().into_iter().flatten() {
        eprintln!("warning: {}", w.as_str().unwrap_or(""));
    }
}

/// Wait for the job and print where the file is.
fn follow(ctx: &Ctx, c: &Client, started: &Value, no_wait: bool) -> Result<()> {
    let id = started["job"].as_u64().ok_or_else(|| bail(Code::Error, "the server did not start the job"))?;
    if no_wait {
        if !ctx.print_json(started)? {
            println!("job {id} started");
        }
        return Ok(());
    }
    let live = std::io::stderr().is_terminal();
    let job = loop {
        let j = c.get_json(&format!("/jobs/{id}"))?;
        if j["state"] != "running" {
            break j;
        }
        if live {
            eprint!("\r{:3.0} %  {:<60}", j["progress"].as_f64().unwrap_or(0.0) * 100.0, clip(&text(&j["message"]), 60));
            let _ = std::io::stderr().flush();
        }
        std::thread::sleep(POLL);
    };
    if live {
        eprint!("\r{:68}\r", "");
    }
    let result = outcome(&job)?;
    if !ctx.print_json(result)? {
        warnings(result);
        println!("{}", result["path"].as_str().unwrap_or("done"));
    }
    Ok(())
}

/// The result of a finished job, or why there is none.
fn outcome(job: &Value) -> Result<&Value> {
    match job["state"].as_str() {
        Some("done") => Ok(&job["result"]),
        Some("cancelled") => Err(bail(Code::Cancelled, "cancelled")),
        _ => Err(bail(Code::Error, text(&job["message"]))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Cmd};
    use crate::exit::code_of;
    use clap::Parser;

    fn air(args: &[&str]) -> AirArgs {
        let cli = Cli::parse_from(["liverix", "export", "air"].iter().chain(args));
        let Cmd::Export(ExportCmd::Air(a)) = cli.cmd else { panic!("{:?}", cli.cmd) };
        a
    }

    #[test]
    fn air_request_from_arguments() {
        let a = air(&["--from", "2026-12-29T10:00:00", "--to", "2026-12-29T11:30:00", "--title", "Утро", "--to-library"]);
        let b = air_body(&a).unwrap();
        assert_eq!(b["from"], "2026-12-29T10:00:00");
        assert_eq!(b["title"], "Утро");
        assert_eq!((&b["fast"], &b["to_library"]), (&json!(false), &json!(true)));
        // the engine reads what we send
        let r: lvx_engine::export::air::AirRequest = serde_json::from_value(b).unwrap();
        r.check().unwrap();
        assert_eq!(r.format, ExportFormat::default());
        let gpu = air(&["--from", "2026-12-29T10:00:00", "--to", "2026-12-29T11:30:00", "--gpu"]);
        assert_eq!(air_body(&gpu).unwrap()["format"]["device"], "gpu");
        let wrong = air(&["--from", "2026-12-29T11:00:00", "--to", "2026-12-29T11:00:00"]);
        assert_eq!(code_of(&air_body(&wrong).unwrap_err()), Code::Invalid);
    }

    #[test]
    fn job_outcome_sets_the_exit_code() {
        let done = json!({ "state": "done", "result": { "path": "x.mp4" } });
        assert_eq!(outcome(&done).unwrap()["path"], "x.mp4");
        assert_eq!(code_of(&outcome(&json!({ "state": "cancelled" })).unwrap_err()), Code::Cancelled);
        let e = outcome(&json!({ "state": "failed", "message": "no space" })).unwrap_err();
        assert_eq!((code_of(&e), e.to_string()), (Code::Error, "no space".into()));
    }
}
