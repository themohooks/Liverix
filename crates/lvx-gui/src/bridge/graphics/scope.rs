//! What the editor edits: the channel graphics (the whole broadcast), the
//! own graphics of one scene or of one video. They are kept apart — saving
//! one never writes another — so a scene made from a template cannot reset
//! the channel graphics, and the channel graphics never leak into a scene
//! or a video.

use slint::ComponentHandle;

use lvx_core::graphics::GraphicsConfig;
use lvx_core::media::MediaItem;
use lvx_core::video::VideoProject;

use super::{Ctx, vec_model, with};
use crate::shell::Gfx;

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Scope {
    /// The whole broadcast.
    #[default]
    Channel,
    /// A scene of the library.
    Scene(String),
    /// A video of the channel.
    Video(String),
}

pub fn connect(g: &Gfx) {
    g.on_scope_changed(|i| with(move |c| pick(c, i)));
}

/// Everything to pick in the select: scenes, then videos, each by title.
fn options(c: &Ctx) -> Vec<(Scope, String)> {
    let named = |id: &str, title: &str| if title.is_empty() { id.to_string() } else { title.to_string() };
    let mut scenes: Vec<(Scope, String)> =
        c.model.library.iter().filter(|m| m.is_scene()).map(|m| (Scope::Scene(m.id.clone()), named(&m.id, &m.title))).collect();
    let mut videos: Vec<(Scope, String)> =
        c.model.videos.iter().map(|v| (Scope::Video(v.id.clone()), named(&v.id, &v.name))).collect();
    scenes.sort_by_key(|(_, t)| t.to_lowercase());
    videos.sort_by_key(|(_, t)| t.to_lowercase());
    std::iter::once((Scope::Channel, "Весь эфир".to_string()))
        .chain(scenes.into_iter().map(|(s, t)| (s, format!("Сцена: {t}"))))
        .chain(videos.into_iter().map(|(s, t)| (s, format!("Ролик: {t}"))))
        .collect()
}

/// The scene being edited.
pub fn scene(c: &Ctx) -> Option<&MediaItem> {
    let Scope::Scene(id) = &c.gfx.scope else { return None };
    c.model.library.iter().find(|m| &m.id == id && m.is_scene())
}

/// The video being edited.
fn video(c: &Ctx) -> Option<&VideoProject> {
    let Scope::Video(id) = &c.gfx.scope else { return None };
    c.model.videos.iter().find(|v| &v.id == id)
}

/// The saved document of the current scope.
pub fn source(c: &Ctx) -> GraphicsConfig {
    match &c.gfx.scope {
        Scope::Channel => c.model.graphics.clone(),
        Scope::Scene(_) => scene(c).and_then(|m| m.scene.as_ref()).map(|s| s.graphics.clone()).unwrap_or_default(),
        Scope::Video(_) => video(c).map(|v| v.graphics.clone()).unwrap_or_default(),
    }
}

/// Fill the scope select.
pub fn show(c: &mut Ctx) {
    // a removed scene or video: back to the channel graphics
    let gone = match &c.gfx.scope {
        Scope::Channel => false,
        Scope::Scene(_) => scene(c).is_none() && c.lib.loaded,
        Scope::Video(_) => video(c).is_none() && c.videos.loaded,
    };
    if gone {
        c.gfx.scope = Scope::Channel;
    }
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Gfx>();
    let list = options(c);
    let i = list.iter().position(|(s, _)| *s == c.gfx.scope).unwrap_or(0);
    g.set_scopes(vec_model(list.into_iter().map(|(_, t)| t.into()).collect()));
    g.set_scope(i as i32);
    g.set_own_scope(i > 0);
    g.set_scope_hint(
        match c.gfx.scope {
            Scope::Channel => "",
            Scope::Scene(_) => "своя графика сцены: в эфире только на ней",
            Scope::Video(_) => "своя графика ролика: в эфир не попадает",
        }
        .into(),
    );
}

/// Switch to `scope`, dropping the draft of the previous one.
pub fn set(c: &mut Ctx, scope: Scope) {
    if c.gfx.scope == scope && c.gfx.draft.is_some() {
        return;
    }
    let fonts = std::mem::take(&mut c.gfx.fonts);
    let templates = std::mem::take(&mut c.gfx.templates);
    let items = c.gfx.items.clone();
    c.gfx = super::GraphicsState { scope, fonts, templates, items, ..Default::default() };
    if c.section() == "graphics" {
        super::opened(c);
    } else {
        show(c);
    }
}

fn pick(c: &mut Ctx, i: i32) {
    let scope = usize::try_from(i).ok().and_then(|i| options(c).into_iter().nth(i)).map(|(s, _)| s).unwrap_or_default();
    if scope == c.gfx.scope {
        return;
    }
    if c.gfx.dirty() {
        c.ask(
            "Сохранить изменения графики?",
            "Изменения графики ещё не сохранены и пропадут при переключении.",
            "Не сохранять",
            move |c| set(c, scope),
        );
        // the select shows the old scope until the answer
        show(c);
        return;
    }
    set(c, scope);
}

/// Open the editor on a scene or a video (from its screen).
pub fn open(c: &mut Ctx, scope: Scope) {
    if c.gfx.dirty() && c.gfx.scope != scope {
        c.ask(
            "Сохранить изменения графики?",
            "В редакторе графики есть несохранённые изменения, они пропадут.",
            "Не сохранять",
            move |c| {
                set(c, scope);
                super::super::shell::navigate(c, "graphics");
            },
        );
        return;
    }
    set(c, scope);
    super::super::shell::navigate(c, "graphics");
}

/// Save `cfg` into the current scope.
pub fn save(c: &mut Ctx, cfg: GraphicsConfig) {
    // the latest copy of the scene or the video: only its graphics change
    match c.gfx.scope {
        Scope::Channel => c.save_doc("/graphics", cfg, "Графика"),
        Scope::Scene(_) => {
            let Some(mut item) = scene(c).cloned() else {
                c.toast("Сцена не найдена в медиатеке", true);
                return;
            };
            if let Some(s) = item.scene.as_mut() {
                s.graphics = cfg;
            }
            let ch = c.model.ch();
            let name = if item.title.is_empty() { item.id.clone() } else { item.title.clone() };
            c.change(move |api| {
                api.put(&format!("/channels/{ch}/media/{}", item.id), &item)?;
                Ok(format!("Графика сцены «{name}» сохранена"))
            });
        }
        Scope::Video(_) => {
            let Some(mut v) = video(c).cloned() else {
                c.toast("Ролик не найден", true);
                return;
            };
            v.graphics = cfg;
            let ch = c.model.ch();
            let name = if v.name.is_empty() { v.id.clone() } else { v.name.clone() };
            c.change(move |api| {
                api.put(&format!("/channels/{ch}/videos/{}", v.id), &v)?;
                Ok(format!("Графика ролика «{name}» сохранена"))
            });
        }
    }
}

/// The library or the videos reloaded: the edited graphics may have changed.
pub fn library_changed(c: &mut Ctx) {
    show(c);
    if c.gfx.scope != Scope::Channel {
        super::reloaded(c);
    }
}
