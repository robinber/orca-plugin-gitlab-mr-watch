//! Watches GitLab merge requests and hands new activity to an Orca bot: the user's own, those
//! they review, those of the projects they follow and those they pin, archived projects left
//! out unless asked.
//!
//! The crate backs one binary. GitLab is only ever read, through `glab api --method GET`;
//! Orca is reached through its own CLI. [`run`] is the whole public surface.

mod archiving;
mod cli;
mod domain;
mod gitlab;
mod merges;
mod message;
mod orca;
mod process;
mod report;
mod scan;
mod scope;
mod store;
mod timestamp;
mod tools;
mod watch;

pub use cli::run;
