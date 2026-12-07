# Changelog

All notable changes to `larust-migrate` are documented in this file.

## [0.2.0] - 2026-12-07

### Added
- **Deterministic CRUD Handler Translation (`codegen-laravel-rust` + `php-analyzer`):** Automatically detects `index`/`show`/`destroy` Eloquent patterns (`Model::all()`, `Model::query()->...->get()`, route-model binding, `$model->delete()`) and emits idiomatic `laravel-rust` async handlers returning `Json<Vec<Model>>`, `Json<Model>`, or `StatusCode::NO_CONTENT`.
- **Inline Validation Extraction:** Extracts `$request->validate([...])` calls inside PHP controller actions into typed `#[laravel::input]` structs wired via `Valid<T>` into generated handlers.
- **Migration `->change()` & Multi-Operation Support:** Separates `up()` vs `down()`, captures multiple `Schema::create`/`Schema::table` operations per migration file, merges altered columns into models, supports `rememberToken()`, `softDeletes()`, `decimal(name, total, places)`, `enum`/`set`, large `i64` defaults, and flags `DB::statement()` calls.
- **Opt-In AI Logic Bridge (`crates/ai-bridge`):** Pluggable `LlmProvider` (`openai`, `anthropic`, `ollama`) with `--with-ai` and an automated `cargo check --message-format=json` self-healing loop that rolls back cleanly if compilation fails.
- **HTTP Parity Verifier & Strangler Fig Proxy (`crates/verifier`):** `larust-migrate verify` probes GET routes across running PHP and Rust servers and diffs HTTP status codes + JSON shapes; `larust-migrate proxy` generates `Caddyfile` or `nginx.conf` cutover manifests.

## [0.1.0] - 2026-12-07

### Added
- Initial 7-crate architecture blueprint, MIT OR Apache-2.0 dual licensing, and `fixtures/mini-blog/` test fixture.
- Semantic IR (`crates/ir`) with `schemars` JSON Schema generation (`larust-migrate schema`).
- Mago-powered PHP 8.x AST analyzer (`crates/php-analyzer`) covering Composer packages, migrations, models, relations, routes (`prefix`/`middleware`/`group`, `resource`/`apiResource`), FormRequests, controllers, `DB::raw`, N+1 lazy-load warnings, and Blade templates.
- Curated Composer-to-Laravel-Rust mapping registry (`crates/package-registry` + `registry/packages.toml`).
- Deterministic Laravel Rust `0.2.0` code generator (`crates/codegen-laravel-rust`).
