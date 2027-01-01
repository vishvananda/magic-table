# Repository Instructions

## Boundary Exhaustiveness

Protocol serialization, admission, validation, redaction, and engine-adapter
mappings over protocol or engine enums must name every handled or rejected
variant. Do not use `_ =>` or a catch-all binding; enforce this across owned
crates with workspace `wildcard_enum_match_arm = "deny"` and in boundary
modules with `#![forbid(clippy::wildcard_enum_match_arm)]`. Keep unknown wire
enum rejection strict while keeping wire structs forward-compatible (never
add `#[serde(deny_unknown_fields)]` to protocol structs).

## Licensing Hygiene

`magic-table` is strictly clean-room **Apache-2.0**. Do not add AGPL or
copyleft dependencies (such as `manabrew-protocol`) anywhere in the workspace.

## Lint & Quality Gates

Before committing any Rust change:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`

All `#[allow(...)]` attributes require an explicit `reason = "..."`
(`clippy::allow_attributes_without_reason = "deny"`), `unsafe_code` is denied,
and `clippy.toml` caps functions at 7 arguments.

## Reading Instructions

Read these before changing protocol schemas, transports, or performance paths:

- [Performance & Systems Specification](design/spec.md)
- [Cross-Engine Protocol & Adapter Design](design/protocol.md)
