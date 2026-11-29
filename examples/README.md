# Zenmanage Rust SDK Examples

These examples mirror the sample set from the JavaScript and PHP SDKs. The web framework examples read the user from a `?user=` query parameter.

## Run

```bash
export ZENMANAGE_ENVIRONMENT_TOKEN="srv_your_server_key_here"

cargo run --example simple_flags
cargo run --example context_based_flags
cargo run --example defaults
cargo run --example caching
cargo run --example ab_testing
cargo run --example percentage_rollouts
```

Framework integration examples:

```bash
cargo run --example axum_integration --features axum
cargo run --example actix_integration --features actix
cargo run --example rocket_integration --features rocket
```
