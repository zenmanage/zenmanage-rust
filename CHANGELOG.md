# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Renamed request headers to use a consistent `X-ZEN-` prefix: `X-API-Key` → `X-ZEN-API-KEY`, `X-ZENMANAGE-CONTEXT` → `X-ZEN-CONTEXT`, and `X-Default-Value` → `X-ZEN-DEFAULT-VALUE`.

### Fixed

- A rules payload containing a flag of an unrecognized `type` (e.g. a future `json` flag) no longer fails to parse. The unrecognized flag is skipped with a one-time log, evaluation falls back to the caller-provided default for it, and every other flag in the payload still evaluates normally.

## 0.1.0 - 2026-05-08

- Initial Rust SDK release
- Async `Zenmanage` client with rule fetch, cache, and evaluation
- Deterministic CRC32B percentage rollouts
- Cache backends: memory, filesystem, null
- Optional integrations: Actix, Axum, Rocket
- Example set aligned with PHP/JavaScript SDKs
- Unit tests for core modules
