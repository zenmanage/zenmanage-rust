# Contributing

Thanks for your interest in contributing.

## Development Setup

1. Install Rust 1.88 or later with [rustup](https://rustup.rs)
2. Clone the repository
3. Run the tests

```bash
cargo test --all-features
```

4. Run the formatter and linter

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

## Quality Bar

- Keep public APIs documented
- Add tests for all behavior changes
- Preserve backward compatibility unless explicitly changing major versions
- Keep examples and README aligned with actual API behavior

## Pull Requests

- Keep PRs focused and reviewable
- Include rationale in commit messages and PR description
- Update CHANGELOG.md for user-visible changes
