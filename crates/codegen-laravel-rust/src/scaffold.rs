use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use larust_migrate_ir::{DiagnosticSeverity, LaravelProject, PackageMappingStatus};

use crate::naming::to_kebab_case;
use crate::{DatabaseDriver, GenerateOptions, MigrationPhase};

pub fn scaffold_files(
    project: &LaravelProject,
    options: &GenerateOptions,
    has_web_routes: bool,
    has_api_routes: bool,
    has_policies: bool,
) -> Vec<(PathBuf, String)> {
    let include_data = options.phases.contains(&MigrationPhase::Data);
    let include_http = options.phases.contains(&MigrationPhase::Http);
    let has_migrations = include_data && !project.migrations.is_empty();

    vec![
        (
            PathBuf::from("Cargo.toml"),
            render_cargo_toml(project, options),
        ),
        (
            PathBuf::from(".env.example"),
            render_env_example(project, options),
        ),
        (
            PathBuf::from("build.rs"),
            "fn main() {\n    println!(\"cargo::rerun-if-changed=database/migrations\");\n}\n"
                .to_string(),
        ),
        (
            PathBuf::from("src/lib.rs"),
            render_lib_rs(include_data, include_http, has_policies),
        ),
        (
            PathBuf::from("src/app.rs"),
            render_app_rs(
                project,
                include_data,
                include_http,
                has_migrations,
                has_web_routes,
                has_api_routes,
            ),
        ),
        (
            PathBuf::from("src/main.rs"),
            "use std::process::ExitCode;\n\nfn main() -> ExitCode {\n    app::app::configure().run()\n}\n"
                .to_string(),
        ),
        (
            PathBuf::from("MIGRATION_REPORT.md"),
            render_migration_report(project),
        ),
    ]
}

pub(crate) fn resolve_package_name(project: &LaravelProject) -> String {
    let composer_kebab = project
        .name
        .as_deref()
        .filter(|n| !n.eq_ignore_ascii_case("laravel/laravel"))
        .and_then(|n| n.rsplit('/').next())
        .map(to_kebab_case)
        .filter(|k| !k.is_empty() && k != "laravel" && k != "app");

    if let Some(name) = composer_kebab {
        return name;
    }

    let dir_kebab = Path::new(&project.root_path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(to_kebab_case)
        .filter(|k| !k.is_empty() && k != "laravel" && k != "app");

    dir_kebab.unwrap_or_else(|| "laravel-rust-app".to_string())
}

fn render_cargo_toml(project: &LaravelProject, options: &GenerateOptions) -> String {
    let pkg_name = resolve_package_name(project);
    let db_feature = options.db_driver.feature_name();

    format!(
        r#"[package]
name = "{pkg_name}"
version = "0.1.0"
edition = "2024"

[workspace]

[lib]
name = "app"
path = "src/lib.rs"

[dependencies]
laravel = {{ package = "laravel-rust", version = "0.2.0", features = ["{db_feature}"] }}
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
"#
    )
}

fn render_env_example(project: &LaravelProject, options: &GenerateOptions) -> String {
    let app_name = resolve_package_name(project);
    let (db_conn, db_url) = match options.db_driver {
        DatabaseDriver::Sqlite => ("sqlite", "sqlite://storage/app/database.sqlite?mode=rwc"),
        DatabaseDriver::Postgres => ("postgres", "postgres://postgres@127.0.0.1/laravel"),
        DatabaseDriver::Mysql => ("mysql", "mysql://root@127.0.0.1/laravel"),
    };

    format!(
        r#"APP_NAME="{app_name}"
APP_ENV=local
APP_DEBUG=true
APP_URL=http://127.0.0.1:8000
APP_KEY=

DB_CONNECTION={db_conn}
DATABASE_URL={db_url}
"#
    )
}

fn render_lib_rs(include_data: bool, include_http: bool, has_policies: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "pub mod app;");
    if include_http {
        let _ = writeln!(out, "pub mod http;");
    }
    if include_data {
        let _ = writeln!(out, "pub mod models;");
    }
    if has_policies {
        let _ = writeln!(out, "pub mod policies;");
    }
    if include_http {
        let _ = writeln!(out, "pub mod routes;");
    }
    out
}

fn render_app_rs(
    project: &LaravelProject,
    include_data: bool,
    include_http: bool,
    has_migrations: bool,
    has_web_routes: bool,
    has_api_routes: bool,
) -> String {
    let has_auth_user = include_data && crate::models::user_is_authenticatable(project);

    let mut global_mw = Vec::new();
    let mut web_mw = Vec::new();
    let mut api_mw = Vec::new();
    if include_http && !project.middleware.is_empty() {
        let mw_names = crate::http::assign_middleware_functions(&project.middleware);
        for mw in &project.middleware {
            if let Some(fn_name) = mw_names.get(&(mw.file_path.clone(), mw.name.clone())) {
                for g in &mw.groups {
                    match g.as_str() {
                        "global" => global_mw.push(fn_name.clone()),
                        "web" => web_mw.push(fn_name.clone()),
                        "api" => api_mw.push(fn_name.clone()),
                        _ => {}
                    }
                }
            }
        }
    }
    let has_app_mw = !global_mw.is_empty() || !web_mw.is_empty() || !api_mw.is_empty();

    let mut out = String::new();
    let _ = writeln!(out, "use laravel::Application;");
    let _ = writeln!(out, "use laravel::foundation::ApplicationBuilder;");
    let _ = writeln!(out);
    if has_migrations {
        let _ = writeln!(
            out,
            "laravel::db::migrations!(fn migrations = \"database/migrations\");"
        );
        let _ = writeln!(out);
    }
    if has_app_mw {
        let _ = writeln!(out, "use crate::http::middleware as http_middleware;");
    }
    if has_auth_user {
        let _ = writeln!(out, "use crate::models::User;");
    }
    if has_web_routes || has_api_routes {
        let _ = writeln!(out, "use crate::routes;");
    }
    if has_app_mw || has_auth_user || has_web_routes || has_api_routes {
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "pub fn configure() -> ApplicationBuilder {{");
    let _ = writeln!(out, "    Application::configure()");
    if has_migrations {
        let _ = writeln!(out, "        .with_migrations(migrations())");
    }
    if has_auth_user {
        let _ = writeln!(out, "        .with_auth(|auth, _| {{");
        let _ = writeln!(
            out,
            "            auth.session::<laravel::model::Users<User>>();"
        );
        let _ = writeln!(out, "        }})");
    }
    if has_app_mw {
        let _ = writeln!(out, "        .with_middleware(|middleware, _| {{");
        for fn_name in &global_mw {
            let _ = writeln!(
                out,
                "            middleware.append(http_middleware::{fn_name});"
            );
        }
        if !web_mw.is_empty() {
            let _ = writeln!(out, "            middleware.web(|web| {{");
            for fn_name in &web_mw {
                let _ = writeln!(
                    out,
                    "                web.append(http_middleware::{fn_name});"
                );
            }
            let _ = writeln!(out, "            }});");
        }
        if !api_mw.is_empty() {
            let _ = writeln!(out, "            middleware.api(|api| {{");
            for fn_name in &api_mw {
                let _ = writeln!(
                    out,
                    "                api.append(http_middleware::{fn_name});"
                );
            }
            let _ = writeln!(out, "            }});");
        }
        let _ = writeln!(out, "        }})");
    }
    if has_web_routes || has_api_routes {
        let _ = writeln!(out, "        .with_routing(|routing, _| {{");
        let _ = writeln!(out, "            routing");
        match (has_web_routes, has_api_routes) {
            (true, true) => {
                let _ = writeln!(out, "                .web(routes::web::routes)");
                let _ = writeln!(out, "                .api(routes::api::routes);");
            }
            (true, false) => {
                let _ = writeln!(out, "                .web(routes::web::routes);");
            }
            (false, true) => {
                let _ = writeln!(out, "                .api(routes::api::routes);");
            }
            (false, false) => {}
        }
        let _ = writeln!(out, "        }})");
    }
    let _ = writeln!(out, "}}");
    out
}

fn render_migration_report(project: &LaravelProject) -> String {
    let summary = project.readiness_summary();
    let name = project.name.as_deref().unwrap_or("<unnamed>");
    let mut out = String::new();
    let _ = writeln!(out, "# Migration Report: `{name}`");
    let _ = writeln!(out);
    let _ = writeln!(out, "- **Readiness Score:** {}%", summary.score_percent);
    let _ = writeln!(out, "- **Migrations:** {}", summary.migrations_count);
    let _ = writeln!(out, "- **Models:** {}", summary.models_count);
    let _ = writeln!(out, "- **Routes:** {}", summary.routes_count);
    let _ = writeln!(out, "- **FormRequests:** {}", summary.form_requests_count);
    let _ = writeln!(out, "- **Controllers:** {}", summary.controllers_count);
    let _ = writeln!(out, "- **Middleware:** {}", summary.middleware_count);
    let _ = writeln!(out, "- **Policies:** {}", summary.policies_count);
    let _ = writeln!(out, "- **Blade Views:** {}", summary.blade_views_count);

    if !project.packages.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Composer Package Mappings");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Composer Package | Scope | Status | Target / Feature | Notes |"
        );
        let _ = writeln!(out, "| :--- | :--- | :--- | :--- | :--- |");
        for pkg in &project.packages {
            let scope = if pkg.dev { "dev" } else { "prod" };
            if let Some(rec) = &pkg.recommendation {
                let status = match rec.status {
                    PackageMappingStatus::Builtin => "builtin",
                    PackageMappingStatus::Crate => "crate",
                    PackageMappingStatus::Guided => "guided",
                    PackageMappingStatus::Manual => "manual",
                    PackageMappingStatus::Unmapped => "unmapped",
                };
                let target = match (rec.target.as_deref(), rec.feature.as_deref()) {
                    (Some(t), Some(f)) => format!("`{t}` (`{f}`)"),
                    (Some(t), None) => format!("`{t}`"),
                    (None, _) => "—".to_string(),
                };
                let notes = rec.notes.as_deref().unwrap_or("—");
                let _ = writeln!(
                    out,
                    "| `{}` ({}) | {scope} | {status} | {target} | {notes} |",
                    pkg.name, pkg.version_constraint
                );
            } else {
                let _ = writeln!(
                    out,
                    "| `{}` ({}) | {scope} | unmapped | — | — |",
                    pkg.name, pkg.version_constraint
                );
            }
        }
    }

    if !project.diagnostics.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Diagnostics & Action Items");
        let _ = writeln!(out);
        for d in &project.diagnostics {
            let sev = match d.severity {
                DiagnosticSeverity::Info => "INFO",
                DiagnosticSeverity::Warning => "WARN",
                DiagnosticSeverity::Blocker => "BLOCKER",
            };
            let loc = match d.line {
                Some(l) => format!("{}:{l}", d.file_path),
                None => d.file_path.clone(),
            };
            let _ = writeln!(
                out,
                "- **[{sev}]** (`{}`) `{loc}`: {}",
                d.category, d.message
            );
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use larust_migrate_ir::LaravelProject;

    use super::resolve_package_name;

    #[test]
    fn resolves_generic_laravel_name_from_root_dir() {
        let project = LaravelProject {
            root_path: "/tmp/projects/club-ms".to_string(),
            name: Some("laravel/laravel".to_string()),
            php_version: None,
            laravel_version: None,
            packages: vec![],
            migrations: vec![],
            models: vec![],
            routes: vec![],
            form_requests: vec![],
            controllers: vec![],
            middleware: vec![],
            policies: vec![],
            blade_views: vec![],
            diagnostics: vec![],
        };
        assert_eq!(resolve_package_name(&project), "club-ms");
    }
}
