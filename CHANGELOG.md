# Changelog

All notable changes to `larust-migrate` are documented in this file.

## [0.3.0] - 2026-12-08

### Added
- **Deterministic `store` / `update` CRUD & Query Modifiers (`ir` + `php-analyzer` + `codegen-laravel-rust`):**
  - Detects standalone `FormRequest` parameters and `Model::create($validated)` / `$model->update($validated)` JSON handlers, emitting `Model::create()` and `item.update()` builders wired with `Valid<T>` field assignments and missing-column diagnostics.
  - Parses fluent Eloquent chains (`with`, `where`, `whereNull`, `whereNotNull`, `orderBy`, `orderByDesc`, `latest`, `oldest`, `limit`/`take`, `paginate`/`simplePaginate`) and emits typed `.filter(...)`, `.order_by(...)`, `.with(...)`, `.limit(...)`, and `Json<Paginator<Model>>` handlers.
- **Middleware & Auth Guard Translation (`php-analyzer` + `codegen-laravel-rust`):**
  - Scans `app/Http/Middleware/**/*.php`, `bootstrap/app.php` aliases/groups/global registrations, and `app/Http/Kernel.php` arrays into `MiddlewareDef` IR nodes.
  - Emits `#[middleware]` stubs under `src/http/middleware/`, wires `.with_middleware(...)` in `src/app.rs`, and attaches `Authenticate`, `RedirectIfAuthenticated`, `RequireVerifiedEmail`, `ValidateSignature`, `Throttle::per_minute` / `Throttle::per`, and custom alias middleware onto generated routes.
  - Derives `Authenticatable` (and `MustVerifyEmail` when `email_verified_at` is present) on eligible `User` models using `PasswordHash`, `RememberToken`, `#[serde(skip)]`, and `.with_auth(...)` in `src/app.rs`.
- **Policy Extraction & Scaffolding (`php-analyzer` + `codegen-laravel-rust`):**
  - Scans `app/Policies/**/*.php` for policy abilities (`before`, model-scoped, and user-only methods) and emits `#[policy]` modules under `src/policies/`.
- **CLI & Reporting (`cli` + `codegen-laravel-rust`):** Reports discovered Middleware and Policies counts in `larust-migrate analyze` and `MIGRATION_REPORT.md`.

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
