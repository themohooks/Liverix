//! Settings → «Хранение»: automatic backups, how long service files are
//! kept and the thumbnail cache (admin API `/server/*`). Loaded each time
//! the section is opened: the values live on the server.

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Ctx, with};
use crate::net::Msg;
use crate::shell::{AppWindow, InfoLine, Settings};

/// Backups shown in the card (newest first).
const SHOWN_BACKUPS: usize = 5;

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Settings>();
    g.on_storage_open(|| with(open));
    g.on_storage_save(|| with(save));
    g.on_backup_now(|| with(backup_now));
    g.on_storage_sweep(|| with(sweep));
    g.on_cache_clear(|| {
        with(|c| {
            c.ask(
                "Очистить кэш?",
                "Миниатюры медиа будут созданы заново при следующем показе. Эфир это не затрагивает.",
                "Очистить",
                cache_clear,
            )
        })
    });
}

/// Ask the server for settings, usage and backups.
pub fn open(c: &mut Ctx) {
    busy(c, true);
    c.worker.spawn(|api| {
        let r = (|| -> Result<(Value, Value, Value), String> {
            Ok((api.get("/server/settings")?, api.get("/server/storage")?, api.get("/server/backups")?))
        })();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            busy(c, false);
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Settings>();
            match r {
                Ok((settings, usage, backups)) => {
                    g.set_st_error("".into());
                    show_settings(&g, &settings);
                    show_usage(&g, &usage);
                    show_backups(&g, &backups);
                    g.set_st_loaded(true);
                }
                Err(e) => {
                    g.set_st_loaded(false);
                    g.set_st_error(error_text(&e).into());
                }
            }
        })))
    });
}

fn error_text(e: &str) -> String {
    if e.starts_with("Недостаточно прав") || e.contains("requires Admin") {
        "Раздел доступен только администратору сервера.".into()
    } else {
        format!("Не удалось получить данные сервера: {}", crate::ru::server(e))
    }
}

fn busy(c: &Ctx, on: bool) {
    if let Some(ui) = c.window() {
        ui.global::<Settings>().set_st_busy(on);
    }
}

fn num(v: &Value) -> String {
    v.as_u64().map(|n| n.to_string()).unwrap_or_default()
}

fn show_settings(g: &Settings<'_>, s: &Value) {
    let b = &s["backup"];
    g.set_st_backup_on(b["enabled"].as_bool().unwrap_or(false));
    g.set_st_backup_hours(num(&b["interval_hours"]).into());
    g.set_st_backup_keep(num(&b["keep"]).into());
    g.set_st_backup_dir(b["dir"].as_str().unwrap_or_default().into());
    g.set_st_backup_path(s["backup_dir"].as_str().unwrap_or_default().into());
    let r = &s["retention"];
    g.set_st_asrun_days(num(&r["asrun_days"]).into());
    g.set_st_log_days(num(&r["log_days"]).into());
    g.set_st_cache_days(num(&r["cache_days"]).into());
}

fn files_text(n: u64) -> String {
    let word = match (n % 10, n % 100) {
        (1, r) if r != 11 => "файл",
        (2..=4, r) if !(12..=14).contains(&r) => "файла",
        _ => "файлов",
    };
    format!("{n} {word}")
}

fn usage_line(label: &str, u: &Value) -> InfoLine {
    let files = u["files"].as_u64().unwrap_or(0);
    let value = if files == 0 {
        "пусто".to_string()
    } else {
        format!("{} · {}", crate::fmt::bytes(u["bytes"].as_u64().unwrap_or(0)), files_text(files))
    };
    InfoLine { label: label.into(), value: value.into() }
}

fn show_usage(g: &Settings<'_>, u: &Value) {
    let lines = vec![
        usage_line("Журнал эфира", &u["asrun"]),
        usage_line("Журналы программы", &u["logs"]),
        usage_line("Кэш миниатюр", &u["cache"]),
        usage_line("Резервные копии", &u["backups"]),
    ];
    g.set_st_usage(ModelRc::new(VecModel::from(lines)));
}

fn show_backups(g: &Settings<'_>, b: &Value) {
    let items = b["items"].as_array().cloned().unwrap_or_default();
    let lines: Vec<InfoLine> = items
        .iter()
        .take(SHOWN_BACKUPS)
        .map(|i| {
            let kind = if i["auto"].as_bool().unwrap_or(false) { "авто" } else { "вручную" };
            InfoLine {
                label: i["created"].as_str().unwrap_or_default().into(),
                value: format!(
                    "{} · {} · {kind}",
                    i["name"].as_str().unwrap_or_default(),
                    crate::fmt::bytes(i["size"].as_u64().unwrap_or(0))
                )
                .into(),
            }
        })
        .collect();
    g.set_st_backups(ModelRc::new(VecModel::from(lines)));
}

/// A whole number from a field, with the field's name in the error.
fn field(text: &str, what: &str) -> Result<u32, String> {
    text.trim().parse::<u32>().map_err(|_| format!("«{what}»: нужно целое число"))
}

/// Settings from the fields; problems are shown to the operator.
fn values(g: &Settings<'_>) -> Result<Value, String> {
    let dir = g.get_st_backup_dir().trim().to_string();
    let backup = lvx_core::config::BackupConfig {
        enabled: g.get_st_backup_on(),
        interval_hours: field(&g.get_st_backup_hours(), "Каждые, ч")?,
        keep: field(&g.get_st_backup_keep(), "Хранить копий")?,
        dir,
    };
    let retention = lvx_core::config::RetentionConfig {
        asrun_days: field(&g.get_st_asrun_days(), "Журнал эфира")?,
        log_days: field(&g.get_st_log_days(), "Журналы программы")?,
        cache_days: field(&g.get_st_cache_days(), "Кэш миниатюр")?,
    };
    backup.check()?;
    retention.check()?;
    Ok(json!({ "backup": backup, "retention": retention }))
}

fn save(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let body = match values(&ui.global::<Settings>()) {
        Ok(b) => b,
        Err(e) => return c.toast(capitalize(&e), true),
    };
    busy(c, true);
    c.worker.spawn(move |api| {
        let r = api.put("/server/settings", &body);
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            busy(c, false);
            match r {
                Ok(s) => {
                    if let Some(ui) = c.window() {
                        show_settings(&ui.global::<Settings>(), &s);
                    }
                    c.toast("Настройки хранения сохранены", false);
                }
                Err(e) => c.toast(format!("Хранение: {}", crate::ru::server(&e)), true),
            }
        })))
    });
}

fn capitalize(s: &str) -> String {
    let mut ch = s.chars();
    ch.next().map(|f| f.to_uppercase().chain(ch).collect()).unwrap_or_default()
}

/// POST an action, report it and load the card again.
fn action(c: &mut Ctx, path: &'static str, done: fn(&Value) -> String, failed: &'static str) {
    busy(c, true);
    c.worker.spawn(move |api| {
        let r = api.post(path, &json!({}));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            busy(c, false);
            match r {
                Ok(v) => c.toast(done(&v), false),
                Err(e) => c.toast(format!("{failed}: {}", crate::ru::server(&e)), true),
            }
            open(c);
        })))
    });
}

fn removed_text(v: &Value) -> String {
    let files = v["files"].as_u64().unwrap_or(0);
    if files == 0 {
        "нечего удалять".into()
    } else {
        format!("удалено {} ({})", files_text(files), crate::fmt::bytes(v["bytes"].as_u64().unwrap_or(0)))
    }
}

fn backup_now(c: &mut Ctx) {
    action(c, "/server/backup", |v| format!("Копия сохранена: {}", v["name"].as_str().unwrap_or_default()), "Резервная копия");
}

fn sweep(c: &mut Ctx) {
    action(c, "/server/storage/sweep", |v| format!("Старые файлы: {}", removed_text(v)), "Очистка");
}

fn cache_clear(c: &mut Ctx) {
    action(c, "/server/cache/clear", |v| format!("Кэш: {}", removed_text(v)), "Очистка кэша");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_lines_read_sizes_and_file_counts() {
        let l = usage_line("Кэш", &json!({"files": 2, "bytes": 1536}));
        assert_eq!(l.value.as_str(), "1,5 КБ · 2 файла");
        assert_eq!(usage_line("Кэш", &json!({"files": 0, "bytes": 0})).value.as_str(), "пусто");
        assert_eq!(files_text(11), "11 файлов");
        assert_eq!(files_text(21), "21 файл");
    }

    #[test]
    fn forbidden_means_admin_only() {
        assert!(error_text("Недостаточно прав: requires Admin role").contains("администратору"));
        assert_eq!(capitalize("«x»: нужно"), "«x»: нужно");
        assert_eq!(capitalize("интервал"), "Интервал");
    }
}
