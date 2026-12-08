use std::collections::BTreeSet;
use std::path::Path;

use larust_migrate_ir::{
    ActionDef, ActionPattern, ControllerDef, DiagnosticSeverity, EloquentModel, FormRequestDef,
    ListQuerySpec, MigrationDiagnostic, QueryFilterDef, QueryFilterValue, QueryOrderDef,
};
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::{
    Argument, Block, Call, Class, ClassLikeMember, Expression, Foreach, Hint, Literal, Method,
    MethodBody, Modifier, NullSafePropertyAccess, Program, PropertyAccess, UnaryPrefixOperator,
};
use mago_syntax::walker::MutWalker;

use crate::ast::{
    bytes_to_string, expr_to_class_name, expr_to_string_literal, extract_string_array,
    find_db_raw_lines, is_db_raw_call, member_selector_name, parse_php_file,
};
use crate::requests::extract_rules_map;
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_controllers(
    root: &Path,
    models: &[EloquentModel],
    form_request_names: &BTreeSet<String>,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<(Vec<ControllerDef>, Vec<FormRequestDef>), AnalyzerError> {
    let dir = root.join("app/Http/Controllers");
    if !dir.is_dir() {
        return Ok((Vec::new(), Vec::new()));
    }

    let model_names: BTreeSet<String> = models.iter().map(|m| m.name.clone()).collect();
    let relation_names: BTreeSet<String> = models
        .iter()
        .flat_map(|m| m.relations.iter().map(|r| r.name.clone()))
        .collect();

    let mut controllers = Vec::new();
    let mut inline_requests = Vec::new();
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
        let (ctrls, reqs) = extract_controllers_from_program(
            &rel,
            &file,
            program,
            &model_names,
            form_request_names,
        );
        controllers.extend(ctrls);
        inline_requests.extend(reqs);
    }

    controllers.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));
    Ok((controllers, inline_requests))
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

fn extract_controllers_from_program(
    rel_path: &str,
    file: &File,
    program: &Program<'_>,
    model_names: &BTreeSet<String>,
    form_request_names: &BTreeSet<String>,
) -> (Vec<ControllerDef>, Vec<FormRequestDef>) {
    struct ControllerVisitor<'a> {
        rel_path: &'a str,
        file: &'a File,
        model_names: &'a BTreeSet<String>,
        form_request_names: &'a BTreeSet<String>,
        controllers: Vec<ControllerDef>,
        inline_requests: Vec<FormRequestDef>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for ControllerVisitor<'_> {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            let name = bytes_to_string(class.name.value);
            let mut actions = Vec::new();
            let mut action_defs = Vec::new();
            let ctrl_stem = name
                .strip_suffix("Controller")
                .filter(|s| !s.is_empty())
                .unwrap_or(&name);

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
                        let span = method.span();
                        let start = (span.start.offset as usize).min(self.file.contents.len());
                        let end = (span.end.offset as usize).min(self.file.contents.len());
                        let source_snippet = (start < end).then(|| {
                            String::from_utf8_lossy(&self.file.contents[start..end]).into_owned()
                        });

                        let mut request_type =
                            detect_form_request_param(method, self.form_request_names);

                        let pattern = match &method.body {
                            MethodBody::Concrete(block) => {
                                if let Some(rules) = extract_inline_validate(block)
                                    && !rules.is_empty()
                                {
                                    let req_name = format!(
                                        "{}{}Request",
                                        to_pascal_ident(&method_name),
                                        ctrl_stem
                                    );
                                    if request_type.is_none() {
                                        request_type = Some(req_name.clone());
                                    }
                                    self.inline_requests.push(FormRequestDef {
                                        name: req_name,
                                        file_path: self.rel_path.to_string(),
                                        rules,
                                        controller: Some(name.clone()),
                                        action: Some(method_name.clone()),
                                    });
                                }
                                detect_action_pattern(
                                    method,
                                    block,
                                    self.model_names,
                                    request_type.as_deref(),
                                )
                            }
                            MethodBody::Abstract(_) => ActionPattern::Custom,
                        };

                        actions.push(method_name.clone());
                        action_defs.push(ActionDef {
                            name: method_name,
                            pattern,
                            request_type,
                            source_snippet,
                        });
                    }
                }
            }

            self.controllers.push(ControllerDef {
                name,
                file_path: self.rel_path.to_string(),
                actions,
                action_defs,
            });
        }
    }

    let mut visitor = ControllerVisitor {
        rel_path,
        file,
        model_names,
        form_request_names,
        controllers: Vec::new(),
        inline_requests: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    (visitor.controllers, visitor.inline_requests)
}

fn detect_form_request_param(
    method: &Method<'_>,
    form_request_names: &BTreeSet<String>,
) -> Option<String> {
    for param in method.parameter_list.parameters.iter() {
        if let Some(Hint::Identifier(ident)) = &param.hint {
            let candidate = bytes_to_string(ident.last_segment());
            if form_request_names.contains(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn detect_action_pattern(
    method: &Method<'_>,
    block: &Block<'_>,
    model_names: &BTreeSet<String>,
    request_type: Option<&str>,
) -> ActionPattern {
    let mut bound_model: Option<String> = None;
    for param in method.parameter_list.parameters.iter() {
        if let Some(Hint::Identifier(ident)) = &param.hint {
            let candidate = bytes_to_string(ident.last_segment());
            if model_names.contains(&candidate) {
                bound_model = Some(candidate);
                break;
            }
        }
    }

    struct BodyInspector<'a> {
        model_names: &'a BTreeSet<String>,
        has_raw_sql: bool,
        returns_json: bool,
        calls_delete: bool,
        calls_update_validated: bool,
        create_model: Option<String>,
        list_model: Option<String>,
        list_query: ListQuerySpec,
        find_model: Option<String>,
        show_eager_loads: Vec<String>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for BodyInspector<'_> {
        fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
            match call {
                Call::StaticMethod(sc) => {
                    if is_db_raw_call(sc) {
                        self.has_raw_sql = true;
                        return;
                    }
                    let Some(cls) = expr_to_class_name(sc.class) else {
                        return;
                    };
                    if !self.model_names.contains(&cls) {
                        return;
                    }
                    let Some(m) = member_selector_name(&sc.method) else {
                        return;
                    };
                    let args: Vec<&Argument<'_>> = sc.argument_list.arguments.iter().collect();
                    match m.as_str() {
                        "all" | "get" if self.list_model.is_none() => {
                            self.list_model = Some(cls);
                        }
                        "paginate" | "simplePaginate" if self.list_model.is_none() => {
                            let per_page = args
                                .first()
                                .copied()
                                .and_then(arg_expr)
                                .and_then(expr_to_u64)
                                .unwrap_or(15);
                            self.list_model = Some(cls);
                            self.list_query.paginate = Some(per_page);
                        }
                        "findOrFail" | "find" if self.find_model.is_none() => {
                            self.find_model = Some(cls);
                        }
                        "create" if self.create_model.is_none() => {
                            if let Some(first_arg) = args.first().copied().and_then(arg_expr)
                                && is_validated_payload_expr(first_arg)
                            {
                                self.create_model = Some(cls);
                            }
                        }
                        _ => {}
                    }
                }
                Call::Method(mc) => {
                    let Some(m) = member_selector_name(&mc.method) else {
                        return;
                    };
                    match m.as_str() {
                        "json" => self.returns_json = true,
                        "delete" => self.calls_delete = true,
                        "update" => {
                            if let Some(first_arg) =
                                mc.argument_list.arguments.iter().next().and_then(arg_expr)
                                && is_validated_payload_expr(first_arg)
                            {
                                self.calls_update_validated = true;
                            }
                        }
                        "get" | "paginate" | "simplePaginate" => {
                            if self.list_model.is_none()
                                && let Some((root_model, chain)) =
                                    collect_static_model_chain(call, self.model_names)
                            {
                                let mut spec = parse_query_chain(&chain);
                                if m == "paginate" || m == "simplePaginate" {
                                    let per_page = mc
                                        .argument_list
                                        .arguments
                                        .iter()
                                        .next()
                                        .and_then(arg_expr)
                                        .and_then(expr_to_u64)
                                        .unwrap_or(15);
                                    spec.paginate = Some(per_page);
                                }
                                self.list_model = Some(root_model);
                                self.list_query = spec;
                            }
                        }
                        "findOrFail" | "find" => {
                            if self.find_model.is_none()
                                && let Some((root_model, chain)) =
                                    collect_static_model_chain(call, self.model_names)
                            {
                                let spec = parse_query_chain(&chain);
                                self.find_model = Some(root_model);
                                self.show_eager_loads = spec.eager_loads;
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    let mut inspector = BodyInspector {
        model_names,
        has_raw_sql: false,
        returns_json: false,
        calls_delete: false,
        calls_update_validated: false,
        create_model: None,
        list_model: None,
        list_query: ListQuerySpec::default(),
        find_model: None,
        show_eager_loads: Vec::new(),
    };
    inspector.walk_block(block, &mut ());

    if inspector.has_raw_sql {
        return ActionPattern::Custom;
    }

    let target_single = bound_model.or(inspector.find_model);
    if let Some(model) = target_single {
        if inspector.calls_delete {
            return ActionPattern::DeleteModel { model };
        }
        if inspector.calls_update_validated
            && inspector.returns_json
            && let Some(req) = request_type
        {
            return ActionPattern::UpdateModel {
                model,
                request_type: Some(req.to_string()),
            };
        }
        if inspector.returns_json {
            return ActionPattern::ShowModel {
                model,
                eager_loads: inspector.show_eager_loads,
            };
        }
    }

    if let Some(model) = inspector.create_model
        && inspector.returns_json
        && let Some(req) = request_type
    {
        return ActionPattern::CreateModel {
            model,
            request_type: Some(req.to_string()),
        };
    }

    if inspector.returns_json
        && let Some(model) = inspector.list_model
    {
        return ActionPattern::ListModel {
            model,
            query: inspector.list_query,
        };
    }

    ActionPattern::Custom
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

fn is_validated_payload_expr(expr: &Expression<'_>) -> bool {
    let expr = unwrap_paren(expr);
    if matches!(expr, Expression::Variable(_)) {
        return true;
    }
    if let Expression::Call(Call::Method(mc)) = expr {
        return member_selector_name(&mc.method).as_deref() == Some("validated");
    }
    false
}

fn expr_to_u64(expr: &Expression<'_>) -> Option<u64> {
    match unwrap_paren(expr) {
        Expression::Literal(Literal::Integer(i)) => i
            .value
            .or_else(|| bytes_to_string(i.raw).replace('_', "").parse().ok()),
        _ => None,
    }
}

fn expr_to_i64(expr: &Expression<'_>) -> Option<i64> {
    match unwrap_paren(expr) {
        Expression::Literal(Literal::Integer(i)) => i
            .value
            .and_then(|v| i64::try_from(v).ok())
            .or_else(|| bytes_to_string(i.raw).replace('_', "").parse().ok()),
        Expression::UnaryPrefix(u) => match u.operator {
            UnaryPrefixOperator::Negation(_) => {
                expr_to_i64(u.operand).and_then(|v| v.checked_neg())
            }
            UnaryPrefixOperator::Plus(_) => expr_to_i64(u.operand),
            _ => None,
        },
        _ => None,
    }
}

fn expr_to_filter_value(expr: &Expression<'_>) -> Option<QueryFilterValue> {
    let expr = unwrap_paren(expr);
    if let Some(s) = expr_to_string_literal(expr) {
        return Some(QueryFilterValue::String(s));
    }
    if let Some(n) = expr_to_i64(expr) {
        return Some(QueryFilterValue::Int(n));
    }
    match expr {
        Expression::Literal(Literal::True(_)) => Some(QueryFilterValue::Bool(true)),
        Expression::Literal(Literal::False(_)) => Some(QueryFilterValue::Bool(false)),
        _ => None,
    }
}

type ChainCall<'a, 'arena> = (String, Vec<&'a Argument<'arena>>);

/// Walks a fluent call chain backward toward its `Model::...` static root.
/// Returns `(model_name, calls_in_execution_order)` if rooted at a known Eloquent model.
fn collect_static_model_chain<'a, 'arena>(
    call: &'a Call<'arena>,
    model_names: &BTreeSet<String>,
) -> Option<(String, Vec<ChainCall<'a, 'arena>>)> {
    let mut rev_calls: Vec<ChainCall<'a, 'arena>> = Vec::new();
    let mut current_call = call;

    loop {
        match current_call {
            Call::Method(mc) => {
                let name = member_selector_name(&mc.method)?;
                let args: Vec<_> = mc.argument_list.arguments.iter().collect();
                rev_calls.push((name, args));
                let Expression::Call(inner_call) = unwrap_paren(mc.object) else {
                    return None;
                };
                current_call = inner_call;
            }
            Call::StaticMethod(sc) => {
                let cls = expr_to_class_name(sc.class)?;
                if !model_names.contains(&cls) {
                    return None;
                }
                let name = member_selector_name(&sc.method)?;
                let args: Vec<_> = sc.argument_list.arguments.iter().collect();
                rev_calls.push((name, args));
                rev_calls.reverse();
                return Some((cls, rev_calls));
            }
            _ => return None,
        }
    }
}

fn parse_query_chain(chain: &[ChainCall<'_, '_>]) -> ListQuerySpec {
    let mut spec = ListQuerySpec::default();

    for (method, args) in chain {
        match method.as_str() {
            "with" => {
                for arg in args {
                    let Some(expr) = arg_expr(arg) else {
                        continue;
                    };
                    if let Some(rel) = expr_to_string_literal(expr) {
                        if !rel.contains('.')
                            && !rel.contains(':')
                            && !spec.eager_loads.contains(&rel)
                        {
                            spec.eager_loads.push(rel);
                        }
                    } else if let Some(rels) = extract_string_array(expr) {
                        for rel in rels {
                            if !rel.contains('.')
                                && !rel.contains(':')
                                && !spec.eager_loads.contains(&rel)
                            {
                                spec.eager_loads.push(rel);
                            }
                        }
                    }
                }
            }
            "where" => {
                if args.len() == 2
                    && let (Some(col_expr), Some(val_expr)) = (arg_expr(args[0]), arg_expr(args[1]))
                    && let (Some(col), Some(val)) = (
                        expr_to_string_literal(col_expr),
                        expr_to_filter_value(val_expr),
                    )
                {
                    spec.filters.push(QueryFilterDef {
                        column: col,
                        op: "=".to_string(),
                        value: val,
                    });
                } else if args.len() >= 3
                    && let (Some(col_expr), Some(op_expr), Some(val_expr)) =
                        (arg_expr(args[0]), arg_expr(args[1]), arg_expr(args[2]))
                    && let (Some(col), Some(op_str), Some(val)) = (
                        expr_to_string_literal(col_expr),
                        expr_to_string_literal(op_expr),
                        expr_to_filter_value(val_expr),
                    )
                {
                    let op = match op_str.as_str() {
                        "=" | "!=" | ">" | ">=" | "<" | "<=" => Some(op_str),
                        "<>" => Some("!=".to_string()),
                        _ => None,
                    };
                    if let Some(op) = op {
                        spec.filters.push(QueryFilterDef {
                            column: col,
                            op,
                            value: val,
                        });
                    }
                }
            }
            "whereNull" => {
                if let Some(col_expr) = args.first().copied().and_then(arg_expr)
                    && let Some(col) = expr_to_string_literal(col_expr)
                {
                    spec.filters.push(QueryFilterDef {
                        column: col,
                        op: "is_null".to_string(),
                        value: QueryFilterValue::Null,
                    });
                }
            }
            "whereNotNull" => {
                if let Some(col_expr) = args.first().copied().and_then(arg_expr)
                    && let Some(col) = expr_to_string_literal(col_expr)
                {
                    spec.filters.push(QueryFilterDef {
                        column: col,
                        op: "is_not_null".to_string(),
                        value: QueryFilterValue::Null,
                    });
                }
            }
            "orderBy" => {
                if let Some(col_expr) = args.first().copied().and_then(arg_expr)
                    && let Some(col) = expr_to_string_literal(col_expr)
                {
                    let descending = args
                        .get(1)
                        .copied()
                        .and_then(arg_expr)
                        .and_then(expr_to_string_literal)
                        .is_some_and(|d| d.eq_ignore_ascii_case("desc"));
                    spec.orders.push(QueryOrderDef {
                        column: col,
                        descending,
                    });
                }
            }
            "orderByDesc" => {
                if let Some(col_expr) = args.first().copied().and_then(arg_expr)
                    && let Some(col) = expr_to_string_literal(col_expr)
                {
                    spec.orders.push(QueryOrderDef {
                        column: col,
                        descending: true,
                    });
                }
            }
            "latest" => {
                let col = args
                    .first()
                    .copied()
                    .and_then(arg_expr)
                    .and_then(expr_to_string_literal)
                    .unwrap_or_else(|| "created_at".to_string());
                spec.orders.push(QueryOrderDef {
                    column: col,
                    descending: true,
                });
            }
            "oldest" => {
                let col = args
                    .first()
                    .copied()
                    .and_then(arg_expr)
                    .and_then(expr_to_string_literal)
                    .unwrap_or_else(|| "created_at".to_string());
                spec.orders.push(QueryOrderDef {
                    column: col,
                    descending: false,
                });
            }
            "limit" | "take" => {
                if let Some(n) = args
                    .first()
                    .copied()
                    .and_then(arg_expr)
                    .and_then(expr_to_u64)
                {
                    spec.limit = Some(n);
                }
            }
            _ => {}
        }
    }

    spec
}

fn extract_inline_validate(
    block: &Block<'_>,
) -> Option<std::collections::BTreeMap<String, Vec<String>>> {
    #[derive(Default)]
    struct ValidateVisitor {
        rules: Option<std::collections::BTreeMap<String, Vec<String>>>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for ValidateVisitor {
        fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
            if self.rules.is_some() {
                return;
            }
            let Call::Method(mc) = call else {
                return;
            };
            if member_selector_name(&mc.method).as_deref() != Some("validate") {
                return;
            }
            let Some(first_arg) = mc.argument_list.arguments.iter().next() else {
                return;
            };
            let expr = match first_arg {
                Argument::Positional(p) => p.value,
                Argument::Named(n) => n.value,
            };
            if matches!(
                expr,
                Expression::Array(_) | Expression::LegacyArray(_) | Expression::Parenthesized(_)
            ) {
                let parsed = extract_rules_map(expr);
                if !parsed.is_empty() {
                    self.rules = Some(parsed);
                }
            }
        }
    }

    let mut visitor = ValidateVisitor::default();
    visitor.walk_block(block, &mut ());
    visitor.rules
}

fn to_pascal_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut cap = true;
    for ch in s.chars() {
        if !ch.is_ascii_alphanumeric() {
            cap = true;
        } else if cap {
            out.push(ch.to_ascii_uppercase());
            cap = false;
        } else {
            out.push(ch);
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
    fn extracts_inline_request_validate_into_form_request() {
        let php = r#"<?php
namespace App\Http\Controllers;

use Illuminate\Http\Request;

class EventController extends Controller
{
    public function store(Request $request)
    {
        $validated = $request->validate([
            'title' => 'required|string|max:255',
            'is_public' => ['boolean'],
        ]);
    }
}
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(
            Cow::Borrowed(b"app/Http/Controllers/EventController.php"),
            Cow::Borrowed(php.as_bytes()),
        );
        let program = parse_file(&arena, &file);
        let models = BTreeSet::new();
        let req_names = BTreeSet::new();
        let (ctrls, reqs) = extract_controllers_from_program(
            "app/Http/Controllers/EventController.php",
            &file,
            program,
            &models,
            &req_names,
        );

        assert_eq!(ctrls.len(), 1);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].name, "StoreEventRequest");
        assert_eq!(reqs[0].controller.as_deref(), Some("EventController"));
        assert_eq!(reqs[0].action.as_deref(), Some("store"));
        assert_eq!(
            reqs[0].rules.get("title").unwrap(),
            &vec!["required", "string", "max:255"]
        );
        assert_eq!(reqs[0].rules.get("is_public").unwrap(), &vec!["boolean"]);
    }

    #[test]
    fn detects_crud_action_patterns_and_source_snippets() {
        let php = r#"<?php
namespace App\Http\Controllers;

use App\Models\Post;
use Illuminate\Http\JsonResponse;

class PostController extends Controller
{
    public function index(): JsonResponse
    {
        return response()->json(Post::all());
    }

    public function show(Post $post): JsonResponse
    {
        return response()->json($post);
    }

    public function destroy(Post $post): JsonResponse
    {
        $post->delete();
        return response()->json(null, 204);
    }
}
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(
            Cow::Borrowed(b"app/Http/Controllers/PostController.php"),
            Cow::Borrowed(php.as_bytes()),
        );
        let program = parse_file(&arena, &file);
        let models = BTreeSet::from(["Post".to_string()]);
        let req_names = BTreeSet::new();
        let (ctrls, _) = extract_controllers_from_program(
            "app/Http/Controllers/PostController.php",
            &file,
            program,
            &models,
            &req_names,
        );

        assert_eq!(ctrls.len(), 1);
        let defs = &ctrls[0].action_defs;
        assert_eq!(defs.len(), 3);
        assert_eq!(
            defs[0].pattern,
            ActionPattern::ListModel {
                model: "Post".to_string(),
                query: ListQuerySpec::default(),
            }
        );
        assert!(
            defs[0]
                .source_snippet
                .as_deref()
                .unwrap()
                .contains("Post::all()")
        );
        assert_eq!(
            defs[1].pattern,
            ActionPattern::ShowModel {
                model: "Post".to_string(),
                eager_loads: vec![],
            }
        );
        assert_eq!(
            defs[2].pattern,
            ActionPattern::DeleteModel {
                model: "Post".to_string()
            }
        );
    }

    #[test]
    fn detects_query_modifiers_store_and_update_patterns() {
        let php = r#"<?php
namespace App\Http\Controllers;

use App\Http\Requests\StorePostRequest;
use App\Models\Post;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;

class PostController extends Controller
{
    public function index(): JsonResponse
    {
        $posts = Post::query()
            ->with('author')
            ->where('published', true)
            ->orderBy('created_at', 'desc')
            ->limit(25)
            ->paginate(15);

        return response()->json($posts);
    }

    public function store(StorePostRequest $request): JsonResponse
    {
        $post = Post::create($request->validated());
        return response()->json($post, 201);
    }

    public function update(Request $request, Post $post): JsonResponse
    {
        $validated = $request->validate([
            'title' => 'required|string|max:255',
            'published' => ['boolean'],
        ]);
        $post->update($validated);
        return response()->json($post);
    }
}
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(
            Cow::Borrowed(b"app/Http/Controllers/PostController.php"),
            Cow::Borrowed(php.as_bytes()),
        );
        let program = parse_file(&arena, &file);
        let models = BTreeSet::from(["Post".to_string()]);
        let req_names = BTreeSet::from(["StorePostRequest".to_string()]);
        let (ctrls, inline_reqs) = extract_controllers_from_program(
            "app/Http/Controllers/PostController.php",
            &file,
            program,
            &models,
            &req_names,
        );

        assert_eq!(inline_reqs.len(), 1);
        assert_eq!(inline_reqs[0].name, "UpdatePostRequest");

        let defs = &ctrls[0].action_defs;
        assert_eq!(defs.len(), 3);

        assert_eq!(
            defs[0].pattern,
            ActionPattern::ListModel {
                model: "Post".to_string(),
                query: ListQuerySpec {
                    filters: vec![QueryFilterDef {
                        column: "published".to_string(),
                        op: "=".to_string(),
                        value: QueryFilterValue::Bool(true),
                    }],
                    orders: vec![QueryOrderDef {
                        column: "created_at".to_string(),
                        descending: true,
                    }],
                    eager_loads: vec!["author".to_string()],
                    limit: Some(25),
                    paginate: Some(15),
                },
            }
        );

        assert_eq!(defs[1].request_type.as_deref(), Some("StorePostRequest"));
        assert_eq!(
            defs[1].pattern,
            ActionPattern::CreateModel {
                model: "Post".to_string(),
                request_type: Some("StorePostRequest".to_string()),
            }
        );

        assert_eq!(defs[2].request_type.as_deref(), Some("UpdatePostRequest"));
        assert_eq!(
            defs[2].pattern,
            ActionPattern::UpdateModel {
                model: "Post".to_string(),
                request_type: Some("UpdatePostRequest".to_string()),
            }
        );
    }
}
