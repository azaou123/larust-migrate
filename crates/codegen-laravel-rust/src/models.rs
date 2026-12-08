use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{
    ColumnDef, EloquentModel, LaravelProject, ModelRelation, RelationKind, SchemaOperation,
};

use crate::naming::{naive_pluralize, sanitize_ident, to_snake_case};

pub(crate) struct ModelSchemaInfo {
    pub(crate) columns: Vec<RenderedField>,
    pub(crate) emitted_relations: BTreeMap<String, String>,
}

pub(crate) fn collect_model_schemas(project: &LaravelProject) -> BTreeMap<String, ModelSchemaInfo> {
    let table_columns = collect_table_columns(project);
    let mut schemas = BTreeMap::new();

    for model in &project.models {
        let expected_table = expected_table_for_model(model);
        let migration_cols = table_columns.get(&expected_table).map(Vec::as_slice);
        let columns = build_model_columns(model, migration_cols);
        let mut emitted_relations = BTreeMap::new();
        for rel in &model.relations {
            if matches!(
                plan_relation(model, rel, &columns, project, &table_columns),
                PlannedRelation::Emit { .. }
            ) {
                emitted_relations.insert(rel.name.clone(), sanitize_ident(&rel.name));
            }
        }
        schemas.insert(
            model.name.clone(),
            ModelSchemaInfo {
                columns,
                emitted_relations,
            },
        );
    }

    schemas
}

fn has_authenticatable_columns(columns: &[RenderedField]) -> bool {
    let has_id = columns.iter().any(|c| c.raw_name == "id");
    let has_email = columns
        .iter()
        .any(|c| c.raw_name == "email" && !c.nullable && c.base_type == "String");
    let has_password = columns
        .iter()
        .any(|c| c.raw_name == "password" && !c.nullable && c.base_type == "String");
    let has_remember = columns
        .iter()
        .any(|c| c.raw_name == "remember_token" && c.nullable && c.base_type == "String");
    has_id && has_email && has_password && has_remember
}

fn has_email_verified_column(columns: &[RenderedField]) -> bool {
    columns
        .iter()
        .any(|c| c.raw_name == "email_verified_at" && c.nullable && c.base_type == "Timestamp")
}

pub(crate) fn user_is_authenticatable(project: &LaravelProject) -> bool {
    let Some(user_model) = project.models.iter().find(|m| m.name == "User") else {
        return false;
    };
    let table_columns = collect_table_columns(project);
    let expected_table = expected_table_for_model(user_model);
    let columns = build_model_columns(
        user_model,
        table_columns.get(&expected_table).map(Vec::as_slice),
    );
    has_authenticatable_columns(&columns)
}

pub fn generate_models(project: &LaravelProject) -> Vec<(PathBuf, String)> {
    let table_columns = collect_table_columns(project);
    let mut files = Vec::new();
    let mut mod_rs = String::new();

    for model in &project.models {
        let mod_name = to_snake_case(&model.name);
        let _ = writeln!(mod_rs, "pub mod {mod_name};");
        let _ = writeln!(mod_rs, "pub use {mod_name}::{};", model.name);
        files.push((
            PathBuf::from(format!("src/models/{mod_name}.rs")),
            render_model(model, project, &table_columns),
        ));
    }

    if project.models.is_empty() {
        let _ = writeln!(mod_rs, "// No Eloquent models discovered.");
    }

    files.push((PathBuf::from("src/models/mod.rs"), mod_rs));
    files
}

fn collect_table_columns(project: &LaravelProject) -> BTreeMap<String, Vec<ColumnDef>> {
    let mut tables: BTreeMap<String, Vec<ColumnDef>> = BTreeMap::new();

    for mig in &project.migrations {
        let ops: Vec<SchemaOperation> = if !mig.operations.is_empty() {
            mig.operations.clone()
        } else if let Some(table) = &mig.table_name {
            vec![SchemaOperation {
                kind: larust_migrate_ir::SchemaOpKind::Create,
                table_name: table.clone(),
                columns: mig.columns.clone(),
            }]
        } else {
            vec![]
        };

        for op in ops {
            let cols = tables.entry(op.table_name).or_default();
            for col in op.columns {
                if let Some(existing) = cols.iter_mut().find(|c| c.name == col.name) {
                    // Preserve original type if alter re-specified; update nullable/default/unique.
                    existing.nullable = col.nullable;
                    if col.default_value.is_some() {
                        existing.default_value = col.default_value.clone();
                    }
                    if col.unique {
                        existing.unique = true;
                    }
                    if col.constrained {
                        existing.constrained = true;
                    }
                } else {
                    cols.push(col);
                }
            }
        }
    }

    tables
}

fn expected_table_for_model(model: &EloquentModel) -> String {
    model
        .table_name
        .clone()
        .unwrap_or_else(|| naive_pluralize(&to_snake_case(&model.name)))
}

fn render_model(
    model: &EloquentModel,
    project: &LaravelProject,
    table_columns: &BTreeMap<String, Vec<ColumnDef>>,
) -> String {
    let expected_table = expected_table_for_model(model);
    let migration_cols = table_columns.get(&expected_table).map(Vec::as_slice);
    let columns = build_model_columns(model, migration_cols);

    let mut model_imports = BTreeSet::new();
    model_imports.insert("model");
    let mut sibling_models = BTreeSet::new();
    let mut rendered_relations = Vec::new();

    for rel in &model.relations {
        match plan_relation(model, rel, &columns, project, table_columns) {
            PlannedRelation::Emit {
                import_type,
                target_model,
                lines,
            } => {
                if let Some(imp) = import_type {
                    model_imports.insert(imp);
                }
                if let Some(target) = target_model
                    && target != model.name
                {
                    sibling_models.insert(target);
                }
                rendered_relations.extend(lines);
            }
            PlannedRelation::Todo(comment) => {
                rendered_relations.push(comment);
            }
        }
    }

    let uses_timestamp = columns.iter().any(|c| c.rust_type.contains("Timestamp"));
    let uses_decimal = columns.iter().any(|c| c.rust_type.contains("Decimal"));
    let uses_civil = columns
        .iter()
        .any(|c| c.rust_type.contains("civil::Date") || c.rust_type.contains("civil::Time"));
    let uses_json_value = columns
        .iter()
        .any(|c| c.rust_type.contains("serde_json::Value"));
    let uses_ip_addr = columns.iter().any(|c| c.rust_type.contains("IpAddr"));
    let is_auth_user = model.name == "User" && has_authenticatable_columns(&columns);
    let has_verify_email = is_auth_user && has_email_verified_column(&columns);

    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", model.file_path);

    if is_auth_user {
        if has_verify_email {
            let _ = writeln!(
                out,
                "use laravel::auth::{{Authenticatable, MustVerifyEmail, RememberToken}};"
            );
        } else {
            let _ = writeln!(
                out,
                "use laravel::auth::{{Authenticatable, RememberToken}};"
            );
        }
        let _ = writeln!(out, "use laravel::hash::PasswordHash;");
    }

    let model_import_list: Vec<_> = model_imports.into_iter().collect();
    let _ = writeln!(
        out,
        "use laravel::model::{{{}}};",
        model_import_list.join(", ")
    );
    if uses_decimal {
        let _ = writeln!(out, "use laravel::numeric::Decimal;");
    }
    if uses_timestamp {
        let _ = writeln!(out, "use laravel::time::Timestamp;");
    }
    if uses_civil {
        let _ = writeln!(out, "use laravel::time::civil;");
    }
    if uses_ip_addr {
        let _ = writeln!(out, "use std::net::IpAddr;");
    }
    let _ = uses_json_value; // Referenced with full path `serde_json::Value`.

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
    if is_auth_user {
        if has_verify_email {
            let _ = writeln!(out, "#[derive(Authenticatable, MustVerifyEmail)]");
        } else {
            let _ = writeln!(out, "#[derive(Authenticatable)]");
        }
    }
    let _ = writeln!(out, "pub struct {} {{", model.name);

    for col in &columns {
        if col.has_default {
            let _ = writeln!(out, "    #[default]");
        }
        if let Some(orig) = &col.column_rename {
            let _ = writeln!(out, "    #[column({orig:?})]");
        }
        if is_auth_user && col.raw_name == "password" {
            let _ = writeln!(out, "    #[serde(skip)]");
            let _ = writeln!(out, "    pub {}: PasswordHash,", col.rust_name);
        } else if is_auth_user && col.raw_name == "remember_token" {
            let _ = writeln!(out, "    #[serde(skip)]");
            let _ = writeln!(out, "    pub {}: Option<RememberToken>,", col.rust_name);
        } else {
            let _ = writeln!(out, "    pub {}: {},", col.rust_name, col.rust_type);
        }
    }

    if !rendered_relations.is_empty() {
        let _ = writeln!(out);
        for line in rendered_relations {
            let _ = writeln!(out, "{line}");
        }
    }

    let _ = writeln!(out, "}}");
    out
}

pub(crate) struct RenderedField {
    pub(crate) raw_name: String,
    pub(crate) rust_name: String,
    pub(crate) base_type: String,
    pub(crate) rust_type: String,
    pub(crate) nullable: bool,
    pub(crate) has_default: bool,
    pub(crate) column_rename: Option<String>,
}

fn build_model_columns(
    model: &EloquentModel,
    migration_cols: Option<&[ColumnDef]>,
) -> Vec<RenderedField> {
    if let Some(cols) = migration_cols {
        return cols
            .iter()
            .map(|col| {
                let mut rust_name = sanitize_ident(&col.name);
                if matches!(
                    rust_name.as_str(),
                    "query" | "find" | "create" | "update" | "delete" | "all"
                ) {
                    rust_name = format!("{rust_name}_col");
                }
                let column_rename = (rust_name != col.name).then(|| col.name.clone());
                let base_type =
                    map_column_rust_type(col, model.casts.get(&col.name).map(String::as_str))
                        .to_string();
                let rust_type = if col.nullable {
                    format!("Option<{base_type}>")
                } else {
                    base_type.clone()
                };
                RenderedField {
                    raw_name: col.name.clone(),
                    rust_name,
                    base_type,
                    rust_type,
                    nullable: col.nullable,
                    has_default: col.default_value.is_some(),
                    column_rename,
                }
            })
            .collect();
    }

    let mut seen = BTreeSet::new();
    let mut fields = vec![RenderedField {
        raw_name: "id".to_string(),
        rust_name: "id".to_string(),
        base_type: "i64".to_string(),
        rust_type: "i64".to_string(),
        nullable: false,
        has_default: false,
        column_rename: None,
    }];
    seen.insert("id".to_string());

    for field in &model.fillable {
        if !seen.insert(field.clone()) {
            continue;
        }
        let rust_name = sanitize_ident(field);
        let column_rename = (rust_name != *field).then(|| field.clone());
        let cast = model.casts.get(field).map(String::as_str);
        let base_type = match cast {
            Some("boolean" | "bool") => "bool",
            Some("integer" | "int") => "i64",
            Some("datetime" | "timestamp") => "Timestamp",
            Some("date") => "civil::Date",
            Some("decimal") => "Decimal",
            Some("array" | "json") => "serde_json::Value",
            _ => "String",
        }
        .to_string();
        fields.push(RenderedField {
            raw_name: field.clone(),
            rust_name,
            base_type: base_type.clone(),
            rust_type: base_type,
            nullable: false,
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
            "decimal" => return "Decimal",
            "datetime" | "timestamp" | "immutable_datetime" => return "Timestamp",
            "date" | "immutable_date" => return "civil::Date",
            "array" | "json" => return "serde_json::Value",
            _ => {}
        }
    }

    match col.column_type.as_str() {
        "bigIncrements" | "increments" | "foreignId" | "foreign_id" | "bigInteger"
        | "big_integer" | "integer" | "mediumInteger" | "medium_integer" | "smallInteger"
        | "small_integer" | "tinyInteger" | "tiny_integer" | "year" => "i64",
        "boolean" => "bool",
        "float" | "double" => "f64",
        "decimal" => "Decimal",
        "timestamp" | "softDeletes" | "dateTime" | "datetime" => "Timestamp",
        "date" => "civil::Date",
        "time" => "civil::Time",
        "json" | "jsonb" => "serde_json::Value",
        "ipAddress" | "ip_address" => "IpAddr",
        _ => "String",
    }
}

enum PlannedRelation {
    Emit {
        import_type: Option<&'static str>,
        target_model: Option<String>,
        lines: Vec<String>,
    },
    Todo(String),
}

fn plan_relation(
    owner: &EloquentModel,
    rel: &ModelRelation,
    owner_columns: &[RenderedField],
    project: &LaravelProject,
    table_columns: &BTreeMap<String, Vec<ColumnDef>>,
) -> PlannedRelation {
    let field_name = sanitize_ident(&rel.name);
    let Some(target) = project.models.iter().find(|m| m.name == rel.target_model) else {
        return PlannedRelation::Todo(format!(
            "    // TODO(migrate): target model `{}` for relation `{}` was not found in app/Models",
            rel.target_model, rel.name
        ));
    };

    match rel.kind {
        RelationKind::BelongsTo => {
            let expected_fk = rel
                .foreign_key
                .clone()
                .unwrap_or_else(|| format!("{}_id", to_snake_case(&rel.name)));
            let Some(fk_col) = owner_columns.iter().find(|c| c.raw_name == expected_fk) else {
                return PlannedRelation::Todo(format!(
                    "    // TODO(migrate): belongs_to `{}` requires foreign key `{expected_fk}` on `{}`",
                    rel.name, owner.name
                ));
            };

            let default_fk = format!("{}_id", to_snake_case(&rel.name));
            let attr = if expected_fk != default_fk {
                format!("    #[belongs_to(foreign_key = {expected_fk:?})]")
            } else {
                "    #[belongs_to]".to_string()
            };
            let ty = if fk_col.nullable {
                format!("BelongsTo<Option<{}>>", rel.target_model)
            } else {
                format!("BelongsTo<{}>", rel.target_model)
            };
            PlannedRelation::Emit {
                import_type: Some("BelongsTo"),
                target_model: Some(rel.target_model.clone()),
                lines: vec![attr, format!("    pub {field_name}: {ty},")],
            }
        }
        RelationKind::HasMany | RelationKind::HasOne => {
            let expected_fk = rel
                .foreign_key
                .clone()
                .unwrap_or_else(|| format!("{}_id", to_snake_case(&owner.name)));
            let target_table = expected_table_for_model(target);
            let target_cols =
                build_model_columns(target, table_columns.get(&target_table).map(Vec::as_slice));
            if !target_cols.iter().any(|c| c.raw_name == expected_fk) {
                return PlannedRelation::Todo(format!(
                    "    // TODO(migrate): relation `{}` expects `{expected_fk}` on `{}`",
                    rel.name, rel.target_model
                ));
            }

            let is_has_many = rel.kind == RelationKind::HasMany;
            let default_fk = format!("{}_id", to_snake_case(&owner.name));
            let macro_name = if is_has_many { "has_many" } else { "has_one" };
            let attr = if expected_fk != default_fk {
                format!("    #[{macro_name}(foreign_key = {expected_fk:?})]")
            } else {
                format!("    #[{macro_name}]")
            };
            let (import_type, ty) = if is_has_many {
                ("HasMany", format!("HasMany<{}>", rel.target_model))
            } else {
                ("HasOne", format!("HasOne<Option<{}>>", rel.target_model))
            };
            PlannedRelation::Emit {
                import_type: Some(import_type),
                target_model: Some(rel.target_model.clone()),
                lines: vec![attr, format!("    pub {field_name}: {ty},")],
            }
        }
        RelationKind::BelongsToMany => PlannedRelation::Todo(format!(
            "    // TODO(migrate): verify pivot table for belongs_to_many `{}` -> `{}`",
            rel.name, rel.target_model
        )),
        RelationKind::MorphTo | RelationKind::MorphMany | RelationKind::Other => {
            PlannedRelation::Todo(format!(
                "    // TODO(migrate): polymorphic/custom relation `{}` -> `{}`",
                rel.name, rel.target_model
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use larust_migrate_ir::{
        ColumnDef, EloquentModel, LaravelProject, MigrationFile, SchemaOpKind, SchemaOperation,
    };

    use super::{generate_models, user_is_authenticatable};

    fn col(name: &str, col_type: &str, nullable: bool) -> ColumnDef {
        ColumnDef {
            name: name.to_string(),
            column_type: col_type.to_string(),
            nullable,
            unique: false,
            constrained: false,
            default_value: None,
            unsigned: false,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: false,
        }
    }

    #[test]
    fn emits_authenticatable_and_must_verify_email_when_user_has_required_columns() {
        let mut project = LaravelProject {
            root_path: ".".to_string(),
            name: Some("acme/app".to_string()),
            php_version: None,
            laravel_version: None,
            packages: vec![],
            migrations: vec![MigrationFile {
                file_path: "database/migrations/create_users_table.php".to_string(),
                table_name: Some("users".to_string()),
                columns: vec![],
                has_raw_sql: false,
                operations: vec![SchemaOperation {
                    kind: SchemaOpKind::Create,
                    table_name: "users".to_string(),
                    columns: vec![
                        col("id", "bigIncrements", false),
                        col("email", "string", false),
                        col("email_verified_at", "timestamp", true),
                        col("password", "string", false),
                        col("remember_token", "rememberToken", true),
                    ],
                }],
            }],
            models: vec![EloquentModel {
                name: "User".to_string(),
                file_path: "app/Models/User.php".to_string(),
                table_name: Some("users".to_string()),
                fillable: vec![],
                casts: BTreeMap::new(),
                relations: vec![],
            }],
            routes: vec![],
            form_requests: vec![],
            controllers: vec![],
            middleware: vec![],
            policies: vec![],
            blade_views: vec![],
            diagnostics: vec![],
        };

        assert!(user_is_authenticatable(&project));
        let files = generate_models(&project);
        let user_rs = files
            .iter()
            .find(|(p, _)| p.ends_with("user.rs"))
            .map(|(_, c)| c.as_str())
            .expect("user.rs");
        assert!(user_rs.contains("#[derive(Authenticatable, MustVerifyEmail)]"));
        assert!(user_rs.contains("#[serde(skip)]\n    pub password: PasswordHash,"));
        assert!(user_rs.contains("#[serde(skip)]\n    pub remember_token: Option<RememberToken>,"));

        // Removing remember_token falls back cleanly to a plain model.
        project.migrations[0].operations[0].columns.pop();
        assert!(!user_is_authenticatable(&project));
        let files_plain = generate_models(&project);
        let user_plain = files_plain
            .iter()
            .find(|(p, _)| p.ends_with("user.rs"))
            .map(|(_, c)| c.as_str())
            .expect("user.rs");
        assert!(!user_plain.contains("Authenticatable"));
    }
}
