//! Graphics of a scene on air: the scene keeps its own elements and rules
//! (stored in the scene, edited apart from the channel graphics); while the
//! scene is on air they are merged with the channel's graphics.

use super::{ElementKind, GraphicsConfig};

/// Prefix of a scene's element and rule ids in the merged configuration
/// (`<scene>/<id>`), so they never clash with the channel's own.
pub fn scene_prefix(scene: &str) -> String {
    format!("{scene}/")
}

/// [`scene_prefix`] for a standalone video.
pub fn video_prefix(video: &str) -> String {
    format!("video:{video}/")
}

impl GraphicsConfig {
    /// The configuration to draw while scene `scene_id` is on air: the
    /// channel graphics (`channel`: their rules too, otherwise only rules
    /// limited to this scene by its media id) plus the scene's own.
    pub fn with_scene(&self, scene_id: &str, own: &GraphicsConfig, channel: bool) -> GraphicsConfig {
        let mut out = self.clone();
        if !channel {
            out.rules.retain(|r| r.conditions.media.iter().any(|m| m == scene_id));
        }
        out.add_own(&scene_prefix(scene_id), own);
        out
    }

    /// The configuration to draw in video `id`: the channel graphics
    /// (`channel`; without the rules switched off there) plus the video's own.
    pub fn with_video(&self, id: &str, own: &GraphicsConfig, channel: bool, hidden_rules: &[String]) -> GraphicsConfig {
        let mut out = self.clone();
        out.rules.retain(|r| channel && !hidden_rules.contains(&r.id));
        out.add_own(&video_prefix(id), own);
        out
    }

    /// Lay `own` over this configuration, its ids starting with `p`.
    fn add_own(&mut self, p: &str, own: &GraphicsConfig) {
        let out = self;
        if own.elements.is_empty() {
            return;
        }
        for e in &own.elements {
            let mut e = e.clone();
            e.id = format!("{p}{}", e.id);
            if let ElementKind::Group { children } = &mut e.kind {
                for c in children.iter_mut() {
                    *c = format!("{p}{c}");
                }
            }
            out.elements.push(e);
        }
        for r in &own.rules {
            let mut r = r.clone();
            r.id = format!("{p}{}", r.id);
            r.element = format!("{p}{}", r.element);
            out.rules.push(r);
        }
        for l in &own.layers {
            if !out.layers.iter().any(|x| x.id == l.id) {
                out.layers.push(l.clone());
            }
        }
        // its defaults win
        out.vars.extend(own.vars.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}
