use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{ColumnDef, LaravelProject, MigrationFile, SchemaOpKind, SchemaOperation};

use crate::naming::to_snake_case;

pub fn generate_migrations(project: &LaravelProject) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();

    for mig in &project.migrations {
        let stem = PathBuf::from(&mig.file_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(to_snake_case)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "migration".to_string());

        let rel_out = PathBuf::from(format!("database/migrations/{stem}.rs"));
        files.push((rel_out, render_migration(mig)));
    }

    files
}

fn render_migration(mig: &MigrationFile) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", mig.file_path);
    if mig.has_raw_sql {
        let _ = writeln!(
            out,
            "// TODO(migrate): original migration contained DB::raw(...); review generated schema"
        );
    }
    let _ = writeln!(out, "use laravel::db::AnyTransaction;");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {{"
    );

    let ops: Vec<SchemaOperation> = if !mig.operations.is_empty() {
        mig.operations.clone()
    } else if let Some(table) = &mig.table_name {
        vec![SchemaOperation {
            kind: SchemaOpKind::Create,
            table_name: table.clone(),
            columns: mig.columns.clone(),
        }]
    } else {
        vec![]
    };

    if ops.is_empty() {
        let _ = writeln!(
            out,
            "    // TODO(migrate): could not infer schema operations from {}",
            mig.file_path
        );
        let _ = writeln!(out, "    let _ = tx;");
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}");
        return out;
    }

    let op_count = ops.len();
    for (idx, op) in ops.iter().enumerate() {
        let method = match op.kind {
            SchemaOpKind::Create => "create",
            SchemaOpKind::Alter => "alter",
        };
        let lines = render_columns(&op.columns);
        let param_name = if lines.is_empty() { "_table" } else { "table" };

        let _ = writeln!(out, "    tx.schema()");
        let _ = writeln!(
            out,
            "        .{method}({:?}, |{param_name}| {{",
            op.table_name
        );
        for line in lines {
            let _ = writeln!(out, "            {line}");
        }
        let _ = writeln!(out, "        }})");
        if idx + 1 < op_count {
            let _ = writeln!(out, "        .await?;");
        } else {
            let _ = writeln!(out, "        .await");
        }
    }

    let _ = writeln!(out, "}}");
    out
}

fn render_columns(columns: &[ColumnDef]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut i = 0;
    while i < columns.len() {
        let col = &columns[i];

        if col.name == "created_at"
            && col.column_type == "timestamp"
            && columns
                .get(i + 1)
                .is_some_and(|next| next.name == "updated_at" && next.column_type == "timestamp")
        {
            lines.push("table.timestamps();".to_string());
            i += 2;
            continue;
        }

        lines.push(render_column(col));
        i += 1;
    }
    lines
}

fn render_column(col: &ColumnDef) -> String {
    if col.column_type == "bigIncrements" && col.name == "id" {
        return "table.id();".to_string();
    }
    if col.column_type == "rememberToken" {
        return "table.remember_token();".to_string();
    }
    if col.column_type == "softDeletes" {
        return "table.soft_deletes();".to_string();
    }

    if col.column_type == "decimal" {
        let total = col.precision.unwrap_or(8);
        let places = col.scale.unwrap_or(2);
        let mut chain = format!("table.decimal({:?}, {total}, {places})", col.name);
        append_modifiers(&mut chain, col, false);
        chain.push(';');
        return chain;
    }

    if col.column_type == "enum" || col.column_type == "set" {
        let vals = if col.enum_values.is_empty() {
            "[\"default\"]".to_string()
        } else {
            let quoted: Vec<_> = col.enum_values.iter().map(|v| format!("{v:?}")).collect();
            format!("[{}]", quoted.join(", "))
        };
        let method = if col.column_type == "set" {
            "set"
        } else {
            "enumeration"
        };
        let mut chain = format!("table.{method}({:?}, {vals})", col.name);
        append_modifiers(&mut chain, col, false);
        chain.push(';');
        return chain;
    }

    let (method, is_int, todo_comment) = match col.column_type.as_str() {
        "foreignId" | "foreign_id" => ("foreign_id", false, None),
        "foreignUuid" | "foreign_uuid" => ("foreign_uuid", false, None),
        "foreignUlid" | "foreign_ulid" => ("foreign_ulid", false, None),
        "bigIncrements" => ("big_increments", true, None),
        "increments" => ("increments", true, None),
        "bigInteger" | "big_integer" => ("big_integer", true, None),
        "integer" => ("integer", true, None),
        "mediumInteger" | "medium_integer" => ("medium_integer", true, None),
        "smallInteger" | "small_integer" => ("small_integer", true, None),
        "tinyInteger" | "tiny_integer" => ("tiny_integer", true, None),
        "char" => ("char", false, None),
        "string" => ("string", false, None),
        "tinyText" | "tiny_text" => ("tiny_text", false, None),
        "text" => ("text", false, None),
        "mediumText" | "medium_text" => ("medium_text", false, None),
        "longText" | "long_text" => ("long_text", false, None),
        "boolean" => ("boolean", false, None),
        "float" => ("float", false, None),
        "double" => ("double", false, None),
        "timestamp" => ("timestamp", false, None),
        "dateTime" | "datetime" => ("date_time", false, None),
        "date" => ("date", false, None),
        "time" => ("time", false, None),
        "year" => ("year", false, None),
        "binary" => ("binary", false, None),
        "json" => ("json", false, None),
        "jsonb" => ("jsonb", false, None),
        "uuid" => ("uuid", false, None),
        "ulid" => ("ulid", false, None),
        "ipAddress" | "ip_address" => ("ip_address", false, None),
        "macAddress" | "mac_address" => ("mac_address", false, None),
        other => (
            "string",
            false,
            Some(format!(
                " // TODO(migrate): verify column type '{other}' from PHP migration"
            )),
        ),
    };

    let mut chain = format!("table.{method}({:?})", col.name);
    append_modifiers(&mut chain, col, is_int);
    chain.push(';');
    if let Some(comment) = todo_comment {
        chain.push_str(&comment);
    }
    chain
}

fn append_modifiers(chain: &mut String, col: &ColumnDef, is_int: bool) {
    if is_int && col.unsigned {
        chain.push_str(".unsigned()");
    }
    // `.nullable()` and column modifiers MUST precede `.constrained()`, because `.constrained()`
    // transitions the builder to `&mut ForeignKeyDefinition`.
    if col.nullable {
        chain.push_str(".nullable()");
    }
    if col.unique {
        chain.push_str(".unique()");
    }
    if let Some(default) = &col.default_value {
        let formatted_default = match default.parse::<i64>() {
            Ok(n) if i32::try_from(n).is_err() => format!("{n}_i64"),
            _ => default.clone(),
        };
        chain.push_str(&format!(".default({formatted_default})"));
    }
    if col.is_change {
        chain.push_str(".change()");
    }
    if col.constrained && !col.is_change {
        chain.push_str(".constrained()");
    }
}

#[cfg(test)]
mod tests {
    use larust_migrate_ir::ColumnDef;

    use super::render_column;

    #[test]
    fn renders_large_int_default_and_nullable_before_constrained() {
        let big = ColumnDef {
            name: "storage_limit".to_string(),
            column_type: "bigInteger".to_string(),
            nullable: false,
            unique: false,
            constrained: false,
            default_value: Some("5368709120".to_string()),
            unsigned: true,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: false,
        };
        assert_eq!(
            render_column(&big),
            r#"table.big_integer("storage_limit").unsigned().default(5368709120_i64);"#
        );

        let fk = ColumnDef {
            name: "cell_id".to_string(),
            column_type: "foreignId".to_string(),
            nullable: true,
            unique: false,
            constrained: true,
            default_value: None,
            unsigned: false,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: false,
        };
        assert_eq!(
            render_column(&fk),
            r#"table.foreign_id("cell_id").nullable().constrained();"#
        );

        let changed = ColumnDef {
            name: "cell_id".to_string(),
            column_type: "foreignId".to_string(),
            nullable: true,
            unique: false,
            constrained: false,
            default_value: None,
            unsigned: false,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: true,
        };
        assert_eq!(
            render_column(&changed),
            r#"table.foreign_id("cell_id").nullable().change();"#
        );
    }
}
