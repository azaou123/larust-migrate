mod ast;
mod composer;
mod controllers;
mod middleware;
mod migrations;
mod models;
mod policies;
mod requests;
mod routes;

use std::path::{Path, PathBuf};

use larust_migrate_ir::{
    DiagnosticSeverity, LaravelProject, MigrationDiagnostic, PackageMappingStatus,
};
use larust_migrate_package_registry::PackageRegistry;
use thiserror::Error;
use walkdir::WalkDir;

#[derive(Debug, Error)]
pub enum AnalyzerError {
    #[error("project root does not exist or is not a directory: {0}")]
    InvalidRoot(PathBuf),

    #[error("I/O error reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse composer.json at {path}: {source}")]
    ComposerJson {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("directory traversal failed: {0}")]
    WalkDir(#[from] walkdir::Error),
}

/// Analyzes a Laravel PHP repository at `root` and produces a deterministic `LaravelProject` IR.
pub fn analyze_project(root: impl AsRef<Path>) -> Result<LaravelProject, AnalyzerError> {
    let root = root.as_ref();
    if !root.is_dir() {
        return Err(AnalyzerError::InvalidRoot(root.to_path_buf()));
    }

    let composer = composer::parse_composer_json(root)?;
    let mut packages = composer
        .as_ref()
        .map(|c| c.packages.clone())
        .unwrap_or_default();
    PackageRegistry::builtin().annotate_packages(&mut packages);

    let mut diagnostics = Vec::new();
    for pkg in &packages {
        if !pkg.dev
            && let Some(rec) = &pkg.recommendation
            && matches!(
                rec.status,
                PackageMappingStatus::Manual | PackageMappingStatus::Unmapped
            )
        {
            diagnostics.push(MigrationDiagnostic {
                severity: DiagnosticSeverity::Info,
                category: "package_mapping".to_string(),
                message: format!(
                    "Composer package `{}` ({}) has status {:?}{}",
                    pkg.name,
                    pkg.version_constraint,
                    rec.status,
                    rec.notes
                        .as_deref()
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                file_path: "composer.json".to_string(),
                line: None,
            });
        }
    }

    let migrations = migrations::scan_migrations(root, &mut diagnostics)?;
    let models = models::scan_models(root, &mut diagnostics)?;
    let routes = routes::scan_routes(root, &mut diagnostics)?;
    let mut form_requests = requests::scan_form_requests(root, &mut diagnostics)?;
    let form_request_names: std::collections::BTreeSet<String> =
        form_requests.iter().map(|r| r.name.clone()).collect();
    let (mut controllers, inline_requests) =
        controllers::scan_controllers(root, &models, &form_request_names, &mut diagnostics)?;

    let mut used_req_names = form_request_names;
    for mut req in inline_requests {
        let base = req.name.clone();
        let mut candidate = base.clone();
        let mut idx = 2;
        while !used_req_names.insert(candidate.clone()) {
            candidate = format!("{base}{idx}");
            idx += 1;
        }
        if candidate != base {
            for ctrl in &mut controllers {
                if req.controller.as_deref() == Some(ctrl.name.as_str()) {
                    for action_def in &mut ctrl.action_defs {
                        if req.action.as_deref() == Some(action_def.name.as_str()) {
                            if action_def.request_type.as_deref() == Some(base.as_str()) {
                                action_def.request_type = Some(candidate.clone());
                            }
                            match &mut action_def.pattern {
                                larust_migrate_ir::ActionPattern::CreateModel {
                                    request_type,
                                    ..
                                }
                                | larust_migrate_ir::ActionPattern::UpdateModel {
                                    request_type,
                                    ..
                                } if request_type.as_deref() == Some(base.as_str()) => {
                                    *request_type = Some(candidate.clone());
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        req.name = candidate;
        form_requests.push(req);
    }
    form_requests.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));

    let blade_views = scan_blade_views(root)?;
    let middleware = middleware::scan_middleware(root, &mut diagnostics)?;
    let policies = policies::scan_policies(root, &models, &mut diagnostics)?;

    if !blade_views.is_empty() {
        diagnostics.push(MigrationDiagnostic {
            severity: DiagnosticSeverity::Info,
            category: "blade_views".to_string(),
            message: format!(
                "{} Blade template(s) detected; plan conversion to Inertia.js or Rust templates",
                blade_views.len()
            ),
            file_path: "resources/views".to_string(),
            line: None,
        });
    }

    diagnostics.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then(a.line.cmp(&b.line))
            .then(a.category.cmp(&b.category))
    });

    Ok(LaravelProject {
        root_path: root.to_string_lossy().into_owned(),
        name: composer.as_ref().and_then(|c| c.name.clone()),
        php_version: composer.as_ref().and_then(|c| c.php_version.clone()),
        laravel_version: composer.as_ref().and_then(|c| c.laravel_version.clone()),
        packages,
        migrations,
        models,
        routes,
        form_requests,
        controllers,
        middleware,
        policies,
        blade_views,
        diagnostics,
    })
}

pub(crate) fn collect_php_files(dir: &Path) -> Result<Vec<PathBuf>, AnalyzerError> {
    let mut files = Vec::new();
    for entry in WalkDir::new(dir).sort_by_file_name() {
        let entry = entry?;
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "php") {
            files.push(entry.into_path());
        }
    }
    Ok(files)
}

pub(crate) fn relative_path(root: &Path, full_path: &Path) -> String {
    full_path
        .strip_prefix(root)
        .unwrap_or(full_path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn scan_blade_views(root: &Path) -> Result<Vec<String>, AnalyzerError> {
    let dir = root.join("resources/views");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut views = Vec::new();
    for entry in WalkDir::new(&dir).sort_by_file_name() {
        let entry = entry?;
        if entry.file_type().is_file() {
            let name = entry.file_name().to_string_lossy();
            if name.ends_with(".blade.php") {
                views.push(relative_path(root, entry.path()));
            }
        }
    }
    views.sort();
    Ok(views)
}
