//! "Export of the air": a stretch of the broadcast as one video file. The
//! dialog asks the server what the stretch would be made of (recordings,
//! items of the as-run log, the schedule) before anything starts.

use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use serde_json::json;
use slint::ComponentHandle;

use lvx_core::history::{AsRunRecord, AsRunStatus};
use lvx_core::media::MediaKind;
use lvx_core::video::ExportFormat;

use super::export_format::{self, Choices};
use super::{Ctx, vec_model, with};
use crate::fmt::hms;
use crate::net::Msg;
use crate::shell::{AirExport, AppWindow, DateValue, SpanRow};

const TODAY: i32 = 0;
const INTERVAL: i32 = 1;
const PROGRAMME: i32 = 2;

/// Lines of the contents shown; the strip shows them all.
const MAX_SPANS: usize = 400;

#[derive(Default)]
pub struct AirExportState {
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    log_date: Option<NaiveDate>,
    programmes: Vec<Programme>,
    log_ticket: u64,
    /// Answers to older questions are dropped.
    ticket: u64,
    /// The name was made by the dialog, not typed.
    made_title: String,
}

/// Something that aired, ad breaks inside it included.
#[derive(Debug, Clone, PartialEq)]
struct Programme {
    title: String,
    media: String,
    from: NaiveDateTime,
    to: NaiveDateTime,
}

#[derive(serde::Deserialize)]
struct Preview {
    spans: Vec<Span>,
    duration_ms: i64,
    recorded_ms: i64,
    rebuilt_ms: i64,
    planned_ms: i64,
    missing_ms: i64,
    fast: bool,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(serde::Deserialize)]
struct Span {
    from: NaiveDateTime,
    to: NaiveDateTime,
    source: String,
    #[serde(default)]
    title: String,
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<AirExport>();
    g.on_show(|range| with(move |c| show(c, (range >= 0).then_some(range))));
    g.on_range_changed(|_| {
        with(|c| {
            load_log(c);
            changed(c);
        })
    });
    g.on_date_picked(|which, text| with(move |c| date_picked(c, which.as_str(), text.as_str())));
    g.on_time_edited(|| with(changed));
    g.on_programme_picked(|_| with(changed));
    g.on_format_changed(|| with(format_changed));
    g.on_start(|| with(start));
}

fn date_value(d: Option<NaiveDate>) -> DateValue {
    d.map_or(DateValue { year: 0, month: 0, day: 0 }, |d| DateValue { year: d.year(), month: d.month() as i32, day: d.day() as i32 })
}

fn now() -> NaiveDateTime {
    Local::now().naive_local().with_nanosecond(0).unwrap_or_default()
}

/// Open the dialog; `range`: on this kind of stretch, else on the last one.
pub fn show(c: &mut Ctx, range: Option<i32>) {
    if c.model.ch().is_empty() {
        return c.toast("Сначала выберите канал", true);
    }
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    let now = now();
    if c.air_export.from.is_none() {
        // the last hour to begin with
        let from = now - chrono::Duration::hours(1);
        c.air_export.from = Some(from.date());
        c.air_export.to = Some(now.date());
        c.air_export.log_date = Some(now.date());
        g.set_from_time(from.format("%H:%M:%S").to_string().into());
        g.set_to_time(now.format("%H:%M:%S").to_string().into());
        g.set_title("".into());
        let choices = choices(c);
        g.set_f_format(choices.form(&ExportFormat::default()));
    }
    if let Some(r) = range {
        g.set_range(r);
    }
    let choices = choices(c);
    g.set_sizes(choices.sizes());
    g.set_rates(choices.rates());
    g.set_qualities(choices.qualities());
    g.set_speeds(choices.speeds());
    g.set_sounds(choices.sounds());
    g.set_today(date_value(Some(now.date())));
    dates(c);
    format_changed(c);
    g.set_open(true);
    load_log(c);
    changed(c);
}

fn choices(c: &Ctx) -> Choices {
    Choices::new(&ExportFormat::default(), export_format::channel(c))
}

fn format_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    g.set_format_summary(choices(c).summary(&g.get_f_format()).into());
}

fn dates(c: &Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    g.set_from_date(date_value(c.air_export.from));
    g.set_to_date(date_value(c.air_export.to));
    g.set_log_date(date_value(c.air_export.log_date));
}

fn date_picked(c: &mut Ctx, which: &str, text: &str) {
    let Ok(d) = NaiveDate::parse_from_str(text.trim(), "%d.%m.%Y") else { return };
    match which {
        "from" => {
            c.air_export.from = Some(d);
            // the end follows a beginning moved past it
            if c.air_export.to.is_some_and(|t| t < d) {
                c.air_export.to = Some(d);
            }
        }
        "to" => c.air_export.to = Some(d),
        _ => {
            c.air_export.log_date = Some(d);
            load_log(c);
        }
    }
    dates(c);
    changed(c);
}

/// Programmes of the chosen day, for the list.
fn load_log(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    let Some(day) = c.air_export.log_date.filter(|_| g.get_range() == PROGRAMME) else { return };
    let ch = c.model.ch();
    c.air_export.log_ticket += 1;
    let ticket = c.air_export.log_ticket;
    c.air_export.programmes.clear();
    g.set_programmes(vec_model(vec![]));
    g.set_programme(-1);
    g.set_programmes_loading(true);
    c.worker.spawn(move |api| {
        let r: Result<Vec<AsRunRecord>, String> = api.get(&format!("/channels/{ch}/asrun?from={day}&to={day}"));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.air_export.log_ticket != ticket || c.model.ch() != ch {
                return;
            }
            let Some(ui) = c.window() else { return };
            let g = ui.global::<AirExport>();
            g.set_programmes_loading(false);
            match r {
                Ok(recs) => c.air_export.programmes = programmes(&recs),
                Err(e) => c.toast(crate::ru::server(&e), true),
            }
            let names =
                c.air_export.programmes.iter().map(|p| format!("{}–{} · {}", p.from.format("%H:%M"), p.to.format("%H:%M"), p.title).into());
            g.set_programmes(vec_model(names.collect()));
            // the last one that aired is the likely choice
            g.set_programme(c.air_export.programmes.len() as i32 - 1);
            changed(c);
        })))
    });
}

/// What aired as programmes: parts of one file go together with the ads
/// and jingles between them.
fn programmes(recs: &[AsRunRecord]) -> Vec<Programme> {
    let mut recs: Vec<&AsRunRecord> = recs.iter().filter(|r| r.status != AsRunStatus::Skipped && r.ended > r.started).collect();
    recs.sort_by_key(|r| r.started);
    let mut out: Vec<Programme> = Vec::new();
    for r in recs {
        if matches!(r.kind, MediaKind::Ad | MediaKind::Jingle | MediaKind::Promo | MediaKind::Filler) {
            continue;
        }
        match out.last_mut() {
            // a second part begins inside the file, a repeat from its start
            Some(p) if p.media == r.media && r.seek_ms.is_some_and(|s| s > 0) => p.to = r.ended,
            _ => out.push(Programme {
                title: if r.title.is_empty() { r.media.clone() } else { r.title.clone() },
                media: r.media.clone(),
                from: r.started,
                to: r.ended,
            }),
        }
    }
    out
}

/// `HH:MM:SS` or `HH:MM`; `24:00` is the end of the day.
fn at(date: NaiveDate, t: &str) -> Option<NaiveDateTime> {
    let t = t.trim();
    if t == "24:00" || t == "24:00:00" {
        return date.succ_opt()?.and_hms_opt(0, 0, 0);
    }
    let t = NaiveTime::parse_from_str(t, "%H:%M:%S").or_else(|_| NaiveTime::parse_from_str(t, "%H:%M")).ok()?;
    Some(date.and_time(t))
}

/// The chosen stretch; fields with mistakes are marked.
fn stretch(c: &Ctx) -> Option<(NaiveDateTime, NaiveDateTime, String)> {
    let ui = c.window()?;
    let g = ui.global::<AirExport>();
    g.set_e_from("".into());
    g.set_e_to("".into());
    let s = &c.air_export;
    match g.get_range() {
        TODAY => {
            let now = now();
            Some((now.date().and_hms_opt(0, 0, 0)?, now, format!("Эфир {}", now.format("%d.%m.%Y"))))
        }
        INTERVAL => {
            let from = at(s.from?, g.get_from_time().as_str());
            let to = at(s.to?, g.get_to_time().as_str());
            if from.is_none() {
                g.set_e_from("ЧЧ:ММ:СС".into());
            }
            if to.is_none() {
                g.set_e_to("ЧЧ:ММ:СС".into());
            }
            let (from, to) = (from?, to?);
            if to <= from {
                g.set_e_to("Раньше начала".into());
                return None;
            }
            Some((from, to, format!("Эфир {}", from.format("%d.%m.%Y %H-%M"))))
        }
        _ => {
            let p = s.programmes.get(usize::try_from(g.get_programme()).ok()?)?;
            Some((p.from, p.to, format!("{} {}", p.title, p.from.format("%d.%m.%Y"))))
        }
    }
}

/// The stretch changed: ask what it is made of once the typing stops.
fn changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    c.air_export.ticket += 1;
    let ticket = c.air_export.ticket;
    g.set_ready(false);
    g.set_error("".into());
    let chosen = stretch(c);
    g.set_loading(chosen.is_some());
    clear(c);
    let Some((from, to, title)) = chosen else { return };
    if g.get_title().is_empty() || g.get_title() == c.air_export.made_title.as_str() {
        g.set_title(title.as_str().into());
        c.air_export.made_title = title;
    }
    slint::Timer::single_shot(Duration::from_millis(400), move || {
        with(move |c| {
            if c.air_export.ticket == ticket {
                ask(c, ticket, from, to);
            }
        })
    });
}

fn clear(c: &Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    g.set_spans(vec_model(vec![]));
    g.set_warnings(vec_model(vec![]));
    for set in [AirExport::set_summary, AirExport::set_recorded, AirExport::set_rebuilt, AirExport::set_planned, AirExport::set_missing] {
        set(&g, "".into());
    }
}

fn ask(c: &mut Ctx, ticket: u64, from: NaiveDateTime, to: NaiveDateTime) {
    let ch = c.model.ch();
    let api = c.worker.api().patient(120);
    c.worker.spawn(move |_| {
        let r = api
            .post(&format!("/channels/{ch}/export/air/preview"), &json!({ "from": from, "to": to }))
            .and_then(|v| serde_json::from_value::<Preview>(v).map_err(|e| e.to_string()));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.air_export.ticket == ticket {
                previewed(c, r);
            }
        })))
    });
}

fn previewed(c: &mut Ctx, r: Result<Preview, String>) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    g.set_loading(false);
    let p = match r {
        Ok(p) => p,
        Err(e) => return g.set_error(crate::ru::server(&e).into()),
    };
    let time = |ms: i64| if ms > 0 { hms(ms) } else { String::new() };
    g.set_recorded(time(p.recorded_ms).into());
    g.set_rebuilt(time(p.rebuilt_ms).into());
    g.set_planned(time(p.planned_ms).into());
    g.set_missing(time(p.missing_ms).into());
    g.set_summary(
        match p.duration_ms {
            0 => "За это время ничего не выходило в эфир".to_string(),
            d => format!("Длительность видео {}", hms(d)),
        }
        .into(),
    );
    g.set_warnings(vec_model(p.warnings.iter().map(|w| crate::ru::server(w).into()).collect()));
    g.set_can_fast(p.fast);
    if !p.fast {
        g.set_mode(0);
    }
    g.set_spans(vec_model(span_rows(&p.spans)));
    g.set_ready(p.duration_ms > 0);
}

fn span_rows(spans: &[Span]) -> Vec<SpanRow> {
    let len = |s: &Span| (s.to - s.from).num_milliseconds().max(0) as f32;
    let total: f32 = spans.iter().map(len).sum::<f32>().max(1.0);
    spans
        .iter()
        .take(MAX_SPANS)
        .map(|s| SpanRow {
            source: s.source.as_str().into(),
            title: if s.source == "missing" {
                "ничего не выходило, в файл не попадёт"
            } else {
                s.title.as_str()
            }
            .into(),
            time: format!("{}–{}", s.from.format("%H:%M:%S"), s.to.format("%H:%M:%S")).into(),
            share: len(s) / total,
        })
        .collect()
}

fn start(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<AirExport>();
    if !g.get_ready() {
        return;
    }
    let Some((from, to, _)) = stretch(c) else { return };
    let body = json!({
        "from": from,
        "to": to,
        "fast": g.get_mode() == 1 && g.get_can_fast(),
        "format": choices(c).format(&g.get_f_format()),
        "title": g.get_title().trim(),
        "to_library": g.get_to_library(),
    });
    let ch = c.model.ch();
    g.set_ready(false);
    c.worker.spawn(move |api| {
        let r = api.post(&format!("/channels/{ch}/export/air"), &body);
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<AirExport>();
            match r {
                Ok(v) => {
                    if let Some(job) = v["job"].as_u64() {
                        super::jobs::started(c, job);
                    }
                    g.set_open(false);
                    c.toast("Эфир экспортируется в фоне, вещание не прерывается", false);
                }
                Err(e) => {
                    g.set_ready(true);
                    g.set_error(crate::ru::server(&e).into());
                }
            }
        })))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    fn rec(media: &str, kind: MediaKind, from: NaiveDateTime, to: NaiveDateTime, seek_ms: Option<i64>) -> AsRunRecord {
        AsRunRecord {
            channel: "main".into(),
            uid: "u".into(),
            media: media.into(),
            title: media.to_uppercase(),
            kind,
            category: None,
            block: None,
            rule: None,
            block_title: None,
            block_key: None,
            origin: None,
            planned_start: from,
            started: from,
            ended: to,
            planned_duration_ms: 0,
            seek_ms,
            played_ms: (to - from).num_milliseconds(),
            status: AsRunStatus::Completed,
            note: String::new(),
        }
    }

    #[test]
    fn parts_of_a_programme_go_together() {
        let v = programmes(&[
            rec("film", MediaKind::Program, t(10, 0), t(10, 30), None),
            rec("ad", MediaKind::Ad, t(10, 30), t(10, 33), None),
            rec("film", MediaKind::Program, t(10, 33), t(11, 0), Some(1_800_000)),
            // shown again: another programme
            rec("film", MediaKind::Program, t(11, 0), t(11, 57), None),
            rec("news", MediaKind::Program, t(11, 57), t(12, 0), None),
        ]);
        let got: Vec<_> = v.iter().map(|p| (p.title.as_str(), p.from, p.to)).collect();
        assert_eq!(got, [("FILM", t(10, 0), t(11, 0)), ("FILM", t(11, 0), t(11, 57)), ("NEWS", t(11, 57), t(12, 0))]);
    }

    #[test]
    fn what_never_aired_is_no_programme() {
        let mut r = rec("film", MediaKind::Program, t(10, 0), t(10, 30), None);
        r.status = AsRunStatus::Skipped;
        assert!(programmes(&[r]).is_empty());
    }

    #[test]
    fn times_of_the_interval() {
        let d = NaiveDate::from_ymd_opt(2026, 10, 21).unwrap();
        assert_eq!(at(d, "10:05"), Some(t(10, 5)));
        assert_eq!(at(d, "24:00"), d.succ_opt().unwrap().and_hms_opt(0, 0, 0));
        assert_eq!(at(d, "10:75"), None);
    }

    #[test]
    fn shares_of_the_strip_make_a_whole() {
        let s = |a, b, source: &str| Span { from: a, to: b, source: source.into(), title: "x".into() };
        let v = span_rows(&[s(t(10, 0), t(10, 45), "recording"), s(t(10, 45), t(11, 0), "log")]);
        assert_eq!((v[0].share, v[1].share), (0.75, 0.25));
        assert_eq!(v[1].time, "10:45:00–11:00:00");
    }
}
