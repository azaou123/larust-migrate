use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

use mago_allocator::LocalArena;
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::{
    Access, ArrayElement, Call, ClassLikeConstantSelector, ClassLikeMemberSelector, Expression,
    Literal, Program, StaticMethodCall, Variable,
};
use mago_syntax::parser::parse_file;
use mago_syntax::walker::MutWalker;

use crate::AnalyzerError;

/// Reads a PHP file from disk and parses it into a Mago CST inside `arena`.
pub fn parse_php_file<'arena>(
    arena: &'arena LocalArena,
    rel_path: &str,
    full_path: &Path,
) -> Result<(File, &'arena Program<'arena>), AnalyzerError> {
    let bytes = std::fs::read(full_path).map_err(|source| AnalyzerError::Io {
        path: full_path.to_path_buf(),
        source,
    })?;
    let file = File::ephemeral(Cow::Owned(rel_path.as_bytes().to_vec()), Cow::Owned(bytes));
    let program = parse_file(arena, &file);
    Ok((file, program))
}

pub fn bytes_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn last_ident_segment(name: &str) -> String {
    name.rsplit('\\').next().unwrap_or(name).to_string()
}

pub fn member_selector_name(selector: &ClassLikeMemberSelector<'_>) -> Option<String> {
    match selector {
        ClassLikeMemberSelector::Identifier(ident) => Some(bytes_to_string(ident.value)),
        _ => None,
    }
}

pub fn constant_selector_name(selector: &ClassLikeConstantSelector<'_>) -> Option<String> {
    match selector {
        ClassLikeConstantSelector::Identifier(ident) => Some(bytes_to_string(ident.value)),
        _ => None,
    }
}

pub fn variable_name(var: &Variable<'_>) -> Option<String> {
    match var {
        Variable::Direct(direct) => Some(bytes_to_string(direct.name)),
        _ => None,
    }
}

pub fn expr_to_string_literal(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::Parenthesized(p) => expr_to_string_literal(p.expression),
        Expression::Literal(Literal::String(s)) => {
            if let Some(val) = s.value {
                Some(bytes_to_string(val))
            } else {
                let raw = bytes_to_string(s.raw);
                let trimmed = raw
                    .strip_prefix('\'')
                    .and_then(|r| r.strip_suffix('\''))
                    .or_else(|| raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')))
                    .unwrap_or(&raw);
                Some(trimmed.to_string())
            }
        }
        _ => None,
    }
}

pub fn expr_to_literal_display(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::Parenthesized(p) => expr_to_literal_display(p.expression),
        Expression::Literal(lit) => match lit {
            Literal::String(_) => expr_to_string_literal(expr).map(|s| format!("{s:?}")),
            Literal::Integer(i) => Some(bytes_to_string(i.raw)),
            Literal::Float(f) => Some(bytes_to_string(f.raw)),
            Literal::True(_) => Some("true".to_string()),
            Literal::False(_) => Some("false".to_string()),
            Literal::Null(_) => Some("null".to_string()),
        },
        _ => None,
    }
}

pub fn expr_to_u32(expr: &Expression<'_>) -> Option<u32> {
    match expr {
        Expression::Parenthesized(p) => expr_to_u32(p.expression),
        Expression::Literal(Literal::Integer(i)) => i.value.and_then(|v| u32::try_from(v).ok()),
        _ => None,
    }
}

/// Extracts a short class name from `Post::class`, `App\Models\Post`, or `'Post'`.
pub fn expr_to_class_name(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::Parenthesized(p) => expr_to_class_name(p.expression),
        Expression::Identifier(ident) => Some(bytes_to_string(ident.last_segment())),
        Expression::Access(Access::ClassConstant(cc)) => {
            let const_name = constant_selector_name(&cc.constant)?;
            if const_name.eq_ignore_ascii_case("class") {
                expr_to_class_name(cc.class)
            } else {
                None
            }
        }
        Expression::Literal(Literal::String(_)) => {
            expr_to_string_literal(expr).map(|s| last_ident_segment(&s))
        }
        _ => None,
    }
}

pub fn extract_string_array(expr: &Expression<'_>) -> Option<Vec<String>> {
    let elements = match expr {
        Expression::Parenthesized(p) => return extract_string_array(p.expression),
        Expression::Array(arr) => &arr.elements,
        Expression::LegacyArray(arr) => &arr.elements,
        _ => return None,
    };

    let mut out = Vec::new();
    for elem in elements.iter() {
        if let ArrayElement::Value(val) = elem
            && let Some(s) = expr_to_string_literal(val.value)
        {
            out.push(s);
        }
    }
    Some(out)
}

pub fn extract_kv_string_map(expr: &Expression<'_>) -> Option<BTreeMap<String, String>> {
    let elements = match expr {
        Expression::Parenthesized(p) => return extract_kv_string_map(p.expression),
        Expression::Array(arr) => &arr.elements,
        Expression::LegacyArray(arr) => &arr.elements,
        _ => return None,
    };

    let mut out = BTreeMap::new();
    for elem in elements.iter() {
        if let ArrayElement::KeyValue(kv) = elem
            && let (Some(k), Some(v)) = (
                expr_to_string_literal(kv.key),
                expr_to_string_literal(kv.value),
            )
        {
            out.insert(k, v);
        }
    }
    Some(out)
}

/// Checks if a `StaticMethodCall` is `DB::raw(...)` or `DB::statement(...)`.
pub fn is_db_raw_call(call: &StaticMethodCall<'_>) -> bool {
    let Some(class_name) = expr_to_class_name(call.class) else {
        return false;
    };
    let Some(method_name) = member_selector_name(&call.method) else {
        return false;
    };
    class_name == "DB" && (method_name == "raw" || method_name == "statement")
}

/// Collects 1-based line numbers of every `DB::raw(...)` call inside a parsed PHP program.
pub fn find_db_raw_lines(file: &File, program: &Program<'_>) -> Vec<usize> {
    struct DbRawVisitor<'a> {
        file: &'a File,
        lines: Vec<usize>,
    }

    impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for DbRawVisitor<'_> {
        fn walk_in_call(&mut self, call: &'ast Call<'arena>, _context: &mut ()) {
            if let Call::StaticMethod(static_call) = call
                && is_db_raw_call(static_call)
            {
                let line = self.file.line_number(static_call.span().start.offset) as usize + 1;
                self.lines.push(line);
            }
        }
    }

    let mut visitor = DbRawVisitor {
        file,
        lines: Vec::new(),
    };
    visitor.walk_program(program, &mut ());
    visitor.lines
}
