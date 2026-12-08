use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use larust_migrate_ai_bridge::{
    AiTranslationConfig, AnthropicProvider, LlmProvider, OpenAiCompatibleProvider,
    translate_project_handlers,
};
use larust_migrate_codegen_laravel_rust::{
    DatabaseDriver, GenerateOptions, MigrationPhase, generate_laravel_rust,
};
use larust_migrate_ir::{DiagnosticSeverity, LaravelProject, PackageMappingStatus};
use larust_migrate_php_analyzer::analyze_project;
use larust_migrate_verifier::{
    ParityOptions, ParityStatus, ProxyFormat, ProxyOptions, generate_strangler_proxy,
    verify_http_parity,
};

#[derive(Parser)]
#[command(
    name = "larust-migrate",
    version,
    about = "Analyze and migrate Laravel (PHP) applications to Laravel Rust"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Analyze a Laravel PHP project and generate a Migration Readiness Report
    Analyze {
        /// Path to the Laravel PHP project root
        path: PathBuf,

        /// Write the Semantic IR JSON to a file
        #[arg(long, value_name = "FILE")]
        emit_ir: Option<PathBuf>,

        /// Print the Semantic IR JSON to stdout instead of the human-readable report
        #[arg(long)]
        json: bool,
    },

    /// Print the JSON Schema for the Laravel Semantic IR
    Schema,

    /// Migrate a Laravel PHP project to a Laravel Rust workspace
    Migrate {
        /// Path to the Laravel PHP project root
        path: PathBuf,

        /// Output directory for the generated Laravel Rust project
        #[arg(long, value_name = "DIR")]
        out: PathBuf,

        /// Comma-separated migration phases to generate (data, http)
        #[arg(long, value_delimiter = ',', default_values_t = [PhaseArg::Data, PhaseArg::Http])]
        phases: Vec<PhaseArg>,

        /// Target database driver feature for Cargo.toml
        #[arg(long, default_value_t = DbArg::Sqlite)]
        db: DbArg,

        /// Allow writing into a non-empty output directory
        #[arg(long)]
        force: bool,

        /// Opt-in compiler-verified AI translation for TODO controller bodies
        #[arg(long)]
        with_ai: bool,

        /// AI provider when --with-ai is enabled
        #[arg(long, default_value_t = AiProviderArg::Openai)]
        ai_provider: AiProviderArg,

        /// AI model name override
        #[arg(long)]
        ai_model: Option<String>,

        /// Custom OpenAI-compatible base URL (e.g. for Ollama or proxy endpoints)
        #[arg(long)]
        ai_base_url: Option<String>,

        /// Maximum cargo check self-healing attempts per file when --with-ai is enabled
        #[arg(long, default_value_t = 3)]
        max_fix_attempts: usize,
    },

    /// Verify HTTP status and JSON contract parity between running PHP and Rust servers
    Verify {
        /// Path to a Laravel PHP project root or a pre-generated ir.json file
        path_or_ir: PathBuf,

        /// Base URL of the running Laravel PHP server
        #[arg(long, value_name = "URL")]
        php_url: String,

        /// Base URL of the running Laravel Rust server
        #[arg(long, value_name = "URL")]
        rust_url: String,

        /// Sample route parameter substitution in key=value form (repeatable)
        #[arg(long = "param", value_name = "KEY=VAL")]
        params: Vec<String>,

        /// Output the parity report as JSON
        #[arg(long)]
        json: bool,
    },

    /// Generate a Strangler Fig reverse-proxy manifest (Caddyfile or nginx.conf)
    Proxy {
        /// Path to a Laravel PHP project root or a pre-generated ir.json file
        path_or_ir: PathBuf,

        /// Reverse proxy configuration format
        #[arg(long, default_value_t = ProxyFormatArg::Caddy)]
        format: ProxyFormatArg,

        /// Legacy Laravel PHP upstream host:port
        #[arg(long, default_value = "127.0.0.1:8080")]
        php_upstream: String,

        /// Migrated Laravel Rust upstream host:port
        #[arg(long, default_value = "127.0.0.1:8000")]
        rust_upstream: String,

        /// Write the generated proxy manifest to a file instead of stdout
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
}

#[derive(Copy, Clone, ValueEnum)]
enum ProxyFormatArg {
    Caddy,
    Nginx,
}

impl std::fmt::Display for ProxyFormatArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ProxyFormatArg::Caddy => "caddy",
            ProxyFormatArg::Nginx => "nginx",
        };
        f.write_str(s)
    }
}

impl From<ProxyFormatArg> for ProxyFormat {
    fn from(value: ProxyFormatArg) -> Self {
        match value {
            ProxyFormatArg::Caddy => ProxyFormat::Caddy,
            ProxyFormatArg::Nginx => ProxyFormat::Nginx,
        }
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum AiProviderArg {
    Openai,
    Anthropic,
    Ollama,
}

impl std::fmt::Display for AiProviderArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            AiProviderArg::Openai => "openai",
            AiProviderArg::Anthropic => "anthropic",
            AiProviderArg::Ollama => "ollama",
        };
        f.write_str(s)
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum PhaseArg {
    Data,
    Http,
}

impl std::fmt::Display for PhaseArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            PhaseArg::Data => "data",
            PhaseArg::Http => "http",
        };
        f.write_str(s)
    }
}

impl From<PhaseArg> for MigrationPhase {
    fn from(value: PhaseArg) -> Self {
        match value {
            PhaseArg::Data => MigrationPhase::Data,
            PhaseArg::Http => MigrationPhase::Http,
        }
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum DbArg {
    Sqlite,
    Postgres,
    Mysql,
}

impl std::fmt::Display for DbArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            DbArg::Sqlite => "sqlite",
            DbArg::Postgres => "postgres",
            DbArg::Mysql => "mysql",
        };
        f.write_str(s)
    }
}

impl From<DbArg> for DatabaseDriver {
    fn from(value: DbArg) -> Self {
        match value {
            DbArg::Sqlite => DatabaseDriver::Sqlite,
            DbArg::Postgres => DatabaseDriver::Postgres,
            DbArg::Mysql => DatabaseDriver::Mysql,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Analyze {
            path,
            emit_ir,
            json,
        } => run_analyze(path, emit_ir, json),
        Commands::Schema => run_schema(),
        Commands::Migrate {
            path,
            out,
            phases,
            db,
            force,
            with_ai,
            ai_provider,
            ai_model,
            ai_base_url,
            max_fix_attempts,
        } => run_migrate(
            path,
            out,
            phases,
            db,
            force,
            with_ai,
            ai_provider,
            ai_model,
            ai_base_url,
            max_fix_attempts,
        ),
        Commands::Verify {
            path_or_ir,
            php_url,
            rust_url,
            params,
            json,
        } => run_verify(path_or_ir, php_url, rust_url, params, json),
        Commands::Proxy {
            path_or_ir,
            format,
            php_upstream,
            rust_upstream,
            out,
        } => run_proxy(path_or_ir, format, php_upstream, rust_upstream, out),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_migrate(
    path: PathBuf,
    out: PathBuf,
    phases: Vec<PhaseArg>,
    db: DbArg,
    force: bool,
    with_ai: bool,
    ai_provider: AiProviderArg,
    ai_model: Option<String>,
    ai_base_url: Option<String>,
    max_fix_attempts: usize,
) -> ExitCode {
    let project = match analyze_project(&path) {
        Ok(project) => project,
        Err(err) => {
            eprintln!("error analyzing {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };

    let options = GenerateOptions {
        phases: phases.into_iter().map(Into::into).collect(),
        db_driver: db.into(),
    };

    let generated = match generate_laravel_rust(&project, &options) {
        Ok(gen_proj) => gen_proj,
        Err(err) => {
            eprintln!("error generating Laravel Rust project: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = generated.write_to_dir(&out, force) {
        eprintln!("error writing output directory {}: {err}", out.display());
        return ExitCode::FAILURE;
    }

    let summary = project.readiness_summary();
    println!(
        "Generated Laravel Rust project ({} files) at {}",
        generated.files.len(),
        out.display()
    );
    println!("Readiness Score : {}%", summary.score_percent);
    for file in generated.files.keys() {
        println!("  + {}", file.display());
    }

    if with_ai {
        let provider: Box<dyn LlmProvider> =
            match build_ai_provider(ai_provider, ai_model, ai_base_url) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("error configuring AI provider: {err}");
                    return ExitCode::FAILURE;
                }
            };
        println!();
        println!(
            "Running opt-in AI Logic Bridge ({}, max {} attempts/file)...",
            provider.name(),
            max_fix_attempts.max(1)
        );
        match translate_project_handlers(
            &out,
            &project,
            provider.as_ref(),
            &AiTranslationConfig { max_fix_attempts },
        ) {
            Ok(report) => {
                println!(
                    "AI translation finished: {} succeeded, {} rolled back ({} total cargo check attempts)",
                    report.translated_files, report.rolled_back_files, report.total_attempts
                );
            }
            Err(err) => {
                eprintln!("error during AI translation: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    println!();
    println!("Next steps:");
    println!("  cd {}", out.display());
    println!("  cargo check");

    ExitCode::SUCCESS
}

fn build_ai_provider(
    provider: AiProviderArg,
    model: Option<String>,
    base_url: Option<String>,
) -> Result<Box<dyn LlmProvider>, String> {
    match provider {
        AiProviderArg::Openai => {
            let api_key = std::env::var("OPENAI_API_KEY").map_err(|_| {
                "OPENAI_API_KEY environment variable is required for openai".to_string()
            })?;
            let mut p = OpenAiCompatibleProvider::openai(
                api_key,
                model.unwrap_or_else(|| "gpt-4o-mini".to_string()),
            );
            if let Some(url) = base_url {
                p.base_url = url;
            }
            Ok(Box::new(p))
        }
        AiProviderArg::Anthropic => {
            let api_key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| {
                "ANTHROPIC_API_KEY environment variable is required for anthropic".to_string()
            })?;
            Ok(Box::new(AnthropicProvider::new(
                api_key,
                model.unwrap_or_else(|| "claude-sonnet-4-20250514".to_string()),
            )))
        }
        AiProviderArg::Ollama => {
            let mut p = OpenAiCompatibleProvider::ollama(
                model.unwrap_or_else(|| "qwen2.5-coder:14b".to_string()),
            );
            if let Some(url) = base_url {
                p.base_url = url;
            }
            Ok(Box::new(p))
        }
    }
}

fn run_analyze(path: PathBuf, emit_ir: Option<PathBuf>, json: bool) -> ExitCode {
    let project = match analyze_project(&path) {
        Ok(project) => project,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(ir_path) = &emit_ir {
        match serde_json::to_string_pretty(&project) {
            Ok(serialized) => {
                if let Err(err) = std::fs::write(ir_path, serialized) {
                    eprintln!("error writing IR to {}: {err}", ir_path.display());
                    return ExitCode::FAILURE;
                }
            }
            Err(err) => {
                eprintln!("error serializing IR: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    if json {
        match serde_json::to_string_pretty(&project) {
            Ok(serialized) => println!("{serialized}"),
            Err(err) => {
                eprintln!("error serializing IR: {err}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }

    print_report(&project, emit_ir.as_deref());
    ExitCode::SUCCESS
}

fn load_project_or_ir(path_or_ir: &std::path::Path) -> Result<LaravelProject, String> {
    if path_or_ir.is_file() {
        let content = std::fs::read_to_string(path_or_ir)
            .map_err(|e| format!("failed to read {}: {e}", path_or_ir.display()))?;
        serde_json::from_str(&content)
            .map_err(|e| format!("failed to parse IR JSON {}: {e}", path_or_ir.display()))
    } else {
        analyze_project(path_or_ir).map_err(|e| e.to_string())
    }
}

fn run_verify(
    path_or_ir: PathBuf,
    php_url: String,
    rust_url: String,
    params: Vec<String>,
    json: bool,
) -> ExitCode {
    let project = match load_project_or_ir(&path_or_ir) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut sample_params = BTreeMap::new();
    for pair in params {
        if let Some((k, v)) = pair.split_once('=') {
            sample_params.insert(k.trim().to_string(), v.trim().to_string());
        } else {
            eprintln!("error: invalid --param `{pair}` (expected KEY=VAL)");
            return ExitCode::FAILURE;
        }
    }

    let report = match verify_http_parity(
        &project,
        &ParityOptions {
            php_base_url: php_url,
            rust_base_url: rust_url,
            sample_params,
        },
    ) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error verifying HTTP parity: {err}");
            return ExitCode::FAILURE;
        }
    };

    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("error serializing parity report: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!(
            "HTTP Parity Summary: {} passed, {} failed, {} skipped",
            report.passed, report.failed, report.skipped
        );
        for res in &report.results {
            let tag = match res.status {
                ParityStatus::Passed => "PASS",
                ParityStatus::Failed => "FAIL",
                ParityStatus::Skipped => "SKIP",
            };
            let target = res.resolved_path.as_deref().unwrap_or(&res.uri);
            println!("  [{tag}] {} {target} - {}", res.method, res.details);
        }
    }

    if report.failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn run_proxy(
    path_or_ir: PathBuf,
    format: ProxyFormatArg,
    php_upstream: String,
    rust_upstream: String,
    out: Option<PathBuf>,
) -> ExitCode {
    let project = match load_project_or_ir(&path_or_ir) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let manifest = generate_strangler_proxy(
        &project,
        &ProxyOptions {
            format: format.into(),
            php_upstream,
            rust_upstream,
            ..Default::default()
        },
    );

    if let Some(out_path) = out {
        if let Err(err) = std::fs::write(&out_path, manifest) {
            eprintln!("error writing {}: {err}", out_path.display());
            return ExitCode::FAILURE;
        }
        println!(
            "Wrote Strangler Fig proxy manifest -> {}",
            out_path.display()
        );
    } else {
        print!("{manifest}");
    }

    ExitCode::SUCCESS
}

fn run_schema() -> ExitCode {
    let schema = schemars::schema_for!(LaravelProject);
    match serde_json::to_string_pretty(&schema) {
        Ok(serialized) => {
            println!("{serialized}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error serializing JSON schema: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_report(project: &LaravelProject, emit_ir: Option<&std::path::Path>) {
    let summary = project.readiness_summary();
    let title = project
        .name
        .as_deref()
        .unwrap_or("<unnamed laravel project>");
    let php_ver = project.php_version.as_deref().unwrap_or("unknown");
    let laravel_ver = project.laravel_version.as_deref().unwrap_or("unknown");

    println!("Laravel -> Laravel Rust Readiness Report");
    println!("========================================");
    println!("Project          : {title}");
    println!("Root             : {}", project.root_path);
    println!("PHP / Laravel    : {php_ver} / {laravel_ver}");
    println!("Readiness Score  : {}%", summary.score_percent);
    println!();
    println!("Discovered Surface:");
    println!("  - Migrations    : {}", summary.migrations_count);
    println!("  - Models        : {}", summary.models_count);
    println!("  - Routes        : {}", summary.routes_count);
    println!("  - FormRequests  : {}", summary.form_requests_count);
    println!("  - Controllers   : {}", summary.controllers_count);
    println!("  - Middleware    : {}", summary.middleware_count);
    println!("  - Policies      : {}", summary.policies_count);
    println!("  - Blade Views   : {}", summary.blade_views_count);

    if !project.packages.is_empty() {
        println!();
        println!("Composer Packages ({}):", project.packages.len());
        for pkg in &project.packages {
            let scope = if pkg.dev { "dev" } else { "prod" };
            let mapping = match &pkg.recommendation {
                Some(rec) => {
                    let status = match rec.status {
                        PackageMappingStatus::Builtin => "builtin",
                        PackageMappingStatus::Crate => "crate",
                        PackageMappingStatus::Guided => "guided",
                        PackageMappingStatus::Manual => "manual",
                        PackageMappingStatus::Unmapped => "unmapped",
                    };
                    let target = rec.target.as_deref().unwrap_or("-");
                    match rec.feature.as_deref() {
                        Some(feat) => format!(" -> [{status}] {target} (feature: {feat})"),
                        None => format!(" -> [{status}] {target}"),
                    }
                }
                None => String::new(),
            };
            println!(
                "  - {} ({}, {}){mapping}",
                pkg.name, pkg.version_constraint, scope
            );
        }
    }

    if !project.diagnostics.is_empty() {
        println!();
        println!(
            "Diagnostics ({} warnings, {} blockers):",
            summary.warnings_count, summary.blockers_count
        );
        for diag in &project.diagnostics {
            let tag = match diag.severity {
                DiagnosticSeverity::Info => "INFO",
                DiagnosticSeverity::Warning => "WARN",
                DiagnosticSeverity::Blocker => "BLOCKER",
            };
            let loc = match diag.line {
                Some(line) => format!("{}:{line}", diag.file_path),
                None => diag.file_path.clone(),
            };
            println!("  [{tag}] ({}) {loc} - {}", diag.category, diag.message);
        }
    }

    if let Some(ir_path) = emit_ir {
        println!();
        println!("Exported Semantic IR -> {}", ir_path.display());
    }
}
