# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.2.0] - 2026-12-28

### Fixed

- `all()` no longer returns an error when the rules have never been loaded and can't be, for example because the API is down or the key is wrong. It now returns your `DefaultsCollection` as flags, in key order, or an empty list if you have none. Before, it returned the error, while `single()` already used your default. Nothing changes once rules are loaded or cached: `all()` lists the flags in them, without adding defaults for others. It still returns a `Result`, so your code compiles as it is. (ZEN-2561)

  **Check this before upgrading** if your code handles the error from `all()`, for example to log it, to retry or to stop at startup. That code no longer runs, and an empty list can now mean that the rules couldn't be loaded. Call `refresh_rules()` for this instead: it fetches the rules from the API and still returns the error, with the HTTP status if there is one. After an error, flags use your defaults for up to 30 seconds before the SDK tries again.
- With a `RulesApiClient` of your own, one flag with a rollout percentage above 100 no longer makes `all()` return an error. That flag is left out and a warning is logged with its key. The SDK's own client already holds the percentage to 0 to 100.
- An outage of the API no longer makes every `single()` and `all()` of an app without rules ask it again, up to three times, and wait for it. After a failed first load, evaluations use your defaults and wait 30 seconds before they ask again, or the cache TTL if that is shorter. With a TTL of 0 the wait is 30 seconds, also after a failed reload, which had no wait. (ZEN-1766)
- A failed `refresh_rules()` now starts the same wait. The rules you had stay in use, and the first evaluation after the wait asks the API, even if those rules are still within their TTL. Before, evaluations went on as if there had been no refresh. `refresh_rules()` itself never waits. (ZEN-1766)
- A failed load logs one warning, not one for every evaluation. It says why the load failed, and whether the old rules or your defaults are used. (ZEN-1766)
- Refreshes that wait at the same time share one request, instead of making one each in turn. (ZEN-1766)
- Evaluations that wait for the first load no longer wait until the rules are saved to the cache as well. (ZEN-1766)
- A slow load no longer puts older rules back in the cache after another process has saved newer ones. (ZEN-1766)
- Rules are loaded again on time after the machine has slept. Before, the TTL could stand still during the sleep. (ZEN-1766)
- A cache or logger that panics, or a cache that never answers, no longer breaks an evaluation or stops later loads. The SDK gives each cache call 10 seconds. (ZEN-1766)
- A cache or `RulesApiClient` that evaluates a flag as a part of a load no longer hangs. It gets the old rules or your default, and `refresh_rules()` returns an error there. (ZEN-1766)
- A process that reads the file system cache while another one writes it no longer gets half a file, and a full disk no longer costs the value that was there. This needs a directory in which the SDK may create files. Elsewhere it still writes in place. A new checksum shows a reader a file that mixes two values, and a write that fails puts the old value back. (ZEN-1766)
- The error for a rules request that can't connect or times out names only the host, not the full address. Whoever has the address of a rules file can read it, and this error can end up in your logs or, through `single()`, in front of your users. (ZEN-1766)

### Changed

- When the rules can't be loaded, the error that `single()` returns for a flag without a default says why: `flag not found: my-flag (rules failed to load: ...)`. It is still `ZenmanageError::Evaluation`. (ZEN-1766)
- The warnings for failed loads have new texts. After a failed reload it is `failed to load rules, keeping the old rules`, for rules in memory and for those from the cache. If you match log lines, check them. (ZEN-1766)
- `fetched_at_ms` in the cached rules is now the time the API was asked, not the time the answer arrived. A time more than 30 seconds ahead of the clock counts as old, so the rules are loaded again. The cache key and format are the same, and 2.x releases can read each other's entries. (ZEN-1766)
- The file system cache replaces a file instead of writing over it, and keeps its permissions. It no longer deletes an expired file when it reads it. The next save replaces it. The file has a new `checksum` field, which earlier releases ignore. (ZEN-1766)

## [2.1.0] - 2026-12-27

### Changed

- Updated the `sha2` dependency from 0.10 to 0.11. The SDK uses it only internally, to match hashed identifiers, so there are no API changes and the minimum Rust version is still 1.88.
- Updated the `taiki-e/install-action` action (2.90.19 to 2.91.3) that CI uses, and the CI check on Rust 1.88 now uses `tokio` 1.54.2. With the `actix` feature, `tokio` 1.55 brings in `parking_lot` 0.13, which needs Rust 1.95. If you build with `actix` on an older Rust, run `cargo update tokio --precise 1.54.2`.

## [2.0.0] - 2026-12-20

### Added

- Rules that list identifiers as digests are matched. A rules payload can carry an `identifier_hash` marker, `{"algorithm": "sha256", "salt": "..."}`. With it, the identifier of a context or segment rule is the lowercase hex of the SHA-256 of `salt:identifier`, and the SDK hashes the evaluating context's identifier the same way before it compares. A payload without the marker is read exactly as before. Attribute rules are not affected, and a rollout still buckets on the raw identifier. The identifier is hashed as the app gave it: no trimming and no case folding. A context with no identifier, or an empty one, matches no context or segment rule, as before. If the marker names another algorithm, or has no salt, no context or segment rule matches, `notequal` and `notin` included, and one warning is logged when the rules load. The API sends hashed rules only to SDK versions that match them, so an older version keeps getting raw identifiers. (ZEN-2254)
- `RuleEngine::evaluate_with()` evaluates rules from a payload with a marker, and `IdentifierHash` is the marker.

### Changed

- The rules are cached under a new key, `zenmanage_rules_v2`, together with the marker, so an app that goes back to an older version never reads rules that list digests. The first load after the upgrade fetches the rules once more. A custom cache backend sees the new key.
- `RulesResponse` has a new field, `identifier_hash`. This is breaking for code that builds a `RulesResponse` itself, such as a custom `RulesApiClient`: set it to `None`.

### Fixed

- A flag whose value the SDK can't read is now treated as missing. A `string` flag whose value is `{"duration": "PT5S"}` made `single()` serve an empty string, and `all()` list the flag, instead of your default. Now `single()` serves your default and `all()` leaves the flag out. That also covers a value of another type and a value of the wrong shape under the flag's own type, such as an object under `string`, which used to make the whole flag unreadable. The value is checked after the rollout and the rules have chosen it, so this holds for the flag's own value, for the value of a rule that matches and for the rollout's value. Only a context that is served such a value is affected: it is not served the rule after it or the flag's own value, and every other context is served as before. A flag with an unreadable own value still serves a readable value from a matching rule or rollout. A rule with nothing in its value is skipped, where before it matched and served an empty value, and a value that isn't an object no longer makes the whole flag unreadable. The flag's key is logged at debug level. (ZEN-2729)
- A flag with a base value and an active rollout that has no value of its own is no longer left out of the rules, so everyone got your default. A rollout with no value of its own (a `target` of `[]`, `{}` or `null`, or one with no value) is now ignored, rules and all, and the base value is served, as in the JavaScript, Java and Kotlin SDKs. A rollout whose value the SDK can't read still makes the flag missing for the people it serves.
- A flag with no value of its own and an active rollout is no longer left out of the rules. That is the state of a flag whose only published value is rolling out, with a `target` of `[]`. A context inside the rollout is now served the rollout value, and `all()` lists the flag. A context outside the rollout, or with no identifier, gets your default, and `all()` leaves the flag out. A flag with an empty `target` and no readable rollout is still treated as missing. Rules on the flag's own, missing value are not evaluated. To carry this, `FlagData::target` and `Flag::target()` are now `Option`s, `None` for a flag with no value of its own. (ZEN-2719)

## [1.0.4] - 2026-12-14

### Fixed

- A rollout percentage outside 0 to 100 in the rules is now held to that range: below 0 nobody is in the rollout, above 100 everyone with a context identifier is. Before, a value above 100 made `single()` and `all()` return an error, even with a default, and a value below 0 made the flag unreadable, so the app got its default. A percentage with a fraction is now read with the fraction cut off, where before the flag couldn't be read.

## [1.0.3] - 2026-12-13

### Fixed

- A rules request that answers 429 (rate limited) is now tried up to 3 times, as server errors and failed connections already were. Before, the first 429 gave the app its saved rules or the defaults. Usage reports are not retried on a 429.

## [1.0.2] - 2026-12-11

### Fixed

- An app that restarts while the API is down now uses the rules it last saved, once they are older than the cache TTL. Before, the cache dropped them when the TTL passed, so the app got the defaults. Rules are now kept for 30 days past the TTL. They are still reloaded from the API once the TTL has passed, and the 30 days only matter when that fails.

## [1.0.1] - 2026-12-04

### Fixed

- A `context` rule using `notequal` or `notin` now matches a context when none of the rule's targets is of that context's type. With a rule listing the user `alice`, an organization (even one also identified as `alice`) now matches `notin`, because it isn't one of the listed contexts. Before, no `context` rule matched it. A context without an identifier, and a rule without any targets, still match nothing.

  **Check this before upgrading** if you use negated `context` rules and evaluate more than one context type: some contexts will now match a rule they used to skip, and get its value.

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
