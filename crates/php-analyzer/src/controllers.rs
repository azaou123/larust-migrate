use std::collections::BTreeSet;
use std::path::Path;

use larust_migrate_ir::{
    ActionDef, ActionPattern, ControllerDef, DiagnosticSeverity, EloquentModel, FormRequestDef,
    MigrationDiagnostic,
};
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::{
    Argument, Block, Call, Class, ClassLikeMember, Expression, Foreach, Hint, Method, MethodBody,
    Modifier, NullSafePropertyAccess, Program, PropertyAccess,
};
use mago_syntax::walker::MutWalker;

use crate::ast::{
    bytes_to_string, expr_to_class_name, find_db_raw_lines, is_db_raw_call, member_selector_name,
    parse_php_file,
};
use crate::requests::extract_rules_map;
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_controllers(
    root: &Path,
    models: &[EloquentModel],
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
        let (ctrls, reqs) = extract_controllers_from_program(&rel, &file, program, &model_names);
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
) -> (Vec<ControllerDef>, Vec<FormRequestDef>) {
    struct ControllerVisitor<'a> {
        rel_path: &'a str,
        file: &'a File,
        model_names: &'a BTreeSet<String>,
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
                                    self.inline_requests.push(FormRequestDef {
                                        name: req_name,
                                        file_path: self.rel_path.to_string(),
                                        rules,
                                        controller: Some(name.clone()),
                                        action: Some(method_name.clone()),
                                    });
                                }
                                detect_action_pattern(method, block, self.model_names)
                            }
                            MethodBody::Abstract(_) => ActionPattern::Custom,
                        };

                        actions.push(method_name.clone());
                        action_defs.push(ActionDef {
                            name: method_name,
                            pattern,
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
        controllers: Vec::new(),
        inline_requests: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    (visitor.controllers, visitor.inline_requests)
}

fn detect_action_pattern(
    method: &Method<'_>,
    block: &Block<'_>,
    model_names: &BTreeSet<String>,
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
        list_model: Option<String>,
        find_model: Option<String>,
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
                    match m.as_str() {
                        "all" | "get" if self.list_model.is_none() => {
                            self.list_model = Some(cls);
                        }
                        "findOrFail" | "find" if self.find_model.is_none() => {
                            self.find_model = Some(cls);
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
                        "get" => {
                            if let Some(root_model) =
                                find_static_model_root(mc.object, self.model_names)
                                && self.list_model.is_none()
                            {
                                self.list_model = Some(root_model);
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
        list_model: None,
        find_model: None,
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
        if inspector.returns_json {
            return ActionPattern::ShowModel { model };
        }
    }

    if inspector.returns_json
        && let Some(model) = inspector.list_model
    {
        return ActionPattern::ListModel { model };
    }

    ActionPattern::Custom
}

fn find_static_model_root(expr: &Expression<'_>, model_names: &BTreeSet<String>) -> Option<String> {
    let mut current = expr;
    while let Expression::Call(call) = current {
        match call {
            Call::Method(mc) => current = mc.object,
            Call::StaticMethod(sc) => {
                let cls = expr_to_class_name(sc.class)?;
                return model_names.contains(&cls).then_some(cls);
            }
            _ => return None,
        }
    }
    None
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
        let (ctrls, reqs) = extract_controllers_from_program(
            "app/Http/Controllers/EventController.php",
            &file,
            program,
            &models,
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
        let (ctrls, _) = extract_controllers_from_program(
            "app/Http/Controllers/PostController.php",
            &file,
            program,
            &models,
        );

        assert_eq!(ctrls.len(), 1);
        let defs = &ctrls[0].action_defs;
        assert_eq!(defs.len(), 3);
        assert_eq!(
            defs[0].pattern,
            ActionPattern::ListModel {
                model: "Post".to_string()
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
                model: "Post".to_string()
            }
        );
        assert_eq!(
            defs[2].pattern,
            ActionPattern::DeleteModel {
                model: "Post".to_string()
            }
        );
    }
}
