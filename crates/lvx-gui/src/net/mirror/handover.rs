//! Handing the broadcast from one side to the other. There is never a
//! moment when both sides may be on air: the side that gives the air away
//! has stopped before the other one may start, and takes it back when the
//! other one does not get on air.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::plan::{Choice, Side};
use super::run::{Link, Progress, Report};
use crate::net::upload::CANCELLED;

/// A closing broadcast (final clip) may take a while to end.
const STOP: Duration = Duration::from_secs(180);
const START: Duration = Duration::from_secs(90);

impl Link {
    fn state(&self, side: Side) -> Result<String, String> {
        let v: Value = self.api(side).get(&self.path(side, "/status"))?;
        Ok(v["state"].as_str().unwrap_or("stopped").to_string())
    }

    fn autostart(&self, side: Side) -> Result<bool, String> {
        let list: Vec<Value> = self.api(side).get("/channels")?;
        let id = match side {
            Side::Local => &self.local_id,
            Side::Server => &self.server_id,
        };
        Ok(list.iter().any(|c| c["channel"] == id.as_str() && c["autostart"] == true))
    }

    fn set_autostart(&self, side: Side, on: bool) -> Result<(), String> {
        self.api(side).put(&self.path(side, ""), &json!({ "autostart": on })).map(|_| ())
    }

    fn command(&self, side: Side, name: &str) -> Result<(), String> {
        self.api(side).patient(60).post(&self.path(side, &format!("/{name}")), &json!({})).map(|_| ())
    }

    fn stop(&self, side: Side) -> Result<(), String> {
        if self.state(side)? == "stopped" {
            return Ok(());
        }
        self.command(side, "stop")?;
        let since = Instant::now();
        while since.elapsed() < STOP {
            if self.state(side)? == "stopped" {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err("Канал не остановился: эфир остаётся там, где был".into())
    }

    /// Start and wait until it is really on air.
    fn start(&self, side: Side) -> Result<(), String> {
        self.command(side, "start")?;
        let since = Instant::now();
        while since.elapsed() < START {
            match self.state(side).as_deref() {
                Ok("on_air") => return Ok(()),
                Ok("stopped") if since.elapsed() > Duration::from_secs(5) => return Err("канал остановился сразу после запуска".into()),
                // a lost answer is not a failed start
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err("канал не вышел в эфир за полторы минуты: проверьте адрес вещания и журнал".into())
    }

    /// Whose the air is, in the record kept on this computer.
    fn give_air(&self, to: Side) -> Result<(), String> {
        let mut r = self.remote()?.ok_or("Канал не связан с сервером")?;
        r.on_air = to == Side::Server;
        self.save_remote(&r)
    }

    /// Move the air to `to`; `start` it there (none: if it was on air).
    pub fn hand_over(&self, to: Side, start: Option<bool>, progress: Progress) -> Result<Report, String> {
        let from = to.other();
        // while the air goes on: the long part
        let first = self.sync(&Choice::default(), progress)?;
        if !first.conflicts.is_empty() {
            return Err("Одно и то же изменено и на компьютере, и на сервере: сначала выберите, какую версию оставить".into());
        }
        if !progress(1, 1) {
            return Err(CANCELLED.into());
        }
        let was_running = self.state(from)? != "stopped";
        let had_autostart = self.autostart(from)?;
        let mut given = false;
        let moved = self.switch(to, start.unwrap_or(was_running), had_autostart, &mut given, progress);
        let e = match moved {
            Ok(last) => {
                return Ok(Report {
                    to_server: first.to_server + last.to_server,
                    to_local: first.to_local + last.to_local,
                    files: first.files + last.files,
                    ..last
                });
            }
            Err(e) => e,
        };
        self.take_back(to, given, was_running, had_autostart).map_or_else(
            |back| Err(format!("Эфир не передан: {e}. Вернуть его обратно тоже не удалось: {back}")),
            |()| Err(format!("Эфир не передан: {e}")),
        )
    }

    /// `given`: the other side may be on air from here on.
    fn switch(&self, to: Side, start: bool, autostart: bool, given: &mut bool, progress: Progress) -> Result<Report, String> {
        let from = to.other();
        self.stop(to)?;
        self.stop(from)?;
        self.set_autostart(from, false)?;
        let last = self.sync(&Choice::default(), progress)?;
        if !last.conflicts.is_empty() {
            return Err("канал изменён с обеих сторон во время переноса".into());
        }
        let air: Value = self.api(from).patient(120).get(&self.path(from, "/mirror/air"))?;
        self.api(to).patient(120).put(&self.path(to, "/mirror/air"), &air)?;
        *given = true;
        self.give_air(to)?;
        if start {
            self.start(to)?;
        }
        self.set_autostart(to, start || autostart)?;
        Ok(last)
    }

    /// The move failed: `to` must be silent before the air returns (it is,
    /// and need not even answer, when it was never given the air).
    fn take_back(&self, to: Side, given: bool, was_running: bool, had_autostart: bool) -> Result<(), String> {
        let from = to.other();
        if given {
            self.set_autostart(to, false)?;
            self.stop(to)?;
            self.give_air(from)?;
        }
        self.set_autostart(from, had_autostart)?;
        if was_running && self.state(from)? == "stopped" {
            self.command(from, "start")?;
        }
        Ok(())
    }
}
