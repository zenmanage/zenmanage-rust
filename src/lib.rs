//! Zenmanage Rust SDK.
//!
//! This crate provides async feature-flag evaluation with local rule caching,
//! deterministic percentage rollouts, and optional web framework integrations.

pub mod api_client;
pub mod cache;
pub mod config;
pub mod context;
pub mod defaults;
pub mod errors;
pub mod flag;
pub mod flag_manager;
pub mod rollout;
pub mod rule_engine;
pub mod types;
pub mod zenmanage;

#[cfg(any(feature = "actix", feature = "axum", feature = "rocket"))]
pub mod integrations;

pub use config::{CacheBackendType, Config, ConfigBuilder};
pub use context::{Attribute, Context, ContextValue};
pub use defaults::DefaultsCollection;
pub use errors::{Result, ZenmanageError};
pub use flag::{Flag, FlagValue};
pub use flag_manager::FlagManager;
pub use zenmanage::Zenmanage;
