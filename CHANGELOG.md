# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## 0.3.0 - 2026-11-21

### Changed

- **Breaking:** upgraded `reqwest` from 0.12 to 0.13. `Error::Network` wraps a `reqwest::Error`, so code that names or matches that type must use `reqwest` 0.13 as well. The TLS backend is now selected with reqwest's `rustls` feature (it was `rustls-tls` in 0.12); nothing changes for users of this crate.
- Pinned GitHub Actions to commit SHAs and enabled Dependabot updates for them. No SDK behavior changes.

### Fixed

- `FlagManager::single()` no longer returns an error when the environment is unreachable or invalid. Previously, a failed rules load propagated straight to the caller instead of falling through to the effective default (inline argument or `DefaultsCollection` entry), unlike the reference PHP SDK and the dotnet/flutter SDKs. Explicit `refresh_rules()` calls still surface their own failure. (ZEN-1748)

## 0.2.0 - 2026-09-25

### Added

- Support for the `json` flag type: `Flag::as_json()` / `FlagValue::as_json()` return the decoded `serde_json::Value` for a `json`-typed flag (both JSON objects and JSON arrays), falling back to `serde_json::Value::Null` for any other flag type instead of attempting a lossy conversion.
- Object/array-shaped `serde_json::Value` defaults passed to `single()` or `DefaultsCollection` now synthesize a `json`-typed flag instead of being coerced to a string.
- Baseline unit test coverage for the flag/value layer (`src/flag.rs`, `src/flag_manager.rs`, `src/api_client.rs`), covering the existing boolean/string/number accessors and cross-type coercion behavior alongside the new `json` coverage.

### Changed

- Renamed request headers to use a consistent `X-ZEN-` prefix: `X-API-Key` → `X-ZEN-API-KEY`, `X-ZENMANAGE-CONTEXT` → `X-ZEN-CONTEXT`, and `X-Default-Value` → `X-ZEN-DEFAULT-VALUE`.

### Fixed

- A rules payload containing a flag of an unrecognized `type` (e.g. a future type this SDK release predates) no longer fails to parse. The unrecognized flag is skipped with a one-time log, evaluation falls back to the caller-provided default for it, and every other flag in the payload still evaluates normally.

## 0.1.0 - 2026-05-08

- Initial Rust SDK release
- Async `Zenmanage` client with rule fetch, cache, and evaluation
- Deterministic CRC32B percentage rollouts
- Cache backends: memory, filesystem, null
- Optional integrations: Actix, Axum, Rocket
- Example set aligned with PHP/JavaScript SDKs
- Unit tests for core modules
