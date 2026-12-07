use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{ColumnDef, LaravelProject, MigrationFile};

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

    let table = mig.table_name.as_deref().unwrap_or("unknown_table");
    if mig.table_name.is_none() {
        let _ = writeln!(
            out,
            "    // TODO(migrate): could not infer table name from {}",
            mig.file_path
        );
    }

    let _ = writeln!(out, "    tx.schema()");
    let _ = writeln!(out, "        .create({table:?}, |table| {{");

    let mut i = 0;
    while i < mig.columns.len() {
        let col = &mig.columns[i];

        // Collapse adjacent created_at + updated_at timestamp columns into `table.timestamps();`.
        if col.name == "created_at"
            && col.column_type == "timestamp"
            && mig
                .columns
                .get(i + 1)
                .is_some_and(|next| next.name == "updated_at" && next.column_type == "timestamp")
        {
            let _ = writeln!(out, "            table.timestamps();");
            i += 2;
            continue;
        }

        let _ = writeln!(out, "            {}", render_column(col));
        i += 1;
    }

    let _ = writeln!(out, "        }})");
    let _ = writeln!(out, "        .await");
    let _ = writeln!(out, "}}");

    out
}

fn render_column(col: &ColumnDef) -> String {
    if col.column_type == "bigIncrements" && col.name == "id" {
        return "table.id();".to_string();
    }

    let (method, todo_comment) = match col.column_type.as_str() {
        "foreignId" | "foreign_id" => ("foreign_id", None),
        "bigIncrements" => ("big_increments", None),
        "bigInteger" | "big_integer" => ("big_integer", None),
        "unsignedBigInteger" => ("unsigned_big_integer", None),
        "unsignedInteger" => ("unsigned_integer", None),
        "string" => ("string", None),
        "text" => ("text", None),
        "mediumText" => ("medium_text", None),
        "longText" => ("long_text", None),
        "boolean" => ("boolean", None),
        "integer" => ("integer", None),
        "smallInteger" => ("small_integer", None),
        "tinyInteger" => ("tiny_integer", None),
        "float" => ("float", None),
        "double" => ("double", None),
        "decimal" => ("decimal", None),
        "timestamp" => ("timestamp", None),
        "dateTime" | "datetime" => ("date_time", None),
        "date" => ("date", None),
        "time" => ("time", None),
        "json" => ("json", None),
        "jsonb" => ("jsonb", None),
        "uuid" => ("uuid", None),
        "ulid" => ("ulid", None),
        other => (
            "string",
            Some(format!(
                " // TODO(migrate): verify column type '{other}' from PHP migration"
            )),
        ),
    };

    let mut chain = format!("table.{method}({:?})", col.name);
    if col.constrained {
        chain.push_str(".constrained()");
    }
    if col.nullable {
        chain.push_str(".nullable()");
    }
    if col.unique {
        chain.push_str(".unique()");
    }
    if let Some(default) = &col.default_value {
        chain.push_str(&format!(".default({default})"));
    }
    chain.push(';');
    if let Some(comment) = todo_comment {
        chain.push_str(&comment);
    }
    chain
}
