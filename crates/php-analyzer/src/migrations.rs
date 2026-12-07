use std::path::Path;

use larust_migrate_ir::{
    ColumnDef, DiagnosticSeverity, MigrationDiagnostic, MigrationFile, SchemaOpKind,
    SchemaOperation,
};
use mago_syntax::cst::{Argument, Block, Call, Expression, MethodBody, Program};
use mago_syntax::walker::MutWalker;

use crate::ast::{
    bytes_to_string, expr_to_class_name, expr_to_literal_display, expr_to_string_literal,
    expr_to_u32, extract_string_array, find_db_raw_lines, member_selector_name, parse_php_file,
    variable_name,
};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_migrations(
    root: &Path,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<MigrationFile>, AnalyzerError> {
    let dir = root.join("database/migrations");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut migrations = Vec::new();
    for full_path in collect_php_files(&dir)? {
        let rel = relative_path(root, &full_path);
        let arena = mago_allocator::LocalArena::new();
        let (file, program) = parse_php_file(&arena, &rel, &full_path)?;

        for err in program.errors {
            diagnostics.push(MigrationDiagnostic {
                severity: DiagnosticSeverity::Blocker,
                category: "parse_error".to_string(),
                message: format!("PHP parse error: {err}"),
                file_path: rel.clone(),
                line: None,
            });
        }

        let raw_lines = find_db_raw_lines(&file, program);
        let has_raw_sql = !raw_lines.is_empty();
        for line in raw_lines {
            diagnostics.push(MigrationDiagnostic {
                severity: DiagnosticSeverity::Warning,
                category: "raw_sql".to_string(),
                message: "DB::raw() / DB::statement() call inside migration requires manual review"
                    .to_string(),
                file_path: rel.clone(),
                line: Some(line),
            });
        }

        let operations = extract_migration_operations(program);
        let table_name = operations.first().map(|op| op.table_name.clone());
        let columns = operations
            .first()
            .map(|op| op.columns.clone())
            .unwrap_or_default();

        migrations.push(MigrationFile {
            file_path: rel,
            table_name,
            columns,
            has_raw_sql,
            operations,
        });
    }

    migrations.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    Ok(migrations)
}

fn extract_migration_operations(program: &Program<'_>) -> Vec<SchemaOperation> {
    // Prefer scanning only `up()` so `down()`'s `dropIfExists` / `dropColumn` don't pollute IR.
    struct UpFinder<'ast, 'arena> {
        up_blocks: Vec<&'ast Block<'arena>>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for UpFinder<'ast, 'arena> {
        fn walk_in_method(
            &mut self,
            method: &'ast mago_syntax::cst::Method<'arena>,
            _context: &mut (),
        ) {
            if bytes_to_string(method.name.value) == "up"
                && let MethodBody::Concrete(block) = &method.body
            {
                self.up_blocks.push(block);
            }
        }
    }

    let mut up_finder = UpFinder {
        up_blocks: Vec::new(),
    };
    up_finder.walk_program(program, &mut ());

    struct SchemaVisitor {
        operations: Vec<SchemaOperation>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for SchemaVisitor {
        fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
            let Call::StaticMethod(static_call) = call else {
                return;
            };
            let Some(class_name) = expr_to_class_name(static_call.class) else {
                return;
            };
            let Some(method_name) = member_selector_name(&static_call.method) else {
                return;
            };
            let kind = match method_name.as_str() {
                "create" => SchemaOpKind::Create,
                "table" => SchemaOpKind::Alter,
                _ => return,
            };
            if class_name != "Schema" {
                return;
            }

            let args: Vec<_> = static_call.argument_list.arguments.iter().collect();
            let Some(table_name) = args.first().and_then(|a| match a {
                Argument::Positional(p) => expr_to_string_literal(p.value),
                Argument::Named(n) => expr_to_string_literal(n.value),
            }) else {
                return;
            };

            let mut columns = Vec::new();
            if let Some(Argument::Positional(pos)) = args.get(1)
                && let Expression::Closure(closure) = pos.value
            {
                let mut col_visitor = BlueprintVisitor::default();
                col_visitor.walk_block(&closure.body, &mut ());
                columns.extend(col_visitor.columns);
            }

            self.operations.push(SchemaOperation {
                kind,
                table_name,
                columns,
            });
        }
    }

    let mut visitor = SchemaVisitor {
        operations: Vec::new(),
    };
    if up_finder.up_blocks.is_empty() {
        visitor.walk_program(program, &mut ());
    } else {
        for block in up_finder.up_blocks {
            visitor.walk_block(block, &mut ());
        }
    }
    visitor.operations
}

#[derive(Default)]
struct BlueprintVisitor {
    columns: Vec<ColumnDef>,
}

impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for BlueprintVisitor {
    fn walk_in_statement_expression(
        &mut self,
        stmt: &'ast mago_syntax::cst::ExpressionStatement<'arena>,
        _context: &mut (),
    ) {
        if let Some(mut cols) = parse_blueprint_chain(stmt.expression) {
            self.columns.append(&mut cols);
        }
    }
}

fn is_non_column_blueprint_method(name: &str) -> bool {
    matches!(
        name,
        "index"
            | "unique"
            | "primary"
            | "fullText"
            | "spatialIndex"
            | "foreign"
            | "dropColumn"
            | "dropForeign"
            | "dropConstrainedForeignId"
            | "dropIndex"
            | "dropUnique"
            | "dropPrimary"
            | "dropFullText"
            | "dropSpatialIndex"
            | "renameColumn"
            | "renameIndex"
            | "dropTimestamps"
            | "dropSoftDeletes"
            | "dropRememberToken"
            | "dropMorphs"
            | "engine"
            | "charset"
            | "collation"
            | "comment"
            | "after"
    )
}

fn parse_blueprint_chain(expr: &Expression<'_>) -> Option<Vec<ColumnDef>> {
    struct ChainItem<'a> {
        method: String,
        args: Vec<&'a Argument<'a>>,
    }

    let mut chain = Vec::new();
    let mut current = expr;
    while let Expression::Call(Call::Method(mc)) = current {
        let method = member_selector_name(&mc.method)?;
        let args: Vec<_> = mc.argument_list.arguments.iter().collect();
        chain.push(ChainItem { method, args });
        current = mc.object;
    }

    let Expression::Variable(var) = current else {
        return None;
    };
    if variable_name(var).as_deref() != Some("$table") {
        return None;
    }

    chain.reverse();
    let base = chain.first()?;
    let base_method = base.method.as_str();

    if is_non_column_blueprint_method(base_method) {
        return None;
    }

    let first_arg_expr = base.args.first().map(|arg| match arg {
        Argument::Positional(p) => p.value,
        Argument::Named(n) => n.value,
    });
    let first_arg_str = first_arg_expr.and_then(expr_to_string_literal);

    if base_method == "timestamps" || base_method == "nullableTimestamps" {
        return Some(vec![
            ColumnDef {
                name: "created_at".to_string(),
                column_type: "timestamp".to_string(),
                nullable: true,
                unique: false,
                constrained: false,
                default_value: None,
                unsigned: false,
                precision: None,
                scale: None,
                enum_values: vec![],
                is_change: false,
            },
            ColumnDef {
                name: "updated_at".to_string(),
                column_type: "timestamp".to_string(),
                nullable: true,
                unique: false,
                constrained: false,
                default_value: None,
                unsigned: false,
                precision: None,
                scale: None,
                enum_values: vec![],
                is_change: false,
            },
        ]);
    }

    if base_method == "rememberToken" {
        return Some(vec![ColumnDef {
            name: "remember_token".to_string(),
            column_type: "rememberToken".to_string(),
            nullable: true,
            unique: false,
            constrained: false,
            default_value: None,
            unsigned: false,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: false,
        }]);
    }

    if base_method == "softDeletes" || base_method == "softDeletesTz" {
        let name = first_arg_str.unwrap_or_else(|| "deleted_at".to_string());
        return Some(vec![ColumnDef {
            name,
            column_type: "softDeletes".to_string(),
            nullable: true,
            unique: false,
            constrained: false,
            default_value: None,
            unsigned: false,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: false,
        }]);
    }

    if base_method == "id" {
        let name = first_arg_str.unwrap_or_else(|| "id".to_string());
        return Some(vec![ColumnDef {
            name,
            column_type: "bigIncrements".to_string(),
            nullable: false,
            unique: true,
            constrained: false,
            default_value: None,
            unsigned: false,
            precision: None,
            scale: None,
            enum_values: vec![],
            is_change: false,
        }]);
    }

    let col_name = first_arg_str?;

    let (normalized_type, mut unsigned) = match base_method {
        "unsignedBigInteger" => ("bigInteger".to_string(), true),
        "unsignedInteger" => ("integer".to_string(), true),
        "unsignedSmallInteger" => ("smallInteger".to_string(), true),
        "unsignedTinyInteger" => ("tinyInteger".to_string(), true),
        other => (other.to_string(), false),
    };

    let precision = base
        .args
        .get(1)
        .map(|arg| match arg {
            Argument::Positional(p) => p.value,
            Argument::Named(n) => n.value,
        })
        .and_then(expr_to_u32);
    let scale = base
        .args
        .get(2)
        .map(|arg| match arg {
            Argument::Positional(p) => p.value,
            Argument::Named(n) => n.value,
        })
        .and_then(expr_to_u32);

    let enum_values = if base_method == "enum" || base_method == "set" {
        base.args
            .get(1)
            .map(|arg| match arg {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            })
            .and_then(extract_string_array)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut nullable = false;
    let mut unique = false;
    let mut constrained = false;
    let mut is_change = false;
    let mut default_value = None;
    for item in chain.iter().skip(1) {
        match item.method.as_str() {
            "nullable" => {
                // `->nullable(false)` makes it non-null; `->nullable()` / `->nullable(true)` makes it nullable.
                let arg_bool = item.args.first().and_then(|arg| {
                    let expr = match arg {
                        Argument::Positional(p) => p.value,
                        Argument::Named(n) => n.value,
                    };
                    expr_to_literal_display(expr)
                });
                if arg_bool.as_deref() != Some("false") {
                    nullable = true;
                }
            }
            "unique" => unique = true,
            "constrained" => constrained = true,
            "unsigned" => unsigned = true,
            "change" => is_change = true,
            "default" => {
                if let Some(arg) = item.args.first() {
                    let expr = match arg {
                        Argument::Positional(p) => p.value,
                        Argument::Named(n) => n.value,
                    };
                    if let Some(lit) = expr_to_literal_display(expr) {
                        default_value = Some(lit);
                    }
                }
            }
            _ => {}
        }
    }

    Some(vec![ColumnDef {
        name: col_name,
        column_type: normalized_type,
        nullable,
        unique,
        constrained,
        default_value,
        unsigned,
        precision,
        scale,
        enum_values,
        is_change,
    }])
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use mago_database::file::File;
    use mago_syntax::parser::parse_file;

    use super::*;

    #[test]
    fn parses_change_modifier_and_ignores_down_method() {
        let php = r#"<?php
use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration {
    public function up(): void {
        Schema::table('meetings', function (Blueprint $table) {
            $table->foreignId('cell_id')->nullable()->change();
        });
    }

    public function down(): void {
        Schema::table('meetings', function (Blueprint $table) {
            $table->foreignId('cell_id')->nullable(false)->change();
        });
    }
};
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(Cow::Borrowed(b"mig.php"), Cow::Borrowed(php.as_bytes()));
        let program = parse_file(&arena, &file);
        let ops = extract_migration_operations(program);

        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, SchemaOpKind::Alter);
        assert_eq!(ops[0].table_name, "meetings");
        assert_eq!(ops[0].columns.len(), 1);
        assert!(ops[0].columns[0].nullable);
        assert!(ops[0].columns[0].is_change);
    }
}
