//! oneCursor engine: pure, deterministic input-routing logic.
//!
//! No OS calls and no clocks — the caller injects `now_ms`. That keeps every
//! behaviour unit-testable and replayable from recorded traces.

mod engine;
pub mod gesture;
mod geometry;
mod scheduler;

pub use engine::{Command, Config, EnterReason, Engine, ExitReason, Input, Target, TargetId, TargetMode, Verdict};
pub use geometry::{Point, Rect, Side};
pub use scheduler::Scheduler;
