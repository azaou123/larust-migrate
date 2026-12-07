# Contributing to `larust-migrate`

Thank you for helping build the open-source migration bridge from **Laravel (PHP)** to **Laravel Rust**!

## Local Development Setup

Requires Rust (`rustc` / `cargo` >= 1.100, edition 2024).

```bash
# Run all unit and integration tests
cargo test --workspace

# Run clippy with warnings treated as errors
cargo clippy --workspace --all-targets -- -D warnings

# Format code
cargo fmt --all
```

Try the CLI locally against the included Laravel 11 fixture:

```bash
cargo run -p larust-migrate -- analyze fixtures/mini-blog
cargo run -p larust-migrate -- migrate fixtures/mini-blog --out /tmp/mini-blog-rs --force
cargo check --manifest-path /tmp/mini-blog-rs/Cargo.toml
```

## Easy First Contributions: Composer Package Registry

You don't need deep Rust compiler experience to add high-value ecosystem knowledge! Edit [`registry/packages.toml`](registry/packages.toml) to add mappings from PHP Composer packages to Laravel Rust features or community crates:

```toml
[[packages]]
composer = "vendor/package-name"
status = "crate" # builtin | crate | guided | manual
target = "rust-crate-or-module"
feature = "optional-laravel-rust-feature"
notes = "Short migration guidance for developers."
```

Run `cargo test -p larust-migrate-package-registry` to validate your TOML syntax.

## Adding Analyzer or Codegen Support

1. Keep `crates/ir` backwards-compatible where possible (`#[serde(default)]` for new optional fields).
2. Add realistic PHP inputs under `fixtures/` or inline test cases in `crates/php-analyzer`.
3. Verify any generated Laravel Rust code compiles cleanly against `laravel-rust` using `cargo check`.

## License

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project shall be dual-licensed under **MIT OR Apache-2.0**, without any additional terms or conditions.
