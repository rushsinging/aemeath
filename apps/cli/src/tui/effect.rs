#![allow(clippy::module_inception)]

pub mod completion;
mod constants;
pub mod effect;
pub mod executor;
mod open_dispatch;
pub(crate) mod open_target;
pub mod session;
pub mod spawn_guard;
pub mod terminal_notification;
