//! Media library: filtered / sorted table and tiles, multi-select with
//! bulk actions ([`super::bulk`]), metadata editing, import (copying into the channel's
//! storage as a background job) and file check. Folders: [`super::folders`].

use std::collections::HashSet;
use std::rc::Rc;

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, SharedString, VecModel};

use lvx_core::media::{MediaItem, MediaKind};

use super::folders;
use super::{Ctx, thumbs, vec_model, with};
use crate::fmt::{KINDS, hms, kind_id};
use crate::logic::filter::{self, MediaFilter, SortKey};
use crate::net::Msg;
use crate::shell::{AppWindow, Lib, MediaEdit, MediaRow, TileLine};

#[derive(Default)]
pub struct LibraryState {
    pub loaded: bool,
    /// Library indices in display order.
    pub(super) shown: Vec<usize>,
    pub checked: HashSet<String>,
    columns: usize,
    rows: Rc<VecModel<MediaRow>>,
    pub(super) categories: Vec<String>,
    edit_id: Option<String>,
    /// Explicit folders from the server (empty ones included).
    pub folders: Vec<String>,
    /// Folder path → Material Symbols name.
    pub folder_icons: std::collections::BTreeMap<String, String>,
    /// Categories made by the user, with their icons (`/media/categories`).
    pub own_categories: Vec<lvx_core::media::Category>,
    /// Display settings section of the edit sheet.
    pub display: super::media_display::DisplayState,
    /// Timecode events of the edit sheet.
    pub(super) cues: super::cues::CueState,
    /// The project's shared library as the server reports it (`/shared`).
    pub(super) shared: Option<Value>,
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Lib>();
    g.on_refresh_list(|| with(refresh));
    g.on_sort(|k| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Lib>();
            if g.get_sort_key() == k {
                g.set_sort_desc(!g.get_sort_desc());
            } else {
                g.set_sort_key(k);
                g.set_sort_desc(false);
            }
            refresh(c);
        })
    });
    g.on_columns_changed(|n| {
        with(move |c| {
            if c.lib.columns != n as usize {
                c.lib.columns = n.max(1) as usize;
                lines(c);
            }
        })
    });
    g.on_toggle_check(|row| {
        with(move |c| {
            let Some(id) = id_at(c, row) else { return };
            if !c.lib.checked.remove(&id) {
                c.lib.checked.insert(id);
            }
            update_checks(c);
        })
    });
    g.on_check_all(|on| {
        with(move |c| {
            if on {
                c.lib.checked = c.lib.shown.iter().map(|&i| c.model.library[i].id.clone()).collect();
            } else {
                c.lib.checked.clear();
            }
            update_checks(c);
        })
    });
    g.on_open_edit(|row| with(move |c| open_edit(c, row)));
    g.on_validate_edit(|| with(validate_edit));
    g.on_save_edit(|| with(save_edit));
    g.on_edit_close(|| with(edit_close));
    g.on_edit_ui_changed(|| with(edit_ui_changed));
    g.on_row_action(|row, a| with(move |c| row_action(c, row, a.as_str())));
    g.on_bulk(|a, arg| with(move |c| super::bulk::bulk(c, a.as_str(), arg)));
    g.on_bulk_category(|cat| with(move |c| super::bulk::set_category(c, cat.to_string())));
    g.on_browse_import(|folder| {
        with(move |c| {
            let d = rfd::FileDialog::new();
            let picked: Vec<std::path::PathBuf> = if folder {
                d.pick_folder().into_iter().collect()
            } else {
                d.set_title("Выберите ролики")
                    .add_filter("Видео и аудио", MEDIA_EXT)
                    .add_filter("Изображения", &["png", "jpg", "jpeg", "webp", "bmp"])
                    .add_filter("Все файлы", &["*"])
                    .pick_files()
                    .unwrap_or_default()
            };
            if let (false, Some(ui)) = (picked.is_empty(), c.window()) {
                let list: Vec<String> = picked.iter().map(|p| p.display().to_string()).collect();
                let g = ui.global::<Lib>();
                g.set_import_path(list.join(PATH_SEP).into());
                // opened from the toolbar: continue in the dialog (kind, category)
                g.set_import_open(true);
            }
        })
    });
    g.on_do_import(|| with(do_import));
    g.on_check_files(|| with(check_files));
}

pub(super) fn id_at(c: &Ctx, row: i32) -> Option<String> {
    let i = *c.lib.shown.get(usize::try_from(row).ok()?)?;
    Some(c.model.library.get(i)?.id.clone())
}

pub(super) fn item(c: &Ctx, id: &str) -> Option<MediaItem> {
    c.model.library.iter().find(|m| m.id == id).cloned()
}

/// The file is the channel's own copy (`channels/<id>/media/…`).
fn is_own(c: &Ctx, path: &str) -> bool {
    path.replace('\\', "/").starts_with(&format!("channels/{}/media/", c.model.ch()))
}

pub(super) fn format_of(m: &MediaItem) -> String {
    let p = &m.probe;
    let mut parts = Vec::new();
    if let Some(v) = &p.video {
        parts.push(format!("{}×{} · {:.2} fps · {}", v.width, v.height, v.fps, v.codec));
    }
    if p.has_audio {
        parts.push(if p.audio_codec.is_empty() { "звук".into() } else { p.audio_codec.clone() });
    }
    if p.audio_streams.len() > 1 {
        parts.push(tracks(p.audio_streams.len()));
    }
    let subs = p.subtitle_streams.len() + m.subtitles.len();
    if subs > 0 {
        parts.push(format!("субтитры: {subs}"));
    }
    if parts.is_empty() && m.is_url() {
        parts.push("поток (URL)".into());
    }
    parts.join(" · ")
}

/// "2 дорожки", "5 дорожек".
fn tracks(n: usize) -> String {
    let word = match (n % 10, n % 100) {
        (1, r) if r != 11 => "дорожка",
        (2..=4, r) if !(12..=14).contains(&r) => "дорожки",
        _ => "дорожек",
    };
    format!("{n} {word}")
}

/// One line of the audio stream choice: "2 · rus · 5.1 · ac3 · Дубляж".
fn audio_option(s: &lvx_core::media::AudioStreamInfo) -> String {
    let mut p = vec![(s.index + 1).to_string()];
    if !s.lang.is_empty() {
        p.push(s.lang.clone());
    }
    p.push(match s.channels {
        0 => String::new(),
        1 => "моно".into(),
        2 => "стерео".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} кан."),
    });
    p.push(s.codec.clone());
    if !s.title.is_empty() {
        p.push(s.title.clone());
    }
    if s.default {
        p.push("основная".into());
    }
    p.retain(|x| !x.is_empty());
    p.join(" · ")
}

/// Subtitle choices of the edit sheet: label and what is stored.
fn subtitle_choices(m: &MediaItem) -> Vec<(String, Option<lvx_core::media::SubtitleSource>)> {
    use lvx_core::media::SubtitleSource;
    let mut v = vec![("По языку субтитров канала".to_string(), None), ("Без субтитров".to_string(), Some(SubtitleSource::Off))];
    for f in &m.subtitles {
        let name = std::path::Path::new(&f.path).file_name().map_or(f.path.clone(), |n| n.to_string_lossy().into_owned());
        let label = if f.lang.is_empty() { format!("Файл {name}") } else { format!("Файл {name} · {}", f.lang) };
        v.push((label, Some(SubtitleSource::File(f.path.clone()))));
    }
    for s in m.probe.subtitle_streams.iter().filter(|s| s.is_text()) {
        let mut p = vec![format!("Дорожка {}", s.index + 1)];
        for x in [&s.lang, &s.title, &s.codec] {
            if !x.is_empty() {
                p.push(x.clone());
            }
        }
        v.push((p.join(" · "), Some(SubtitleSource::Stream(s.index))));
    }
    v
}

fn media_row(c: &Ctx, row: usize, m: &MediaItem) -> MediaRow {
    let thumb = c.thumbs.get(&m.id);
    MediaRow {
        can_montage: super::editor::can_montage(m),
        row: row as i32,
        id: m.id.clone().into(),
        title: if m.title.is_empty() { m.id.clone() } else { m.title.clone() }.into(),
        kind: kind_id(m.kind).into(),
        duration: hms(m.play_duration()).into(),
        category: m.category.clone().unwrap_or_default().into(),
        format: format_of(m).into(),
        problem: m.probe.error.clone().unwrap_or_default().into(),
        enabled: m.enabled,
        shared: m.shared,
        rights_off: super::shared::off_air(m).into(),
        checked: c.lib.checked.contains(&m.id),
        playable: super::preview::playable(m),
        has_thumb: thumb.is_some(),
        thumb: thumb.unwrap_or_default(),
        ..Default::default()
    }
}

/// Recompute the visible list from filters / sorting.
pub fn refresh(c: &mut Ctx) {
    super::forms::refresh(c);
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    c.lib.categories = super::categories::names(c);
    let mut cats = vec!["Все категории".to_string()];
    cats.extend(c.lib.categories.iter().cloned());
    let cat_idx = (g.get_category_index().max(0) as usize).min(cats.len() - 1);
    let unfiltered = g.get_filter().trim().is_empty() && cat_idx == 0 && !g.get_problems_only() && g.get_kind_filter() < 0;
    let f = MediaFilter {
        text: g.get_filter().to_string(),
        kinds: usize::try_from(g.get_kind_filter()).ok().and_then(|i| KINDS.get(i).copied()).into_iter().collect(),
        category: (cat_idx > 0).then(|| cats[cat_idx].clone()),
        problems_only: g.get_problems_only(),
        folder: Some(g.get_folder().to_string()),
        // browsing shows the open folder's own items under its subfolders;
        // a search, a filter or "with subfolders" looks through the branch
        folder_only: !g.get_flat() && unfiltered,
    };
    c.lib.shown = filter::select(&c.model.library, &f, SortKey::from_index(g.get_sort_key()), g.get_sort_desc());
    let ids: HashSet<&str> = c.model.library.iter().map(|m| m.id.as_str()).collect();
    c.lib.checked.retain(|id| ids.contains(id.as_str()));
    // browsing: "up" and the subfolders come first, like items of the list
    let mut rows = if unfiltered { folders::entries(c, &g.get_folder(), !g.get_flat()) } else { Vec::new() };
    rows.extend(c.lib.shown.iter().enumerate().map(|(r, &i)| media_row(c, r, &c.model.library[i])));
    // the same model is kept: changed rows are patched, the list keeps its
    // scroll position (a new model on every reload redrew everything)
    if c.lib.rows.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if c.lib.rows.row_data(i).as_ref() != Some(&r) {
                c.lib.rows.set_row_data(i, r);
            }
        }
    } else {
        c.lib.rows.set_vec(rows);
    }
    if g.get_items().as_any().downcast_ref::<VecModel<MediaRow>>().is_none_or(|m| !std::ptr::eq(m, &*c.lib.rows)) {
        g.set_items(c.lib.rows.clone().into());
    }
    g.set_shown_count(c.lib.shown.len() as i32);
    let total: i64 = c.lib.shown.iter().map(|&i| c.model.library[i].play_duration()).sum();
    let problems = c.model.library.iter().filter(|m| filter::has_problem(m)).count();
    g.set_summary(
        format!(
            "{} из {} · {}{}",
            c.lib.shown.len(),
            c.model.library.len(),
            hms(total),
            if problems > 0 { format!(" · проблемных файлов: {problems}") } else { String::new() }
        )
        .into(),
    );
    g.set_categories(vec_model(cats.into_iter().map(SharedString::from).collect()));
    g.set_bulk_categories(super::bulk::category_entries(c));
    g.set_category_index(cat_idx as i32);
    g.set_playlists(vec_model(
        c.model.playlists.iter().map(|p| SharedString::from(if p.name.is_empty() { p.id.clone() } else { p.name.clone() })).collect(),
    ));
    g.set_loading(!c.lib.loaded);
    folders::show(c);
    super::categories::show(c);
    g.set_checked_count(c.lib.checked.len() as i32);
    g.set_can_browse(c.server_is_local() || c.remote);
    g.set_remote(c.remote);
    if c.prefs.library_grid != g.get_grid() {
        c.prefs.library_grid = g.get_grid();
        c.prefs.save();
    }
    lines(c);
    let wanted: Vec<String> =
        c.lib.shown.iter().take(120).map(|&i| c.model.library[i].id.clone()).filter(|id| c.thumbs.get(id).is_none()).collect();
    for id in wanted {
        thumbs::request(c, &id);
    }
}

/// Grid view: rows of `columns` tiles.
fn lines(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let cols = c.lib.columns.max(1);
    g.set_columns(cols as i32);
    if !g.get_grid() {
        if g.get_lines().row_count() > 0 {
            g.set_lines(vec_model(Vec::new()));
        }
        return;
    }
    let rows: Vec<MediaRow> = c.lib.rows.iter().collect();
    let lines: Vec<TileLine> = rows.chunks(cols).map(|ch| TileLine { tiles: vec_model(ch.to_vec()) }).collect();
    g.set_lines(vec_model(lines));
}

pub(super) fn update_checks(c: &mut Ctx) {
    for r in 0..c.lib.rows.row_count() {
        if let Some(mut row) = c.lib.rows.row_data(r) {
            let on = c.lib.checked.contains(row.id.as_str());
            if row.checked != on {
                row.checked = on;
                c.lib.rows.set_row_data(r, row.clone());
                patch_tile(c, r, row);
            }
        }
    }
    if let Some(ui) = c.window() {
        ui.global::<Lib>().set_checked_count(c.lib.checked.len() as i32);
    }
}

/// A thumbnail arrived: patch the row in place.
pub fn thumb_arrived(c: &mut Ctx, id: &str) {
    let Some(img) = c.thumbs.get(id) else { return };
    for r in 0..c.lib.rows.row_count() {
        if let Some(mut row) = c.lib.rows.row_data(r)
            && row.id == id
        {
            row.thumb = img.clone();
            row.has_thumb = true;
            c.lib.rows.set_row_data(r, row.clone());
            patch_tile(c, r, row);
        }
    }
}

/// Replace one tile of the grid view in place (no rebuild of all lines).
fn patch_tile(c: &Ctx, r: usize, row: MediaRow) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    if !g.get_grid() {
        return;
    }
    let cols = c.lib.columns.max(1);
    if let Some(line) = g.get_lines().row_data(r / cols)
        && r % cols < line.tiles.row_count()
    {
        line.tiles.set_row_data(r % cols, row);
    }
}

pub(super) fn open_edit(c: &mut Ctx, row: i32) {
    let Some(id) = id_at(c, row) else { return };
    let Some(m) = item(c, &id) else { return };
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let p = &m.probe;
    let mut info = vec![format_of(&m)];
    info.push(format!("длительность {}", hms(m.duration.ms())));
    if m.in_point.is_some() || m.out_point.is_some() {
        info.push(format!(
            "обрезка {}–{}",
            m.in_point.map(|d| hms(d.ms())).unwrap_or_else(|| "начало".into()),
            m.out_point.map(|d| hms(d.ms())).unwrap_or_else(|| "конец".into())
        ));
    }
    if !p.format.is_empty() {
        info.push(format!("контейнер {}", p.format));
    }
    g.set_edit(MediaEdit {
        id: m.id.clone().into(),
        path: m.path.clone().into(),
        original: m.original_name.clone().unwrap_or_default().into(),
        own: is_own(c, &m.path),
        info: info.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n").into(),
        problem: p.error.clone().unwrap_or_default().into(),
    });
    g.set_e_title(m.title.clone().into());
    g.set_e_kind(KINDS.iter().position(|k| *k == m.kind).unwrap_or(0) as i32);
    g.set_e_category(m.category.clone().unwrap_or_default().into());
    g.set_e_volume(format!("{}", m.volume_db).into());
    g.set_e_weight(format!("{}", m.weight).into());
    g.set_e_enabled(m.enabled);
    g.set_e_playable(super::preview::playable(&m));
    g.set_e_folder(folders::option_index(c, &m.folder));
    g.set_e_volume_error(SharedString::new());
    g.set_e_weight_error(SharedString::new());
    let mut audio = vec![SharedString::from("Автоматически")];
    audio.extend(p.audio_streams.iter().map(|s| SharedString::from(audio_option(s))));
    g.set_e_audio_options(vec_model(audio));
    g.set_e_audio(m.audio_track.and_then(|n| p.audio_streams.iter().position(|s| s.index == n)).map_or(0, |i| i as i32 + 1));
    // probed by an older version that did not list the streams
    g.set_e_audio_unknown(p.has_audio && p.audio_streams.is_empty() && !m.is_url());
    let subs = subtitle_choices(&m);
    g.set_e_subs(subs.iter().position(|(_, s)| *s == m.subtitle).unwrap_or(0) as i32);
    g.set_e_subs_options(vec_model(subs.into_iter().map(|(l, _)| SharedString::from(l)).collect()));
    g.set_e_stream(m.scene.is_none() && (m.is_url() || m.kind == MediaKind::Stream));
    g.set_e_backups(m.backup_urls.join(" ").into());
    let s = &c.prefs.sheets;
    g.set_e_tab(s.get("media.tab").copied().unwrap_or(0).clamp(0, 3));
    g.set_e_sound_open(s.get("media.sound").is_some_and(|v| *v != 0));
    g.set_e_backups_open(s.get("media.backups").is_some_and(|v| *v != 0));
    g.set_e_sponsor_open(s.get("media.sponsor").is_some_and(|v| *v != 0));
    g.set_focused(row);
    g.set_edit_open(true);
    c.lib.edit_id = Some(id);
    super::media_display::load(c, &m);
    super::cues::load(c, &m);
    super::shared::load_edit(c, &m);
    super::sponsor::load(c, &m);
}

/// Backup addresses typed in one field: by spaces, commas or lines.
fn backup_list(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || c == ',' || c == ';').filter(|u| !u.is_empty()).map(str::to_string).collect()
}

fn parse_num(s: &str) -> Option<f64> {
    s.trim().replace(',', ".").replace('−', "-").parse().ok()
}

fn validate_edit(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let vol = match parse_num(&g.get_e_volume()) {
        Some(v) if (-30.0..=20.0).contains(&v) => "",
        _ => "Число от −30 до 20",
    };
    let w = match parse_num(&g.get_e_weight()) {
        Some(v) if (0.0..=100.0).contains(&v) => "",
        _ => "Число от 0 до 100",
    };
    g.set_e_volume_error(vol.into());
    g.set_e_weight_error(w.into());
    let rights = super::shared::read_edit(c).err().unwrap_or_default();
    g.set_e_rights_error(rights.into());
}

/// The drawer's tab and folded groups, for the next item and the next run.
fn edit_ui_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let s = &mut c.prefs.sheets;
    s.insert("media.tab".into(), g.get_e_tab());
    s.insert("media.sound".into(), g.get_e_sound_open() as i32);
    s.insert("media.backups".into(), g.get_e_backups_open() as i32);
    s.insert("media.sponsor".into(), g.get_e_sponsor_open() as i32);
    c.prefs.save();
}

/// Close the drawer; with unsaved changes ask first.
fn edit_close(c: &mut Ctx) {
    let original = c.lib.edit_id.clone().and_then(|id| item(c, &id));
    let changed = match (read_edit(c), original) {
        (Some(Ok(m)), Some(o)) => m != o,
        (Some(Err(_)), Some(_)) => true,
        _ => false,
    };
    let close = |c: &mut Ctx| {
        if let Some(ui) = c.window() {
            ui.global::<Lib>().set_edit_open(false);
        }
    };
    if changed {
        c.ask("Закрыть без сохранения?", "Изменения свойств ролика будут потеряны.", "Не сохранять", close);
    } else {
        close(c);
    }
}

/// The item as typed in the drawer; `None` without an open item, `Err`
/// for a field that does not read.
fn read_edit(c: &mut Ctx) -> Option<Result<MediaItem, String>> {
    let ui = c.window()?;
    let g = ui.global::<Lib>();
    let mut m = c.lib.edit_id.clone().and_then(|id| item(c, &id))?;
    let (Some(volume), Some(weight)) = (parse_num(&g.get_e_volume()), parse_num(&g.get_e_weight())) else {
        return Some(Err("Громкость и вес — числа".into()));
    };
    m.title = g.get_e_title().trim().to_string();
    m.kind = KINDS.get(g.get_e_kind().max(0) as usize).copied().unwrap_or(m.kind);
    let cat = g.get_e_category().trim().to_string();
    m.category = (!cat.is_empty()).then_some(cat);
    m.volume_db = volume as f32;
    m.weight = weight;
    m.enabled = g.get_e_enabled();
    m.folder = folders::option_path(c, g.get_e_folder());
    m.audio_track = usize::try_from(g.get_e_audio() - 1).ok().and_then(|i| m.probe.audio_streams.get(i)).map(|s| s.index);
    if let Some((_, s)) = usize::try_from(g.get_e_subs()).ok().and_then(|i| subtitle_choices(&m).into_iter().nth(i)) {
        m.subtitle = s;
    }
    if g.get_e_stream() {
        m.backup_urls = backup_list(&g.get_e_backups());
    }
    if let Some(d) = super::media_display::read(c) {
        m.display = d;
    }
    match super::shared::read_edit(c) {
        Ok(r) => m.rights = r,
        Err(e) => return Some(Err(e)),
    }
    match super::cues::read(c) {
        Ok(cues) => m.cues = cues,
        Err(e) => return Some(Err(e)),
    }
    Some(Ok(m))
}

fn save_edit(c: &mut Ctx) {
    validate_edit(c);
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    if !g.get_e_volume_error().is_empty() || !g.get_e_weight_error().is_empty() {
        return;
    }
    match read_edit(c) {
        Some(Ok(m)) => {
            g.set_edit_open(false);
            put_media(c, m, "Сохранено");
        }
        Some(Err(e)) => c.toast(e, true),
        None => {}
    }
}

fn put_media(c: &mut Ctx, m: MediaItem, done: &'static str) {
    let ch = c.model.ch();
    c.change(move |api| {
        api.put(&format!("/channels/{ch}/media/{}", m.id), &m)?;
        Ok(done.into())
    });
}

fn row_action(c: &mut Ctx, row: i32, action: &str) {
    let Some(id) = id_at(c, row) else { return };
    let title = item(c, &id).map(|m| m.title).unwrap_or_else(|| id.clone());
    match action {
        "edit" => open_edit(c, row),
        "preview" => super::preview::open(c, row),
        "video-edit" => super::editor::open(c, &id),
        "queue" => c.command(json!({ "cmd": "queue", "media": id })),
        "play-now" => c.ask(
            "Показать сейчас?",
            &format!("Текущий элемент будет прерван, в эфир пойдёт «{title}»."),
            "Показать сейчас",
            move |c| c.command(json!({ "cmd": "play_now", "media": id })),
        ),
        "add-to-open-playlist" => {
            if c.pl.is_open() {
                super::playlists::append(c, &id);
                c.toast(format!("«{title}» добавлен в открытый плейлист (сохраните его в разделе «Плейлисты»)"), false);
            } else {
                c.toast("Сначала откройте плейлист в разделе «Плейлисты»", true);
            }
        }
        "toggle" => {
            if let Some(mut m) = item(c, &id) {
                m.enabled = !m.enabled;
                put_media(c, m, "Сохранено");
            }
        }
        "delete" => c.ask(
            "Удалить из медиатеки?",
            &format!(
                "«{title}» будет удалён из медиатеки. {}",
                if item(c, &id).is_some_and(|m| is_own(c, &m.path)) {
                    "Его копия в хранилище канала тоже будет удалена."
                } else {
                    "Файл на диске останется."
                }
            ),
            "Удалить",
            move |c| delete_ids(c, vec![id]),
        ),
        _ => {}
    }
}

pub(super) fn delete_ids(c: &mut Ctx, ids: Vec<String>) {
    let ch = c.model.ch();
    let n = ids.len();
    c.change(move |api| {
        for id in &ids {
            api.delete(&format!("/channels/{ch}/media/{id}"))?;
        }
        Ok(format!("Удалено: {n}"))
    });
    c.lib.checked.clear();
}

/// Extensions offered by the file picker (the server probes the rest).
const MEDIA_EXT: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "ts", "mts", "m2ts", "mxf", "webm", "flv", "wmv", "mpg", "mpeg", "m4v", "mp3", "wav", "aac", "flac", "m4a",
    "ogg",
];

/// Several picked files share the path field.
const PATH_SEP: &str = "; ";

fn import_paths(field: &str) -> Vec<String> {
    field.split(';').map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect()
}

/// Picture files offered by the picker (imported as stills).
const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];

/// Local files to send: picked files as they are, folders by extension.
fn local_files(paths: &[String], recursive: bool) -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, recursive: bool, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                if recursive {
                    walk(&p, recursive, out);
                }
            } else if p
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .is_some_and(|e| MEDIA_EXT.contains(&e.as_str()) || IMAGE_EXT.contains(&e.as_str()))
            {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    for p in paths.iter().map(std::path::PathBuf::from) {
        if p.is_dir() {
            walk(&p, recursive, &mut out);
        } else {
            out.push(p);
        }
    }
    out
}

/// Remote server: send the picked files; each one is imported by a job.
fn upload_import(c: &mut Ctx, paths: &[String], finish: Value, recursive: bool) {
    let files = local_files(paths, recursive);
    if files.is_empty() {
        c.toast("В выбранных папках нет роликов", true);
        return;
    }
    if let Some(ui) = c.window() {
        let g = ui.global::<Lib>();
        g.set_import_open(false);
        g.set_import_path(SharedString::new());
    }
    let ch = c.model.ch();
    let title = match files.as_slice() {
        [one] => format!("Отправка «{}» на сервер", one.file_name().unwrap_or_default().to_string_lossy()),
        many => format!("Отправка файлов на сервер: {}", many.len()),
    };
    let total: u64 = files.iter().map(|f| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0)).sum();
    c.toast("Файлы отправляются на сервер — прогресс в шапке окна", false);
    super::jobs::transfer(
        c,
        title,
        Some(ch.clone()),
        move |api, progress| {
            let (mut before, mut jobs, mut errors) = (0u64, Vec::new(), Vec::new());
            for f in &files {
                let size = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
                let r = api.upload(Some(&ch), crate::net::upload::Kind::Media, f, &finish, &|sent, _| progress(before + sent, total));
                match r {
                    Ok(v) => jobs.extend(v["job"].as_u64()),
                    Err(e) if e == crate::net::upload::CANCELLED => return Err(e),
                    Err(e) => errors.push(format!("{}: {e}", f.file_name().unwrap_or_default().to_string_lossy())),
                }
                before += size;
            }
            Ok(json!({ "jobs": jobs, "errors": errors }))
        },
        |c, r| match r {
            Ok(v) => {
                for j in v["jobs"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
                    super::jobs::started(c, j);
                }
                let errors: Vec<String> =
                    v["errors"].as_array().map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect()).unwrap_or_default();
                if !errors.is_empty() {
                    c.toast(format!("Не отправлено: {}", errors.join("; ")), true);
                }
            }
            Err(e) => c.toast(format!("Отправка на сервер: {e}"), true),
        },
    );
}

fn do_import(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let paths = import_paths(&g.get_import_path());
    if paths.is_empty() {
        return;
    }
    let kind: Option<MediaKind> = usize::try_from(g.get_import_kind() - 1).ok().and_then(|i| KINDS.get(i).copied());
    let cat = g.get_import_category().trim().to_string();
    let copy = g.get_import_copy();
    let mut body = json!({
        "paths": paths,
        "kind": kind,
        "category": if cat.is_empty() { Value::Null } else { json!(cat) },
        "recursive": g.get_import_recursive(),
        "folder": folders::option_path(c, g.get_import_folder()),
        "copy": copy,
    });
    if c.remote {
        // files of this computer are sent; links are fetched by the server
        let (urls, local): (Vec<String>, Vec<String>) = paths.iter().cloned().partition(|p| p.contains("://"));
        if !local.is_empty() {
            let finish = json!({ "kind": body["kind"], "category": body["category"], "folder": body["folder"] });
            upload_import(c, &local, finish, g.get_import_recursive());
        }
        if urls.is_empty() {
            return;
        }
        body["paths"] = json!(urls);
    }
    g.set_importing(true);
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        let r = api.post(&format!("/channels/{ch}/media/import"), &body);
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if let Some(ui) = c.window() {
                ui.global::<Lib>().set_importing(false);
            }
            match r {
                Ok(r) if r["job"].is_u64() => {
                    super::jobs::started(c, r["job"].as_u64().unwrap_or_default());
                    if let Some(ui) = c.window() {
                        let g = ui.global::<Lib>();
                        g.set_import_open(false);
                        g.set_import_path(SharedString::new());
                    }
                    c.toast("Копирование началось — прогресс в шапке окна", false);
                }
                Ok(r) => {
                    let added = r["added"].as_array().map(|a| a.len()).unwrap_or(0);
                    let errors: Vec<String> = r["errors"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    if added == 0 && !errors.is_empty() {
                        c.toast(format!("Импорт не выполнен: {}", errors.join("; ")), true);
                        return;
                    }
                    if let Some(ui) = c.window() {
                        let g = ui.global::<Lib>();
                        g.set_import_open(false);
                        g.set_import_path(SharedString::new());
                    }
                    c.toast(
                        format!(
                            "Добавлено: {added}{}",
                            if errors.is_empty() { String::new() } else { format!(", ошибок: {}", errors.len()) }
                        ),
                        !errors.is_empty(),
                    );
                    c.load_all();
                }
                Err(e) => c.toast(format!("Импорт: {e}"), true),
            }
        })))
    });
}

fn check_files(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    ui.global::<Lib>().set_checking(true);
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        let r = api.post(&format!("/channels/{ch}/media/check"), &json!({}));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if let Some(ui) = c.window() {
                ui.global::<Lib>().set_checking(false);
            }
            match r {
                Ok(r) => {
                    let n = r["problems"].as_array().map(|a| a.len()).unwrap_or(0);
                    if n == 0 {
                        c.toast("Все файлы в порядке", false);
                    } else {
                        c.toast(format!("Проблемных файлов: {n} — включён фильтр «Проблемные»"), true);
                        if let Some(ui) = c.window() {
                            ui.global::<Lib>().set_problems_only(true);
                        }
                    }
                    c.load_all();
                }
                Err(e) => c.toast(format!("Проверка файлов: {e}"), true),
            }
        })))
    });
}

pub fn apply_prefs(c: &mut Ctx) {
    if let Some(ui) = c.window() {
        ui.global::<Lib>().set_grid(c.prefs.library_grid);
    }
}

pub fn shortcut(c: &mut Ctx, name: &str) {
    if name == "delete" && !c.lib.checked.is_empty() {
        super::bulk::bulk(c, "delete", 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_addresses() {
        assert_eq!(backup_list(" srt://a:1, rtmp://b/live\nudp://c:2 "), ["srt://a:1", "rtmp://b/live", "udp://c:2"]);
        assert!(backup_list("  ").is_empty());
    }

    #[test]
    fn subtitle_options() {
        use lvx_core::media::{SubtitleFile, SubtitleSource, SubtitleStreamInfo};
        let mut m = MediaItem::new("a", "D:/m/a.mkv", lvx_core::media::MediaKind::Program, lvx_core::Dur::secs(1));
        m.subtitles = vec![SubtitleFile { path: "D:/m/a.rus.srt".into(), lang: "rus".into() }];
        m.probe.subtitle_streams = vec![
            SubtitleStreamInfo { index: 0, codec: "hdmv_pgs_subtitle".into(), ..Default::default() },
            SubtitleStreamInfo { index: 1, lang: "eng".into(), codec: "subrip".into(), ..Default::default() },
        ];
        let c = subtitle_choices(&m);
        let labels: Vec<&str> = c.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["По языку субтитров канала", "Без субтитров", "Файл a.rus.srt · rus", "Дорожка 2 · eng · subrip"]);
        assert_eq!(c[3].1, Some(SubtitleSource::Stream(1)));
    }

    #[test]
    fn track_words() {
        assert_eq!(tracks(2), "2 дорожки");
        assert_eq!(tracks(5), "5 дорожек");
        assert_eq!(tracks(21), "21 дорожка");
        assert_eq!(tracks(12), "12 дорожек");
        let s = lvx_core::media::AudioStreamInfo { index: 1, lang: "rus".into(), channels: 6, codec: "ac3".into(), ..Default::default() };
        assert_eq!(audio_option(&s), "2 · rus · 5.1 · ac3");
    }

    #[test]
    fn several_files_in_one_field() {
        assert_eq!(import_paths("D:/a.mp4; D:/b c.mov;;"), ["D:/a.mp4", "D:/b c.mov"]);
        assert_eq!(import_paths("  https://x/y  "), ["https://x/y"]);
        assert!(import_paths(" ; ").is_empty());
    }
}
