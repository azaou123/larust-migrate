# `larust-migrate`

> **Status:** `v0.3.0` — All 7 workspace crates implemented (`cli`, `ir`, `package-registry`, `php-analyzer`, `codegen-laravel-rust`, `ai-bridge`, `verifier`)  
> **Target Ecosystem:** Laravel (PHP 8.x–12.x) → **Laravel Rust** (`laravel-rust` 0.2.0, Tokio + Axum)

An open-source, **deterministic-first + AI-assisted** migration toolkit that helps teams analyze, scaffold, translate, and verify migrations from PHP **Laravel** applications to idiomatic **Laravel Rust**.

## Quickstart

```bash
# 1. Analyze an existing Laravel PHP repository (read-only readiness report + IR)
cargo run -p larust-migrate -- analyze fixtures/mini-blog --emit-ir migration-ir.json

# 2. Export the Semantic IR JSON Schema
cargo run -p larust-migrate -- schema

# 3. Deterministically generate a compiling Laravel Rust 0.2.0 project (data + HTTP)
cargo run -p larust-migrate -- migrate fixtures/mini-blog --out /tmp/mini-blog-rs --force
cargo check --manifest-path /tmp/mini-blog-rs/Cargo.toml

# 4. (Optional) Translate remaining TODO handler bodies with a cargo-check verified AI loop
OPENAI_API_KEY=... cargo run -p larust-migrate -- migrate fixtures/mini-blog \
  --out /tmp/mini-blog-rs --force --with-ai --ai-provider openai --max-fix-attempts 3

# 5. Verify HTTP contract parity between live PHP and Rust servers
cargo run -p larust-migrate -- verify fixtures/mini-blog \
  --php-url http://127.0.0.1:8080 --rust-url http://127.0.0.1:8000 --param post=1

# 6. Generate a Strangler Fig reverse-proxy manifest (Caddy or Nginx)
cargo run -p larust-migrate -- proxy fixtures/mini-blog --format caddy
```

## Real-World Validation

Tested on a live Laravel 12 multi-tenant application (`club-ms`: **57 migrations, 22 Eloquent models, 155 routes, 34 controllers, 2 middleware, 3 policies, 95 Blade views**):
* All **57 migrations** (`Schema::create`, `Schema::table` alters, `->change()`, `decimal`, `enum`, `rememberToken`) executed cleanly on SQLite.
* **44 inline `$request->validate([...])` blocks** were extracted into typed `#[laravel::input]` structs wired via `Valid<T>`.
* `User` model derives `Authenticatable` + `MustVerifyEmail` (`PasswordHash`, `RememberToken`, `.with_auth(...)`), custom `#[middleware]` + route middleware (`auth`, `verified`, `guest`, `signed`, `throttle`, custom aliases) are wired, and `#[policy]` modules (`CellPolicy`, `MeetingPolicy`, `ProjectPolicy`) are scaffolded.
* All **177 generated Rust files** compile against `laravel-rust` 0.2.0 with **0 errors and 0 warnings**.

---

## Table of Contents

1. [Vision & Design Principles](#vision--design-principles)
2. [Architecture & Pipeline](#architecture--pipeline)
3. [Best-in-Class Tech Stack](#best-in-class-tech-stack)
4. [Laravel PHP → Laravel Rust Migration Matrix](#laravel-php--laravel-rust-migration-matrix)
5. [Proposed Cargo Workspace Structure](#proposed-cargo-workspace-structure)
6. [Phased Implementation Roadmap](#phased-implementation-roadmap)
7. [Planned CLI Experience](#planned-cli-experience)
8. [Open-Source Governance & Contributing](#open-source-governance--contributing)
9. [Open Questions for Discussion](#open-questions-for-discussion)

---

## Vision & Design Principles

Translating a dynamic, runtime-reflective framework like Laravel (PHP) into a statically typed, async-native systems framework like Laravel Rust cannot be done safely via naive regexes or unverified LLM prompting. This project is built around four core principles:

1. **Idiomatic Rust, Not "PHP-in-Rust"**  
   Generated code must embrace Rust and Laravel Rust's compile-time guarantees: strong typing, ownership/borrowing, async Tokio/Axum handlers, compile-time URL macros (`route!(...)`), explicit `.with()` eager loading (eliminating silent N+1 queries), and strict fillable/validation structs.
2. **Deterministic First, AI Where It Shines**  
   Static AST parsing and a typed Intermediate Representation (IR) handle **100% deterministic, zero-hallucination** translation for schemas, migrations, models, routes, middleware, validation rules, and controller skeletons. Optional, pluggable AI/LLM loops—strictly constrained by `cargo check`, `clippy`, and Laravel Rust's built-in agentic guardrails (`AGENTS.md`)—are reserved for imperative business logic and service internals.
3. **Incremental Migration ("Strangler Fig")**  
   Real production teams rarely survive "big-bang" rewrites. The tool supports auditing and migrating module-by-module or route-by-route alongside a live PHP Laravel application, including HTTP contract parity checks and reverse-proxy routing manifests for gradual cutover.
4. **Transparent & Auditable**  
   Every migration starts with a non-destructive **Migration Readiness Report**. Whenever a PHP construct cannot be translated deterministically (e.g., `eval`, magic `__call`, dynamic variable-variables, unsupported Composer packages), the generator emits structured `// TODO(migrate):` markers linked directly to the exact PHP file and line number.

---

## Architecture & Pipeline

Decoupling PHP analysis from Rust code generation via a strongly typed **Laravel Semantic IR** is the architectural backbone of the project. It enables snapshot testing, support for multiple Laravel PHP versions on input, and pluggable output targets on the backend.

```mermaid
flowchart LR
    A["1. PHP & Laravel Analyzer (Mago AST + composer.json + Optional Artisan Metadata)"] --> B["2. Laravel Semantic IR (Typed Rust Structs + JSON Schema)"]
    B --> C["3. Deterministic Codegen (Migrations, Models, Routes, FormRequests, Controllers)"]
    C --> D["4. Optional AI Logic Bridge (BYO-LLM + cargo check / clippy Self-Healing Loop)"]
    D --> E["5. Parity Verifier (Compile Checks + HTTP Contract Diffing PHP vs Rust)"]
```

### Why the Semantic IR Matters
* **Separation of Concerns:** The analyzer never emits Rust strings, and the codegen never inspects raw PHP syntax.
* **Inspectable & Extensible:** Exporting the IR as JSON (with a published JSON Schema) lets external tools, IDE extensions, and visualizers inspect migration coverage before writing a single line of Rust.
* **Testability:** Every stage (`PHP -> IR` and `IR -> Rust`) can be verified independently with deterministic snapshot tests.

---

## Best-in-Class Tech Stack

Built in **Rust** so the migration tool itself compiles into a fast, zero-dependency static binary distributable via `cargo install`, Homebrew, and GitHub Releases.

| Layer | Recommended Tool / Crate | Rationale |
| :--- | :--- | :--- |
| **Core Language** | **Rust** (Cargo Workspace) | Native performance on massive Laravel monorepos; single-binary distribution without requiring PHP or Node at runtime for static analysis. |
| **PHP Parser & Static Analysis** | **Mago** (`mago-parser` / `mago-syntax`) + **`tree-sitter-php`** | Mago provides a blazing-fast, Rust-native PHP 8.x parser and AST; `tree-sitter-php` serves as a fault-tolerant fallback for partial/broken syntax and Blade template scanning. |
| **Runtime Introspection (Optional)** | `composer.json` / `composer.lock` parser + optional `php artisan route:list --json` & `schema:dump` | When PHP is installed locally, optionally resolves dynamically registered routes, service-provider bindings, and macro magic that static AST inspection alone cannot see. |
| **Semantic IR** | Strongly typed Rust structs + `serde` + `schemars` | Guarantees structural validity in memory while exporting clean JSON and JSON Schema for ecosystem tooling. |
| **Rust Code Generation** | `syn` + `quote` + `prettyplease` + `minijinja` + `rustfmt` | `syn`/`quote`/`prettyplease` guarantee syntactically valid Rust AST output; `minijinja` scaffolds `Cargo.toml`, config files, and project layout; `rustfmt` ensures idiomatic formatting. |
| **CLI & Diagnostics UX** | `clap` + `miette` + `indicatif` / `ratatui` | Crisp CLI subcommands (`clap`), rich multi-line source-span diagnostics pointing back to exact PHP lines (`miette`), and progress/TUI reporting. |
| **Primary Target** | **Laravel Rust** (`laravel/rust-framework`) behind a `CodegenTarget` trait | Targets Laravel Rust natively while keeping a clean trait boundary so community adapters (e.g., Loco.rs or raw Axum + SeaORM/SQLx) can be added later without touching the analyzer or IR. |
| **Optional AI Layer** | Model-agnostic `LlmProvider` trait (OpenAI, Anthropic, Gemini, Ollama/local) | Uses `cargo check --message-format=json` and `clippy` diagnostics in an automated feedback loop—never blind text replacement. |
| **Testing & Quality** | `insta` (snapshot testing) + real open-source Laravel fixtures | Validates `PHP -> IR` and `IR -> Rust` regressions across real-world Laravel apps (e.g., Laravel starter kits, Conduit/RealWorld) in CI. |

---

## Laravel PHP → Laravel Rust Migration Matrix

| Laravel PHP Concept | Laravel Rust Equivalent | Strategy | Key Challenges & Notes |
| :--- | :--- | :--- | :--- |
| **Database Migrations** | Rust migrations (`migrations/`) | **Deterministic** | Maps Blueprint column types, indexes, and foreign keys. Custom raw SQL / dynamic PHP conditionals inside `up()` are flagged for review. |
| **Eloquent Models & Relations** | Typed Model structs (`models/`) + `belongs_to` / `has_many` | **Deterministic** | Infers schema columns, `$fillable` structs, `$casts`, and relations. Flags implicit lazy loading so queries adopt explicit `.with()`. |
| **Routes & Route Model Binding** | `src/routes/web.rs` & `api.rs` + `route!(...)` macros | **Deterministic** | Extracts `Route::get/post/...`, prefixes, groups, and middleware. Dynamic route loops/macros benefit from optional `artisan route:list --json` bridge. |
| **FormRequests & Validation** | Typed input structs with `#[validate(...)]` | **Deterministic** | Maps standard Laravel validation rules (`required`, `email`, `max`, `exists`, etc.) to macro rules and `422` responses. Custom `Closure` rules emit `TODO`. |
| **Controllers & Services** | Async Axum/Laravel Rust handlers & service modules | **Hybrid (AST + AI)** | Deterministic scaffolding for handler signatures, DI/state extraction, and simple CRUD; optional AI loop translates complex imperative logic & untyped PHP arrays into typed Rust structs. |
| **Middleware** | Axum / Laravel Rust middleware layers | **Deterministic + Guided** | Maps built-in middleware (`auth`, `throttle`, `verified`, CORS) directly; custom middleware signatures scaffolded with `TODO` or AI bridge. |
| **Policies & Gates** | Authorization contracts / policy guards | **Hybrid (AST + AI)** | Method signatures and route/request attachments map deterministically; complex permission logic translated via AI or manual completion. |
| **Queues, Jobs & Scheduler** | Async Jobs, Durable Workflows & Scheduler | **Hybrid (AST + AI)** | Maps `ShouldQueue`, payloads, and `Schedule` cron expressions deterministically; job `handle()` bodies use hybrid/AI translation. |
| **Views (Blade vs Inertia)** | Inertia.js (React/Vue/Svelte + Vite) or server templates | **Guided / Manual** | Inertia.js apps keep their React/Vue/Svelte frontend nearly intact (updating props/routes). Heavy Blade templates require an explicit migration path (Inertia conversion or Rust template engine). |
| **Auth & Sessions** | Built-in Laravel Rust Auth & Session drivers | **Deterministic + Guided** | Maps Breeze/Fortify/Sanctum patterns to Laravel Rust auth primitives; custom OAuth/SSO guards are flagged in the readiness report. |
| **PHPUnit / Pest Tests** | Rust integration & HTTP feature tests | **Hybrid (AST + AI)** | Translates HTTP endpoint assertions (`getJson`, `assertStatus`, `assertJsonStructure`) into Rust async test helpers. |

---

## Proposed Cargo Workspace Structure

```text
larust-migrate/
├── Cargo.toml                         # Workspace manifest
├── README.md                          # Architecture & vision (this document)
├── crates/
│   ├── cli/                           # Binary entrypoint (clap, miette, progress UI)
│   ├── php-analyzer/                  # Mago AST + tree-sitter + composer/artisan inspection
│   ├── ir/                            # Laravel Semantic IR structs, serde, JSON Schema
│   ├── codegen-laravel-rust/          # syn/quote/prettyplease + minijinja code generator
│   ├── ai-bridge/                     # Pluggable LLM provider + cargo check/clippy loop
│   ├── verifier/                      # Compile runner, HTTP contract diffing, strangler proxy manifest
│   └── package-registry/              # Community TOML/YAML Composer-to-Crate mapping rules
├── registry/
│   └── packages.toml                  # Curated mappings (e.g., spatie/*, sanctum, cashier)
└── fixtures/                          # Real Laravel PHP sample apps + insta expected snapshots
```

---

## Phased Implementation Roadmap

### Phase 0 — Analyzer & Migration Readiness Report (`analyze`)
* **Scope:** Read-only scan of any Laravel PHP repository.
* **Deliverables:**
  * Migration Readiness Score & complexity breakdown by module.
  * Composer package compatibility audit (mapped vs. unmapped crates).
  * Static detection of migration blockers: silent N+1 lazy-loading sites, dynamic/untyped array mutations, magic `__get`/`__call`, raw `DB::raw`, and Blade usage.
  * Exportable `ir.json` representing the entire discovered application graph.
* **Why start here:** Delivers immediate, zero-risk value to any Laravel team evaluating Rust before committing to a migration.

### Phase 1 — Data Layer (`migrate data`)
* **Scope:** Database schema, migrations, Eloquent models, `$fillable` structs, `$casts`, and relationships (`belongs_to`, `has_many`, `belongs_to_many`).
* **Verification:** Generated Rust project compiles cleanly (`cargo check`) and runs migrations against SQLite/PostgreSQL in CI.

### Phase 2 — HTTP Layer (`migrate http`)
* **Scope:** `routes/web.rs`, `routes/api.rs`, route groups, middleware stacks, FormRequest validation structs (`#[validate(...)]`), and typed controller skeletons returning structured `TODO` placeholders.
* **Verification:** Route table parity check against PHP `artisan route:list --json`.

### Phase 3 — Business Logic & AI Loop (`migrate logic`)
* **Scope:** Deterministic translation of standard Eloquent queries and CRUD patterns, paired with an **opt-in** compiler-driven AI loop (`cargo check --message-format=json` + `clippy`) for complex service classes, controllers, jobs, and tests.
* **Guardrails:** Embeds Laravel Rust's `AGENTS.md` rules directly into the AI context so generated code follows framework idioms.

### Phase 4 — Verification & Strangler Fig (`verify` & `proxy`)
* **Scope:** Automated HTTP contract parity runner that sends matching requests to both the legacy Laravel PHP app and the new Laravel Rust binary, diffing status codes, headers, and JSON payloads.
* **Strangler Fig Output:** Generates a reverse-proxy routing manifest (Nginx / Caddy / Traefik) to route migrated endpoints to Rust while unmigrated routes stay on PHP.

### Phase 5 — Ecosystem & Community Package Registry
* **Scope:** Crowdsourced, declarative TOML/YAML rules mapping popular Composer packages (e.g., `spatie/laravel-permission`, `laravel/sanctum`, `spatie/laravel-data`) to idiomatic Rust crates or Laravel Rust patterns.

---

## Planned CLI Experience

```bash
# 1. Audit an existing Laravel PHP project without modifying anything
larust-migrate analyze ./my-laravel-app --report readiness.md --emit-ir ir.json

# 2. Deterministic-only migration of data models, migrations, routes, and validation
larust-migrate migrate ./my-laravel-app \
  --out ./my-laravel-rust-app \
  --phases data,http \
  --deterministic-only

# 3. Full migration with optional compiler-verified AI translation for business logic
larust-migrate migrate ./my-laravel-app \
  --out ./my-laravel-rust-app \
  --with-ai \
  --provider anthropic \
  --max-fix-attempts 3

# 4. Verify HTTP contract parity between running PHP and Rust instances
larust-migrate verify \
  --php-url http://127.0.0.1:8000 \
  --rust-url http://127.0.0.1:3000 \
  --routes ir.json
```

---

## Open-Source Governance & Contributing

* **Recommended License:** Dual-licensed under **MIT OR Apache-2.0** (the standard convention across the Rust ecosystem, maximizing adoption for both open-source and commercial teams).
* **RFC Process:** Significant IR additions, target framework changes, and codegen conventions should go through lightweight Markdown RFCs before implementation.
* **Snapshot-Driven Testing (`insta`):** Every parser or codegen PR should include minimal PHP input fixtures and verified Rust output snapshots so regressions are caught immediately in CI.
* **Low-Barrier Community Contributions:** Adding Composer-to-Crate mappings in `registry/packages.toml` will allow Laravel developers who are still learning Rust to contribute high-value ecosystem knowledge right away.

---

## Open Questions for Discussion

Before scaffolding the Cargo workspace, let's align on a few foundational choices:

1. **Project Name & Branding:** What name should we claim on GitHub and `crates.io` (e.g., `larust-migrate`, `artisan-rs`, `ferris-shift`, `laravel-to-rust`)?
2. **MVP Scope:** Should our first milestone (`v0.1.0`) focus strictly on **Phase 0 (`analyze`) + Phase 1 (`migrate data`)** so we ship something immediately useful and rock-solid?
3. **Target Scope:** Should we focus 100% on **Laravel Rust** (`laravel/rust-framework`) first, or invest early in a `CodegenTarget` trait for Loco.rs / raw Axum as well?
4. **Blade Templates:** For apps not already using Inertia.js, should we flag Blade views as manual/guided conversion, or invest in an automated Blade-to-Inertia/Askama converter?
5. **AI Integration Boundaries:** Should the core binary remain 100% offline/deterministic by default with AI strictly opt-in (`--with-ai`), or shipped as a separate companion crate?
