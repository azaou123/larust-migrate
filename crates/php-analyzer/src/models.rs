use std::collections::BTreeMap;
use std::path::Path;

use larust_migrate_ir::{
    DiagnosticSeverity, EloquentModel, MigrationDiagnostic, ModelRelation, RelationKind,
};
use mago_syntax::cst::{
    Argument, Call, Class, ClassLikeMember, Expression, MethodBody, Program, Property, PropertyItem,
};
use mago_syntax::walker::MutWalker;

use crate::ast::{
    bytes_to_string, expr_to_class_name, expr_to_string_literal, extract_kv_string_map,
    extract_string_array, member_selector_name, parse_php_file, variable_name,
};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_models(
    root: &Path,
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<EloquentModel>, AnalyzerError> {
    let dir = root.join("app/Models");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut models = Vec::new();
    for full_path in collect_php_files(&dir)? {
        let rel = relative_path(root, &full_path);
        if rel.contains("/Scopes/") {
            continue;
        }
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

        models.extend(extract_models_from_program(&rel, program));
    }

    models.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));
    Ok(models)
}

fn extract_models_from_program(rel_path: &str, program: &Program<'_>) -> Vec<EloquentModel> {
    struct ClassVisitor<'a> {
        rel_path: &'a str,
        models: Vec<EloquentModel>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for ClassVisitor<'_> {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            if let Some(implements) = &class.implements
                && implements
                    .types
                    .iter()
                    .any(|t| bytes_to_string(t.last_segment()) == "Scope")
            {
                return;
            }
            self.models
                .push(extract_model_from_class(self.rel_path, class));
        }
    }

    let mut visitor = ClassVisitor {
        rel_path,
        models: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    visitor.models
}

fn extract_model_from_class(rel_path: &str, class: &Class<'_>) -> EloquentModel {
    let name = bytes_to_string(class.name.value);
    let mut table_name = None;
    let mut fillable = Vec::new();
    let mut casts = BTreeMap::new();
    let mut relations = Vec::new();

    for member in class.members.iter() {
        match member {
            ClassLikeMember::Property(Property::Plain(plain)) => {
                for item in plain.items.iter() {
                    if let PropertyItem::Concrete(concrete) = item {
                        let prop_name = bytes_to_string(concrete.variable.name);
                        match prop_name.as_str() {
                            "$table" => {
                                table_name = expr_to_string_literal(concrete.value);
                            }
                            "$fillable" => {
                                if let Some(items) = extract_string_array(concrete.value) {
                                    fillable = items;
                                }
                            }
                            "$casts" => {
                                if let Some(map) = extract_kv_string_map(concrete.value) {
                                    casts = map;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            ClassLikeMember::Method(method) => {
                let method_name = bytes_to_string(method.name.value);
                if let MethodBody::Concrete(block) = &method.body {
                    let mut rel_visitor = RelationVisitor::default();
                    rel_visitor.walk_block(block, &mut ());
                    if let Some((kind, target_model, foreign_key)) = rel_visitor.found {
                        relations.push(ModelRelation {
                            name: method_name,
                            kind,
                            target_model,
                            foreign_key,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    EloquentModel {
        name,
        file_path: rel_path.to_string(),
        table_name,
        fillable,
        casts,
        relations,
    }
}

#[derive(Default)]
struct RelationVisitor {
    found: Option<(RelationKind, String, Option<String>)>,
}

impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for RelationVisitor {
    fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
        if self.found.is_some() {
            return;
        }
        let Call::Method(mc) = call else {
            return;
        };
        let Expression::Variable(var) = mc.object else {
            return;
        };
        if variable_name(var).as_deref() != Some("$this") {
            return;
        }
        let Some(method_name) = member_selector_name(&mc.method) else {
            return;
        };
        let kind = match method_name.as_str() {
            "belongsTo" => RelationKind::BelongsTo,
            "hasMany" => RelationKind::HasMany,
            "hasOne" => RelationKind::HasOne,
            "belongsToMany" => RelationKind::BelongsToMany,
            "morphTo" => RelationKind::MorphTo,
            "morphMany" => RelationKind::MorphMany,
            _ => return,
        };

        let mut args = mc.argument_list.arguments.iter();
        let target_model = args
            .next()
            .and_then(|arg| match arg {
                Argument::Positional(p) => expr_to_class_name(p.value),
                Argument::Named(n) => expr_to_class_name(n.value),
            })
            .unwrap_or_else(|| "Unknown".to_string());

        let foreign_key = args.next().and_then(|arg| match arg {
            Argument::Positional(p) => expr_to_string_literal(p.value),
            Argument::Named(n) => expr_to_string_literal(n.value),
        });

        self.found = Some((kind, target_model, foreign_key));
    }
}
