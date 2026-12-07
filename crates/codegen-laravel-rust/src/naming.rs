pub fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    let mut prev_lower_or_digit = false;
    for ch in input.chars() {
        if ch == '-' || ch == ' ' || ch == '.' || ch == '/' || ch == '\\' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_lower_or_digit = false;
        } else if ch.is_uppercase() {
            if prev_lower_or_digit && !out.ends_with('_') {
                out.push('_');
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_lower_or_digit = false;
        } else {
            out.push(ch);
            prev_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        }
    }
    out.trim_matches('_').to_string()
}

pub fn to_kebab_case(input: &str) -> String {
    to_snake_case(input).replace('_', "-")
}

pub fn naive_pluralize(word: &str) -> String {
    if word.is_empty() {
        return String::new();
    }
    if word.ends_with('s') || word.ends_with('x') || word.ends_with('z') {
        format!("{word}es")
    } else if word.ends_with('y')
        && word.len() >= 2
        && !matches!(
            word.as_bytes()[word.len() - 2],
            b'a' | b'e' | b'i' | b'o' | b'u'
        )
    {
        format!("{}ies", &word[..word.len() - 1])
    } else {
        format!("{word}s")
    }
}

pub fn sanitize_ident(ident: &str) -> String {
    let snake = to_snake_case(ident);
    let candidate = if snake.is_empty() {
        "field".to_string()
    } else if snake.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("col_{snake}")
    } else {
        snake
    };

    match candidate.as_str() {
        "type" | "match" | "mod" | "ref" | "fn" | "struct" | "enum" | "impl" | "trait" | "pub"
        | "use" | "crate" | "super" | "self" | "Self" | "let" | "mut" | "const" | "static"
        | "if" | "else" | "for" | "while" | "loop" | "break" | "continue" | "return" | "async"
        | "await" | "move" | "where" | "as" | "in" | "dyn" | "abstract" | "become" | "box"
        | "do" | "final" | "macro" | "override" | "priv" | "try" | "typeof" | "unsized"
        | "virtual" | "yield" => format!("r#{candidate}"),
        _ => candidate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn naming_conversions() {
        assert_eq!(to_snake_case("PostController"), "post_controller");
        assert_eq!(to_snake_case("StorePostRequest"), "store_post_request");
        assert_eq!(to_kebab_case("acme/mini-blog"), "acme-mini-blog");
        assert_eq!(naive_pluralize("post"), "posts");
        assert_eq!(naive_pluralize("category"), "categories");
        assert_eq!(sanitize_ident("type"), "r#type");
    }
}
