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

## Value Types & Cross-Type Coercion

A flag's `type` is one of `boolean`, `string`, `number`, or `json`. Each type has a matching accessor (`as_bool()`, `as_string()`, `as_number()`, `as_json()`), plus `is_enabled()` for boolean flags specifically. This mirrors the reference behavior shared across the Zenmanage SDK fleet, so the rules below are intentionally exact -- not just "reasonable defaults."

**`as_json()`** returns the decoded value as a `serde_json::Value`. Both JSON objects (`{"a": 1}`) and JSON arrays (`[1, 2, 3]`) are valid decoded shapes.

**Calling the "wrong" accessor for a flag's type never panics or errors.** Each accessor only recognizes its own value wrapper (`{"boolean": ...}`, `{"string": ...}`, `{"number": ...}`, `{"json": ...}`) and falls back to a safe zero value for every other type -- it never attempts a lossy conversion between types:

| Called on →<br>Flag type ↓ | `as_bool()` | `as_string()` | `as_number()` | `as_json()` |
|---|---|---|---|---|
| `boolean` | the bool | `""` | `0` | `Value::Null` |
| `string` | `true` | the string | `0` | `Value::Null` |
| `number` | `true` | `""` | the number | `Value::Null` |
| `json` | `true` | `""` | `0` | the decoded value |

**`as_bool()` returns `true` for every non-boolean type, regardless of the underlying value** (including a `number` flag set to `0`, or a `json` flag whose decoded value is falsy in other languages). Use `is_enabled()`, not `as_bool()`, when you specifically mean "is this boolean flag on" -- `is_enabled()` returns `false` outright for any non-boolean flag instead.

**Default values** passed to `single(key, default)` or `DefaultsCollection` are typed from the Rust value passed in: a `bool` becomes a `boolean`-typed flag, a `String`/`&str` becomes `string`, numeric types become `number`, and a `serde_json::Value` becomes `json` when it's an object or array (or `null`) -- not a stringified fallback. A `serde_json::Value` default that happens to be a scalar (`Value::Bool`, `Value::Number`, `Value::String`) resolves to the matching primitive type instead.

```rust
let theme = sdk
    .flags()
    .single("theme-config", Some(serde_json::json!({"mode": "light", "accent": "#4f46e5"})))
    .await?;

println!("{}", theme.as_json());
```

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
