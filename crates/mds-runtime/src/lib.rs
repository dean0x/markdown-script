//! MDS (Markdown Script) compiler — safe file writes for the command line.
//!
//! This crate is the file writer of the `mds` program. It has no public API: each module
//! is hidden, and it can change in any release. It writes to no standard stream.

#[doc(hidden)]
pub mod text;
#[doc(hidden)]
pub mod write;
