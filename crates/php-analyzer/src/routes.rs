use std::path::Path;

use larust_migrate_ir::{DiagnosticSeverity, MigrationDiagnostic, RouteDef};
use mago_syntax::cst::{
    Argument, ArrayElement, Block, Call, Expression, Program, Statement, StaticMethodCall,
};

use crate::ast::{
    expr_to_class_name, expr_to_string_literal, extract_string_array, member_selector_name,
    parse_php_file,
};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_routes(
    root: &Path,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<RouteDef>, AnalyzerError> {
    let dir = root.join("routes");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut routes = Vec::new();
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

        routes.extend(extract_routes_from_program(&rel, program));
    }

    routes.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then(a.uri.cmp(&b.uri))
            .then(a.method.cmp(&b.method))
    });
    Ok(routes)
}

#[derive(Default, Clone)]
struct GroupScope {
    prefix: String,
    middleware: Vec<String>,
}

fn extract_routes_from_program(rel_path: &str, program: &Program<'_>) -> Vec<RouteDef> {
    let mut routes = Vec::new();
    let scope = GroupScope::default();
    for stmt in program.statements.iter() {
        visit_statement_for_routes(rel_path, stmt, &scope, &mut routes);
    }
    routes
}

fn visit_block_for_routes(
    rel_path: &str,
    block: &Block<'_>,
    scope: &GroupScope,
    routes: &mut Vec<RouteDef>,
) {
    for stmt in block.statements.iter() {
        visit_statement_for_routes(rel_path, stmt, scope, routes);
    }
}

fn visit_statement_for_routes(
    rel_path: &str,
    stmt: &Statement<'_>,
    scope: &GroupScope,
    routes: &mut Vec<RouteDef>,
) {
    match stmt {
        Statement::Expression(expr_stmt) => {
            parse_route_chain(rel_path, expr_stmt.expression, scope, routes);
        }
        Statement::Block(block) => {
            visit_block_for_routes(rel_path, block, scope, routes);
        }
        Statement::Namespace(ns) => {
            for inner in ns.statements().iter() {
                visit_statement_for_routes(rel_path, inner, scope, routes);
            }
        }
        _ => {}
    }
}

fn parse_route_chain(
    rel_path: &str,
    expr: &Expression<'_>,
    parent_scope: &GroupScope,
    out: &mut Vec<RouteDef>,
) {
    let mut chain: Vec<(String, Vec<&Argument<'_>>)> = Vec::new();
    let mut current = expr;

    while let Expression::Call(Call::Method(mc)) = current {
        let Some(method_name) = member_selector_name(&mc.method) else {
            return;
        };
        let args: Vec<_> = mc.argument_list.arguments.iter().collect();
        chain.push((method_name, args));
        current = mc.object;
    }

    let Expression::Call(Call::StaticMethod(static_call)) = current else {
        return;
    };

    let Some(class_name) = expr_to_class_name(static_call.class) else {
        return;
    };
    if class_name != "Route" {
        return;
    }

    let Some(base_method) = member_selector_name(&static_call.method) else {
        return;
    };
    let base_args: Vec<_> = static_call.argument_list.arguments.iter().collect();

    // Reverse so index 0 is the first chained call after `Route::<base_method>`,
    // and prepend `(base_method, base_args)` when it is a group builder (`prefix`, `middleware`, `group`).
    chain.reverse();

    let mut scope_prefix = parent_scope.prefix.clone();
    let mut scope_middleware = parent_scope.middleware.clone();

    let mut is_group = false;
    let mut group_closure: Option<&Block<'_>> = None;
    let mut only_actions: Option<Vec<String>> = None;
    let mut except_actions: Vec<String> = Vec::new();

    let mut all_calls = Vec::with_capacity(chain.len() + 1);
    all_calls.push((base_method.clone(), base_args.clone()));
    all_calls.extend(chain);

    for (method, args) in &all_calls {
        match method.as_str() {
            "prefix" => {
                if let Some(arg) = args.first().copied()
                    && let Some(p) = extract_arg_string(arg)
                {
                    scope_prefix = join_uri(&scope_prefix, &p);
                }
            }
            "middleware" => {
                for arg in args {
                    extract_middleware_arg(arg, &mut scope_middleware);
                }
            }
            "only" => {
                let mut list = Vec::new();
                for arg in args {
                    extract_middleware_arg(arg, &mut list);
                }
                only_actions = Some(list);
            }
            "except" => {
                for arg in args {
                    extract_middleware_arg(arg, &mut except_actions);
                }
            }
            "group" => {
                is_group = true;
                if let Some(block) = extract_closure_block(args.last().copied()) {
                    group_closure = Some(block);
                }
            }
            _ => {}
        }
    }

    if is_group {
        if let Some(block) = group_closure {
            let nested_scope = GroupScope {
                prefix: scope_prefix,
                middleware: scope_middleware,
            };
            visit_block_for_routes(rel_path, block, &nested_scope, out);
        }
        return;
    }

    // Handle `Route::apiResource('posts', PostController::class)` and `Route::resource(...)`.
    if base_method == "apiResource" || base_method == "resource" {
        if let (Some(resource_arg), Some(ctrl_arg)) =
            (base_args.first().copied(), base_args.get(1).copied())
            && let (Some(resource), Some(controller)) = (
                extract_arg_string(resource_arg),
                extract_arg_class(ctrl_arg),
            )
        {
            let include_forms = base_method == "resource";
            expand_resource_routes(
                rel_path,
                &scope_prefix,
                &scope_middleware,
                &resource,
                &controller,
                include_forms,
                only_actions.as_deref(),
                &except_actions,
                out,
            );
        }
        return;
    }

    if let Some(route) =
        extract_static_route(rel_path, static_call, &scope_prefix, scope_middleware)
    {
        out.push(route);
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_resource_routes(
    rel_path: &str,
    prefix: &str,
    middleware: &[String],
    resource: &str,
    controller: &str,
    include_forms: bool,
    only: Option<&[String]>,
    except: &[String],
    out: &mut Vec<RouteDef>,
) {
    let base_uri = join_uri(prefix, resource);
    let param = singularize(resource.rsplit('/').next().unwrap_or(resource));
    let item_uri = join_uri(&base_uri, &format!("{{{param}}}"));

    let mut specs: Vec<(&str, String, &str)> = vec![
        ("GET", base_uri.clone(), "index"),
        ("POST", base_uri.clone(), "store"),
        ("GET", item_uri.clone(), "show"),
        ("PUT", item_uri.clone(), "update"),
        ("DELETE", item_uri, "destroy"),
    ];

    if include_forms {
        specs.insert(1, ("GET", join_uri(&base_uri, "create"), "create"));
        specs.insert(
            4,
            (
                "GET",
                join_uri(&base_uri, &format!("{{{param}}}/edit")),
                "edit",
            ),
        );
    }

    for (method, uri, action) in specs {
        if let Some(only_list) = only
            && !only_list.iter().any(|a| a == action)
        {
            continue;
        }
        if except.iter().any(|a| a == action) {
            continue;
        }
        out.push(RouteDef {
            method: method.to_string(),
            uri,
            handler: format!("{controller}@{action}"),
            middleware: middleware.to_vec(),
            file_path: rel_path.to_string(),
        });
    }
}

fn extract_static_route(
    rel_path: &str,
    call: &StaticMethodCall<'_>,
    prefix: &str,
    middleware: Vec<String>,
) -> Option<RouteDef> {
    let method_name = member_selector_name(&call.method)?;
    let http_method = match method_name.as_str() {
        "get" | "post" | "put" | "patch" | "delete" | "options" | "any" => {
            method_name.to_ascii_uppercase()
        }
        _ => return None,
    };

    let args: Vec<_> = call.argument_list.arguments.iter().collect();
    let raw_uri = extract_arg_string(args.first().copied()?)?;
    let uri = join_uri(prefix, &raw_uri);

    let handler = args
        .get(1)
        .copied()
        .and_then(|arg| extract_route_handler(arg_expr(arg)))
        .unwrap_or_else(|| "Unknown".to_string());

    Some(RouteDef {
        method: http_method,
        uri,
        handler,
        middleware,
        file_path: rel_path.to_string(),
    })
}

fn arg_expr<'a>(arg: &'a Argument<'a>) -> &'a Expression<'a> {
    match arg {
        Argument::Positional(p) => p.value,
        Argument::Named(n) => n.value,
    }
}

fn extract_arg_string(arg: &Argument<'_>) -> Option<String> {
    expr_to_string_literal(arg_expr(arg))
}

fn extract_arg_class(arg: &Argument<'_>) -> Option<String> {
    expr_to_class_name(arg_expr(arg))
}

fn extract_middleware_arg(arg: &Argument<'_>, out: &mut Vec<String>) {
    let val = arg_expr(arg);
    if let Some(single) = expr_to_string_literal(val) {
        out.push(single);
    } else if let Some(list) = extract_string_array(val) {
        out.extend(list);
    }
}

fn extract_closure_block<'a>(arg: Option<&'a Argument<'a>>) -> Option<&'a Block<'a>> {
    let expr = arg_expr(arg?);
    match expr {
        Expression::Closure(c) => Some(&c.body),
        _ => None,
    }
}

fn join_uri(prefix: &str, path: &str) -> String {
    let p = prefix.trim_matches('/');
    let s = path.trim_matches('/');
    match (p.is_empty(), s.is_empty()) {
        (true, true) => "/".to_string(),
        (true, false) => format!("/{s}"),
        (false, true) => format!("/{p}"),
        (false, false) => format!("/{p}/{s}"),
    }
}

fn singularize(word: &str) -> String {
    if let Some(stem) = word.strip_suffix("ies")
        && !stem.is_empty()
    {
        format!("{stem}y")
    } else if let Some(stem) = word.strip_suffix('s')
        && !stem.is_empty()
    {
        stem.to_string()
    } else {
        word.to_string()
    }
}

fn extract_route_handler(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::Parenthesized(p) => extract_route_handler(p.expression),
        Expression::Literal(_) => expr_to_string_literal(expr),
        Expression::Closure(_) | Expression::ArrowFunction(_) => Some("Closure".to_string()),
        Expression::Array(arr) => extract_tuple_handler(arr.elements.iter()),
        Expression::LegacyArray(arr) => extract_tuple_handler(arr.elements.iter()),
        _ => expr_to_class_name(expr),
    }
}

fn extract_tuple_handler<'a>(
    elements: impl Iterator<Item = &'a ArrayElement<'a>>,
) -> Option<String> {
    let vals: Vec<_> = elements
        .filter_map(|e| match e {
            ArrayElement::Value(v) => Some(v.value),
            _ => None,
        })
        .collect();
    let controller = expr_to_class_name(vals.first()?)?;
    if let Some(action) = vals.get(1).and_then(|e| expr_to_string_literal(e)) {
        Some(format!("{controller}@{action}"))
    } else {
        Some(controller)
    }
}

// Keep `MutWalker` imported only if needed in future expansions — wait, remove unused import!
#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use mago_database::file::File;
    use mago_syntax::parser::parse_file;

    use super::*;

    #[test]
    fn expands_api_resource_and_nested_groups() {
        let php = r#"<?php
use Illuminate\Support\Facades\Route;

Route::prefix('v2')->middleware(['auth:sanctum'])->group(function () {
    Route::apiResource('comments', CommentController::class);
});
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(
            Cow::Borrowed(b"routes/api.php"),
            Cow::Borrowed(php.as_bytes()),
        );
        let program = parse_file(&arena, &file);
        let routes = extract_routes_from_program("routes/api.php", program);

        assert_eq!(routes.len(), 5);
        assert!(routes.iter().any(|r| {
            r.method == "GET"
                && r.uri == "/v2/comments"
                && r.handler == "CommentController@index"
                && r.middleware == vec!["auth:sanctum"]
        }));
        assert!(routes.iter().any(|r| {
            r.method == "POST" && r.uri == "/v2/comments" && r.handler == "CommentController@store"
        }));
        assert!(routes.iter().any(|r| {
            r.method == "DELETE"
                && r.uri == "/v2/comments/{comment}"
                && r.handler == "CommentController@destroy"
        }));
    }

    #[test]
    fn respects_only_and_except_on_resource_routes() {
        let php = r#"<?php
use Illuminate\Support\Facades\Route;

Route::resource('documents', DocumentController::class)->only(['index', 'store', 'destroy']);
Route::resource('treasury', TransactionController::class)->except(['show', 'edit', 'update']);
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(
            Cow::Borrowed(b"routes/web.php"),
            Cow::Borrowed(php.as_bytes()),
        );
        let program = parse_file(&arena, &file);
        let routes = extract_routes_from_program("routes/web.php", program);

        let doc_routes: Vec<_> = routes
            .iter()
            .filter(|r| r.handler.starts_with("DocumentController@"))
            .collect();
        assert_eq!(doc_routes.len(), 3);

        let treasury_routes: Vec<_> = routes
            .iter()
            .filter(|r| r.handler.starts_with("TransactionController@"))
            .collect();
        assert_eq!(treasury_routes.len(), 4);
        assert!(!treasury_routes.iter().any(|r| r.handler.ends_with("@show")));
    }
}
