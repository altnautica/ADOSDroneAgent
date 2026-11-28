//! Child-process primitives shared by the agent daemons. Every process the
//! agent starts is built here (`scripts/check-raw-spawn.sh` enforces it).
//!
//! - [`cmd`]: [`Cmd`], a short-lived command run with a timeout as its own
//!   process group, async or blocking, with optional stdin bytes and working
//!   directory; or handed the terminal in the foreground.
//! - [`group`]: a long-lived child spawned as its own process-group leader,
//!   terminated or killed as a whole group, with a `Drop` backstop.
//! - [`lines`]: a line reader that bounds each line and splits on `\n` or `\r`.
//! - [`logcap`]: empty a child's log file once it outgrows a cap.
//! - [`run`]: the outcome of a [`Cmd`] run and the async shorthands.

pub mod cmd;
pub mod group;
pub mod lines;
pub mod logcap;
pub mod run;

pub use cmd::Cmd;
pub use group::{GroupChild, Spec, StderrMode, StdoutMode};
pub use run::{Outcome, RunOutcome};
