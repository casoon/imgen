//! imgen: a build system for AI image resources.
//!
//! The stable surface is [`api`] (plan, apply, jobs) and [`backend`] (the trait to plug in an
//! image backend). The library parses no command line: the `imgen` binary, the optional local
//! HTTP API (`http-api`) and the MCP server (`mcp`) are front ends on top of it. Everything else
//! is internal and may change.

// Without the command line, the printing half of the project commands has no caller.
#![cfg_attr(not(feature = "cli"), allow(dead_code))]

pub mod api;
pub mod backend;

mod build;
mod estimate;
mod fsguard;
mod license;
mod local;
mod models;
mod output;
mod project;
mod route;
mod security;

#[cfg(feature = "cli")]
mod batch;
#[cfg(feature = "cli")]
mod cli;
#[cfg(feature = "cli")]
mod convert;
#[cfg(feature = "cli")]
mod crop;
#[cfg(feature = "cli")]
mod layers;
#[cfg(feature = "cli")]
mod video;

/// The command line (`feature = "cli"`); only the `imgen` binary uses it.
#[cfg(feature = "cli")]
#[doc(hidden)]
pub mod app;

#[cfg(feature = "http-api")]
pub mod http;
#[cfg(feature = "mcp")]
pub mod mcp;
