//! A channel on this computer and its copy on a server: copying it there,
//! carrying later changes both ways, handing the broadcast over and back.
//!
//! * [`plan`] — what differs and which way it goes
//! * [`run`] — the requests to both sides
//! * [`handover`] — moving the air from one side to the other
//!
//! The application asks both sides and carries the differences; the servers
//! never talk to each other (see `lvx_engine::mirror`).

pub mod handover;
pub mod plan;
pub mod run;

#[cfg(test)]
mod tests;

pub use plan::{Choice, Side};
pub use run::{Link, Report};
