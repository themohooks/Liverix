//! Home and On-Air screens: now / next, queue, quick actions, transport.

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use lvx_core::graphics::ElementKind;
use lvx_core::rundown::{Origin, RundownItem};

use super::{Ctx, cmd, thumbs, with};
use crate::fmt::{hms, item_kind};
use crate::shell::{Air, AppWindow, DetailField, DetailSection, GfxRow, ItemDetail, MediaPick, NextInfo, NowInfo, QueueRow};

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn strings(v: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    model(v.into_iter().map(SharedString::from).collect())
}

pub fn connect(ui: &AppWindow) {
    let a = ui.global::<Air>();
    a.on_inspect_queue(|uid| with(move |c| inspect_queue(c, uid.as_str())));
    a.on_queue_action(|uid, action| with(move |c| queue_action(c, uid.as_str(), action.as_str())));
    a.on_transport(|action| with(move |c| transport(c, action.as_str())));
    a.on_maint_open(|mode| with(move |c| maint_open(c, mode)));
    a.on_maint_pick(|| {
        with(|c| {
            let resume = c.window().is_some_and(|ui| ui.global::<Air>().get_maint_dialog() == 2);
            let title = if resume {
                "С чего возобновить эфир"
            } else {
                "Что показывать во время профилактики"
            };
            super::picker::open(c, super::picker::Target::Maintenance, title);
        })
    });
    a.on_maint_clear(|| with(|c| maint_picked(c, String::new())));
    a.on_maint_confirm(|| with(maint_confirm));
    a.on_search_media(|_| with(media_results));
    a.on_play_now(|id| {
        with(move |c| {
            let title = c.model.library.iter().find(|m| m.id == id.as_str()).map(|m| m.title.clone()).unwrap_or_else(|| id.to_string());
            let id = id.to_string();
            c.ask(
                "Показать сейчас?",
                &format!("Текущий элемент будет прерван, в эфир пойдёт «{title}»."),
                "Показать сейчас",
                move |c| c.command(json!({ "cmd": "play_now", "media": id })),
            );
        })
    });
    a.on_queue_media(|id| with(move |c| c.command(json!({ "cmd": "queue", "media": id.as_str() }))));
    a.on_ad_break(|i, now| {
        with(move |c| {
            let Some(b) = c.model.rules.ad_breaks.get(i as usize).map(|b| b.id.clone()) else { return };
            if now {
                c.ask(
                    "Запустить рекламу сейчас?",
                    "Текущий элемент будет прерван.",
                    "Запустить",
                    move |c| c.command(json!({ "cmd": "ad_break", "ad_break": b, "now": true })),
                );
            } else {
                c.command(json!({ "cmd": "ad_break", "ad_break": b, "now": false }));
            }
        })
    });
    a.on_switch_schedule(|i| {
        with(move |c| {
            let id: Value = match i {
                0 => Value::Null,
                n => match c.model.schedules.schedules.get(n as usize - 1) {
                    Some(s) => json!(s.id),
                    None => return,
                },
            };
            c.command(json!({ "cmd": "switch_schedule", "schedule": id }));
        })
    });
    a.on_graphic(|id, action| {
        with(move |c| {
            let body = if action == "auto" {
                json!({ "cmd": "graphic_auto", "element": id.as_str() })
            } else {
                json!({ "cmd": "graphic", "element": id.as_str(), "action": action.as_str() })
            };
            c.command(body);
        })
    });
    a.on_guest_apply(|id, i| with(move |c| super::graphics::guests::apply_on_air(c, id.to_string(), i)));
    a.on_seek_to(|f| {
        with(move |c| {
            let Some(it) = c.model.status.on_air.as_ref().and_then(|o| o.item.as_ref()) else { return };
            let to = (f.clamp(0.0, 1.0) as f64 * it.duration_ms as f64) as i64;
            c.command(json!({ "cmd": "seek", "to_ms": to }));
        })
    });
    a.on_seek_by(|s| with(move |c| c.command(json!({ "cmd": "seek", "by_ms": s as i64 * 1000 }))));
    a.on_time_of(|s| hms((s.max(0.0) * 1000.0) as i64).into());
    a.on_apply_ticker(|text| {
        with(move |c| {
            let value = if text.trim().is_empty() { Value::Null } else { json!(text.as_str()) };
            c.command(json!({ "cmd": "set_var", "key": "ticker", "value": value }));
        })
    });
}

pub fn transport(c: &mut Ctx, action: &str) {
    match action {
        "start" => super::shell::encoder_command(c, c.model.ch(), "start"),
        "stop" if !c.prefs.confirm_exit => c.command(cmd("stop")),
        "stop" => c.ask(
            "Остановить вещание?",
            "Зрители увидят обрыв трансляции. Состояние эфира будет сохранено, продолжить можно кнопкой «Начать вещание».",
            "Остановить",
            |c| c.command(cmd("stop")),
        ),
        "skip" => c.command(cmd("skip")),
        "restart" => c.command(cmd("restart")),
        "restart-schedule" => c.ask(
            "Начать сетку с самого начала?",
            "Сейчас выйдет первый блок сегодняшней сетки, плейлисты начнутся с первой строки. Текущий ролик прервётся, ручной режим и профилактика закончатся, очередь оператора очистится. Блоки, время которых ещё не наступило, начнутся вовремя.",
            "Начать сначала",
            |c| c.command(cmd("restart_schedule")),
        ),
        "manual-on" => c.command(json!({ "cmd": "manual", "enabled": true })),
        "manual-off" => c.command(json!({ "cmd": "manual", "enabled": false })),
        "clear-queue" => c.ask(
            "Очистить очередь оператора?",
            "Все ролики, добавленные вручную, будут убраны из очереди.",
            "Очистить",
            |c| c.command(cmd("clear_queue")),
        ),
        _ => {}
    }
}

/// Open the maintenance dialog: 1 to interrupt the broadcast, 2 to resume it.
/// Nothing is chosen at first: the standby slate / straight to the schedule.
fn maint_open(c: &mut Ctx, mode: i32) {
    maint_picked(c, String::new());
    if let Some(ui) = c.window() {
        ui.global::<Air>().set_maint_dialog(mode);
    }
}

/// The media chosen in the maintenance dialog ("" = none).
pub(super) fn maint_picked(c: &mut Ctx, id: String) {
    let Some(ui) = c.window() else { return };
    let a = ui.global::<Air>();
    let (title, kind, dur) = if id.is_empty() { Default::default() } else { super::picker::describe(c, &id) };
    a.set_maint_media(id.into());
    a.set_maint_title(title.into());
    a.set_maint_kind(kind.into());
    a.set_maint_duration(dur.into());
}

fn maint_confirm(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let a = ui.global::<Air>();
    let media = a.get_maint_media().to_string();
    let media = (!media.is_empty()).then_some(media);
    let body = if a.get_maint_dialog() == 2 {
        json!({ "cmd": "resume", "media": media })
    } else {
        json!({ "cmd": "maintenance", "media": media })
    };
    a.set_maint_dialog(0);
    c.command(body);
}

/// Live part: now / next (every status update).
pub fn status_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let a = ui.global::<Air>();
    let s = &c.model.status;
    let now = match s.on_air.as_ref().and_then(|o| o.item.as_ref().map(|i| (o, i))) {
        Some((o, it)) => {
            let dev = o.deviation_ms / 1000;
            NowInfo {
                has_item: true,
                title: it.title.clone().into(),
                kind: item_kind(it).into(),
                block: it.block_title.clone().unwrap_or_default().into(),
                elapsed: hms(o.elapsed_ms).into(),
                remaining: hms(o.remaining_ms).into(),
                duration: hms(it.duration_ms).into(),
                progress: (o.elapsed_ms as f32 / it.duration_ms.max(1) as f32).clamp(0.0, 1.0),
                deviation: format!("{dev:+} с").into(),
                deviation_warn: dev.abs() > 10,
                started: it.start.format("%H:%M:%S").to_string().into(),
                ends: it.end().format("%H:%M:%S").to_string().into(),
                seekable: !it.media.is_empty()
                    && !matches!(it.kind, lvx_core::media::MediaKind::Stream | lvx_core::media::MediaKind::Image),
                duration_s: (it.duration_ms / 1000) as i32,
            }
        }
        None => NowInfo::default(),
    };
    let next_media = s.next.as_ref().map(|n| n.media.clone()).unwrap_or_default();
    let next = NextInfo {
        has_item: s.next.is_some(),
        title: s.next.as_ref().map(|n| n.title.clone()).unwrap_or_default().into(),
        kind: s.next.as_ref().map(item_kind).unwrap_or("program").into(),
        start: s.next.as_ref().map(|n| n.start.format("%H:%M:%S").to_string()).unwrap_or_default().into(),
        duration: s.next.as_ref().map(|n| hms(n.duration_ms)).unwrap_or_default().into(),
        media: next_media.clone().into(),
        program_title: s
            .next_program
            .as_ref()
            .map(|p| match &p.block_title {
                Some(b) if !b.is_empty() => format!("{b} — {}", p.title),
                _ => p.title.clone(),
            })
            .unwrap_or_default()
            .into(),
        program_start: s.next_program.as_ref().map(|p| p.start.format("%H:%M").to_string()).unwrap_or_default().into(),
        program_in: s.time_to_next_program_ms.map(|t| hms(t.max(0))).unwrap_or_default().into(),
    };
    let current_uid = s.on_air.as_ref().and_then(|o| o.item.as_ref()).map(|i| i.uid.clone());
    let next_uid = s.next.as_ref().map(|i| i.uid.clone());
    let active: Vec<String> = s.graphics.iter().map(|g| g.element.clone()).collect();
    a.set_now(now);
    a.set_next(next);
    thumbs::request(c, &next_media);
    match c.thumbs.get(&next_media) {
        Some(img) => {
            a.set_next_thumb(img);
            a.set_has_next_thumb(true);
        }
        None => a.set_has_next_thumb(false),
    }
    if (current_uid.clone(), next_uid.clone()) != c.air_marks {
        c.air_marks = (current_uid, next_uid);
        queue_changed(c);
    }
    graphics_rows(c, &active);
}

/// Queue rows (rundown) with current / next markers.
pub fn queue_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let a = ui.global::<Air>();
    let r = &c.model.rundown;
    let (cur, nxt) = (&c.air_marks.0, &c.air_marks.1);
    let skip = cur.as_ref().and_then(|u| r.items.iter().position(|i| &i.uid == u)).unwrap_or(0);
    let mut last_block = None;
    // looked up once, not per row: the queue is rebuilt every few seconds
    let scene_ids: std::collections::HashSet<&str> = c.model.library.iter().filter(|m| m.is_scene()).map(|m| m.id.as_str()).collect();
    let editable_ids: std::collections::HashSet<&str> =
        c.model.library.iter().filter(|m| super::editor::can_montage(m)).map(|m| m.id.as_str()).collect();
    // timed actions and premieres run by the clock, apart from the plan:
    // their marks go between the items, from now to the end of the plan
    let now = chrono::Local::now().naive_local();
    let shown = r.items.iter().skip(skip).take(300);
    let until = shown.clone().next_back().map_or(now, |it| it.end()).max(now + chrono::Duration::hours(24));
    let marks = super::automation::marks(c, now, until);
    let mut marks = marks.iter().peekable();
    let mut item_row = |it: &RundownItem| {
        let block_start = it.block_key != last_block;
        last_block = it.block_key.clone();
        let scene = !it.media.is_empty() && scene_ids.contains(it.media.as_str());
        let why = why_of(&c.model, it, scene);
        let mut row = queue_row(it, why, block_start, cur.as_deref() == Some(it.uid.as_str()), nxt.as_deref() == Some(it.uid.as_str()));
        row.can_montage = editable_ids.contains(it.media.as_str());
        if scene {
            row.kind = "scene".into();
        }
        row
    };
    let mut rows: Vec<QueueRow> = Vec::new();
    for it in shown {
        while let Some(m) = marks.next_if(|m| m.at <= it.start) {
            rows.push(mark_row(m));
        }
        rows.push(item_row(it));
    }
    rows.extend(marks.map(mark_row));
    // same length (the usual case): changed rows only, the list keeps its place
    let current = a.get_queue();
    if current.row_count() == rows.len() && !rows.is_empty() {
        for (i, r) in rows.into_iter().enumerate() {
            if current.row_data(i).as_ref() != Some(&r) {
                current.set_row_data(i, r);
            }
        }
    } else {
        a.set_queue(model(rows));
    }
    a.set_queue_summary(format!("{} элементов · {}", r.items.len(), hms(r.total_ms())).into());
    a.set_warnings(strings(r.warnings.iter().map(|w| {
        let at = w.at.map(|t| t.format("%H:%M:%S").to_string()).unwrap_or_default();
        let text = crate::ru::server(&w.message);
        if at.is_empty() { text } else { format!("{at} — {text}") }
    })));
}

/// Why a non-main item is in the queue: the rule (by name) that inserted
/// it, a scene covering a gap.
fn why(m: &crate::model::Model, it: &RundownItem) -> Option<String> {
    why_of(m, it, is_scene(m, it))
}

fn why_of(m: &crate::model::Model, it: &RundownItem, scene: bool) -> Option<String> {
    let rule = it.rule.as_ref().map(|id| {
        m.rules.rules.iter().find(|r| &r.id == id).map_or(id.clone(), |r| if r.name.is_empty() { r.id.clone() } else { r.name.clone() })
    });
    match (scene, rule, it.origin) {
        (true, Some(r), _) => Some(format!("сцена по правилу «{r}»")),
        (true, None, Origin::Filler) => Some("сцена: заполнение пустоты".into()),
        (true, None, Origin::Main) => Some("сцена".into()),
        (false, Some(r), _) => Some(format!("правило «{r}»")),
        _ => None,
    }
}

fn is_scene(m: &crate::model::Model, it: &RundownItem) -> bool {
    !it.media.is_empty() && m.library.iter().any(|x| x.id == it.media && x.is_scene())
}

/// Context menu of a queue row.
fn queue_action(c: &mut Ctx, uid: &str, action: &str) {
    if open_mark(c, uid) {
        return;
    }
    let Some(it) = c.model.rundown.items.iter().find(|it| it.uid == uid).cloned() else { return };
    match action {
        "details" => inspect_queue(c, uid),
        "play-item" => {
            let uid = it.uid.clone();
            c.ask(
                "Запустить досрочно?",
                &format!(
                    "Текущий элемент будет прерван, сейчас в эфир пойдёт «{}» (по плану в {}). План эфира пересчитается.",
                    it.title,
                    it.start.format("%H:%M:%S")
                ),
                "Запустить",
                move |c| c.command(json!({ "cmd": "play_item", "uid": uid })),
            );
        }
        "queue-again" => c.command(json!({ "cmd": "queue", "media": it.media })),
        // an upcoming item: off the air, the rest of the queue moves up
        "skip-item" => c.command(json!({ "cmd": "skip_item", "uid": it.uid })),
        "skip" => c.ask(
            "Пропустить текущий элемент?",
            &format!("«{}» будет остановлен, в эфир пойдёт следующий.", it.title),
            "Пропустить",
            |c| c.command(cmd("skip")),
        ),
        "restart" => c.ask("Начать заново?", &format!("«{}» начнётся с начала.", it.title), "Начать заново", |c| c.command(cmd("restart"))),
        "video-edit" => super::editor::open(c, &it.media),
        _ => {}
    }
}

fn field(key: &str, value: impl Into<String>) -> DetailField {
    DetailField { key: key.into(), value: value.into().into(), mono: false }
}

fn mono(key: &str, value: impl Into<String>) -> DetailField {
    DetailField { key: key.into(), value: value.into().into(), mono: true }
}

fn section(title: &str, fields: Vec<DetailField>) -> Option<DetailSection> {
    (!fields.is_empty()).then(|| DetailSection { title: title.into(), fields: ModelRc::new(VecModel::from(fields)) })
}

/// "Через 12 мин", "Через 2 ч 05 мин".
fn time_until(ms: i64) -> String {
    let min = (ms + 59_999) / 60_000;
    match min {
        ..=0 => "Сейчас".into(),
        1..=59 => format!("Через {min} мин"),
        _ => format!("Через {} ч {:02} мин", min / 60, min % 60),
    }
}

/// The "Подробности" window of a queue item: timing, place in the plan,
/// the file and its streams, tags and the fields of the item.
fn inspect_queue(c: &mut Ctx, uid: &str) {
    if open_mark(c, uid) {
        return;
    }
    let Some(it) = c.model.rundown.items.iter().find(|it| it.uid == uid).cloned() else { return };
    let Some(ui) = c.window() else { return };
    let m = c.model.library.iter().find(|m| m.id == it.media).cloned();
    let why = why(&c.model, &it);
    let now = chrono::Local::now().naive_local();
    let (state, state_text) = if c.air_marks.0.as_deref() == Some(uid) {
        (1, "В эфире".to_string())
    } else if c.air_marks.1.as_deref() == Some(uid) {
        (2, format!("Следующий · {}", time_until((it.start - now).num_milliseconds())))
    } else if it.end() <= now {
        (0, "Уже прошёл".to_string())
    } else {
        (3, time_until((it.start - now).num_milliseconds()))
    };

    let mut plan = vec![field("Блок", it.block_title.clone().or(it.block.clone()).unwrap_or_else(|| "—".into()))];
    if let Some(p) = &it.playlist {
        plan.push(field("Плейлист", p.clone()));
    }
    if let Some(cat) = it.category.as_ref().or(m.as_ref().and_then(|m| m.category.as_ref())) {
        plan.push(field("Категория", cat.clone()));
    }
    if let Some(f) = it.fixed_start {
        let dev = it.fixed_deviation_ms().unwrap_or(0);
        let tail = if dev == 0 { String::new() } else { format!(" (отклонение {:+} с)", dev / 1000) };
        plan.push(field("Фиксированное время", format!("{}{tail}", f.format("%H:%M:%S"))));
    }
    if it.seek_ms > 0 {
        plan.push(mono("Начало с позиции", hms(it.seek_ms)));
    }
    if it.fade_in_ms > 0 || it.fade_out_ms > 0 {
        plan.push(field(
            "Затемнение",
            format!("вход {:.1} с · выход {:.1} с", it.fade_in_ms as f64 / 1000.0, it.fade_out_ms as f64 / 1000.0),
        ));
    }
    if it.optional {
        plan.push(field("Необязательный", "может выпасть при нехватке времени"));
    }
    if it.skip_on_manual {
        plan.push(field("Ручной режим", "пропускается"));
    }

    let mut file = Vec::new();
    let mut stream = Vec::new();
    let mut warnings = Vec::new();
    if it.truncated {
        warnings.push("Ролик будет обрезан по правилу планирования".to_string());
    }
    let mut tags = Vec::new();
    let mut meta = Vec::new();
    if let Some(m) = &m {
        file.push(mono("ID", m.id.clone()));
        if !m.path.is_empty() {
            file.push(mono("Файл", m.path.clone()));
        }
        if let Some(n) = &m.original_name {
            file.push(field("Исходное имя", n.clone()));
        }
        if !m.folder.is_empty() {
            file.push(field("Папка", m.folder.clone()));
        }
        file.push(mono("Полная длительность", hms(m.duration.ms())));
        if m.in_point.is_some() || m.out_point.is_some() {
            let a = m.in_point.map_or("начало".into(), |d| hms(d.ms()));
            let b = m.out_point.map_or("конец".into(), |d| hms(d.ms()));
            file.push(mono("Обрезка", format!("{a} – {b}")));
        }
        if m.volume_db != 0.0 {
            file.push(mono("Громкость", format!("{:+.1} дБ", m.volume_db)));
        }
        if let Some(a) = m.added_at {
            file.push(field("Добавлен", a.format("%d.%m.%Y %H:%M").to_string()));
        }
        if let Some(w) = &m.web {
            let site = if w.site.is_empty() { "Сайт".to_string() } else { w.site.clone() };
            file.push(mono(&site, if w.url.is_empty() { w.id.clone() } else { w.url.clone() }));
            if let Some(s) = &w.sponsor {
                let left = s.segments.iter().filter(|x| !x.removed).count();
                if !s.segments.is_empty() {
                    file.push(field("SponsorBlock", format!("сегментов: {} (вырезано {})", s.segments.len(), s.segments.len() - left)));
                }
            }
        }
        let p = &m.probe;
        if let Some(v) = &p.video {
            stream.push(mono("Видео", format!("{}×{} · {:.2} к/с · {}", v.width, v.height, v.fps, v.codec)));
        }
        if p.audio_streams.len() > 1 {
            for a in &p.audio_streams {
                let lang = if a.lang.is_empty() { "?".to_string() } else { a.lang.clone() };
                let mark = if m.audio_track == Some(a.index) {
                    " · в эфире"
                } else if a.default {
                    " · по умолчанию"
                } else {
                    ""
                };
                stream.push(mono(&format!("Звук {}", a.index + 1), format!("{lang} · {} · {} кан.{mark}", a.codec, a.channels)));
            }
        } else if p.has_audio {
            stream.push(mono("Звук", p.audio_codec.clone()));
        } else if p.video.is_some() {
            stream.push(field("Звук", "нет"));
        }
        if !p.subtitle_streams.is_empty() || !m.subtitles.is_empty() {
            let langs: Vec<_> =
                p.subtitle_streams.iter().map(|s| if s.lang.is_empty() { "?".to_string() } else { s.lang.clone() }).collect();
            let mut v = langs.join(", ");
            if !m.subtitles.is_empty() {
                if !v.is_empty() {
                    v.push_str(" · ");
                }
                v.push_str(&format!("файлов рядом: {}", m.subtitles.len()));
            }
            stream.push(field("Субтитры", v));
        }
        if !p.format.is_empty() {
            stream.push(mono("Контейнер", p.format.clone()));
        }
        if let Some(e) = &p.error {
            warnings.push(format!("Ошибка разбора файла: {e}"));
        }
        if !m.enabled {
            warnings.push("Ролик выключен в медиатеке".into());
        }
        tags = m.tags.iter().map(SharedString::from).collect();
        let mut kv: Vec<_> = m.meta.iter().collect();
        kv.sort_by_key(|(k, _)| *k);
        meta = kv.into_iter().map(|(k, v)| field(k, v.clone())).collect();
    } else if !it.media.is_empty() {
        warnings.push("Ролика нет в медиатеке".into());
    }

    let sections: Vec<DetailSection> = [section("В плане", plan), section("Файл", file), section("Дорожки", stream), section("Поля", meta)]
        .into_iter()
        .flatten()
        .collect();
    let kind = item_kind(&it);
    let real = m.is_some();
    thumbs::request(c, &it.media);
    let thumb = c.thumbs.get(&it.media);
    let d = ItemDetail {
        uid: it.uid.clone().into(),
        media: it.media.clone().into(),
        title: it.title.clone().into(),
        kind: kind.into(),
        state,
        state_text: state_text.into(),
        start: it.start.format("%H:%M:%S").to_string().into(),
        end: it.end().format("%H:%M:%S").to_string().into(),
        duration: hms(it.duration_ms).into(),
        reason: why.unwrap_or_default().into(),
        warning: warnings.join("\n").into(),
        sections: ModelRc::new(VecModel::from(sections)),
        tags: ModelRc::new(VecModel::from(tags)),
        has_thumb: thumb.is_some(),
        thumb: thumb.unwrap_or_default(),
        editable: real && !matches!(kind, "image" | "stream" | "gap"),
        queueable: real,
    };
    let air = ui.global::<Air>();
    air.set_detail(d);
    air.set_detail_open(true);
}

/// The picture of the open "Подробности" window arrived.
pub fn detail_thumb(c: &mut Ctx, media: &str) {
    let (Some(img), Some(ui)) = (c.thumbs.get(media), c.window()) else { return };
    let air = ui.global::<Air>();
    let mut d = air.get_detail();
    if d.media.as_str() == media && !d.has_thumb {
        d.thumb = img;
        d.has_thumb = true;
        air.set_detail(d);
    }
}

/// Uid of a queue row standing for a timed action or a premiere.
const MARK_UID: &str = "auto:";

/// A timed action or a premiere in the queue: its time and name, what it
/// does; it has no length.
fn mark_row(m: &super::automation::Mark) -> QueueRow {
    QueueRow {
        can_montage: false,
        uid: format!("{MARK_UID}{}:{}", m.kind, m.index).into(),
        media: SharedString::new(),
        start: m.at.format("%H:%M:%S").to_string().into(),
        end: m.at.format("%H:%M:%S").to_string().into(),
        duration: SharedString::new(),
        title: m.name.as_str().into(),
        kind: if m.kind == "premiere" { "premiere" } else { "action" }.into(),
        block: SharedString::new(),
        note: m.detail.as_str().into(),
        block_start: false,
        current: false,
        next: false,
        main: false,
    }
}

/// The automation item a mark row stands for: (kind, index).
fn mark_of(uid: &str) -> Option<(String, usize)> {
    let (kind, i) = uid.strip_prefix(MARK_UID)?.split_once(':')?;
    Some((kind.to_string(), i.parse().ok()?))
}

/// A mark row clicked: its editor.
fn open_mark(c: &mut Ctx, uid: &str) -> bool {
    let Some((kind, i)) = mark_of(uid) else { return false };
    super::automation::edit(c, &kind, i);
    true
}

pub fn queue_row(it: &RundownItem, why: Option<String>, block_start: bool, current: bool, next: bool) -> QueueRow {
    let mut note = Vec::new();
    if let Some(d) = it.fixed_deviation_ms() {
        note.push(if d == 0 { "фикс. время".to_string() } else { format!("фикс. {:+} с", d / 1000) });
    }
    if it.truncated {
        note.push("обрезано".into());
    }
    if let Some(w) = why {
        note.push(w);
    }
    if it.optional && it.origin != Origin::Main && it.origin != Origin::Filler {
        note.push("необязательный".into());
    }
    QueueRow {
        can_montage: false,
        uid: it.uid.clone().into(),
        media: it.media.clone().into(),
        start: it.start.format("%H:%M:%S").to_string().into(),
        end: it.end().format("%H:%M:%S").to_string().into(),
        duration: hms(it.duration_ms).into(),
        title: it.title.clone().into(),
        kind: item_kind(it).into(),
        block: it.block_title.clone().unwrap_or_default().into(),
        note: note.join(" · ").into(),
        block_start,
        current,
        next,
        main: it.origin == Origin::Main,
    }
}

fn graphics_rows(c: &mut Ctx, active: &[String]) {
    let Some(ui) = c.window() else { return };
    let rows: Vec<GfxRow> = c
        .model
        .graphics
        .elements
        .iter()
        .map(|e| GfxRow {
            id: e.id.clone().into(),
            name: if e.name.is_empty() { e.id.clone() } else { e.name.clone() }.into(),
            kind: element_kind_name(&e.kind).into(),
            layer: e.layer.to_string().into(),
            on: active.contains(&e.id),
            plate: matches!(e.kind, ElementKind::Plate { .. }),
            guest: super::graphics::guests::shown_in(c, e),
        })
        .collect();
    let air = ui.global::<Air>();
    // status comes several times a second: rebuilding the rows would
    // recreate the buttons between press and release and lose the click
    let current = air.get_graphics();
    if current.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if current.row_data(i).as_ref() != Some(&r) {
                current.set_row_data(i, r);
            }
        }
    } else {
        air.set_graphics(model(rows));
    }
}

pub fn element_kind_name(k: &ElementKind) -> &'static str {
    match k {
        ElementKind::Image { path } if path.to_ascii_lowercase().ends_with(".swf") => "SWF анимация",
        ElementKind::Image { path } if [".html", ".htm"].iter().any(|ext| path.to_ascii_lowercase().ends_with(ext)) => "HTML анимация",
        ElementKind::Image { .. } => "изображение",
        ElementKind::Text { .. } => "текст",
        ElementKind::Ticker { .. } => "бегущая строка",
        ElementKind::Clock { .. } => "часы",
        ElementKind::Countdown { target: lvx_core::graphics::CountdownTarget::ProgramRemaining, .. } => "до конца передачи",
        ElementKind::Countdown { .. } => "таймер",
        ElementKind::Progress { .. } => "прогресс передачи",
        ElementKind::Stats { .. } => "статистика эфира",
        ElementKind::Rect { .. } => "фигура",
        ElementKind::Plate { .. } => "плашка",
        ElementKind::Group { .. } => "композиция",
    }
}

/// Library search for "play now / queue".
pub fn media_results(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let a = ui.global::<Air>();
    let f = a.get_media_filter().to_lowercase();
    let mut rows: Vec<MediaPick> = c
        .model
        .library
        .iter()
        .filter(|m| m.enabled)
        .filter(|m| f.is_empty() || m.title.to_lowercase().contains(&f) || m.id.to_lowercase().contains(&f))
        .take(100)
        .map(|m| MediaPick {
            id: m.id.clone().into(),
            title: m.title.clone().into(),
            kind: crate::fmt::kind_id(m.kind).into(),
            duration: hms(m.play_duration()).into(),
            ..Default::default()
        })
        .collect();
    super::thumbs::fill(
        c,
        &mut rows,
        40,
        |r| r.id.as_str(),
        |r, img| {
            r.thumb = img;
            r.has_thumb = true;
        },
    );
    a.set_media_results(model(rows));
}

/// Ad breaks and schedules for the selectors.
pub fn config_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let a = ui.global::<Air>();
    a.set_ad_breaks(strings(
        c.model.rules.ad_breaks.iter().map(|b| if b.name.is_empty() { b.id.clone() } else { format!("{} — {}", b.id, b.name) }),
    ));
    let mut sched = vec!["авто (по времени активации)".to_string()];
    sched.extend(
        c.model.schedules.schedules.iter().map(|s| if s.name.is_empty() { s.id.clone() } else { format!("{} — {}", s.id, s.name) }),
    );
    a.set_schedules(strings(sched));
    let idx = c
        .model
        .status
        .force_schedule
        .as_ref()
        .and_then(|f| c.model.schedules.schedules.iter().position(|s| &s.id == f))
        .map(|i| i as i32 + 1)
        .unwrap_or(0);
    a.set_schedule_index(idx);
}

/// Restore the queue panel width.
pub fn apply_prefs(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    if let Some(w) = c.prefs.panels.get("air.queue") {
        ui.global::<Air>().set_side_width(*w);
        ui.global::<Air>().set_side_auto(false);
    }
}
