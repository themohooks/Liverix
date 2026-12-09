//! On-screen graphics configuration and rule evaluation. Rendering lives
//! in `lvx-gfx`.
//!
//! * [`model`] — elements, placement, styles, animation
//! * [`shape`] — shape design (gradient, border, slant, shadow…), plate fields
//! * [`plate_style`] — a plate design saved under a name
//! * [`config`] — layers, display rules, [`GraphicsConfig`]
//! * [`eval`] — visibility evaluation for the current moment
//! * [`template`] — `{placeholder}` text templates
//! * [`program`] — timing of the programme on air (countdown, progress bar)
//! * [`timezone`] — time zone of a clock
//! * [`scene`] — a scene's own graphics merged in while it is on air

mod config;
mod eval;
mod model;
mod plate_style;
mod program;
mod scene;
mod shape;
mod stats;
mod template;
mod timezone;

pub use config::*;
pub use eval::*;
pub use model::*;
pub use plate_style::*;
pub use program::*;
pub use scene::*;
pub use shape::*;
pub use stats::*;
pub use template::*;
pub use timezone::*;

#[cfg(test)]
mod tests;
