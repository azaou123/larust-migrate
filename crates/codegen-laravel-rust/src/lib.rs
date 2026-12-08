mod http;
mod migrations;
mod models;
mod naming;
mod policies;
mod scaffold;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use larust_migrate_ir::LaravelProject;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CodegenError {
    #[error("output directory {0} already exists and is not empty (pass --force to overwrite)")]
    OutputNotEmpty(PathBuf),

    #[error("I/O error writing {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseDriver {
    Sqlite,
    Postgres,
    Mysql,
}

impl DatabaseDriver {
    pub fn feature_name(self) -> &'static str {
        match self {
            Self::Sqlite => "database-sqlite",
            Self::Postgres => "database-postgres",
            Self::Mysql => "database-mysql",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationPhase {
    Data,
    Http,
}

#[derive(Debug, Clone)]
pub struct GenerateOptions {
    pub phases: Vec<MigrationPhase>,
    pub db_driver: DatabaseDriver,
}

impl Default for GenerateOptions {
    fn default() -> Self {
        Self {
            phases: vec![MigrationPhase::Data, MigrationPhase::Http],
            db_driver: DatabaseDriver::Sqlite,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GeneratedProject {
    pub files: BTreeMap<PathBuf, String>,
}

impl GeneratedProject {
    pub fn write_to_dir(&self, out_dir: &Path, force: bool) -> Result<(), CodegenError> {
        if out_dir.exists() && !force {
            let mut entries = std::fs::read_dir(out_dir).map_err(|source| CodegenError::Io {
                path: out_dir.to_path_buf(),
                source,
            })?;
            if entries.next().is_some() {
                return Err(CodegenError::OutputNotEmpty(out_dir.to_path_buf()));
            }
        }

        for (rel_path, content) in &self.files {
            let full_path = out_dir.join(rel_path);
            if let Some(parent) = full_path.parent() {
                std::fs::create_dir_all(parent).map_err(|source| CodegenError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            std::fs::write(&full_path, content).map_err(|source| CodegenError::Io {
                path: full_path,
                source,
            })?;
        }

        Ok(())
    }
}

pub trait CodegenTarget {
    fn name(&self) -> &'static str;

    fn generate(
        &self,
        project: &LaravelProject,
        options: &GenerateOptions,
    ) -> Result<GeneratedProject, CodegenError>;
}

pub struct LaravelRustTarget;

impl CodegenTarget for LaravelRustTarget {
    fn name(&self) -> &'static str {
        "laravel-rust"
    }

    fn generate(
        &self,
        project: &LaravelProject,
        options: &GenerateOptions,
    ) -> Result<GeneratedProject, CodegenError> {
        let mut files = BTreeMap::new();
        let include_data = options.phases.contains(&MigrationPhase::Data);
        let include_http = options.phases.contains(&MigrationPhase::Http);

        let mut has_policies = false;
        if include_data {
            for (path, content) in migrations::generate_migrations(project) {
                files.insert(path, content);
            }
            for (path, content) in models::generate_models(project) {
                files.insert(path, content);
            }
            let (policy_files, emitted_policies) = policies::generate_policies(project);
            has_policies = emitted_policies;
            for (path, content) in policy_files {
                files.insert(path, content);
            }
        }

        let (has_web_routes, has_api_routes) = if include_http {
            let http_out = http::generate_http(project, include_data);
            for (path, content) in http_out.files {
                files.insert(path, content);
            }
            (http_out.has_web_routes, http_out.has_api_routes)
        } else {
            (false, false)
        };

        for (path, content) in scaffold::scaffold_files(
            project,
            options,
            has_web_routes,
            has_api_routes,
            has_policies,
        ) {
            files.insert(path, content);
        }

        Ok(GeneratedProject { files })
    }
}

pub fn generate_laravel_rust(
    project: &LaravelProject,
    options: &GenerateOptions,
) -> Result<GeneratedProject, CodegenError> {
    LaravelRustTarget.generate(project, options)
}
