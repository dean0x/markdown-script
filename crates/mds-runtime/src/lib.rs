//! MDS (Markdown Script) compiler — live pages, and the safe file writes of the command
//! line.
//!
//! A Rust program reads a live page with [`read()`], and reads and waits many times with an
//! [`Engine`]. Both give a [`Reading`] or a [`ReadError`]. These items are the public API.
//!
//! The crate also is the file writer of the `mds` program, and the private state that the
//! program keeps for a folder. Each module is hidden, and it can change in any release. The
//! crate writes to no standard stream.

// The error of a read carries what its reader needs, such as the questions of a page. A
// read does file and network work, so the size of its error costs nothing that counts.
#![allow(clippy::result_large_err)]

#[doc(hidden)]
pub mod address;
#[doc(hidden)]
pub mod answers;
#[doc(hidden)]
pub mod autostart;
#[doc(hidden)]
pub mod base;
#[doc(hidden)]
pub mod binding;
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
#[doc(hidden)]
pub mod history;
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
mod question;
#[doc(hidden)]
pub mod read;
pub use engine::{read, Engine};
pub use question::{Question, QuestionKind, Use};
pub use read::{Freshness, ReadError, Reading};
#[doc(hidden)]
pub mod refresh;
#[doc(hidden)]
pub mod repo;
#[doc(hidden)]
pub mod secrets;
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
