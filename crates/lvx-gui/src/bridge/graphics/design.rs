//! Shape design fields (rectangles and plate backgrounds) and plate text
//! lines: showing them in the properties panel, reading them back, and
//! the line list actions (select, add, remove, reorder).

use slint::{ComponentHandle, SharedString};

use lvx_core::graphics::{
    Accent, Cascade, ElementKind, Overflow, PlateField, PlateIcon, PlateLayout, PlateVideo, RevealKind, ShapeStyle, Side, TextAlign,
    TextReveal, TextStyle, VAlign, VideoMode,
};

use super::{color_of, fmt_num, mutate, props, s, update_item, with};
use crate::bridge::{Ctx, vec_model};
use crate::shell::{AppWindow, Gfx, PlateFieldRow};

const SIDES: [Side; 4] = [Side::Left, Side::Top, Side::Right, Side::Bottom];
const ALIGNS: [TextAlign; 3] = [TextAlign::Left, TextAlign::Center, TextAlign::Right];
const VALIGNS: [VAlign; 3] = [VAlign::Top, VAlign::Center, VAlign::Bottom];
const OVERFLOWS: [Overflow; 3] = [Overflow::Shrink, Overflow::Marquee, Overflow::Clip];
const REVEALS: [RevealKind; 5] =
    [RevealKind::Fade, RevealKind::SlideLeft, RevealKind::SlideRight, RevealKind::SlideUp, RevealKind::SlideDown];
const MODES: [VideoMode; 4] = [VideoMode::Loop, VideoMode::Once, VideoMode::IntroHoldOutro, VideoMode::IntroLoopOutro];

/// Seconds as typed in the editor, from milliseconds.
fn secs(ms: u32) -> String {
    fmt_num((ms as f32 / 100.0).round() / 10.0)
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Gfx>();
    g.on_plate_field_select(|i| {
        with(move |c| {
            c.gfx.field = i.max(0) as usize;
            props(c);
        })
    });
    g.on_plate_field_add(|| with(add_field));
    g.on_plate_field_remove(|i| with(move |c| remove_field(c, i.max(0) as usize)));
    g.on_plate_field_move(|i, d| with(move |c| move_field(c, i.max(0) as usize, d)));
    g.on_pick_shape_image(|| with(pick_image));
}

/// Number readers / colour readers that collect errors (from `props_changed`).
pub type Num<'a> = dyn FnMut(&str, SharedString, f32) -> f32 + 'a;
pub type Col<'a> = dyn FnMut(&str, SharedString, bool) -> Option<String> + 'a;

pub fn show_shape(g: &Gfx, sh: &ShapeStyle) {
    g.set_sh_gradient(s(sh.gradient.clone().unwrap_or_default()));
    g.set_sh_angle(s(fmt_num(sh.gradient_angle)));
    g.set_sh_border(s(sh.border_color.clone().unwrap_or_default()));
    g.set_sh_border_w(s(fmt_num(sh.border_width)));
    g.set_sh_corners(s(sh.corners.map(|c| c.iter().map(|v| fmt_num(*v)).collect::<Vec<_>>().join(" ")).unwrap_or_default()));
    g.set_sh_skew(s(fmt_num(sh.skew)));
    g.set_sh_shadow(s(sh.shadow_color.clone().unwrap_or_default()));
    g.set_sh_shadow_blur(s(fmt_num(sh.shadow_blur)));
    g.set_sh_shadow_x(s(fmt_num(sh.shadow_offset.0)));
    g.set_sh_shadow_y(s(fmt_num(sh.shadow_offset.1)));
    match &sh.accent {
        Some(a) => {
            g.set_sh_accent_side(SIDES.iter().position(|x| *x == a.side).unwrap_or(0) as i32 + 1);
            g.set_sh_accent_size(s(fmt_num(a.size)));
            g.set_sh_accent_color(s(a.color.clone()));
        }
        None => {
            g.set_sh_accent_side(0);
            g.set_sh_accent_size(s("8"));
            g.set_sh_accent_color(s("#E11D48"));
        }
    }
    g.set_sh_image(s(sh.image.clone().unwrap_or_default()));
    swatches(g);
}

pub fn swatches(g: &Gfx) {
    g.set_sw_sh_gradient(color_of(&g.get_sh_gradient()));
    g.set_sw_sh_border(color_of(&g.get_sh_border()));
    g.set_sw_sh_shadow(color_of(&g.get_sh_shadow()));
    g.set_sw_sh_accent(color_of(&g.get_sh_accent_color()));
}

pub fn read_shape(g: &Gfx, old: &ShapeStyle, num: &mut Num, color: &mut Col, errors: &mut Vec<String>) -> ShapeStyle {
    let corners = {
        let t = g.get_sh_corners();
        let parts: Vec<f32> = t.split([' ', ',', ';']).filter(|p| !p.is_empty()).filter_map(|p| p.replace(',', ".").parse().ok()).collect();
        match parts.as_slice() {
            [] if t.trim().is_empty() => None,
            [a] => Some([*a; 4]),
            [a, b, c, d] => Some([*a, *b, *c, *d].map(|v| v.max(0.0))),
            _ => {
                errors.push("Углы: одно число или четыре через пробел".into());
                old.corners
            }
        }
    };
    let side = g.get_sh_accent_side();
    let accent = (side > 0).then(|| Accent {
        side: SIDES.get(side as usize - 1).copied().unwrap_or_default(),
        size: num("Ширина полосы", g.get_sh_accent_size(), old.accent.as_ref().map_or(8.0, |a| a.size)).max(1.0),
        color: color("Цвет полосы", g.get_sh_accent_color(), true).unwrap_or_else(|| "#E11D48".into()),
    });
    let image = g.get_sh_image().trim().to_string();
    ShapeStyle {
        gradient: color("Градиент", g.get_sh_gradient(), false),
        gradient_angle: num("Угол градиента", g.get_sh_angle(), old.gradient_angle),
        border_color: color("Рамка", g.get_sh_border(), false),
        border_width: num("Толщина рамки", g.get_sh_border_w(), old.border_width).max(0.0),
        corners,
        skew: num("Наклон", g.get_sh_skew(), old.skew).clamp(-45.0, 45.0),
        shadow_color: color("Тень", g.get_sh_shadow(), false),
        shadow_blur: num("Размытие тени", g.get_sh_shadow_blur(), old.shadow_blur).clamp(0.0, 100.0),
        shadow_offset: (num("Тень dx", g.get_sh_shadow_x(), old.shadow_offset.0), num("Тень dy", g.get_sh_shadow_y(), old.shadow_offset.1)),
        accent,
        image: (!image.is_empty()).then_some(image),
    }
}

/// Plate layout fields and its lines; returns the selected line's style
/// (shown in the text section).
pub fn show_plate(c: &Ctx, g: &Gfx, kind: &ElementKind) -> Option<TextStyle> {
    let ElementKind::Plate {
        fields,
        color,
        radius,
        shape,
        width,
        min_width,
        padding_x,
        padding_y,
        spacing,
        align,
        layout,
        valign,
        fit,
        icon,
        video,
        auto_hide_s,
        cascade,
    } = kind
    else {
        return None;
    };
    g.set_pl_auto_hide(s(auto_hide_s.map(fmt_num).unwrap_or_default()));
    let cs = cascade.clone().unwrap_or_default();
    g.set_pl_cascade(cascade.is_some());
    g.set_pl_cascade_effect(REVEALS.iter().position(|r| *r == cs.effect).unwrap_or(3) as i32);
    g.set_pl_cascade_step(s(cs.step_ms.to_string()));
    g.set_pl_cascade_ms(s(cs.duration_ms.to_string()));
    let id = c.gfx.selected.and_then(|i| c.gfx.draft.as_ref()?.elements.get(i)).map(|e| e.id.clone()).unwrap_or_default();
    show_video(g, &id, video.as_ref());
    g.set_p_color(s(color.clone()));
    g.set_sw_p_color(color_of(color));
    g.set_p_radius(s(fmt_num(*radius)));
    g.set_pl_width(s(width.map(fmt_num).unwrap_or_default()));
    g.set_pl_min_width(s(fmt_num(*min_width)));
    g.set_pl_pad_x(s(fmt_num(*padding_x)));
    g.set_pl_pad_y(s(fmt_num(*padding_y)));
    g.set_pl_spacing(s(fmt_num(*spacing)));
    g.set_pl_align(ALIGNS.iter().position(|a| a == align).unwrap_or(0) as i32);
    g.set_pl_layout(if *layout == PlateLayout::Row { 1 } else { 0 });
    g.set_pl_valign(VALIGNS.iter().position(|a| a == valign).unwrap_or(1) as i32);
    g.set_pl_fit(*fit);
    let ic = icon.clone().unwrap_or(PlateIcon { path: String::new(), size: 64.0, side: Side::Left, gap: 16.0, radius: 0.0 });
    g.set_pl_icon(s(ic.path.clone()));
    g.set_pl_icon_side(if ic.side == Side::Right { 1 } else { 0 });
    g.set_pl_icon_size(s(fmt_num(ic.size)));
    g.set_pl_icon_gap(s(fmt_num(ic.gap)));
    g.set_pl_icon_radius(s(fmt_num(ic.radius)));
    let rows: Vec<PlateFieldRow> = fields.iter().map(|f| PlateFieldRow { label: s(f.label.clone()), text: s(f.text.clone()) }).collect();
    g.set_pl_fields(vec_model(rows));
    let i = c.gfx.field.min(fields.len().saturating_sub(1));
    g.set_pl_field(i as i32);
    show_shape(g, shape);
    let f = fields.get(i)?;
    g.set_pl_label(s(f.label.clone()));
    g.set_p_text(s(f.text.clone()));
    g.set_pl_line_align(f.align.and_then(|a| ALIGNS.iter().position(|x| *x == a)).map_or(0, |i| i as i32 + 1));
    g.set_pl_gap(s(fmt_num(f.gap_before)));
    g.set_pl_overflow(f.overflow.and_then(|o| OVERFLOWS.iter().position(|x| *x == o)).map_or(0, |i| i as i32 + 1));
    g.set_pl_marquee_speed(s(fmt_num(f.marquee_speed)));
    Some(f.style.clone())
}

thread_local! {
    /// The video of a plate switched to a shape in this session (by
    /// element id): switching back brings it back.
    static PUT_AWAY: std::cell::RefCell<std::collections::HashMap<String, PlateVideo>> = Default::default();
}

/// The scale of a video as its field shows it.
pub fn percent(scale: f32) -> String {
    fmt_num((scale * 1000.0).round() / 10.0)
}

/// Video fields of a plate (`None`: a shape plate).
fn show_video(g: &Gfx, id: &str, video: Option<&PlateVideo>) {
    g.set_pv_on(video.is_some());
    let away = PUT_AWAY.with(|p| p.borrow().get(id).cloned());
    let blank = PlateVideo::new("");
    let v = video.or(away.as_ref()).unwrap_or(&blank);
    g.set_pv_path(s(v.path.clone()));
    g.set_pv_scale(s(percent(v.scale)));
    g.set_pv_mode(MODES.iter().position(|m| *m == v.mode).unwrap_or(0) as i32);
    g.set_pv_a(s(secs(v.mark_a_ms)));
    g.set_pv_b(s(secs(v.mark_b_ms)));
    let [x, y, w, h] = v.text_area;
    g.set_pv_x(s(fmt_num(x)));
    g.set_pv_y(s(fmt_num(y)));
    g.set_pv_w(s(fmt_num(w)));
    g.set_pv_h(s(fmt_num(h)));
    g.set_pv_text_effect(REVEALS.iter().position(|r| *r == v.text_in.effect).unwrap_or(0) as i32);
    g.set_pv_text_delay(s(v.text_in.delay_ms.to_string()));
    g.set_pv_text_ms(s(v.text_in.duration_ms.to_string()));
    g.set_pv_intro(s(v.intro.clone()));
    g.set_pv_outro(s(v.outro.clone()));
}

/// The video of a plate as typed (`None` when switched to a shape; a
/// video plate may have no file yet).
fn read_video(g: &Gfx, id: &str, old: Option<PlateVideo>, num: &mut Num) -> Option<PlateVideo> {
    let path = g.get_pv_path().trim().to_string();
    if !g.get_pv_on() {
        if let Some(v) = old {
            PUT_AWAY.with(|p| p.borrow_mut().insert(id.to_string(), v));
        }
        return None;
    }
    let old = old.or_else(|| PUT_AWAY.with(|p| p.borrow_mut().remove(id))).unwrap_or_else(|| PlateVideo::new(&path));
    let ms = |v: f32| (v.max(0.0) * 1000.0).round() as u32;
    let mut int = |label: &str, t: slint::SharedString, old: u32| num(label, t, old as f32).max(0.0).round() as u32;
    let delay = int("Задержка текста", g.get_pv_text_delay(), old.text_in.delay_ms);
    let dur = int("Длительность текста", g.get_pv_text_ms(), old.text_in.duration_ms);
    let a = ms(num("Отметка A", g.get_pv_a(), old.mark_a_ms as f32 / 1000.0));
    let b = ms(num("Отметка B", g.get_pv_b(), old.mark_b_ms as f32 / 1000.0)).max(a);
    let [ox, oy, ow, oh] = old.text_area;
    Some(PlateVideo {
        path,
        scale: (num("Масштаб", g.get_pv_scale(), old.scale * 100.0) / 100.0).clamp(0.05, 4.0),
        mode: MODES.get(g.get_pv_mode().max(0) as usize).copied().unwrap_or_default(),
        mark_a_ms: a,
        mark_b_ms: b,
        text_area: [
            num("Область X", g.get_pv_x(), ox).max(0.0),
            num("Область Y", g.get_pv_y(), oy).max(0.0),
            num("Ширина области", g.get_pv_w(), ow).max(0.0),
            num("Высота области", g.get_pv_h(), oh).max(0.0),
        ],
        text_in: TextReveal {
            effect: REVEALS.get(g.get_pv_text_effect().max(0) as usize).copied().unwrap_or_default(),
            delay_ms: delay,
            duration_ms: dur,
        },
        intro: g.get_pv_intro().trim().to_string(),
        outro: g.get_pv_outro().trim().to_string(),
    })
}

/// Plate with its layout and the selected line read from the panel.
pub fn read_plate(
    c: &Ctx,
    g: &Gfx,
    old: ElementKind,
    style: impl FnOnce(&TextStyle) -> TextStyle,
    num: &mut Num,
    color: &mut Col,
    errors: &mut Vec<String>,
) -> ElementKind {
    let ElementKind::Plate {
        mut fields,
        color: old_color,
        radius,
        shape,
        width,
        min_width,
        padding_x,
        padding_y,
        spacing,
        align: _,
        icon,
        video,
        auto_hide_s,
        cascade,
        ..
    } = old
    else {
        return old;
    };
    if let Some(f) = fields.get_mut(c.gfx.field) {
        f.label = g.get_pl_label().trim().to_string();
        f.text = g.get_p_text().to_string();
        f.style = style(&f.style);
        f.align = usize::try_from(g.get_pl_line_align() - 1).ok().and_then(|i| ALIGNS.get(i)).copied();
        f.gap_before = num("Отступ перед строкой", g.get_pl_gap(), f.gap_before).max(0.0);
        f.overflow = usize::try_from(g.get_pl_overflow() - 1).ok().and_then(|i| OVERFLOWS.get(i)).copied();
        f.marquee_speed = num("Скорость бегущей строки", g.get_pl_marquee_speed(), f.marquee_speed).clamp(5.0, 2000.0);
    }
    let id = c.gfx.selected.and_then(|i| c.gfx.draft.as_ref()?.elements.get(i)).map(|e| e.id.clone()).unwrap_or_default();
    let video = read_video(g, &id, video, num);
    let hide = g.get_pl_auto_hide();
    let auto_hide_s = if hide.trim().is_empty() {
        None
    } else {
        Some(num("Скрыть через", hide, auto_hide_s.unwrap_or(10.0)).clamp(0.5, 86_400.0))
    };
    let cascade = g.get_pl_cascade().then(|| {
        let old = cascade.unwrap_or_default();
        Cascade {
            effect: REVEALS.get(g.get_pl_cascade_effect().max(0) as usize).copied().unwrap_or_default(),
            step_ms: num("Шаг строк", g.get_pl_cascade_step(), old.step_ms as f32).clamp(0.0, 10_000.0) as u32,
            duration_ms: num("Длительность строки", g.get_pl_cascade_ms(), old.duration_ms as f32).clamp(0.0, 10_000.0) as u32,
        }
    });
    let path = g.get_pl_icon().trim().to_string();
    let old_icon = icon.unwrap_or(PlateIcon { path: String::new(), size: 64.0, side: Side::Left, gap: 16.0, radius: 0.0 });
    let icon = (!path.is_empty()).then(|| PlateIcon {
        path,
        size: num("Высота картинки", g.get_pl_icon_size(), old_icon.size).clamp(4.0, 1000.0),
        side: if g.get_pl_icon_side() == 1 { Side::Right } else { Side::Left },
        gap: num("Зазор картинки", g.get_pl_icon_gap(), old_icon.gap).max(0.0),
        radius: num("Скругление картинки", g.get_pl_icon_radius(), old_icon.radius).max(0.0),
    });
    let w = g.get_pl_width();
    ElementKind::Plate {
        fields,
        color: color("Цвет фона", g.get_p_color(), true).unwrap_or(old_color),
        radius: num("Скругление", g.get_p_radius(), radius).max(0.0),
        shape: read_shape(g, &shape, num, color, errors),
        width: if w.trim().is_empty() { None } else { Some(num("Ширина", w, width.unwrap_or(400.0)).max(10.0)) },
        min_width: num("Мин. ширина", g.get_pl_min_width(), min_width).max(0.0),
        padding_x: num("Поля ↔", g.get_pl_pad_x(), padding_x).max(0.0),
        padding_y: num("Поля ↕", g.get_pl_pad_y(), padding_y).max(0.0),
        spacing: num("Между строк", g.get_pl_spacing(), spacing),
        align: ALIGNS.get(g.get_pl_align().max(0) as usize).copied().unwrap_or_default(),
        layout: if g.get_pl_layout() == 1 { PlateLayout::Row } else { PlateLayout::Column },
        valign: VALIGNS.get(g.get_pl_valign().max(0) as usize).copied().unwrap_or_default(),
        fit: g.get_pl_fit(),
        icon,
        video,
        auto_hide_s,
        cascade,
    }
}

/// A new plate: name and role lines over a dark background with an accent.
pub fn new_plate() -> ElementKind {
    let mut name = PlateField::new("Имя", "{presenter}", 40.0, "#FFFFFF");
    name.style.bold = true;
    ElementKind::Plate {
        fields: vec![name, PlateField::new("Подпись", "{title}", 26.0, "#FFD166")],
        color: "#101828E6".into(),
        radius: 6.0,
        shape: ShapeStyle {
            gradient: Some("#1E3A8AE6".into()),
            accent: Some(Accent { side: Side::Left, size: 10.0, color: "#E11D48".into() }),
            shadow_color: Some("#00000080".into()),
            shadow_blur: 12.0,
            shadow_offset: (0.0, 4.0),
            ..Default::default()
        },
        width: None,
        min_width: 420.0,
        padding_x: 28.0,
        padding_y: 14.0,
        spacing: 2.0,
        align: TextAlign::Left,
        layout: PlateLayout::Column,
        valign: VAlign::Center,
        fit: false,
        icon: None,
        video: None,
        auto_hide_s: None,
        cascade: None,
    }
}

/// Edit the selected plate's lines.
fn edit_fields(c: &mut Ctx, f: impl FnOnce(&mut Vec<PlateField>, &mut usize)) {
    let Some(i) = c.gfx.selected else { return };
    let mut sel = c.gfx.field;
    mutate(c, None, |cfg| {
        if let Some(ElementKind::Plate { fields, .. }) = cfg.elements.get_mut(i).map(|e| &mut e.kind) {
            f(fields, &mut sel);
        }
    });
    c.gfx.field = sel;
    update_item(c, i);
    props(c);
}

fn add_field(c: &mut Ctx) {
    edit_fields(c, |fields, sel| {
        let style =
            fields.last().map(|f| TextStyle { size: (f.style.size * 0.8).round().max(12.0), ..f.style.clone() }).unwrap_or_default();
        fields.push(PlateField {
            label: format!("Строка {}", fields.len() + 1),
            text: String::new(),
            style,
            align: None,
            gap_before: 0.0,
            overflow: None,
            marquee_speed: lvx_core::graphics::marquee_speed(),
        });
        *sel = fields.len() - 1;
    });
}

fn remove_field(c: &mut Ctx, i: usize) {
    edit_fields(c, |fields, sel| {
        if fields.len() > 1 && i < fields.len() {
            fields.remove(i);
            *sel = (*sel).min(fields.len() - 1);
        }
    });
}

fn move_field(c: &mut Ctx, i: usize, d: i32) {
    edit_fields(c, |fields, sel| {
        let j = i as i64 + d as i64;
        if j >= 0 && (j as usize) < fields.len() && i < fields.len() {
            fields.swap(i, j as usize);
            *sel = j as usize;
        }
    });
}

/// Texture picture for the selected shape.
fn pick_image(c: &mut Ctx) {
    let Some(path) =
        rfd::FileDialog::new().set_title("Картинка-фон").add_filter("Изображения", &["png", "jpg", "jpeg", "webp"]).pick_file()
    else {
        return;
    };
    super::use_file(c, path, crate::net::upload::Kind::Asset, |c, path| {
        if let Some(ui) = c.window() {
            ui.global::<Gfx>().set_sh_image(s(path));
        }
        super::props_changed(c);
    });
}
