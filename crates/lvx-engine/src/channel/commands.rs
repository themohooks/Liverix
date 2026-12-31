//! Commands accepted by a channel actor.

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use lvx_core::graphics::Manual;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Start broadcasting (encoder + playout).
    Start,
    /// Stop broadcasting gracefully (state is saved).
    Stop,
    /// Skip the current item.
    Skip,
    /// Play the current item again from the beginning.
    Restart,
    /// Start the whole schedule over: the first block of today's grid airs
    /// now, playlists from their first entry. Ends manual mode and
    /// maintenance, empties the operator queue; starts broadcasting when the
    /// channel is stopped.
    RestartSchedule,
    /// Restart the encoder, resuming the current item at its current position.
    RestartEncoder,
    /// Jump inside the current item: to `to_ms` from its start, or by
    /// `by_ms` (negative: back) from the current position.
    Seek {
        #[serde(default)]
        to_ms: Option<i64>,
        #[serde(default)]
        by_ms: Option<i64>,
    },
    /// Pause (true) or resume (false) the schedule.
    Manual { enabled: bool },
    /// Interrupt the current item and go to the standby slate (fallback
    /// media or the generated slate) with the schedule paused; `Manual
    /// {enabled: false}` returns to the schedule.
    Standby,
    /// Emergency break for maintenance: interrupt the current item and show
    /// `media` (a scene, slate or clip; none = the standby slate) over and
    /// over, the schedule and the queue held, until `Resume`.
    Maintenance {
        #[serde(default)]
        media: Option<String>,
    },
    /// End maintenance (or standby / manual mode) and go back on air:
    /// with `media` (a scene or programme) first, then the schedule from now.
    /// Starts broadcasting when the channel is stopped.
    Resume {
        #[serde(default)]
        media: Option<String>,
    },
    /// Interrupt and play a media item now.
    PlayNow { media: String },
    /// Start a planned (or queued) rundown item now, ahead of its time.
    PlayItem { uid: String },
    /// Take an upcoming rundown (or queued) item off the air.
    SkipItem { uid: String },
    /// Queue a media item to play after the current one.
    Queue { media: String },
    /// Clear the manual queue.
    ClearQueue,
    /// Unscheduled ad break; `now` interrupts the current item.
    AdBreak {
        ad_break: String,
        #[serde(default)]
        now: bool,
    },
    /// Show / hide a graphic element (overrides rules).
    Graphic { element: String, action: Manual },
    /// Remove a manual graphic override (rules decide again).
    GraphicAuto { element: String },
    /// Set (or remove with `None`) a template variable such as `ticker`.
    SetVar { key: String, value: Option<String> },
    /// Operator-selected schedule (`None` = by activation time).
    SwitchSchedule { schedule: Option<String> },
    /// Configuration / data changed: reload and replan.
    Reload,
    /// Run a macro of `automation.json` (Air › Кнопки, hotkey, the API).
    RunMacro { id: String },
    /// Run a chain of actions (a scenario test, a cue preview).
    RunActions { actions: Vec<lvx_core::automation::Action>, source: String },
    /// Stop broadcasting and end the actor (channel deleted or renamed).
    /// Not accepted from API clients.
    Shutdown,
}

pub type Reply = Result<String, String>;

pub struct Request {
    pub cmd: Command,
    pub reply: Option<oneshot::Sender<Reply>>,
}
