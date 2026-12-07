use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use larust_migrate_ir::{ComposerPackage, PackageMappingStatus, PackageRecommendation};
use serde::Deserialize;
use thiserror::Error;

const BUILTIN_REGISTRY_TOML: &str = include_str!("../../../registry/packages.toml");

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("I/O error reading registry file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse package registry TOML: {0}")]
    Toml(#[from] toml::de::Error),
}

#[derive(Debug, Deserialize)]
struct RegistryFile {
    #[serde(default)]
    packages: Vec<RawPackageEntry>,
}

#[derive(Debug, Deserialize)]
struct RawPackageEntry {
    composer: String,
    status: RawStatus,
    target: Option<String>,
    feature: Option<String>,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawStatus {
    Builtin,
    Crate,
    Guided,
    Manual,
}

impl From<RawStatus> for PackageMappingStatus {
    fn from(value: RawStatus) -> Self {
        match value {
            RawStatus::Builtin => Self::Builtin,
            RawStatus::Crate => Self::Crate,
            RawStatus::Guided => Self::Guided,
            RawStatus::Manual => Self::Manual,
        }
    }
}

/// Curated mapping registry from Composer packages to Laravel Rust crates and patterns.
#[derive(Debug, Clone, Default)]
pub struct PackageRegistry {
    entries: BTreeMap<String, PackageRecommendation>,
}

impl PackageRegistry {
    /// Loads the built-in curated registry embedded from `registry/packages.toml`.
    pub fn builtin() -> Self {
        Self::from_toml_str(BUILTIN_REGISTRY_TOML)
            .expect("embedded registry/packages.toml must be valid TOML")
    }

    pub fn from_toml_str(toml_str: &str) -> Result<Self, RegistryError> {
        let parsed: RegistryFile = toml::from_str(toml_str)?;
        let mut entries = BTreeMap::new();
        for entry in parsed.packages {
            entries.insert(
                entry.composer.to_ascii_lowercase(),
                PackageRecommendation {
                    status: entry.status.into(),
                    target: entry.target,
                    feature: entry.feature,
                    notes: entry.notes,
                },
            );
        }
        Ok(Self { entries })
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, RegistryError> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path).map_err(|source| RegistryError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&content)
    }

    pub fn lookup(&self, composer_name: &str) -> PackageRecommendation {
        self.entries
            .get(&composer_name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| PackageRecommendation {
                status: PackageMappingStatus::Unmapped,
                target: None,
                feature: None,
                notes: Some(
                    "No registry mapping yet; contribute one in registry/packages.toml."
                        .to_string(),
                ),
            })
    }

    pub fn annotate_packages(&self, packages: &mut [ComposerPackage]) {
        for pkg in packages {
            pkg.recommendation = Some(self.lookup(&pkg.name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_resolves_known_and_unknown_packages() {
        let reg = PackageRegistry::builtin();

        let sanctum = reg.lookup("laravel/sanctum");
        assert_eq!(sanctum.status, PackageMappingStatus::Builtin);
        assert_eq!(sanctum.target.as_deref(), Some("laravel-rust"));

        let perm = reg.lookup("spatie/laravel-permission");
        assert_eq!(perm.status, PackageMappingStatus::Guided);
        assert_eq!(perm.target.as_deref(), Some("laravel::auth"));

        let tenancy = reg.lookup("stancl/tenancy");
        assert_eq!(tenancy.status, PackageMappingStatus::Crate);
        assert_eq!(tenancy.target.as_deref(), Some("laravel-tenancy-rs"));

        let unknown = reg.lookup("acme/nonexistent-pkg");
        assert_eq!(unknown.status, PackageMappingStatus::Unmapped);
        assert!(unknown.target.is_none());
    }
}
