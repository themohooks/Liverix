//! «Канал на сервере»: moving a channel of this computer to a server,
//! keeping both copies in step while the program is open, handing the air
//! over and back. The work itself is in [`crate::net::mirror`].

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use slint::{ComponentHandle, Model};

use super::{Ctx, jobs, vec_model, with};
use crate::model::ChannelEntry;
use crate::net::Msg;
use crate::net::api::{Api, enc};
use crate::net::mirror::run::{Conflict, Manifest, Remote, same_version};
use crate::net::mirror::{Choice, Link, Report, Side};
use crate::shell::{AppWindow, Chan, Mirror, MirrorConflict};

/// How often both sides are compared.
const EVERY: Duration = Duration::from_secs(30);

/// What the last synchronisation of a channel left to say.
#[derive(Debug, Clone, Default)]
struct Outcome {
    error: Option<String>,
    conflicts: Vec<Conflict>,
    clock: Option<i64>,
    missing: usize,
}

impl Outcome {
    fn of(r: &Result<Report, String>) -> Outcome {
        match r {
            Ok(r) => Outcome { error: None, conflicts: r.conflicts.clone(), clock: r.clock, missing: r.missing.len() },
            Err(e) => Outcome { error: Some(e.clone()), ..Default::default() },
        }
    }

    /// Text and whether it is a failure.
    fn note(&self) -> (String, bool) {
        if let Some(e) = &self.error {
            return (e.clone(), true);
        }
        let mut parts = Vec::new();
        if let Some(s) = self.clock {
            let dir = if s > 0 { "спешат" } else { "отстают" };
            parts.push(format!("Часы сервера {dir} на {}: сетка на сервере идёт по его времени.", crate::fmt::left(s.unsigned_abs())));
        }
        if self.missing > 0 {
            parts.push(format!("Файлов, которых нет ни здесь, ни на сервере: {}.", self.missing));
        }
        (parts.join(" "), false)
    }
}

thread_local! {
    static TIMER: slint::Timer = slint::Timer::default();
    static OUTCOMES: RefCell<HashMap<String, Outcome>> = RefCell::new(HashMap::new());
    static DIALOG: RefCell<Dialog> = RefCell::new(Dialog::default());
}

/// The channel the dialog is about.
#[derive(Default)]
struct Dialog {
    entry: Option<ChannelEntry>,
    /// Address and token of the servers offered.
    servers: Vec<(String, String)>,
    /// Channels of the chosen server.
    taken: Vec<String>,
    /// What the rows of the choice are, in their order: a synchronisation
    /// going on meanwhile must not shift them.
    conflicts: Vec<Conflict>,
    /// Number of the last check: older answers are dropped.
    check: u64,
}

/// Channels something is running for: a move outlives the window's switch
/// to another server, and nothing else may touch the channel meanwhile.
static BUSY: Mutex<Option<HashSet<String>>> = Mutex::new(None);

struct Busy(String);

impl Busy {
    fn take(id: &str) -> Option<Busy> {
        let mut g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        g.get_or_insert_default().insert(id.to_string()).then(|| Busy(id.to_string()))
    }

    fn is(id: &str) -> bool {
        BUSY.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(id))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if let Some(s) = BUSY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            s.remove(&self.0);
        }
    }
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Mirror>();
    g.on_show(|id| with(move |c| show(c, id.to_string())));
    g.on_server_changed(|| with(check));
    g.on_id_edited(|| with(validate));
    g.on_start(|| with(start));
    g.on_connect_server(|| {
        close();
        crate::shell::switch_server(None, None);
    });
    g.on_sync_now(|| with(|c| sync_now(c, Choice::default())));
    g.on_hand_over(|| with(ask_hand_over));
    g.on_open_server(|| with(open_server));
    g.on_unlink(|| with(ask_unlink));
    g.on_choose(|i, server| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let rows = ui.global::<Mirror>().get_conflicts();
            if let Some(row) = rows.row_data(i as usize) {
                rows.set_row_data(i as usize, MirrorConflict { server, ..row });
            }
        })
    });
    g.on_choose_all(|server| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let rows = ui.global::<Mirror>().get_conflicts();
            for i in 0..rows.row_count() {
                if let Some(row) = rows.row_data(i) {
                    rows.set_row_data(i, MirrorConflict { server, ..row });
                }
            }
        })
    });
    g.on_resolve(|| with(resolve));
    TIMER.with(|t| t.start(slint::TimerMode::Repeated, EVERY, || with(sync_all)));
}

fn close() {
    with(|c| {
        if let Some(ui) = c.window() {
            ui.global::<Mirror>().set_open(false);
        }
    });
}

fn token_of(url: &str) -> Option<String> {
    crate::connect::signed_in().into_iter().find(|(u, _)| u == url).map(|(_, t)| t)
}

/// Both copies of a linked channel.
fn link(local: &Api, id: &str, r: &Remote) -> Result<Link, String> {
    let token = token_of(&r.url).ok_or_else(|| format!("Войдите на сервер {} снова: сеанс не сохранён", r.url))?;
    Ok(Link { local: local.clone(), local_id: id.into(), server: Api::aside(&r.url, Some(token)), server_id: r.channel.clone() })
}

fn local_channels(local: &Api) -> Result<Vec<ChannelEntry>, String> {
    Ok(local.get::<Vec<Value>>("/channels")?.iter().filter_map(ChannelEntry::from_json).collect())
}

/// Run `work` off the UI thread and `then` on it, whatever channel is
/// open by that time.
fn later<T: Send + 'static>(c: &Ctx, work: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(&mut Ctx, T) + Send + 'static) {
    let notify = c.worker.notifier();
    std::thread::spawn(move || {
        let r = work();
        notify(Msg::Apply(Box::new(move |c| then(c, r))));
    });
}

// --- synchronisation while the program is open ------------------------------

static RUNNING: AtomicBool = AtomicBool::new(false);

fn sync_all(c: &mut Ctx) {
    let Some(local) = crate::shell::local_api() else { return };
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::Release);
        }
    }
    let work = move || {
        let _done = Done;
        let mut out = Vec::new();
        for e in local_channels(&local).unwrap_or_default() {
            // the first copy is continued by the user
            let Some(r) = e.remote.as_ref().filter(|r| r.synced_at.is_some()) else { continue };
            let Some(_busy) = Busy::take(&e.id) else { continue };
            let result = link(&local, &e.id, r).and_then(|l| l.sync(&Choice::default(), &|_, _| true));
            out.push((e, result));
        }
        out
    };
    later(c, work, |c, list| {
        for (e, r) in list {
            finished(c, &e, &r);
        }
    });
}

/// Take in what a synchronisation did; new trouble is told once.
fn finished(c: &mut Ctx, e: &ChannelEntry, r: &Result<Report, String>) {
    let now = Outcome::of(r);
    let was = OUTCOMES.with(|o| o.borrow_mut().insert(e.id.clone(), now.clone())).unwrap_or_default();
    if let Ok(r) = r
        && r.changed()
    {
        c.load_all();
    }
    let id = e.id.clone();
    if !now.conflicts.is_empty() && now.conflicts != was.conflicts {
        let text = format!("Канал «{}»: одно и то же изменено и здесь, и на сервере", e.label());
        c.toast_with(text, "Выбрать", move |c| show(c, id));
    } else if let Some(text) = now.error.filter(|_| was.error.is_none()) {
        c.toast(format!("Канал «{}» не синхронизирован. {text}", e.label()), true);
    }
    refresh_dialog(c, &e.id);
}

fn showing_link(c: &Ctx) -> bool {
    c.window().is_some_and(|ui| {
        let g = ui.global::<Mirror>();
        g.get_open() && g.get_view() == "linked"
    })
}

/// The open dialog shows how things are now.
fn refresh_dialog(c: &mut Ctx, id: &str) {
    if showing_link(c) && DIALOG.with(|d| d.borrow().entry.as_ref().is_some_and(|e| e.id == id)) {
        load(c, id.to_string(), true);
    }
}

// --- the dialog -------------------------------------------------------------

fn show(c: &mut Ctx, id: String) {
    if let Some(ui) = c.window() {
        ui.global::<Chan>().set_open(false);
    }
    load(c, id, false);
}

/// `again`: only bring an open dialog up to date.
fn load(c: &mut Ctx, id: String, again: bool) {
    let Some(local) = crate::shell::local_api() else { return };
    let work = move || {
        let e = local_channels(&local)?.into_iter().find(|e| e.id == id).ok_or("Канала больше нет на этом компьютере")?;
        Ok::<_, String>((e, crate::connect::signed_in()))
    };
    later(c, work, move |c, r| match r {
        _ if again && !showing_link(c) => {}
        Err(e) => c.toast(e, true),
        Ok((e, servers)) => fill(c, e, servers),
    });
}

fn fill(c: &mut Ctx, e: ChannelEntry, servers: Vec<(String, String)>) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Mirror>();
    g.set_channel_name(e.label().into());
    g.set_busy(Busy::is(&e.id));
    let id = e.id.clone();
    if let Some(r) = &e.remote {
        let o = OUTCOMES.with(|o| o.borrow().get(&e.id).cloned()).unwrap_or_default();
        let (note, error) = o.note();
        g.set_place(format!("{} · канал «{}»", r.label, r.channel).into());
        g.set_server_air(r.on_air);
        g.set_complete(r.synced_at.is_some());
        g.set_synced(r.synced_at.map(|t| t.format("%d.%m.%Y %H:%M").to_string()).unwrap_or_default().into());
        g.set_note(note.into());
        g.set_note_error(error);
        g.set_conflict_count(o.conflicts.len() as i32);
        g.set_conflicts(vec_model(
            o.conflicts.iter().map(|x| MirrorConflict { label: x.label.as_str().into(), server: false }).collect::<Vec<_>>(),
        ));
        g.set_view("linked".into());
        DIALOG.with(|d| d.borrow_mut().conflicts = o.conflicts);
    } else {
        g.set_servers(vec_model(servers.iter().map(|(u, _)| u.as_str().into()).collect::<Vec<slint::SharedString>>()));
        g.set_server(0);
        g.set_id(e.id.as_str().into());
        g.set_air(true);
        g.set_volume("".into());
        g.set_problem("".into());
        g.set_view("setup".into());
    }
    let setup = e.remote.is_none();
    DIALOG.with(|d| {
        let mut d = d.borrow_mut();
        (d.entry, d.servers) = (Some(e), servers);
    });
    g.set_open(true);
    if setup {
        measure(c, id);
        check(c);
    }
}

/// How much there is to copy.
fn measure(c: &mut Ctx, id: String) {
    let Some(local) = crate::shell::local_api() else { return };
    let path = format!("/channels/{}/mirror", enc(&id));
    later(
        c,
        move || local.patient(300).get::<Manifest>(&path),
        move |c, m| {
            let Some(ui) = c.window() else { return };
            if !DIALOG.with(|d| d.borrow().entry.as_ref().is_some_and(|e| e.id == id)) {
                return;
            }
            let text = match m {
                Ok(m) => {
                    let there = m.files.iter().filter(|f| !f.missing);
                    let (n, size) = there.fold((0, 0), |(n, s), f| (n + 1, s + f.size));
                    let lost = m.files.len() - n;
                    let lost = if lost > 0 { format!("; не найдено на диске: {lost}") } else { String::new() };
                    format!("Файлов: {n}, {}{lost}", crate::fmt::bytes(size))
                }
                Err(e) => e,
            };
            ui.global::<Mirror>().set_volume(text.into());
        },
    );
}

fn chosen_server(c: &Ctx) -> Option<(String, String)> {
    let i = c.window()?.global::<Mirror>().get_server();
    DIALOG.with(|d| d.borrow().servers.get(usize::try_from(i).ok()?).cloned())
}

fn is_open_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    !["localhost", "127.", "[::1]"].iter().any(|h| rest.starts_with(h))
}

/// Does the chosen server take channels, and which ids it has.
fn check(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Mirror>();
    let Some((url, token)) = chosen_server(c) else { return };
    g.set_insecure(is_open_http(&url));
    g.set_checking(true);
    g.set_problem("".into());
    let n = DIALOG.with(|d| {
        let mut d = d.borrow_mut();
        d.taken.clear();
        d.check += 1;
        d.check
    });
    let work = move || {
        let api = Api::aside(&url, Some(token));
        let v: Value = api.get("/version")?;
        same_version(env!("CARGO_PKG_VERSION"), v["version"].as_str().unwrap_or("?"))?;
        if !v["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "channel_mirror")) {
            return Err("Сервер не умеет принимать каналы: обновите его".to_string());
        }
        let list: Vec<Value> = api.get("/channels")?;
        Ok(list.iter().filter_map(|v| v["channel"].as_str().map(str::to_string)).collect::<Vec<_>>())
    };
    later(c, work, move |c, r| {
        let Some(ui) = c.window() else { return };
        if DIALOG.with(|d| d.borrow().check) != n {
            return;
        }
        let g = ui.global::<Mirror>();
        g.set_checking(false);
        match r {
            Ok(ids) => {
                DIALOG.with(|d| d.borrow_mut().taken = ids);
                validate(c);
            }
            Err(e) => g.set_problem(e.into()),
        }
    });
}

fn validate(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Mirror>();
    let id = g.get_id().trim().to_string();
    let taken = DIALOG.with(|d| d.borrow().taken.contains(&id));
    g.set_problem(id_problem(&id, taken).into());
}

fn id_problem(id: &str, taken: bool) -> &'static str {
    if !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        "Идентификатор: допустимы латиница, цифры, «-» и «_»"
    } else if taken {
        "На сервере уже есть канал с таким идентификатором: укажите другой"
    } else {
        ""
    }
}

/// The dialog's channel, its link and the sole right to work with it.
fn begin(c: &mut Ctx) -> Option<(ChannelEntry, Api, Busy)> {
    let e = DIALOG.with(|d| d.borrow().entry.clone())?;
    let local = crate::shell::local_api()?;
    let Some(busy) = Busy::take(&e.id) else {
        c.toast(format!("Канал «{}» уже синхронизируется: подождите немного", e.label()), false);
        return None;
    };
    if let Some(ui) = c.window() {
        ui.global::<Mirror>().set_busy(true);
    }
    Some((e, local, busy))
}

/// Run `work` as a transfer in the job list.
fn run(
    c: &mut Ctx,
    title: String,
    e: ChannelEntry,
    busy: Busy,
    work: impl FnOnce(&dyn Fn(u64, u64) -> bool) -> Result<Report, String> + Send + 'static,
    done: impl FnOnce(&mut Ctx, &ChannelEntry, Report) + Send + 'static,
) {
    let result = std::sync::Arc::new(Mutex::new(None::<Report>));
    let slot = result.clone();
    let channel = Some(e.id.clone());
    jobs::transfer(
        c,
        title,
        channel,
        move |_, progress| {
            let _busy = busy;
            let r = work(progress)?;
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            Ok(Value::Null)
        },
        move |c, r| {
            super::channels::reload_list(c);
            let report = result.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            match r {
                Ok(_) => {
                    finished(c, &e, &Ok(report.clone()));
                    done(c, &e, report);
                }
                Err(text) => {
                    OUTCOMES.with(|o| o.borrow_mut().insert(e.id.clone(), Outcome { error: Some(text.clone()), ..Default::default() }));
                    c.toast(text, true);
                    refresh_dialog(c, &e.id);
                }
            }
        },
    );
}

fn start(c: &mut Ctx) {
    validate(c);
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Mirror>();
    if !g.get_problem().is_empty() {
        return;
    }
    let (server_id, air) = (g.get_id().trim().to_string(), g.get_air());
    let Some((url, token)) = chosen_server(c) else { return };
    let Some((e, local, busy)) = begin(c) else { return };
    g.set_open(false);
    let title = format!("Перенос канала «{}» на сервер", e.label());
    let (id, name) = (e.id.clone(), e.label().to_string());
    let label = crate::shell::place_label(&url);
    let work = move |progress: &dyn Fn(u64, u64) -> bool| {
        let server = Api::aside(&url, Some(token));
        server.patient(60).post("/channels", &json!({ "id": server_id, "name": name, "empty": true }))?;
        let l = Link { local, local_id: id, server, server_id: server_id.clone() };
        l.save_remote(&Remote { url, label, channel: server_id, ..Default::default() })?;
        copy_all(&l, air, progress)
    };
    run(c, title, e, busy, work, move |c, e, _| {
        let text = if air {
            format!("Канал «{}» вещает с сервера", e.label())
        } else {
            format!("Канал «{}» скопирован на сервер", e.label())
        };
        let id = e.id.clone();
        c.toast_with(text, "Открыть на сервере", move |c| open_linked(c, id));
    });
}

/// The first copy: the computer's version of everything.
fn copy_all(l: &Link, air: bool, progress: &dyn Fn(u64, u64) -> bool) -> Result<Report, String> {
    let first = l.sync(&Choice { all: Some(Side::Local), ..Default::default() }, progress)?;
    if !air {
        return Ok(first);
    }
    let r = l.hand_over(Side::Server, Some(true), progress)?;
    Ok(Report { to_server: first.to_server + r.to_server, files: first.files + r.files, ..r })
}

fn sync_now(c: &mut Ctx, choice: Choice) {
    let Some((e, local, busy)) = begin(c) else { return };
    let Some(r) = e.remote.clone() else { return };
    let (id, first) = (e.id.clone(), r.synced_at.is_none());
    let title = format!("Синхронизация канала «{}»", e.label());
    let work = move |progress: &dyn Fn(u64, u64) -> bool| {
        let l = link(&local, &id, &r)?;
        if first { copy_all(&l, false, progress) } else { l.sync(&choice, progress) }
    };
    run(c, title, e, busy, work, |c, e, r| {
        if r.conflicts.is_empty() {
            let text = if r.changed() { "изменения перенесены" } else { "изменений нет" };
            c.toast(format!("Канал «{}»: {text}", e.label()), false);
        }
    });
}

fn resolve(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Mirror>();
    let open = DIALOG.with(|d| d.borrow().conflicts.clone());
    let keys: BTreeMap<String, Side> = open
        .into_iter()
        .zip(g.get_conflicts().iter())
        .map(|(k, row)| (k.key, if row.server { Side::Server } else { Side::Local }))
        .collect();
    g.set_view("linked".into());
    sync_now(c, Choice { all: None, keys });
}

fn ask_hand_over(c: &mut Ctx) {
    let Some(e) = DIALOG.with(|d| d.borrow().entry.clone()) else { return };
    let to = if e.remote.as_ref().is_some_and(|r| r.on_air) { Side::Local } else { Side::Server };
    let (title, text, ok) = match to {
        Side::Server => (
            "Передать эфир серверу?",
            "Вещание с компьютера остановится и продолжится с сервера с того же места. Между ними будет перерыв в несколько секунд.",
            "Передать",
        ),
        Side::Local => (
            "Вернуть эфир на компьютер?",
            "Вещание с сервера остановится и продолжится с этого компьютера с того же места. Между ними будет перерыв в несколько секунд.",
            "Вернуть",
        ),
    };
    c.confirm(title, text, ok, move |c| hand_over(c, to));
}

fn hand_over(c: &mut Ctx, to: Side) {
    let Some((e, local, busy)) = begin(c) else { return };
    let Some(r) = e.remote.clone() else { return };
    let id = e.id.clone();
    let title = format!("Передача эфира канала «{}»", e.label());
    let work = move |progress: &dyn Fn(u64, u64) -> bool| link(&local, &id, &r)?.hand_over(to, None, progress);
    run(c, title, e, busy, work, move |c, e, _| {
        let place = if to == Side::Server { "на сервере" } else { "на этом компьютере" };
        c.toast(format!("Эфир канала «{}» теперь {place}", e.label()), false);
    });
}

fn ask_unlink(c: &mut Ctx) {
    let Some(e) = DIALOG.with(|d| d.borrow().entry.clone()) else { return };
    let text = if e.remote.as_ref().is_some_and(|r| r.on_air) {
        "Программа перестанет считать, что эфиром управляет сервер, но не остановит его. Если канал вещает и там, и здесь, обе трансляции пойдут по одному ключу. Сначала остановите канал на сервере или верните эфир."
    } else {
        "Канал останется и на компьютере, и на сервере, но изменения больше не будут переноситься."
    };
    c.ask("Отвязать канал от сервера?", text, "Отвязать", |c| {
        let Some((e, local, busy)) = begin(c) else { return };
        let path = format!("/channels/{}/mirror/remote", enc(&e.id));
        let work = move || {
            let _busy = busy;
            local.delete(&path)
        };
        later(c, work, move |c, r| {
            OUTCOMES.with(|o| o.borrow_mut().remove(&e.id));
            close_dialog(c);
            super::channels::reload_list(c);
            match r {
                Ok(_) => c.toast(format!("Канал «{}» отвязан от сервера", e.label()), false),
                Err(e) => c.toast(e, true),
            }
        });
    });
}

fn close_dialog(c: &Ctx) {
    if let Some(ui) = c.window() {
        ui.global::<Mirror>().set_open(false);
    }
}

fn open_server(c: &mut Ctx) {
    let Some(id) = DIALOG.with(|d| d.borrow().entry.as_ref().map(|e| e.id.clone())) else { return };
    close_dialog(c);
    open_linked(c, id);
}

/// Show the server's copy of a channel of this computer.
fn open_linked(c: &mut Ctx, id: String) {
    let Some(local) = crate::shell::local_api() else { return };
    let work = move || local_channels(&local).map(|l| l.into_iter().find(|e| e.id == id).and_then(|e| e.remote));
    later(c, work, |c, r| {
        let r = match r {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(e) => return c.toast(e, true),
        };
        if c.remote && c.worker.api().base == r.url {
            super::channels::select(c, r.channel);
            return;
        }
        match crate::shell::other_places().into_iter().find(|p| p.base == r.url) {
            // the window is connected anew: outside this context
            Some(p) => slint::Timer::single_shot(Duration::ZERO, move || crate::shell::open_channel_on(p, r.channel)),
            None => c.toast(format!("Войдите на сервер {} снова", r.url), true),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_open_connections_over_the_network_are_warned_about() {
        assert!(is_open_http("http://10.0.0.5:8080"));
        assert!(!is_open_http("https://tv.example"));
        assert!(!is_open_http("http://127.0.0.1:8080"));
    }

    #[test]
    fn a_channel_has_one_worker_at_a_time() {
        let first = Busy::take("test-busy");
        assert!(first.is_some() && Busy::take("test-busy").is_none());
        drop(first);
        assert!(!Busy::is("test-busy"));
    }

    #[test]
    fn taken_and_wrong_ids_are_refused() {
        assert_eq!(id_problem("tv-1", false), "");
        assert!(!id_problem("tv-1", true).is_empty());
        assert!(!id_problem("канал", false).is_empty());
    }
}
