# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Documentation

- The README links to the Rust quickstart on zenmanage.com, and lists the `tokio` features its first example needs.

## [1.0.0] - 2026-11-29

First public release.

### Added

- Async `Zenmanage` client for server keys (`srv_...`), identifying itself to the API as `zenmanage-rust/<version>`.
- `boolean`, `string`, `number` and `json` flags. Typed accessors follow the same coercion rules as the other Zenmanage SDKs: calling the wrong one returns an empty value instead of converting.
- Targeting by context, segment and attributes, with rules tried in position order.
- Percentage rollouts with deterministic CRC32B bucketing.
- Defaults passed to `single()` or collected in a `DefaultsCollection`, used when a flag is missing or the rules can't be loaded.
- Rules are reloaded when the cache TTL passes, and the loaded rules keep being served if a reload fails. `refresh_rules()` reloads on demand.
- Memory, filesystem, no-op and custom cache backends. A failing cache doesn't stop evaluation.
- Background usage reporting, `report_usage()` for manual reports and `flush_usage()` for short-lived programs.
- Retries for failed connections, timeouts and 5xx responses.
- A flag this release can't read, such as one of a newer type, is skipped without affecting the others.
- State helpers for Axum, Actix Web and Rocket behind optional features.
