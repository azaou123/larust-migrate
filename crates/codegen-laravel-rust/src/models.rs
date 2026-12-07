use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{ColumnDef, EloquentModel, LaravelProject, ModelRelation, RelationKind};

use crate::naming::{naive_pluralize, sanitize_ident, to_snake_case};

pub fn generate_models(project: &LaravelProject) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    let mut mod_rs = String::new();

    for model in &project.models {
        let mod_name = to_snake_case(&model.name);
        let _ = writeln!(mod_rs, "pub mod {mod_name};");
        let _ = writeln!(mod_rs, "pub use {mod_name}::{};", model.name);
        files.push((
            PathBuf::from(format!("src/models/{mod_name}.rs")),
            render_model(model, project),
        ));
    }

    if project.models.is_empty() {
        let _ = writeln!(mod_rs, "// No Eloquent models discovered.");
    }

    files.push((PathBuf::from("src/models/mod.rs"), mod_rs));
    files
}

fn render_model(model: &EloquentModel, project: &LaravelProject) -> String {
    let expected_table = model
        .table_name
        .clone()
        .unwrap_or_else(|| naive_pluralize(&to_snake_case(&model.name)));

    let matching_migration = project
        .migrations
        .iter()
        .find(|m| m.table_name.as_deref() == Some(expected_table.as_str()));

    let columns = build_model_columns(model, matching_migration.map(|m| m.columns.as_slice()));

    let uses_timestamp = columns.iter().any(|c| c.rust_type.contains("Timestamp"));
    let mut model_imports = BTreeSet::new();
    model_imports.insert("model");
    let mut sibling_models = BTreeSet::new();

    for rel in &model.relations {
        match rel.kind {
            RelationKind::BelongsTo => {
                model_imports.insert("BelongsTo");
            }
            RelationKind::HasMany => {
                model_imports.insert("HasMany");
            }
            RelationKind::HasOne => {
                model_imports.insert("HasOne");
            }
            RelationKind::BelongsToMany => {
                model_imports.insert("BelongsToMany");
            }
            RelationKind::MorphTo | RelationKind::MorphMany | RelationKind::Other => {}
        }
        if rel.target_model != model.name
            && project.models.iter().any(|m| m.name == rel.target_model)
        {
            sibling_models.insert(rel.target_model.as_str());
        }
    }

    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", model.file_path);

    let model_import_list: Vec<_> = model_imports.into_iter().collect();
    let _ = writeln!(
        out,
        "use laravel::model::{{{}}};",
        model_import_list.join(", ")
    );
    if uses_timestamp {
        let _ = writeln!(out, "use laravel::time::Timestamp;");
    }
    if !sibling_models.is_empty() {
        let siblings: Vec<_> = sibling_models.into_iter().collect();
        if siblings.len() == 1 {
            let _ = writeln!(out, "use crate::models::{};", siblings[0]);
        } else {
            let _ = writeln!(out, "use crate::models::{{{}}};", siblings.join(", "));
        }
    }

    let _ = writeln!(out);
    if let Some(table) = &model.table_name {
        let default_inferred = naive_pluralize(&to_snake_case(&model.name));
        if table != &default_inferred {
            let _ = writeln!(out, "#[model(table = {table:?})]");
        } else {
            let _ = writeln!(out, "#[model]");
        }
    } else {
        let _ = writeln!(out, "#[model]");
    }
    let _ = writeln!(out, "pub struct {} {{", model.name);

    for col in &columns {
        if col.has_default {
            let _ = writeln!(out, "    #[default]");
        }
        if let Some(orig) = &col.column_rename {
            let _ = writeln!(out, "    #[column({orig:?})]");
        }
        let _ = writeln!(out, "    pub {}: {},", col.rust_name, col.rust_type);
    }

    if !model.relations.is_empty() {
        let _ = writeln!(out);
        for rel in &model.relations {
            render_relation(&mut out, rel, project);
        }
    }

    let _ = writeln!(out, "}}");
    out
}

struct RenderedField {
    rust_name: String,
    rust_type: String,
    has_default: bool,
    column_rename: Option<String>,
}

fn build_model_columns(
    model: &EloquentModel,
    migration_cols: Option<&[ColumnDef]>,
) -> Vec<RenderedField> {
    if let Some(cols) = migration_cols {
        return cols
            .iter()
            .map(|col| {
                let rust_name = sanitize_ident(&col.name);
                let column_rename = (rust_name != col.name).then(|| col.name.clone());
                let base_type =
                    map_column_rust_type(col, model.casts.get(&col.name).map(String::as_str));
                let rust_type = if col.nullable {
                    format!("Option<{base_type}>")
                } else {
                    base_type.to_string()
                };
                RenderedField {
                    rust_name,
                    rust_type,
                    has_default: col.default_value.is_some(),
                    column_rename,
                }
            })
            .collect();
    }

    // Fallback when no matching migration exists in IR: emit `id` + `$fillable`.
    let mut fields = vec![RenderedField {
        rust_name: "id".to_string(),
        rust_type: "i64".to_string(),
        has_default: false,
        column_rename: None,
    }];
    for field in &model.fillable {
        let rust_name = sanitize_ident(field);
        let column_rename = (rust_name != *field).then(|| field.clone());
        let cast = model.casts.get(field).map(String::as_str);
        let rust_type = match cast {
            Some("boolean" | "bool") => "bool",
            Some("integer" | "int") => "i64",
            Some("datetime" | "timestamp") => "Timestamp",
            _ => "String",
        }
        .to_string();
        fields.push(RenderedField {
            rust_name,
            rust_type,
            has_default: false,
            column_rename,
        });
    }
    fields
}

fn map_column_rust_type(col: &ColumnDef, cast: Option<&str>) -> &'static str {
    if let Some(c) = cast {
        match c {
            "boolean" | "bool" => return "bool",
            "integer" | "int" => return "i64",
            "float" | "double" | "real" => return "f64",
            "datetime" | "timestamp" | "immutable_datetime" => return "Timestamp",
            _ => {}
        }
    }

    match col.column_type.as_str() {
        "bigIncrements" | "foreignId" | "foreign_id" | "bigInteger" | "big_integer"
        | "unsignedBigInteger" | "integer" | "unsignedInteger" | "smallInteger" | "tinyInteger" => {
            "i64"
        }
        "boolean" => "bool",
        "float" | "double" => "f64",
        "timestamp" | "dateTime" | "datetime" => "Timestamp",
        _ => "String",
    }
}

fn render_relation(out: &mut String, rel: &ModelRelation, project: &LaravelProject) {
    let field_name = sanitize_ident(&rel.name);
    let target_exists = project.models.iter().any(|m| m.name == rel.target_model);

    if !target_exists {
        let _ = writeln!(
            out,
            "    // TODO(migrate): target model `{}` for relation `{}` was not found in app/Models",
            rel.target_model, rel.name
        );
        return;
    }

    match rel.kind {
        RelationKind::BelongsTo => {
            if let Some(fk) = &rel.foreign_key {
                let default_fk = format!("{}_id", to_snake_case(&rel.name));
                if fk != &default_fk {
                    let _ = writeln!(out, "    #[belongs_to(foreign_key = {fk:?})]");
                } else {
                    let _ = writeln!(out, "    #[belongs_to]");
                }
            } else {
                let _ = writeln!(out, "    #[belongs_to]");
            }
            let _ = writeln!(
                out,
                "    pub {field_name}: BelongsTo<{}>,",
                rel.target_model
            );
        }
        RelationKind::HasMany => {
            if let Some(fk) = &rel.foreign_key {
                let _ = writeln!(out, "    #[has_many(foreign_key = {fk:?})]");
            } else {
                let _ = writeln!(out, "    #[has_many]");
            }
            let _ = writeln!(out, "    pub {field_name}: HasMany<{}>,", rel.target_model);
        }
        RelationKind::HasOne => {
            if let Some(fk) = &rel.foreign_key {
                let _ = writeln!(out, "    #[has_one(foreign_key = {fk:?})]");
            } else {
                let _ = writeln!(out, "    #[has_one]");
            }
            let _ = writeln!(
                out,
                "    pub {field_name}: HasOne<Option<{}>>,",
                rel.target_model
            );
        }
        RelationKind::BelongsToMany => {
            let _ = writeln!(out, "    #[belongs_to_many]");
            let _ = writeln!(
                out,
                "    pub {field_name}: BelongsToMany<{}>,",
                rel.target_model
            );
        }
        RelationKind::MorphTo | RelationKind::MorphMany | RelationKind::Other => {
            let _ = writeln!(
                out,
                "    // TODO(migrate): polymorphic/custom relation `{}` -> `{}`",
                rel.name, rel.target_model
            );
        }
    }
}
