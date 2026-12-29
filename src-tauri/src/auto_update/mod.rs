//! Updating installed games without being asked. Off unless turned on, in
//! Settings or on a game's page.
//!
//! An automatic update is the same job as pressing "Update", so it changes and
//! removes exactly what that would. What differs is when it may start:
//!
//! - one at a time, only when nothing else is queued or uploading, downloads
//!   aren't paused and no game is running or starting,
//! - inside the time window, when one is set,
//! - never for a pinned version, an unfinished install (except an automatic
//!   update that quitting cut short), or unsettled cloud saves,
//! - never to another platform's build or to an older version,
//! - not again for a version that failed, or that the player paused or removed
//!   from the queue.

pub mod commands;
mod rules;
mod schedule;
mod store;

pub use schedule::{job_finished, job_starting, start, user_stopped};
pub use store::Store;
