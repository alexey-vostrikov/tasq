//! tasq — локальный трекер задач для ИИ-агентов.
//!
//! Библиотека содержит всю логику; `main.rs` — тонкая обёртка над CLI,
//! чтобы модули были доступны интеграционным тестам.

#![forbid(unsafe_code)]

pub mod activity;
pub mod archive;
pub mod audit;
pub mod bench;
pub mod budget;
pub mod burnup;
pub mod comment;
pub mod connect;
pub mod db;
pub mod docs;
pub mod edge;
pub mod error;
pub mod git;
pub mod history;
pub mod lease;
pub mod lint;
pub mod mcp;
pub mod meta;
pub mod metrics;
pub mod node;
pub mod overview;
pub mod project;
pub mod refs;
pub mod resource;
pub mod risk;
pub mod runtime;
pub mod session;
pub mod status;
pub mod surface;
pub mod template;
pub mod transfer;
pub mod tree;
pub mod tui;
pub mod wake;
pub mod watch;

pub use error::{Error, Result};

/// Версия бинаря (из `Cargo.toml`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
