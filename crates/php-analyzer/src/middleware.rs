use std::collections::BTreeMap;
use std::path::Path;

use larust_migrate_ir::{DiagnosticSeverity, MiddlewareDef, MigrationDiagnostic};
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::{
    Argument, ArrayElement, Call, Class, ClassLikeMember, Expression, Program, Property,
    PropertyItem,
};
use mago_syntax::walker::MutWalker;

use crate::ast::{bytes_to_string, expr_to_class_name, expr_to_string_literal, parse_php_file};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_middleware(
    root: &Path,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<MiddlewareDef>, AnalyzerError> {
    let mut middleware = Vec::new();
    let dir = root.join("app/Http/Middleware");
    if dir.is_dir() {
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

            middleware.extend(extract_middleware_from_program(&rel, &file, program));
        }
    }

    let bootstrap_app = root.join("bootstrap/app.php");
    if bootstrap_app.is_file() {
        let rel = relative_path(root, &bootstrap_app);
        let arena = mago_allocator::LocalArena::new();
        let (_file, program) = parse_php_file(&arena, &rel, &bootstrap_app)?;
        apply_bootstrap_middleware_registrations(program, &mut middleware);
    }

    let kernel_php = root.join("app/Http/Kernel.php");
    if kernel_php.is_file() {
        let rel = relative_path(root, &kernel_php);
        let arena = mago_allocator::LocalArena::new();
        let (_file, program) = parse_php_file(&arena, &rel, &kernel_php)?;
        apply_kernel_middleware_registrations(program, &mut middleware);
    }

    middleware.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));
    Ok(middleware)
}

fn extract_middleware_from_program(
    rel_path: &str,
    file: &File,
    program: &Program<'_>,
) -> Vec<MiddlewareDef> {
    struct MiddlewareVisitor<'a> {
        rel_path: &'a str,
        file: &'a File,
        items: Vec<MiddlewareDef>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for MiddlewareVisitor<'_> {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            let name = bytes_to_string(class.name.value);
            let mut source_snippet = None;

            for member in class.members.iter() {
                if let ClassLikeMember::Method(method) = member
                    && bytes_to_string(method.name.value) == "handle"
                {
                    let span = method.span();
                    let start = (span.start.offset as usize).min(self.file.contents.len());
                    let end = (span.end.offset as usize).min(self.file.contents.len());
                    if start < end {
                        source_snippet = Some(
                            String::from_utf8_lossy(&self.file.contents[start..end]).into_owned(),
                        );
                    }
                    break;
                }
            }

            self.items.push(MiddlewareDef {
                name,
                file_path: self.rel_path.to_string(),
                alias: None,
                groups: Vec::new(),
                source_snippet,
            });
        }
    }

    let mut visitor = MiddlewareVisitor {
        rel_path,
        file,
        items: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    visitor.items
}

fn apply_bootstrap_middleware_registrations(
    program: &Program<'_>,
    middleware: &mut [MiddlewareDef],
) {
    struct BootstrapVisitor {
        aliases: BTreeMap<String, String>,
        groups: Vec<(String, String)>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for BootstrapVisitor {
        fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
            let Call::Method(mc) = call else {
                return;
            };
            let Some(method_name) = crate::ast::member_selector_name(&mc.method) else {
                return;
            };
            let args: Vec<_> = mc.argument_list.arguments.iter().collect();
            match method_name.as_str() {
                "alias" => {
                    if let Some(expr) = args.first().copied().and_then(arg_expr) {
                        for (alias, cls) in extract_alias_map(expr) {
                            self.aliases.insert(cls, alias);
                        }
                    }
                }
                "web" | "api" => {
                    for arg in args {
                        if let Some(expr) = arg_expr(arg) {
                            for cls in extract_class_list(expr) {
                                self.groups.push((cls, method_name.clone()));
                            }
                        }
                    }
                }
                "append" | "prepend" | "use" => {
                    if matches!(unwrap_paren(mc.object), Expression::Variable(_)) {
                        for arg in args {
                            if let Some(expr) = arg_expr(arg) {
                                for cls in extract_class_list(expr) {
                                    self.groups.push((cls, "global".to_string()));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut visitor = BootstrapVisitor {
        aliases: BTreeMap::new(),
        groups: Vec::new(),
    };
    visitor.walk_program(program, &mut ());

    apply_metadata(middleware, &visitor.aliases, &visitor.groups);
}

fn apply_kernel_middleware_registrations(program: &Program<'_>, middleware: &mut [MiddlewareDef]) {
    struct KernelVisitor {
        aliases: BTreeMap<String, String>,
        groups: Vec<(String, String)>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for KernelVisitor {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            for member in class.members.iter() {
                if let ClassLikeMember::Property(Property::Plain(plain)) = member {
                    for item in plain.items.iter() {
                        if let PropertyItem::Concrete(concrete) = item {
                            let prop_name = bytes_to_string(concrete.variable.name);
                            match prop_name.as_str() {
                                "$middlewareAliases" | "$routeMiddleware" => {
                                    for (alias, cls) in extract_alias_map(concrete.value) {
                                        self.aliases.insert(cls, alias);
                                    }
                                }
                                "$middleware" => {
                                    for cls in extract_class_list(concrete.value) {
                                        self.groups.push((cls, "global".to_string()));
                                    }
                                }
                                "$middlewareGroups" => {
                                    if let Some(elements) = array_elements(concrete.value) {
                                        for elem in elements.iter() {
                                            if let ArrayElement::KeyValue(kv) = elem
                                                && let Some(group_name) =
                                                    expr_to_string_literal(kv.key)
                                                && matches!(group_name.as_str(), "web" | "api")
                                            {
                                                for cls in extract_class_list(kv.value) {
                                                    self.groups.push((cls, group_name.clone()));
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    let mut visitor = KernelVisitor {
        aliases: BTreeMap::new(),
        groups: Vec::new(),
    };
    visitor.walk_program(program, &mut ());

    apply_metadata(middleware, &visitor.aliases, &visitor.groups);
}

fn apply_metadata(
    middleware: &mut [MiddlewareDef],
    aliases: &BTreeMap<String, String>,
    groups: &[(String, String)],
) {
    for mw in middleware {
        if let Some(alias) = aliases.get(&mw.name) {
            mw.alias = Some(alias.clone());
        }
        for (cls, group) in groups {
            if cls == &mw.name && !mw.groups.contains(group) {
                mw.groups.push(group.clone());
            }
        }
    }
}

fn arg_expr<'a, 'arena>(arg: &'a Argument<'arena>) -> Option<&'a Expression<'arena>> {
    match arg {
        Argument::Positional(p) => Some(p.value),
        Argument::Named(n) => Some(n.value),
    }
}

fn unwrap_paren<'a, 'arena>(mut expr: &'a Expression<'arena>) -> &'a Expression<'arena> {
    while let Expression::Parenthesized(p) = expr {
        expr = p.expression;
    }
    expr
}

fn array_elements<'a, 'arena>(
    expr: &'a Expression<'arena>,
) -> Option<&'a mago_syntax::cst::TokenSeparatedSequence<'arena, ArrayElement<'arena>>> {
    match unwrap_paren(expr) {
        Expression::Array(arr) => Some(&arr.elements),
        Expression::LegacyArray(arr) => Some(&arr.elements),
        _ => None,
    }
}

fn extract_alias_map(expr: &Expression<'_>) -> Vec<(String, String)> {
    let Some(elements) = array_elements(expr) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for elem in elements.iter() {
        if let ArrayElement::KeyValue(kv) = elem
            && let (Some(alias), Some(cls)) =
                (expr_to_string_literal(kv.key), expr_to_class_name(kv.value))
        {
            out.push((alias, cls));
        }
    }
    out
}

fn extract_class_list(expr: &Expression<'_>) -> Vec<String> {
    let expr = unwrap_paren(expr);
    if let Some(cls) = expr_to_class_name(expr) {
        return vec![cls];
    }
    let Some(elements) = array_elements(expr) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for elem in elements.iter() {
        if let ArrayElement::Value(val) = elem
            && let Some(cls) = expr_to_class_name(val.value)
        {
            out.push(cls);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use mago_database::file::File;
    use mago_syntax::parser::parse_file;

    use super::*;

    #[test]
    fn extracts_middleware_aliases_and_bootstrap_groups() {
        let mw_php = r#"<?php
namespace App\Http\Middleware;

use Closure;
use Illuminate\Http\Request;

class EnsureOnboardingCompleted
{
    public function handle(Request $request, Closure $next)
    {
        return $next($request);
    }
}

class UpdateLastSeen
{
    public function handle(Request $request, Closure $next)
    {
        return $next($request);
    }
}
"#;
        let bootstrap_php = r#"<?php
return Application::configure(basePath: dirname(__DIR__))
    ->withMiddleware(function ($middleware) {
        $middleware->web(append: [
            \App\Http\Middleware\UpdateLastSeen::class,
        ]);
        $middleware->alias([
            'onboarding.completed' => \App\Http\Middleware\EnsureOnboardingCompleted::class,
        ]);
    })->create();
"#;
        let arena = mago_allocator::LocalArena::new();
        let mw_file = File::ephemeral(
            Cow::Borrowed(b"app/Http/Middleware/EnsureOnboardingCompleted.php"),
            Cow::Borrowed(mw_php.as_bytes()),
        );
        let mw_program = parse_file(&arena, &mw_file);
        let mut items = extract_middleware_from_program(
            "app/Http/Middleware/EnsureOnboardingCompleted.php",
            &mw_file,
            mw_program,
        );

        let boot_file = File::ephemeral(
            Cow::Borrowed(b"bootstrap/app.php"),
            Cow::Borrowed(bootstrap_php.as_bytes()),
        );
        let boot_program = parse_file(&arena, &boot_file);
        apply_bootstrap_middleware_registrations(boot_program, &mut items);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "EnsureOnboardingCompleted");
        assert_eq!(items[0].alias.as_deref(), Some("onboarding.completed"));
        assert!(items[0].source_snippet.is_some());
        assert_eq!(items[1].name, "UpdateLastSeen");
        assert_eq!(items[1].groups, vec!["web"]);
    }
}
