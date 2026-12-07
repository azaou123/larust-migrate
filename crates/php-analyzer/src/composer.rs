use std::path::Path;

use larust_migrate_ir::ComposerPackage;
use serde::Deserialize;
use std::collections::BTreeMap;

use crate::AnalyzerError;

#[derive(Debug, Deserialize)]
struct ComposerJson {
    name: Option<String>,
    #[serde(default)]
    require: BTreeMap<String, String>,
    #[serde(rename = "require-dev", default)]
    require_dev: BTreeMap<String, String>,
}

pub struct ComposerMetadata {
    pub name: Option<String>,
    pub php_version: Option<String>,
    pub laravel_version: Option<String>,
    pub packages: Vec<ComposerPackage>,
}

pub fn parse_composer_json(root: &Path) -> Result<Option<ComposerMetadata>, AnalyzerError> {
    let path = root.join("composer.json");
    if !path.is_file() {
        return Ok(None);
    }

    let content = std::fs::read_to_string(&path).map_err(|source| AnalyzerError::Io {
        path: path.clone(),
        source,
    })?;
    let parsed: ComposerJson = serde_json::from_str(&content)
        .map_err(|source| AnalyzerError::ComposerJson { path, source })?;

    let php_version = parsed.require.get("php").cloned();
    let laravel_version = parsed.require.get("laravel/framework").cloned();

    let mut packages = Vec::new();
    for (name, version_constraint) in parsed.require {
        if name == "php" {
            continue;
        }
        packages.push(ComposerPackage {
            name,
            version_constraint,
            dev: false,
            recommendation: None,
        });
    }
    for (name, version_constraint) in parsed.require_dev {
        packages.push(ComposerPackage {
            name,
            version_constraint,
            dev: true,
            recommendation: None,
        });
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name).then(a.dev.cmp(&b.dev)));

    Ok(Some(ComposerMetadata {
        name: parsed.name,
        php_version,
        laravel_version,
        packages,
    }))
}
