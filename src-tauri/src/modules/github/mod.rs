//! GitHub panel: use the locally logged-in gh CLI to fetch the repositories the current
//! account can reach, CI status, run lists and run details (job/step and logs), and to
//! rerun / cancel a run.
//!
//! Releases and asset downloads come in a later slice.

mod actions;
mod activity;
mod auth;
mod ci;
pub mod commands;
// The version check reads GitHub through this too, when it is logged in: see
// modules/agent_versions.rs.
pub(crate) mod gh;
mod issues;
mod permission;
pub(crate) mod releases;
mod repo_admin;
mod repos;
pub mod types;
