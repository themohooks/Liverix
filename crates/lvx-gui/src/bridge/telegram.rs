//! Settings → Telegram: a draft of the channel's Telegram settings, edited
//! here and saved with the channel configuration; bot and chat lookups, a
//! test message and the picture preview go through the server.

use std::cell::RefCell;

use lvx_core::config::{CardAlign, CardLayer, CardLayerKind, TelegramCard, TelegramChat, TelegramConfig, TelegramRule, TelegramTrigger};
use serde_json::json;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};

use super::{Ctx, vec_model, with};
use crate::net::Msg;
use crate::shell::{AppWindow, Tg, TgChat, TgLayerRow, TgRuleRow};

#[derive(Default)]
struct Draft {
    /// Channel the draft belongs to.
    channel: String,
    saved: TelegramConfig,
    cfg: TelegramConfig,
    rule: Option<usize>,
    layer: Option<usize>,
    /// Ticket of the newest preview request (older answers are dropped).
    ticket: u64,
    /// The card (selected layer opaque) and layer the shown planes are of.
    planes: Option<(TelegramCard, usize)>,
}

/// The card with layer `layer` opaque: equal before and after an edit that
/// only changed that layer's opacity.
fn opaque(card: &TelegramCard, layer: usize) -> TelegramCard {
    let mut c = card.clone();
    if let Some(l) = c.layers.get_mut(layer) {
        l.opacity = 1.0;
    }
    c
}

/// Three cards whose pictures stacked give `card`: the background and the
/// layers under `layer`, the layer itself opaque on a clear card, and the
/// layers over it on a clear card.
fn plane_cards(card: &TelegramCard, layer: usize) -> Option<[TelegramCard; 3]> {
    let mut own = card.layers.get(layer)?.clone();
    own.opacity = 1.0;
    let clear = "#00000000".to_string();
    Some([
        TelegramCard { layers: card.layers[..layer].to_vec(), ..card.clone() },
        TelegramCard { layers: vec![own], background: clear.clone(), ..card.clone() },
        TelegramCard { layers: card.layers[layer + 1..].to_vec(), background: clear, ..card.clone() },
    ])
}

thread_local! {
    static DRAFT: RefCell<Draft> = RefCell::new(Draft::default());
}

fn draft<R>(f: impl FnOnce(&mut Draft) -> R) -> R {
    DRAFT.with(|d| f(&mut d.borrow_mut()))
}

const ALIGNS: [CardAlign; 3] = [CardAlign::Left, CardAlign::Center, CardAlign::Right];
const KINDS: [CardLayerKind; 4] = [CardLayerKind::Text, CardLayerKind::Image, CardLayerKind::Rect, CardLayerKind::Frame];

pub fn trigger_label(t: TelegramTrigger) -> &'static str {
    match t {
        TelegramTrigger::ProgramStarted => "Началась передача",
        TelegramTrigger::ItemStarted => "Начался любой ролик",
        TelegramTrigger::BeforeProgram => "За N минут до передачи",
        TelegramTrigger::AirStarted => "Эфир запущен",
        TelegramTrigger::AirStopped => "Эфир остановлен",
        TelegramTrigger::EncoderDown => "Сбой: эфир упал",
        TelegramTrigger::EncoderRestored => "Эфир восстановлен",
        TelegramTrigger::SignalProblem => "Тишина, чёрный кадр, стоп-кадр",
        TelegramTrigger::Critical => "Любое критичное событие",
        TelegramTrigger::Manual => "Только вручную",
    }
}

fn layer_title(l: &CardLayer) -> String {
    match l.kind {
        CardLayerKind::Text => format!("Текст: {}", l.text.replace('\n', " ")),
        CardLayerKind::Image => format!("Картинка: {}", l.path.rsplit(['/', '\\']).next().unwrap_or("")),
        CardLayerKind::Rect => format!("Прямоугольник {}", l.color),
        CardLayerKind::Frame => "Кадр эфира".into(),
    }
}

/// The box a layer covers on the card (x, y, w, h). Text without a width is
/// measured roughly from its longest line and font size; the server draws
/// the real thing.
fn layer_box(l: &CardLayer, card: &TelegramCard) -> (f32, f32, f32, f32) {
    let (cw, ch) = (card.width as f32, card.height as f32);
    match l.kind {
        CardLayerKind::Text => {
            let lines = l.text.lines().count().max(1) as f32;
            let longest = l.text.lines().map(|s| s.chars().count()).max().unwrap_or(0).max(4) as f32;
            let w = if l.w > 0.0 { l.w } else { longest * l.size * if l.bold { 0.6 } else { 0.55 } };
            let h = if l.h > 0.0 { l.h } else { lines * l.size * 1.25 };
            let x = if l.w > 0.0 {
                l.x
            } else {
                match l.align {
                    CardAlign::Left => l.x,
                    CardAlign::Center => l.x - w / 2.0,
                    CardAlign::Right => l.x - w,
                }
            };
            (x, l.y, w, h)
        }
        CardLayerKind::Image if l.w <= 0.0 && l.h <= 0.0 => (l.x, l.y, 160.0, 160.0),
        _ => {
            let w = if l.w > 0.0 { l.w } else { cw - l.x };
            let h = if l.h > 0.0 { l.h } else { ch - l.y };
            (l.x, l.y, w, h)
        }
    }
}

/// Rows of the layer list, the top layer first.
fn layer_rows(card: &TelegramCard) -> slint::ModelRc<TgLayerRow> {
    vec_model(
        card.layers
            .iter()
            .rev()
            .map(|l| {
                let (x, y, w, h) = layer_box(l, card);
                TgLayerRow {
                    title: layer_title(l).into(),
                    kind: KINDS.iter().position(|k| *k == l.kind).unwrap_or(0) as i32,
                    hidden: l.hidden,
                    x,
                    y,
                    w,
                    h,
                }
            })
            .collect(),
    )
}

/// The layer of list row `row` (the list shows the top layer first).
fn row_layer(d: &mut Draft, row: i32) -> Option<(usize, &mut CardLayer)> {
    let card = d.rule.and_then(|r| d.cfg.rules.get_mut(r)).and_then(|r| r.card.as_mut())?;
    let n = card.layers.len();
    let i = usize::try_from(row).ok().filter(|r| *r < n).map(|r| n - 1 - r)?;
    Some((i, &mut card.layers[i]))
}

fn num(v: &SharedString) -> Option<f32> {
    v.trim().replace(',', ".").parse::<f32>().ok().filter(|x| x.is_finite())
}

fn fmt(v: f32) -> SharedString {
    if v.fract() == 0.0 { format!("{}", v as i64).into() } else { format!("{v:.1}").into() }
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Tg>();
    g.set_triggers(vec_model(TelegramTrigger::ALL.iter().map(|t| SharedString::from(trigger_label(*t))).collect()));
    g.on_open(|| with(open));
    g.on_changed(|| with(read_fields));
    g.on_check_bot(|| with(check_bot));
    g.on_find_chats(|| with(find_chats));
    g.on_add_chat(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            let id = g.get_new_chat_id().trim().to_string();
            if id.is_empty() {
                return;
            }
            let name = g.get_new_chat_name().trim().to_string();
            edit(c, |d| {
                if !d.cfg.chats.iter().any(|x| x.id == id) {
                    d.cfg.chats.push(TelegramChat { id, name });
                }
            });
            g.set_new_chat_id(SharedString::new());
            g.set_new_chat_name(SharedString::new());
        })
    });
    g.on_add_found(|i| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            let found: Vec<TgChat> = slint::Model::iter(&g.get_found()).collect();
            let Some(f) = found.get(i as usize).cloned() else { return };
            edit(c, |d| {
                if !d.cfg.chats.iter().any(|x| x.id == f.id.as_str()) {
                    d.cfg.chats.push(TelegramChat { id: f.id.to_string(), name: f.name.to_string() });
                }
            });
            g.set_found(vec_model(found.into_iter().filter(|x| x.id != f.id).collect()));
        })
    });
    g.on_remove_chat(|i| {
        with(move |c| {
            edit(c, |d| {
                if (i as usize) < d.cfg.chats.len() {
                    let id = d.cfg.chats.remove(i as usize).id;
                    for r in &mut d.cfg.rules {
                        r.chats.retain(|x| *x != id);
                    }
                }
            })
        })
    });
    g.on_rule_add(|| {
        with(|c| {
            edit(c, |d| {
                let n = (1..).find(|n| !d.cfg.rules.iter().any(|r| r.id == format!("rule-{n}"))).unwrap_or(1);
                d.cfg.rules.push(TelegramRule { id: format!("rule-{n}"), card: Some(TelegramCard::default()), ..Default::default() });
                d.rule = Some(d.cfg.rules.len() - 1);
                d.layer = None;
            });
            preview(c);
        })
    });
    g.on_rule_select(|i| {
        with(move |c| {
            draft(|d| {
                d.rule = Some(i as usize).filter(|i| *i < d.cfg.rules.len());
                d.layer = None;
            });
            show(c);
            preview(c);
        })
    });
    g.on_rule_remove(|| {
        with(|c| {
            edit(c, |d| {
                if let Some(i) = d.rule.take().filter(|i| *i < d.cfg.rules.len()) {
                    d.cfg.rules.remove(i);
                }
            })
        })
    });
    g.on_rule_toggle(|i, on| {
        with(move |c| {
            edit(c, |d| {
                if let Some(r) = d.cfg.rules.get_mut(i as usize) {
                    r.enabled = on;
                }
            })
        })
    });
    g.on_rule_toggle_chat(|i| {
        with(move |c| {
            edit(c, |d| {
                let Some(id) = d.cfg.chats.get(i as usize).map(|x| x.id.clone()) else { return };
                let Some(r) = d.rule.and_then(|r| d.cfg.rules.get_mut(r)) else { return };
                match r.chats.iter().position(|x| *x == id) {
                    Some(p) => {
                        r.chats.remove(p);
                    }
                    None => r.chats.push(id),
                }
            })
        })
    });
    g.on_insert_var(|v| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            let t = g.get_r_text();
            let sep = if t.is_empty() || t.ends_with(char::is_whitespace) { "" } else { " " };
            g.set_r_text(format!("{t}{sep}{v}").into());
            read_fields(c);
        })
    });
    g.on_test(|| with(test));
    g.on_layer_add(|k| {
        with(move |c| {
            let kind = KINDS.get(k as usize).copied().unwrap_or_default();
            edit(c, |d| {
                let Some(card) = d.rule.and_then(|r| d.cfg.rules.get_mut(r)).and_then(|r| r.card.as_mut()) else { return };
                let (w, h) = (card.width as f32, card.height as f32);
                let layer = match kind {
                    CardLayerKind::Text => CardLayer { text: "{title}".into(), x: 48.0, y: 48.0, ..Default::default() },
                    CardLayerKind::Image => CardLayer { kind, x: 48.0, y: 48.0, w: 160.0, h: 160.0, ..Default::default() },
                    CardLayerKind::Rect => {
                        CardLayer { kind, x: 0.0, y: h * 0.7, w, h: h * 0.3, color: "#000000A0".into(), ..Default::default() }
                    }
                    CardLayerKind::Frame => CardLayer { kind, ..Default::default() },
                };
                card.layers.push(layer);
                d.layer = Some(card.layers.len() - 1);
            });
            preview(c);
        })
    });
    g.on_layer_select(|i| {
        with(move |c| {
            // the list shows the top layer first
            draft(|d| {
                let n = d.rule.and_then(|r| d.cfg.rules.get(r)).and_then(|r| r.card.as_ref()).map_or(0, |c| c.layers.len());
                d.layer = (i as usize).lt(&n).then(|| n - 1 - i as usize);
            });
            show(c);
            // the whole picture was not drawn since the opacity changed
            if draft(|d| d.planes.as_ref().is_some_and(|(_, l)| Some(*l) != d.layer)) {
                preview(c);
            }
        })
    });
    g.on_layer_move(|dir| {
        with(move |c| {
            edit(c, |d| {
                let Some(i) = d.layer else { return };
                let Some(card) = d.rule.and_then(|r| d.cfg.rules.get_mut(r)).and_then(|r| r.card.as_mut()) else { return };
                // the list shows the top layer first
                let j = if dir > 0 { i + 1 } else { i.wrapping_sub(1) };
                if i < card.layers.len() && j < card.layers.len() {
                    card.layers.swap(i, j);
                    d.layer = Some(j);
                }
            });
            preview(c);
        })
    });
    g.on_layer_remove(|| {
        with(|c| {
            edit(c, |d| {
                let Some(i) = d.layer.take() else { return };
                if let Some(card) = d.rule.and_then(|r| d.cfg.rules.get_mut(r)).and_then(|r| r.card.as_mut())
                    && i < card.layers.len()
                {
                    card.layers.remove(i);
                }
            });
            preview(c);
        })
    });
    g.on_layer_duplicate(|| {
        with(|c| {
            edit(c, |d| {
                let Some(i) = d.layer else { return };
                let Some(card) = d.rule.and_then(|r| d.cfg.rules.get_mut(r)).and_then(|r| r.card.as_mut()) else { return };
                let Some(mut l) = card.layers.get(i).cloned() else { return };
                l.x += 16.0;
                l.y += 16.0;
                card.layers.insert(i + 1, l);
                d.layer = Some(i + 1);
            });
            preview(c);
        })
    });
    g.on_layer_visible(|row| {
        with(move |c| {
            edit(c, |d| {
                if let Some((_, l)) = row_layer(d, row) {
                    l.hidden = !l.hidden;
                }
            });
            preview(c);
        })
    });
    g.on_layer_drag(|row, dx, dy| {
        with(move |c| {
            edit(c, |d| {
                if let Some((i, l)) = row_layer(d, row) {
                    l.x = (l.x + dx).round();
                    l.y = (l.y + dy).round();
                    d.layer = Some(i);
                }
            });
            preview(c);
        })
    });
    g.on_layer_resize(|row, dw, dh| {
        with(move |c| {
            edit(c, |d| {
                let Some(card) = d.rule.and_then(|r| d.cfg.rules.get(r)).and_then(|r| r.card.clone()) else { return };
                let Some((i, l)) = row_layer(d, row) else { return };
                let (_, _, w, h) = layer_box(l, &card);
                if l.kind == CardLayerKind::Text && l.w <= 0.0 {
                    // text without a box grows with its letters
                    l.size = (l.size * ((h + dh) / h.max(1.0))).clamp(4.0, 400.0).round();
                } else {
                    l.w = (w + dw).max(4.0).round();
                    l.h = (h + dh).max(4.0).round();
                }
                d.layer = Some(i);
            });
            preview(c);
        })
    });
    g.on_layer_browse(|| {
        with(|c| {
            if c.remote {
                super::server_files::pick(c, "Картинка для сообщения", "", |c, path| {
                    if let Some(ui) = c.window() {
                        ui.global::<Tg>().set_l_path(path.into());
                        read_fields(c);
                        preview(c);
                    }
                });
                return;
            }
            let Some(p) = rfd::FileDialog::new().add_filter("Картинки", &["png", "jpg", "jpeg", "webp"]).pick_file() else {
                return;
            };
            if let Some(ui) = c.window() {
                ui.global::<Tg>().set_l_path(p.display().to_string().into());
            }
            read_fields(c);
            preview(c);
        })
    });
    g.on_refresh_preview(|| with(preview));
    g.on_save(|| with(save));
    g.on_revert(|| {
        with(|c| {
            draft(|d| {
                d.cfg = d.saved.clone();
                d.rule = d.rule.filter(|r| *r < d.cfg.rules.len());
                d.layer = None;
            });
            show(c);
            preview(c);
        })
    });
}

/// Load the channel's settings into the draft (unless it is the same
/// channel with unsaved changes).
fn open(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let ch = c.model.ch();
    let Some(cfg) = super::sources::config(c) else {
        g.set_available(false);
        return;
    };
    g.set_available(!ch.is_empty());
    draft(|d| {
        let dirty = d.cfg != d.saved;
        if d.channel != ch || !dirty {
            d.channel = ch;
            d.saved = cfg.telegram.clone();
            d.cfg = cfg.telegram;
            d.rule = d.rule.filter(|r| *r < d.cfg.rules.len()).or((!d.cfg.rules.is_empty()).then_some(0));
            d.layer = None;
        }
    });
    show(c);
    preview(c);
}

/// Change the draft and show it.
fn edit(c: &mut Ctx, f: impl FnOnce(&mut Draft)) {
    draft(f);
    show(c);
}

/// Draft → fields.
fn show(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    draft(|d| {
        let cfg = &d.cfg;
        g.set_dirty(d.cfg != d.saved);
        g.set_enabled(cfg.enabled);
        if g.get_token().as_str() != cfg.token {
            g.set_token(cfg.token.clone().into());
        }
        g.set_chats(vec_model(cfg.chats.iter().map(|x| TgChat { id: x.id.clone().into(), name: x.name.clone().into() }).collect()));
        g.set_rules(vec_model(
            cfg.rules
                .iter()
                .map(|r| TgRuleRow {
                    title: trigger_label(r.trigger).into(),
                    detail: format!("{}{}", if r.card.is_some() { "🖼 " } else { "" }, r.text.lines().next().unwrap_or("")).into(),
                    on: r.enabled,
                })
                .collect(),
        ));
        g.set_rule(d.rule.map_or(-1, |r| r as i32));
        let Some(r) = d.rule.and_then(|r| cfg.rules.get(r)) else {
            g.set_layers(vec_model(vec![]));
            g.set_layer(-1);
            return;
        };
        g.set_r_on(r.enabled);
        g.set_r_trigger(TelegramTrigger::ALL.iter().position(|t| *t == r.trigger).unwrap_or(0) as i32);
        g.set_r_lead(r.lead_min.to_string().into());
        g.set_r_cooldown(r.cooldown_s.to_string().into());
        g.set_r_chats(vec_model(cfg.chats.iter().map(|x| r.chats.contains(&x.id)).collect()));
        if g.get_r_text().as_str() != r.text {
            g.set_r_text(r.text.clone().into());
        }
        g.set_r_html(r.html);
        g.set_r_silent(r.silent);
        g.set_r_card(r.card.is_some());
        let Some(card) = &r.card else {
            g.set_layers(vec_model(vec![]));
            g.set_layer(-1);
            return;
        };
        g.set_c_w(card.width.to_string().into());
        g.set_c_h(card.height.to_string().into());
        g.set_c_bg(card.background.clone().into());
        // the top layer first
        let n = card.layers.len();
        g.set_layers(layer_rows(card));
        let layer = d.layer.filter(|l| *l < n);
        g.set_layer(layer.map_or(-1, |l| (n - 1 - l) as i32));
        let Some(l) = layer.map(|l| &card.layers[l]) else { return };
        g.set_l_kind(KINDS.iter().position(|k| *k == l.kind).unwrap_or(0) as i32);
        g.set_l_text(l.text.replace('\n', "\\n").into());
        g.set_l_path(l.path.clone().into());
        g.set_l_x(fmt(l.x));
        g.set_l_y(fmt(l.y));
        g.set_l_w(fmt(l.w));
        g.set_l_h(fmt(l.h));
        g.set_l_size(fmt(l.size));
        g.set_l_color(l.color.clone().into());
        g.set_l_bold(l.bold);
        g.set_l_align(ALIGNS.iter().position(|a| *a == l.align).unwrap_or(0) as i32);
        g.set_l_radius(fmt(l.radius));
        g.set_l_opacity((l.opacity.clamp(0.0, 1.0) * 100.0).round());
    });
}

/// Fields → draft (on every edit). Numbers that do not parse keep the old
/// value; colours are checked by the server's renderer.
fn read_fields(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let card_before = draft(|d| d.rule.and_then(|r| d.cfg.rules.get(r)).and_then(|r| r.card.clone()));
    draft(|d| {
        d.cfg.enabled = g.get_enabled();
        d.cfg.token = g.get_token().trim().to_string();
        let Some(r) = d.rule.and_then(|r| d.cfg.rules.get_mut(r)) else { return };
        r.trigger = TelegramTrigger::ALL.get(g.get_r_trigger().max(0) as usize).copied().unwrap_or_default();
        r.lead_min = num(&g.get_r_lead()).map_or(r.lead_min, |v| v.clamp(1.0, 24.0 * 60.0) as u32);
        r.cooldown_s = num(&g.get_r_cooldown()).map_or(r.cooldown_s, |v| v.clamp(0.0, 86_400.0) as u32);
        r.text = g.get_r_text().to_string();
        r.html = g.get_r_html();
        r.silent = g.get_r_silent();
        match (g.get_r_card(), r.card.is_some()) {
            (true, false) => r.card = Some(TelegramCard::default()),
            (false, true) => r.card = None,
            _ => {}
        }
        let Some(card) = r.card.as_mut() else { return };
        card.width = num(&g.get_c_w()).map_or(card.width, |v| v.clamp(64.0, 2560.0) as u32);
        card.height = num(&g.get_c_h()).map_or(card.height, |v| v.clamp(64.0, 2560.0) as u32);
        let bg = g.get_c_bg().trim().to_string();
        if crate::logic::placement::valid_color(&bg) {
            card.background = bg;
        }
        let Some(l) = d.layer.and_then(|l| card.layers.get_mut(l)) else { return };
        l.text = g.get_l_text().replace("\\n", "\n");
        l.path = g.get_l_path().trim().to_string();
        l.x = num(&g.get_l_x()).unwrap_or(l.x);
        l.y = num(&g.get_l_y()).unwrap_or(l.y);
        l.w = num(&g.get_l_w()).map_or(l.w, |v| v.max(0.0));
        l.h = num(&g.get_l_h()).map_or(l.h, |v| v.max(0.0));
        l.size = num(&g.get_l_size()).map_or(l.size, |v| v.clamp(4.0, 400.0));
        let color = g.get_l_color().trim().to_string();
        if crate::logic::placement::valid_color(&color) {
            l.color = color;
        }
        l.bold = g.get_l_bold();
        l.align = ALIGNS.get(g.get_l_align().max(0) as usize).copied().unwrap_or_default();
        l.radius = num(&g.get_l_radius()).map_or(l.radius, |v| v.max(0.0));
        l.opacity = (g.get_l_opacity() / 100.0).clamp(0.0, 1.0);
    });
    let (dirty, card_after) = draft(|d| (d.cfg != d.saved, d.rule.and_then(|r| d.cfg.rules.get(r)).and_then(|r| r.card.clone())));
    g.set_dirty(dirty);
    g.set_error(SharedString::new());
    // the list rows follow the edit; the fields themselves stay as typed
    draft(|d| {
        g.set_rules(vec_model(
            d.cfg
                .rules
                .iter()
                .map(|r| TgRuleRow {
                    title: trigger_label(r.trigger).into(),
                    detail: format!("{}{}", if r.card.is_some() { "🖼 " } else { "" }, r.text.lines().next().unwrap_or("")).into(),
                    on: r.enabled,
                })
                .collect(),
        ));
    });
    if card_after != card_before {
        if card_before.is_none() != card_after.is_none() {
            show(c);
        } else if let Some(card) = &card_after {
            g.set_layers(layer_rows(card));
        }
        let layer = draft(|d| d.layer);
        match (&card_before, &card_after, layer) {
            // only the selected layer's opacity: the canvas fades its plane
            (Some(before), Some(after), Some(i)) if opaque(before, i) == opaque(after, i) => planes(c),
            _ => preview(c),
        }
    }
}

/// Split the picture around the selected layer (once per card); after that
/// its opacity is drawn by the canvas alone.
fn planes(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let Some((card, layer)) = draft(|d| Some((d.rule.and_then(|r| d.cfg.rules.get(r)).and_then(|r| r.card.clone())?, d.layer?))) else {
        return preview(c);
    };
    let key = (opaque(&card, layer), layer);
    if draft(|d| d.planes.as_ref() == Some(&key)) {
        return;
    }
    let Some(cards) = plane_cards(&card, layer) else { return preview(c) };
    let ch = c.model.ch();
    if ch.is_empty() {
        return;
    }
    let row = (card.layers.len() - 1 - layer) as i32;
    let ticket = draft(|d| {
        d.ticket += 1;
        d.ticket
    });
    g.set_previewing(true);
    c.worker.spawn(move |api| {
        let images: Vec<Option<image::RgbaImage>> = cards
            .iter()
            .map(|card| {
                let r = api.post_bytes(&format!("/channels/{ch}/telegram/card.png"), &json!({ "card": card }));
                r.ok().and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8())
            })
            .collect();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if draft(|d| d.ticket) != ticket {
                return;
            }
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            g.set_previewing(false);
            if images.iter().any(Option::is_none) {
                preview(c);
                return;
            }
            let images: Vec<Image> = images
                .into_iter()
                .flatten()
                .map(|i| Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(i.as_raw(), i.width(), i.height())))
                .collect();
            g.set_planes(vec_model(images));
            g.set_planes_layer(row);
            g.set_has_planes(true);
            draft(|d| d.planes = Some(key));
        })))
    });
}

fn check_bot(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let token = g.get_token().trim().to_string();
    g.set_busy(true);
    c.worker.spawn(move |api| {
        let r = api.post("/telegram/bot", &json!({ "token": token }));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            g.set_busy(false);
            match r {
                Ok(v) => {
                    g.set_bot_ok(true);
                    g.set_bot(format!("Бот {}", v["name"].as_str().unwrap_or("")).into());
                }
                Err(e) => {
                    g.set_bot_ok(false);
                    g.set_bot(e.into());
                }
            }
        })))
    });
}

fn find_chats(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let token = g.get_token().trim().to_string();
    g.set_busy(true);
    c.worker.spawn(move |api| {
        let r = api.post("/telegram/chats", &json!({ "token": token }));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            g.set_busy(false);
            match r {
                Ok(v) => {
                    let known: Vec<String> = draft(|d| d.cfg.chats.iter().map(|x| x.id.clone()).collect());
                    let found: Vec<TgChat> = v
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|x| Some((x["id"].as_str()?.to_string(), x["name"].as_str().unwrap_or("").to_string())))
                        .filter(|(id, _)| !known.contains(id))
                        .map(|(id, name)| TgChat { id: id.into(), name: name.into() })
                        .collect();
                    if found.is_empty() {
                        c.toast("Новых чатов не найдено: напишите боту или добавьте его в чат и повторите", false);
                    }
                    g.set_found(vec_model(found));
                }
                Err(e) => c.toast(format!("Telegram: {e}"), true),
            }
        })))
    });
}

fn test(c: &mut Ctx) {
    read_fields(c);
    let Some(ui) = c.window() else { return };
    let ch = c.model.ch();
    let Some((cfg, rule)) = draft(|d| Some((d.cfg.clone(), d.rule.and_then(|r| d.cfg.rules.get(r)).cloned()?))) else { return };
    ui.global::<Tg>().set_busy(true);
    c.worker.spawn(move |api| {
        let r = api.post(&format!("/channels/{ch}/telegram/test"), &json!({ "telegram": cfg, "rule": rule }));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if let Some(ui) = c.window() {
                ui.global::<Tg>().set_busy(false);
            }
            match r {
                Ok(v) if v["ok"].as_bool() == Some(true) => c.toast("Проверочное сообщение отправлено", false),
                Ok(v) => {
                    let errors: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(|e| e.as_str()).collect();
                    c.toast(format!("Telegram: {}", errors.join("; ")), true);
                }
                Err(e) => c.toast(format!("Telegram: {e}"), true),
            }
        })))
    });
}

/// Ask the server to draw the selected rule's picture.
fn preview(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let ch = c.model.ch();
    // anything but an opacity change: the split picture is out of date
    draft(|d| d.planes = None);
    g.set_has_planes(false);
    let Some((card, ticket)) = draft(|d| {
        let card = d.rule.and_then(|r| d.cfg.rules.get(r)).and_then(|r| r.card.clone())?;
        d.ticket += 1;
        Some((card, d.ticket))
    }) else {
        g.set_has_preview(false);
        return;
    };
    if ch.is_empty() {
        return;
    }
    g.set_previewing(true);
    c.worker.spawn(move |api| {
        let r = api.post_bytes(&format!("/channels/{ch}/telegram/card.png"), &json!({ "card": card }));
        let img = r.as_ref().ok().and_then(|b| image::load_from_memory(b).ok()).map(|i| i.to_rgba8());
        let err = r.err();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if draft(|d| d.ticket) != ticket {
                return;
            }
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Tg>();
            g.set_previewing(false);
            match img {
                Some(i) => {
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(i.as_raw(), i.width(), i.height());
                    g.set_preview(Image::from_rgba8(buf));
                    g.set_has_preview(true);
                }
                None => {
                    g.set_has_preview(false);
                    if let Some(e) = err {
                        g.set_error(format!("Предпросмотр картинки: {e}").into());
                    }
                }
            }
        })))
    });
}

fn save(c: &mut Ctx) {
    read_fields(c);
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Tg>();
    let Some(mut cfg) = super::sources::config(c) else {
        g.set_error("Настройки канала недоступны: нужна роль администратора".into());
        return;
    };
    let tg = draft(|d| d.cfg.clone());
    if tg.enabled && tg.token.trim().is_empty() {
        g.set_error("Укажите токен бота".into());
        return;
    }
    if tg.enabled && tg.chats.is_empty() {
        g.set_error("Добавьте хотя бы один чат".into());
        return;
    }
    cfg.telegram = tg.clone();
    draft(|d| d.saved = tg);
    g.set_dirty(false);
    g.set_error(SharedString::new());
    c.channel_config = serde_json::to_value(&cfg).ok();
    c.save_doc("/config", cfg, "Настройки Telegram");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_split_the_card_around_the_selected_layer() {
        let mut card = TelegramCard::default();
        card.layers.truncate(0);
        for x in [1.0, 2.0, 3.0] {
            card.layers.push(CardLayer { x, opacity: 0.5, ..Default::default() });
        }
        let [below, own, above] = plane_cards(&card, 1).unwrap();
        assert_eq!(below.layers.len(), 1);
        assert_eq!(below.background, card.background);
        assert_eq!((own.layers[0].x, own.layers[0].opacity), (2.0, 1.0));
        assert_eq!(own.background, "#00000000");
        assert_eq!((above.layers.len(), above.layers[0].x), (1, 3.0));
        assert!(plane_cards(&card, 3).is_none());
        // an opacity change alone keeps the opaque card the same
        let mut faded = card.clone();
        faded.layers[1].opacity = 0.1;
        assert_eq!(opaque(&card, 1), opaque(&faded, 1));
        faded.layers[1].x = 9.0;
        assert_ne!(opaque(&card, 1), opaque(&faded, 1));
    }
}
