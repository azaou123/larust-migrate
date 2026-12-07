use std::collections::BTreeMap;
use std::path::Path;

use larust_migrate_ir::{DiagnosticSeverity, FormRequestDef, MigrationDiagnostic};
use mago_syntax::cst::{
    ArrayElement, Class, ClassLikeMember, Expression, MethodBody, Program, Statement,
};
use mago_syntax::walker::MutWalker;

use crate::ast::{bytes_to_string, expr_to_string_literal, extract_string_array, parse_php_file};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_form_requests(
    root: &Path,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<FormRequestDef>, AnalyzerError> {
    let dir = root.join("app/Http/Requests");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut requests = Vec::new();
    for full_path in collect_php_files(&dir)? {
        let rel = relative_path(root, &full_path);
        let arena = mago_allocator::LocalArena::new();
        let (_file, program) = parse_php_file(&arena, &rel, &full_path)?;

        for err in program.errors {
            diagnostics.push(MigrationDiagnostic {
                severity: DiagnosticSeverity::Blocker,
                category: "parse_error".to_string(),
                message: format!("PHP parse error: {err}"),
                file_path: rel.clone(),
                line: None,
            });
        }

        requests.extend(extract_requests_from_program(&rel, program));
    }

    requests.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));
    Ok(requests)
}

fn extract_requests_from_program(rel_path: &str, program: &Program<'_>) -> Vec<FormRequestDef> {
    struct RequestVisitor<'a> {
        rel_path: &'a str,
        requests: Vec<FormRequestDef>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for RequestVisitor<'_> {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            let name = bytes_to_string(class.name.value);
            let mut rules = BTreeMap::new();

            for member in class.members.iter() {
                if let ClassLikeMember::Method(method) = member
                    && bytes_to_string(method.name.value) == "rules"
                    && let MethodBody::Concrete(block) = &method.body
                {
                    for stmt in block.statements.iter() {
                        if let Statement::Return(ret) = stmt
                            && let Some(expr) = ret.value
                        {
                            rules.extend(extract_rules_map(expr));
                        }
                    }
                }
            }

            self.requests.push(FormRequestDef {
                name,
                file_path: self.rel_path.to_string(),
                rules,
                controller: None,
                action: None,
            });
        }
    }

    let mut visitor = RequestVisitor {
        rel_path,
        requests: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    visitor.requests
}

pub(crate) fn extract_rules_map(expr: &Expression<'_>) -> BTreeMap<String, Vec<String>> {
    let elements = match expr {
        Expression::Parenthesized(p) => return extract_rules_map(p.expression),
        Expression::Array(arr) => &arr.elements,
        Expression::LegacyArray(arr) => &arr.elements,
        _ => return BTreeMap::new(),
    };

    let mut rules = BTreeMap::new();
    for elem in elements.iter() {
        if let ArrayElement::KeyValue(kv) = elem
            && let Some(field) = expr_to_string_literal(kv.key)
        {
            let parsed_rules = if let Some(arr) = extract_string_array(kv.value) {
                arr
            } else if let Some(s) = expr_to_string_literal(kv.value) {
                s.split('|')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(ToString::to_string)
                    .collect()
            } else {
                vec!["<dynamic>".to_string()]
            };
            rules.insert(field, parsed_rules);
        }
    }
    rules
}
