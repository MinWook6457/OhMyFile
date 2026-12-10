//! OhMyFile core: file-name index, full-text content index and the engine that ties them together.
//! The Tauri shell (`main.rs`) is a thin layer over [`engine::Engine`].

pub mod logger;
pub mod util;
pub mod config;
pub mod query;
pub mod fileindex;
pub mod files;
pub mod tokenizer;
pub mod extract;
pub mod hwp;
pub mod content;
pub mod engine;
pub mod fonts;
