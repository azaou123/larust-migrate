use std::collections::BTreeSet;
use std::path::Path;

use larust_migrate_ir::{
    DiagnosticSeverity, EloquentModel, MigrationDiagnostic, PolicyAbilityDef, PolicyDef,
};
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::{Class, ClassLikeMember, Hint, Modifier, Program};
use mago_syntax::walker::MutWalker;

use crate::ast::{bytes_to_string, parse_php_file};
use crate::{AnalyzerError, collect_php_files, relative_path};

pub fn scan_policies(
    root: &Path,
    models: &[EloquentModel],
    diagnostics: &mut Vec<MigrationDiagnostic>,
) -> Result<Vec<PolicyDef>, AnalyzerError> {
    let dir = root.join("app/Policies");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let model_names: BTreeSet<String> = models.iter().map(|m| m.name.clone()).collect();
    let mut policies = Vec::new();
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

        policies.extend(extract_policies_from_program(
            &rel,
            &file,
            program,
            &model_names,
        ));
    }

    policies.sort_by(|a, b| a.name.cmp(&b.name).then(a.file_path.cmp(&b.file_path)));
    Ok(policies)
}

fn extract_policies_from_program(
    rel_path: &str,
    file: &File,
    program: &Program<'_>,
    model_names: &BTreeSet<String>,
) -> Vec<PolicyDef> {
    struct PolicyVisitor<'a> {
        rel_path: &'a str,
        file: &'a File,
        model_names: &'a BTreeSet<String>,
        policies: Vec<PolicyDef>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for PolicyVisitor<'_> {
        fn walk_in_class(&mut self, class: &'ast Class<'arena>, _context: &mut ()) {
            let name = bytes_to_string(class.name.value);
            let mut abilities = Vec::new();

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
                    if !is_public || method.is_static() || method_name.starts_with("__") {
                        continue;
                    }

                    let is_before = method_name == "before";
                    let second_param_model =
                        method.parameter_list.parameters.iter().nth(1).and_then(
                            |param| match &param.hint {
                                Some(Hint::Identifier(ident)) => {
                                    let candidate = bytes_to_string(ident.last_segment());
                                    self.model_names.contains(&candidate).then_some(candidate)
                                }
                                _ => None,
                            },
                        );

                    let accepts_model = !is_before && second_param_model.is_some();
                    let span = method.span();
                    let start = (span.start.offset as usize).min(self.file.contents.len());
                    let end = (span.end.offset as usize).min(self.file.contents.len());
                    let source_snippet = (start < end).then(|| {
                        String::from_utf8_lossy(&self.file.contents[start..end]).into_owned()
                    });

                    abilities.push(PolicyAbilityDef {
                        name: method_name,
                        accepts_model,
                        target_model: second_param_model,
                        is_before,
                        source_snippet,
                    });
                }
            }

            let inferred_from_name = name
                .strip_suffix("Policy")
                .filter(|s| self.model_names.contains(*s))
                .map(ToString::to_string);
            let target_model = inferred_from_name.or_else(|| {
                abilities
                    .iter()
                    .find_map(|a| (!a.is_before).then(|| a.target_model.clone()).flatten())
            });

            self.policies.push(PolicyDef {
                name,
                file_path: self.rel_path.to_string(),
                target_model,
                abilities,
            });
        }
    }

    let mut visitor = PolicyVisitor {
        rel_path,
        file,
        model_names,
        policies: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    visitor.policies
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use mago_database::file::File;
    use mago_syntax::parser::parse_file;

    use super::*;

    #[test]
    fn extracts_policy_abilities_and_target_models() {
        let php = r#"<?php
namespace App\Policies;

use App\Models\Cell;
use App\Models\User;

class CellPolicy
{
    public function before(User $user, string $ability, $cell = null)
    {
        return null;
    }

    public function viewAny(User $user): bool
    {
        return true;
    }

    public function update(User $user, Cell $cell): bool
    {
        return true;
    }
}
"#;
        let arena = mago_allocator::LocalArena::new();
        let file = File::ephemeral(
            Cow::Borrowed(b"app/Policies/CellPolicy.php"),
            Cow::Borrowed(php.as_bytes()),
        );
        let program = parse_file(&arena, &file);
        let models = BTreeSet::from(["User".to_string(), "Cell".to_string()]);
        let policies =
            extract_policies_from_program("app/Policies/CellPolicy.php", &file, program, &models);

        assert_eq!(policies.len(), 1);
        let policy = &policies[0];
        assert_eq!(policy.name, "CellPolicy");
        assert_eq!(policy.target_model.as_deref(), Some("Cell"));
        assert_eq!(policy.abilities.len(), 3);
        assert!(policy.abilities[0].is_before);
        assert!(!policy.abilities[0].accepts_model);
        assert_eq!(policy.abilities[1].name, "viewAny");
        assert!(!policy.abilities[1].accepts_model);
        assert_eq!(policy.abilities[2].name, "update");
        assert!(policy.abilities[2].accepts_model);
        assert_eq!(policy.abilities[2].target_model.as_deref(), Some("Cell"));
    }
}
