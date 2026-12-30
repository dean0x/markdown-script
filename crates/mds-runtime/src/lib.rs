//! MDS (Markdown Script) compiler — safe file writes and private state for the command
//! line.
//!
//! This crate is the file writer of the `mds` program, and the private state that the
//! program keeps for a folder, with the values of a live folder, the address that gives its
//! pages to other programs of this computer, the client of that address and the call
//! [`read()`] on top of it. It has no public API: each module is hidden, and it can change in
//! any release. It writes to no standard stream.

#[doc(hidden)]
pub mod address;
#[doc(hidden)]
pub mod answers;
#[doc(hidden)]
pub mod autostart;
#[doc(hidden)]
pub mod base;
#[doc(hidden)]
pub mod burst;
#[doc(hidden)]
pub mod changes;
#[doc(hidden)]
pub mod client;
#[doc(hidden)]
pub mod engine;
#[doc(hidden)]
pub mod exclude;
#[doc(hidden)]
pub mod folder;
mod jobs;
mod notes;
#[doc(hidden)]
pub mod notice;
#[doc(hidden)]
pub mod origin_queue;
#[doc(hidden)]
pub mod page;
#[doc(hidden)]
pub mod policy;
#[doc(hidden)]
pub mod publish;
#[doc(hidden)]
pub mod publisher;
#[doc(hidden)]
pub mod read;
pub use engine::{read, Engine};
pub use read::{Freshness, ReadError, Reading};
#[doc(hidden)]
pub mod refresh;
#[doc(hidden)]
pub mod repo;
#[doc(hidden)]
pub mod snapshot;
#[doc(hidden)]
pub mod state;
#[doc(hidden)]
pub mod store;
#[doc(hidden)]
pub mod text;
#[doc(hidden)]
pub mod trust;
mod wire;
#[doc(hidden)]
pub mod write;
