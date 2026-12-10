//! Ready-made element templates of the "Добавить графику" dialog: the
//! categories on the left, the templates of the chosen one on the right
//! (each category starts with an empty element), and the recently added
//! ones, kept in the UI preferences.
//!
//! A template id is `<kind>/<variant>`: `add` builds the element of the
//! kind as before, then [`apply`] changes it into the variant.

use lvx_core::graphics::{Accent, Anchor, Element, ElementKind, PlateField, ShapeStyle, Side};
use slint::{ComponentHandle, SharedString};

use super::s;
use crate::bridge::{Ctx, vec_model};
use crate::shell::{Gfx, GfxCategory, GfxPreset};

pub struct Preset {
    pub id: &'static str,
    pub category: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub badge: &'static str,
}

const fn p(id: &'static str, category: &'static str, title: &'static str, icon: &'static str) -> Preset {
    Preset { id, category, title, icon, badge: "" }
}

/// Category id, title, icon (see `preset-icon` in graphics-state.slint).
pub const CATEGORIES: &[(&str, &str, &str)] = &[
    ("text", "Текст", "text-fields"),
    ("plate", "Плашки", "subtitles"),
    ("shape", "Фигуры", "crop-square"),
    ("image", "Изображения", "image"),
    ("time", "Время", "schedule"),
    ("progress", "Прогресс", "linear-scale"),
    ("ticker", "Бегущая строка", "view-timeline"),
    ("stats", "Статистика", "monitoring"),
    ("web", "Веб-анимация", "animation"),
];

const RECENT: (&str, &str, &str) = ("recent", "Недавние", "history");
/// How many recently added templates are remembered.
pub const RECENT_MAX: usize = 8;

pub const PRESETS: &[Preset] = &[
    p("text/empty", "text", "Пустой текст", "text-fields"),
    p("text/title", "text", "Название передачи", "text-fields"),
    p("text/next", "text", "Далее в эфире", "skip-next"),
    p("text/headline", "text", "Крупный заголовок", "format-size"),
    p("text/channel", "text", "Название канала", "live-tv"),
    p("plate/empty", "plate", "Пустая плашка", "subtitles"),
    p("plate/default", "plate", "Имя и подпись", "person"),
    p("plate/lower-third", "plate", "Нижняя треть", "subtitles"),
    p("plate/badge", "plate", "Бейдж", "branding-watermark"),
    p("rect/empty", "shape", "Пустая фигура", "crop-square"),
    p("rect/default", "shape", "Подложка", "crop-square"),
    p("rect/bar", "shape", "Полоса снизу", "vertical-align-top"),
    p("rect/card", "shape", "Карточка с тенью", "branding-watermark"),
    p("rect/circle", "shape", "Круг", "radio-button-checked"),
    p("image/empty", "image", "Пустое изображение", "image"),
    p("image/default", "image", "Логотип", "branding-watermark"),
    p("avatar/default", "image", "Аватар канала", "account-circle"),
    p("clock/default", "time", "Часы ЧЧ:ММ", "schedule"),
    p("clock/seconds", "time", "Часы с секундами", "schedule"),
    p("clock/date", "time", "Дата и время", "today"),
    p("countdown/default", "time", "До следующей передачи", "timer"),
    p("program-left/default", "time", "До конца передачи", "timer"),
    p("progress/default", "progress", "Прогресс передачи", "linear-scale"),
    p("progress/thin", "progress", "Тонкая полоса во всю ширину", "linear-scale"),
    p("ticker/empty", "ticker", "Пустая строка", "view-timeline"),
    p("ticker/default", "ticker", "Строка из переменной", "view-timeline"),
    p("ticker/band", "ticker", "Строка на подложке", "view-timeline"),
    p("stats/default", "stats", "Статистика эфира", "monitoring"),
    Preset { id: "web/default", category: "web", title: "HTML / SWF анимация", icon: "animation", badge: "НЕСТАБИЛЬНО" },
];

pub fn find(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// `"clock/seconds"` → (`"clock"`, `Some("seconds")`); a bare kind has no variant.
pub fn split(id: &str) -> (&str, Option<&str>) {
    match id.split_once('/') {
        Some((k, v)) => (k, Some(v)),
        None => (id, None),
    }
}

/// Change a freshly built element of the template's kind into `variant`.
/// `frame`: output size, for the full-width variants.
pub fn apply(e: &mut Element, variant: &str, frame: (f32, f32)) {
    let (fw, _) = frame;
    let pl = &mut e.placement;
    match (&mut e.kind, variant) {
        (ElementKind::Text { text, style }, "empty") => {
            *text = "Текст".into();
            style.background = None;
        }
        (ElementKind::Text { text, .. }, "next") => {
            *text = "Далее в {next_start}: {next_title}".into();
            e.name = "Далее в эфире".into();
        }
        (ElementKind::Text { text, style }, "headline") => {
            *text = "{title}".into();
            style.size = 72.0;
            style.bold = true;
            style.background = None;
            style.shadow_color = Some("#000000A0".into());
            style.shadow_offset = (0.0, 3.0);
            pl.anchor = Anchor::TopLeft;
            pl.x = 96.0;
            pl.y = 80.0;
            e.name = "Заголовок".into();
        }
        (ElementKind::Text { text, style }, "channel") => {
            *text = "{channel}".into();
            style.size = 32.0;
            style.bold = true;
            style.uppercase = true;
            style.letter_spacing = 2.0;
            style.background = None;
            pl.anchor = Anchor::TopLeft;
            pl.x = 60.0;
            pl.y = 50.0;
            e.name = "Название канала".into();
        }
        (ElementKind::Plate { fields, shape, min_width, .. }, "empty") => {
            *fields = vec![PlateField::new("Текст", "Текст", 36.0, "#FFFFFF")];
            *shape = ShapeStyle::default();
            *min_width = 0.0;
        }
        (ElementKind::Plate { fields, shape, width, .. }, "lower-third") => {
            let mut title = PlateField::new("Заголовок", "{title}", 44.0, "#FFFFFF");
            title.style.bold = true;
            *fields = vec![title, PlateField::new("Далее", "Далее: {next_title}", 26.0, "#CBD5E1")];
            *width = Some((fw - 192.0).max(480.0));
            shape.accent = Some(Accent { side: Side::Left, size: 14.0, color: "#E11D48".into() });
            pl.y = 90.0;
            e.name = "Нижняя треть".into();
        }
        (ElementKind::Plate { fields, color, radius, shape, min_width, padding_x, padding_y, .. }, "badge") => {
            let mut f = PlateField::new("Текст", "{channel}", 26.0, "#FFFFFF");
            f.style.bold = true;
            f.style.uppercase = true;
            f.style.letter_spacing = 1.5;
            *fields = vec![f];
            *color = "#E11D48F0".into();
            *radius = 22.0;
            *shape = ShapeStyle::default();
            *min_width = 0.0;
            *padding_x = 20.0;
            *padding_y = 8.0;
            pl.anchor = Anchor::TopLeft;
            pl.x = 60.0;
            pl.y = 50.0;
            e.name = "Бейдж".into();
        }
        (ElementKind::Rect { color, width, height, radius, .. }, "empty") => {
            *color = "#FFFFFF66".into();
            *width = 320.0;
            *height = 180.0;
            *radius = 0.0;
        }
        (ElementKind::Rect { color, width, height, radius, .. }, "bar") => {
            *color = "#0B1220E6".into();
            *width = fw;
            *height = 72.0;
            *radius = 0.0;
            pl.anchor = Anchor::BottomLeft;
            pl.x = 0.0;
            pl.y = 0.0;
            e.name = "Полоса".into();
        }
        (ElementKind::Rect { color, width, height, radius, shape }, "card") => {
            *color = "#101828E6".into();
            *width = 640.0;
            *height = 220.0;
            *radius = 24.0;
            shape.gradient = Some("#1E3A8AE6".into());
            shape.shadow_color = Some("#00000080".into());
            shape.shadow_blur = 16.0;
            shape.shadow_offset = (0.0, 6.0);
            e.name = "Карточка".into();
        }
        (ElementKind::Rect { color, width, height, radius, .. }, "circle") => {
            *color = "#E11D48E6".into();
            *width = 160.0;
            *height = 160.0;
            *radius = 80.0;
            pl.anchor = Anchor::TopRight;
            pl.x = 60.0;
            pl.y = 50.0;
            e.name = "Круг".into();
        }
        (ElementKind::Image { path }, "empty") => {
            path.clear();
            e.name = "Изображение".into();
        }
        (ElementKind::Clock { format, .. }, "seconds") => {
            *format = "%H:%M:%S".into();
            e.name = "Часы с секундами".into();
        }
        (ElementKind::Clock { format, .. }, "date") => {
            *format = "%d.%m.%Y  %H:%M".into();
            e.name = "Дата и время".into();
        }
        (ElementKind::Progress { width, height, radius, gradient, .. }, "thin") => {
            *width = fw;
            *height = 6.0;
            *radius = 0.0;
            *gradient = None;
            pl.x = 0.0;
            pl.y = 0.0;
        }
        (ElementKind::Ticker { text, style, .. }, "empty") => {
            *text = "Текст бегущей строки".into();
            style.background = None;
        }
        (ElementKind::Ticker { style, width, .. }, "band") => {
            style.size = 34.0;
            style.background = Some("#0B1220E6".into());
            style.padding = 12.0;
            *width = Some(fw);
            pl.x = 0.0;
            pl.y = 0.0;
        }
        _ => {}
    }
}

/// Remember a just added template at the top of the recent list.
pub fn remember(c: &mut Ctx, id: &str) {
    if find(id).is_none() {
        return;
    }
    push_recent(&mut c.prefs.recent_graphics, id);
    c.prefs.save();
}

fn push_recent(list: &mut Vec<String>, id: &str) {
    list.retain(|x| x != id);
    list.insert(0, id.to_string());
    list.truncate(RECENT_MAX);
}

/// Category ids shown in the dialog: "recent" first when there are any.
fn categories(recent: &[String]) -> Vec<(&'static str, &'static str, &'static str)> {
    let mut v = Vec::new();
    if recent.iter().any(|id| find(id).is_some()) {
        v.push(RECENT);
    }
    v.extend_from_slice(CATEGORIES);
    v
}

/// Fill the categories and the templates of the chosen one.
pub fn show(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    fill(&ui.global::<Gfx>(), &c.prefs.recent_graphics);
}

/// Fill the dialog for the recent list `recent` (also the UI snapshots).
pub fn fill(g: &Gfx, recent: &[String]) {
    let cats = categories(recent);
    let i = (g.get_add_category().max(0) as usize).min(cats.len() - 1);
    g.set_add_category(i as i32);
    g.set_add_categories(vec_model(
        cats.iter().map(|(id, title, icon)| GfxCategory { id: s(*id), title: s(*title), icon: s(*icon) }).collect(),
    ));
    let list: Vec<&Preset> = if cats[i].0 == RECENT.0 {
        recent.iter().filter_map(|id| find(id)).collect()
    } else {
        PRESETS.iter().filter(|p| p.category == cats[i].0).collect()
    };
    g.set_add_presets(vec_model(
        list.iter()
            .map(|p| GfxPreset { id: s(p.id), title: s(p.title), icon: s(p.icon), badge: SharedString::from(p.badge) })
            .collect(),
    ));
}

/// Open the dialog on its first category (the recent ones when there are).
pub fn open(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    ui.global::<Gfx>().set_add_category(0);
    show(c);
    ui.global::<Gfx>().set_add_open(true);
}

pub fn pick_category(c: &mut Ctx, i: i32) {
    let Some(ui) = c.window() else { return };
    ui.global::<Gfx>().set_add_category(i);
    show(c);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_categorised() {
        for (i, p) in PRESETS.iter().enumerate() {
            assert!(PRESETS[i + 1..].iter().all(|q| q.id != p.id), "{} twice", p.id);
            assert!(CATEGORIES.iter().any(|c| c.0 == p.category), "{} has no category", p.id);
            assert!(split(p.id).1.is_some(), "{} has no variant", p.id);
        }
        for c in CATEGORIES {
            assert!(PRESETS.iter().any(|p| p.category == c.0), "{} is empty", c.0);
        }
    }

    #[test]
    fn recent_keeps_order_without_duplicates() {
        let mut v = Vec::new();
        for id in ["a", "b", "c", "a"] {
            push_recent(&mut v, id);
        }
        assert_eq!(v, ["a", "c", "b"]);
        for i in 0..20 {
            push_recent(&mut v, &i.to_string());
        }
        assert_eq!(v.len(), RECENT_MAX);
        assert_eq!(v[0], "19");
    }
}
