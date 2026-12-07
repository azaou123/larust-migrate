use std::path::Path;

use larust_migrate_ir::{ColumnDef, DiagnosticSeverity, MigrationDiagnostic, MigrationFile};
use mago_syntax::cst::{Argument, Call, Expression, Program};
use mago_syntax::walker::MutWalker;

use crate::ast::{
    expr_to_class_name, expr_to_literal_display, expr_to_string_literal, find_db_raw_lines,
    member_selector_name, parse_php_file, variable_name,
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
                message: "DB::raw() call inside migration requires manual review".to_string(),
                file_path: rel.clone(),
                line: Some(line),
            });
        }

        let extracted = extract_migration_from_program(program);
        migrations.push(MigrationFile {
            file_path: rel,
            table_name: extracted.table_name,
            columns: extracted.columns,
            has_raw_sql,
        });
    }

    migrations.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    Ok(migrations)
}

struct ExtractedMigration {
    table_name: Option<String>,
    columns: Vec<ColumnDef>,
}

fn extract_migration_from_program(program: &Program<'_>) -> ExtractedMigration {
    struct SchemaVisitor {
        table_name: Option<String>,
        columns: Vec<ColumnDef>,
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
            if class_name != "Schema" || (method_name != "create" && method_name != "table") {
                return;
            }

            let args: Vec<_> = static_call.argument_list.arguments.iter().collect();
            if self.table_name.is_none()
                && let Some(Argument::Positional(pos)) = args.first()
            {
                self.table_name = expr_to_string_literal(pos.value);
            }

            if let Some(Argument::Positional(pos)) = args.get(1)
                && let Expression::Closure(closure) = pos.value
            {
                let mut col_visitor = BlueprintVisitor::default();
                col_visitor.walk_block(&closure.body, &mut ());
                self.columns.extend(col_visitor.columns);
            }
        }
    }

    let mut visitor = SchemaVisitor {
        table_name: None,
        columns: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    ExtractedMigration {
        table_name: visitor.table_name,
        columns: visitor.columns,
    }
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

fn parse_blueprint_chain(expr: &Expression<'_>) -> Option<Vec<ColumnDef>> {
    let mut chain = Vec::new();
    let mut current = expr;
    while let Expression::Call(Call::Method(mc)) = current {
        let method_name = member_selector_name(&mc.method)?;
        let first_arg = mc
            .argument_list
            .arguments
            .iter()
            .next()
            .and_then(|arg| match arg {
                Argument::Positional(p) => {
                    expr_to_string_literal(p.value).or_else(|| expr_to_literal_display(p.value))
                }
                Argument::Named(n) => {
                    expr_to_string_literal(n.value).or_else(|| expr_to_literal_display(n.value))
                }
            });
        let first_lit = mc
            .argument_list
            .arguments
            .iter()
            .next()
            .and_then(|arg| match arg {
                Argument::Positional(p) => expr_to_literal_display(p.value),
                Argument::Named(n) => expr_to_literal_display(n.value),
            });
        chain.push((method_name, first_arg, first_lit));
        current = mc.object;
    }

    let Expression::Variable(var) = current else {
        return None;
    };
    if variable_name(var).as_deref() != Some("$table") {
        return None;
    }

    // `chain` was collected outer-to-inner; reverse so index 0 is the base column call.
    chain.reverse();
    let (base_method, base_arg, _) = chain.first()?;

    if base_method == "timestamps" {
        return Some(vec![
            ColumnDef {
                name: "created_at".to_string(),
                column_type: "timestamp".to_string(),
                nullable: true,
                unique: false,
                constrained: false,
                default_value: None,
            },
            ColumnDef {
                name: "updated_at".to_string(),
                column_type: "timestamp".to_string(),
                nullable: true,
                unique: false,
                constrained: false,
                default_value: None,
            },
        ]);
    }

    if base_method == "id" {
        let name = base_arg.clone().unwrap_or_else(|| "id".to_string());
        return Some(vec![ColumnDef {
            name,
            column_type: "bigIncrements".to_string(),
            nullable: false,
            unique: true,
            constrained: false,
            default_value: None,
        }]);
    }

    let col_name = base_arg.clone()?;
    let mut nullable = false;
    let mut unique = false;
    let mut constrained = false;
    let mut default_value = None;
    for (modifier, _, arg_lit) in chain.iter().skip(1) {
        match modifier.as_str() {
            "nullable" => nullable = true,
            "unique" => unique = true,
            "constrained" => constrained = true,
            "default" => {
                if let Some(lit) = arg_lit {
                    default_value = Some(lit.clone());
                }
            }
            _ => {}
        }
    }

    Some(vec![ColumnDef {
        name: col_name,
        column_type: base_method.clone(),
        nullable,
        unique,
        constrained,
        default_value,
    }])
}
