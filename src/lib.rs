//! The parts of one-unit that need no git, no cargo and no files: for a caller that has a change's files as text,
//! such as a server that reads them through an API.
//!
//! - [`reach`]: which crates of a workspace a change reaches, from `Cargo.lock` and where each package by path is.
//! - [`deps`]: which packages a change to `Cargo.lock` or the root `Cargo.toml` is about.

pub mod deps;
pub mod reach;
