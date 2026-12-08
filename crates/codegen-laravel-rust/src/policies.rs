use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{LaravelProject, PolicyDef};

use crate::naming::{sanitize_ident, to_snake_case};

pub fn generate_policies(project: &LaravelProject) -> (Vec<(PathBuf, String)>, bool) {
    let valid_models: BTreeSet<&str> = project.models.iter().map(|m| m.name.as_str()).collect();
    if project.policies.is_empty() || !valid_models.contains("User") {
        return (Vec::new(), false);
    }

    let mut files = Vec::new();
    let mut mod_rs = String::new();
    let mut seen_mods = BTreeSet::new();

    for policy in &project.policies {
        let base_mod = to_snake_case(&policy.name);
        let mut mod_name = base_mod.clone();
        let mut suffix = 2;
        while !seen_mods.insert(mod_name.clone()) {
            mod_name = format!("{base_mod}_{suffix}");
            suffix += 1;
        }
        let _ = writeln!(mod_rs, "pub mod {mod_name};");
        let _ = writeln!(mod_rs, "pub use {mod_name}::{};", policy.name);
        files.push((
            PathBuf::from(format!("src/policies/{mod_name}.rs")),
            render_policy(policy, &valid_models),
        ));
    }

    files.push((PathBuf::from("src/policies/mod.rs"), mod_rs));
    (files, true)
}

fn render_policy(policy: &PolicyDef, valid_models: &BTreeSet<&str>) -> String {
    let has_before = policy.abilities.iter().any(|a| a.is_before);
    let non_before: Vec<_> = policy.abilities.iter().filter(|a| !a.is_before).collect();

    let mut used_models = BTreeSet::new();
    let mut method_blocks = Vec::new();

    if !non_before.is_empty() {
        used_models.insert("User");
        if has_before {
            method_blocks.push(
                "    fn before(_user: &User, _ability: &str) -> Option<bool> {\n        None\n    }"
                    .to_string(),
            );
        }

        let mut seen_fns = BTreeSet::new();
        seen_fns.insert("before".to_string());

        for ability in non_before {
            let base_fn = sanitize_ident(&to_snake_case(&ability.name));
            let mut fn_name = base_fn.clone();
            let mut suffix = 2;
            while !seen_fns.insert(fn_name.clone()) {
                fn_name = format!("{base_fn}_{suffix}");
                suffix += 1;
            }

            let target = ability
                .accepts_model
                .then(|| {
                    ability
                        .target_model
                        .as_deref()
                        .or(policy.target_model.as_deref())
                })
                .flatten()
                .filter(|m| valid_models.contains(*m));

            let sig = if let Some(target_model) = target {
                used_models.insert(target_model);
                format!(
                    "    pub fn {fn_name}(_user: &User, _model: &{target_model}) -> bool {{\n        false\n    }}"
                )
            } else {
                format!("    pub fn {fn_name}(_user: &User) -> bool {{\n        false\n    }}")
            };
            method_blocks.push(sig);
        }
    }

    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", policy.file_path);

    if !method_blocks.is_empty() {
        let _ = writeln!(out, "use laravel::auth::policy;");
        let models: Vec<_> = used_models.into_iter().collect();
        if models.len() == 1 {
            let _ = writeln!(out, "use crate::models::{};", models[0]);
        } else {
            let _ = writeln!(out, "use crate::models::{{{}}};", models.join(", "));
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "// TODO(migrate): port authorization rules from {}",
        policy.file_path
    );
    let _ = writeln!(out, "pub struct {};", policy.name);

    if !method_blocks.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "#[policy]");
        let _ = writeln!(out, "impl {} {{", policy.name);
        for (i, block) in method_blocks.iter().enumerate() {
            if i > 0 {
                let _ = writeln!(out);
            }
            let _ = writeln!(out, "{block}");
        }
        let _ = writeln!(out, "}}");
    }

    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use larust_migrate_ir::{EloquentModel, LaravelProject, PolicyAbilityDef, PolicyDef};

    use super::generate_policies;

    #[test]
    fn generates_policy_module_with_before_and_model_abilities() {
        let project = LaravelProject {
            root_path: ".".to_string(),
            name: Some("acme/app".to_string()),
            php_version: None,
            laravel_version: None,
            packages: vec![],
            migrations: vec![],
            models: vec![
                EloquentModel {
                    name: "User".to_string(),
                    file_path: "app/Models/User.php".to_string(),
                    table_name: Some("users".to_string()),
                    fillable: vec![],
                    casts: BTreeMap::new(),
                    relations: vec![],
                },
                EloquentModel {
                    name: "Cell".to_string(),
                    file_path: "app/Models/Cell.php".to_string(),
                    table_name: Some("cells".to_string()),
                    fillable: vec![],
                    casts: BTreeMap::new(),
                    relations: vec![],
                },
            ],
            routes: vec![],
            form_requests: vec![],
            controllers: vec![],
            middleware: vec![],
            policies: vec![PolicyDef {
                name: "CellPolicy".to_string(),
                file_path: "app/Policies/CellPolicy.php".to_string(),
                target_model: Some("Cell".to_string()),
                abilities: vec![
                    PolicyAbilityDef {
                        name: "before".to_string(),
                        accepts_model: false,
                        target_model: None,
                        is_before: true,
                        source_snippet: None,
                    },
                    PolicyAbilityDef {
                        name: "viewAny".to_string(),
                        accepts_model: false,
                        target_model: None,
                        is_before: false,
                        source_snippet: None,
                    },
                    PolicyAbilityDef {
                        name: "update".to_string(),
                        accepts_model: true,
                        target_model: Some("Cell".to_string()),
                        is_before: false,
                        source_snippet: None,
                    },
                ],
            }],
            blade_views: vec![],
            diagnostics: vec![],
        };

        let (files, emitted) = generate_policies(&project);
        assert!(emitted);
        let cell_policy = files
            .iter()
            .find(|(p, _)| p.ends_with("cell_policy.rs"))
            .map(|(_, c)| c.as_str())
            .expect("cell_policy.rs");

        assert!(cell_policy.contains("use laravel::auth::policy;"));
        assert!(cell_policy.contains("use crate::models::{Cell, User};"));
        assert!(cell_policy.contains("#[policy]"));
        assert!(cell_policy.contains("fn before(_user: &User, _ability: &str) -> Option<bool>"));
        assert!(cell_policy.contains("pub fn view_any(_user: &User) -> bool"));
        assert!(cell_policy.contains("pub fn update(_user: &User, _model: &Cell) -> bool"));
    }
}
