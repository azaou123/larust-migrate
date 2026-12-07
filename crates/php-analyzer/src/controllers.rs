use std::collections::BTreeSet;
use std::path::Path;

use larust_migrate_ir::{ControllerDef, DiagnosticSeverity, EloquentModel, MigrationDiagnostic};
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::{
    Call, Class, ClassLikeMember, Foreach, Modifier, NullSafePropertyAccess, Program,
    PropertyAccess,
};
use mago_syntax::walker::MutWalker;

use crate::ast::{bytes_to_string, find_db_raw_lines, member_selector_name, parse_php_file};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_controllers(
    root: &Path,
    models: &[EloquentModel],
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<ControllerDef>, AnalyzerError> {
    let dir = root.join("app/Http/Controllers");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let relation_names: BTreeSet<String> = models
        .iter()
        .flat_map(|m| m.relations.iter().map(|r| r.name.clone()))
        .collect();

    let mut controllers = Vec::new();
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

        for line in find_db_raw_lines(&file, program) {
            diagnostics.push(MigrationDiagnostic {
                severity: DiagnosticSeverity::Warning,
                category: "raw_sql".to_string(),
                message: "DB::raw() detected; replace with typed query builder or sqlx query"
                    .to_string(),
                file_path: rel.clone(),
                line: Some(line),
            });
        }

        detect_n_plus_one(&rel, &file, program, &relation_names, diagnostics);
        controllers.extend(extract_controllers_from_program(&rel, program));
    }

    controllers.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));
    Ok(controllers)
}

fn detect_n_plus_one(
    rel_path: &str,
    file: &File,
    program: &Program<'_>,
    relation_names: &BTreeSet<String>,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) {
    if relation_names.is_empty() {
        return;
    }

    struct NPlusOneVisitor<'a> {
        file: &'a File,
        relation_names: &'a BTreeSet<String>,
        loop_depth: usize,
        has_eager_with: bool,
        hits: Vec<(String, usize)>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for NPlusOneVisitor<'_> {
        fn walk_in_foreach(&mut self, _foreach: &'ast Foreach<'arena>, _context: &mut ()) {
            self.loop_depth += 1;
        }

        fn walk_out_foreach(&mut self, _foreach: &'ast Foreach<'arena>, _context: &mut ()) {
            self.loop_depth = self.loop_depth.saturating_sub(1);
        }

        fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
            let method = match call {
                Call::Method(mc) => member_selector_name(&mc.method),
                Call::StaticMethod(sc) => member_selector_name(&sc.method),
                _ => None,
            };
            if method.as_deref() == Some("with") {
                self.has_eager_with = true;
            }
        }

        fn walk_in_property_access(
            &mut self,
            prop: &'ast PropertyAccess<'arena>,
            _context: &mut (),
        ) {
            if self.loop_depth > 0
                && let Some(name) = member_selector_name(&prop.property)
                && self.relation_names.contains(&name)
            {
                let line = self.file.line_number(prop.span().start.offset) as usize + 1;
                self.hits.push((name, line));
            }
        }

        fn walk_in_null_safe_property_access(
            &mut self,
            prop: &'ast NullSafePropertyAccess<'arena>,
            _context: &mut (),
        ) {
            if self.loop_depth > 0
                && let Some(name) = member_selector_name(&prop.property)
                && self.relation_names.contains(&name)
            {
                let line = self.file.line_number(prop.span().start.offset) as usize + 1;
                self.hits.push((name, line));
            }
        }
    }

    let mut visitor = NPlusOneVisitor {
        file,
        relation_names,
        loop_depth: 0,
        has_eager_with: false,
        hits: Vec::new(),
    };
    visitor.walk_program(program, &mut ());

    if !visitor.has_eager_with {
        for (rel_name, line) in visitor.hits {
            diagnostics.push(MigrationDiagnostic {
                severity: DiagnosticSeverity::Warning,
                category: "n_plus_one".to_string(),
                message: format!(
                    "Potential N+1 lazy load on relation `->{rel_name}` inside loop; Laravel Rust requires explicit `.with(...)` eager loading"
                ),
                file_path: rel_path.to_string(),
                line: Some(line),
            });
        }
    }
}

fn extract_controllers_from_program(rel_path: &str, program: &Program<'_>) -> Vec<ControllerDef> {
    struct ControllerVisitor<'a> {
        rel_path: &'a str,
        controllers: Vec<ControllerDef>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for ControllerVisitor<'_> {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            let name = bytes_to_string(class.name.value);
            let mut actions = Vec::new();

            for member in class.members.iter() {
                if let ClassLikeMember::Method(method) = member {
                    let is_public = method
                        .modifiers
                        .iter()
                        .any(|m| matches!(m, Modifier::Public(_)))
                        || !method
                            .modifiers
                            .iter()
                            .any(|m| matches!(m, Modifier::Protected(_) | Modifier::Private(_)));
                    let method_name = bytes_to_string(method.name.value);
                    if is_public && !method.is_static() && !method_name.starts_with("__") {
                        actions.push(method_name);
                    }
                }
            }

            self.controllers.push(ControllerDef {
                name,
                file_path: self.rel_path.to_string(),
                actions,
            });
        }
    }

    let mut visitor = ControllerVisitor {
        rel_path,
        controllers: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    visitor.controllers
}
