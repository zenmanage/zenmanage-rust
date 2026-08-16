# Zenmanage Rust SDK

[![crates.io](https://img.shields.io/crates/v/zenmanage.svg)](https://crates.io/crates/zenmanage)
[![docs.rs](https://docs.rs/zenmanage/badge.svg)](https://docs.rs/zenmanage)

Add feature flags to Rust services with async/await, deterministic percentage rollouts, and framework integrations.

## Requirements

- Rust 1.85+
- Server environment token (`srv_...`)

## Installation

```bash
cargo add zenmanage
```

Optional integrations:

```bash
cargo add zenmanage --features axum
cargo add zenmanage --features actix
cargo add zenmanage --features rocket
```

## Get Started

```rust
use zenmanage::{ConfigBuilder, Zenmanage};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sdk = Zenmanage::new(
        ConfigBuilder::create()
            .with_environment_token("srv_your_server_key_here")
            .build()?
    )?;

    let flag = sdk.flags().single("new-dashboard", Some(false)).await?;
    if flag.is_enabled() {
        println!("New dashboard enabled");
    }

    Ok(())
}
```

## Feature Highlights

- Async-first API with `tokio`
- Deterministic CRC32B percentage bucketing
- Rule evaluation for context, segment, and attribute operators
- Cache backends: memory, filesystem, null, or custom
- Optional integrations for Axum, Actix Web, Rocket

## Configuration

Use `ConfigBuilder`:

- `with_environment_token(...)`
- `with_cache_ttl(...)`
- `with_cache_backend(...)`
- `with_cache_directory(...)`
- `with_usage_reporting(...)`
- `with_api_endpoint(...)`
- `with_cache(...)` for custom cache backends

Environment variables are also supported with `ConfigBuilder::from_environment()`:

- `ZENMANAGE_ENVIRONMENT_TOKEN`
- `ZENMANAGE_CACHE_TTL`
- `ZENMANAGE_CACHE_BACKEND`
- `ZENMANAGE_CACHE_DIR`
- `ZENMANAGE_ENABLE_USAGE_REPORTING`
- `ZENMANAGE_API_ENDPOINT`

## Examples

The crate ships examples matching other Zenmanage SDKs:

- `simple_flags`
- `context_based_flags`
- `defaults`
- `caching`
- `ab_testing`
- `percentage_rollouts`

Framework examples:

- `axum_integration` (`--features axum`)
- `actix_integration` (`--features actix`)
- `rocket_integration` (`--features rocket`)

Run examples:

```bash
export ZENMANAGE_ENVIRONMENT_TOKEN="srv_your_server_key_here"
cargo run --example simple_flags
cargo run --example percentage_rollouts
cargo run --example axum_integration --features axum
```

## crates.io Readiness Checklist

- Public package metadata in `Cargo.toml`
- API docs on public items
- Unit tests across core modules
- Integration examples included

## License

MIT
