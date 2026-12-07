use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{ActionPattern, ControllerDef, FormRequestDef, LaravelProject, RouteDef};

use crate::naming::{sanitize_ident, to_snake_case};

pub struct HttpOutput {
    pub files: Vec<(PathBuf, String)>,
    pub has_web_routes: bool,
    pub has_api_routes: bool,
}

pub fn generate_http(project: &LaravelProject, include_data: bool) -> HttpOutput {
    let mut files = Vec::new();

    // 1. Form Requests -> src/http/requests/
    let mut requests_mod = String::new();
    for req in &project.form_requests {
        let mod_name = to_snake_case(&req.name);
        let _ = writeln!(requests_mod, "pub mod {mod_name};");
        let _ = writeln!(requests_mod, "pub use {mod_name}::{};", req.name);
        files.push((
            PathBuf::from(format!("src/http/requests/{mod_name}.rs")),
            render_form_request(req),
        ));
    }
    if project.form_requests.is_empty() {
        let _ = writeln!(requests_mod, "// No FormRequests discovered.");
    }
    files.push((PathBuf::from("src/http/requests/mod.rs"), requests_mod));

    // 2. Controllers -> src/http/handlers/
    let controller_mods = assign_controller_modules(&project.controllers);
    let mut handlers_mod = String::new();
    let mut handler_param_counts: BTreeMap<(String, String), usize> = BTreeMap::new();

    for ctrl in &project.controllers {
        let mod_name = controller_mods
            .get(&ctrl.file_path)
            .expect("assigned controller module");
        let _ = writeln!(handlers_mod, "pub mod {mod_name};");
        let (code, param_counts) = render_controller(ctrl, project, include_data);
        for (action, count) in param_counts {
            handler_param_counts.insert((ctrl.name.clone(), action), count);
        }
        files.push((
            PathBuf::from(format!("src/http/handlers/{mod_name}.rs")),
            code,
        ));
    }
    if project.controllers.is_empty() {
        let _ = writeln!(handlers_mod, "// No controllers discovered.");
    }
    files.push((PathBuf::from("src/http/handlers/mod.rs"), handlers_mod));

    // 3. src/http/mod.rs
    files.push((
        PathBuf::from("src/http/mod.rs"),
        "pub mod handlers;\npub mod requests;\n".to_string(),
    ));

    // 4. Routes -> src/routes/
    let mut api_routes = Vec::new();
    let mut web_routes = Vec::new();
    for route in &project.routes {
        if route.file_path.contains("api.php") {
            api_routes.push(route);
        } else {
            web_routes.push(route);
        }
    }

    let has_api_routes = !api_routes.is_empty();
    let has_web_routes = !web_routes.is_empty();

    let mut routes_mod = String::new();
    if has_web_routes {
        let _ = writeln!(routes_mod, "pub mod web;");
        files.push((
            PathBuf::from("src/routes/web.rs"),
            render_routes_file(
                &web_routes,
                project,
                &controller_mods,
                &handler_param_counts,
            ),
        ));
    }
    if has_api_routes {
        let _ = writeln!(routes_mod, "pub mod api;");
        files.push((
            PathBuf::from("src/routes/api.rs"),
            render_routes_file(
                &api_routes,
                project,
                &controller_mods,
                &handler_param_counts,
            ),
        ));
    }
    if !has_web_routes && !has_api_routes {
        let _ = writeln!(routes_mod, "// No routes discovered.");
    }
    files.push((PathBuf::from("src/routes/mod.rs"), routes_mod));

    HttpOutput {
        files,
        has_web_routes,
        has_api_routes,
    }
}

fn assign_controller_modules(controllers: &[ControllerDef]) -> BTreeMap<String, String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for ctrl in controllers {
        let base = controller_module_name(&ctrl.name);
        *counts.entry(base).or_default() += 1;
    }

    let mut assigned = BTreeMap::new();
    let mut seen_mods = BTreeSet::new();
    for ctrl in controllers {
        let base = controller_module_name(&ctrl.name);
        let candidate =
            if counts.get(&base).copied().unwrap_or(0) <= 1 && !seen_mods.contains(&base) {
                base
            } else {
                let trimmed_path = ctrl
                    .file_path
                    .strip_prefix("app/Http/Controllers/")
                    .unwrap_or(&ctrl.file_path)
                    .trim_end_matches(".php")
                    .trim_end_matches("Controller");
                to_snake_case(trimmed_path)
            };
        let mut unique = candidate.clone();
        let mut suffix = 2;
        while !seen_mods.insert(unique.clone()) {
            unique = format!("{candidate}_{suffix}");
            suffix += 1;
        }
        assigned.insert(ctrl.file_path.clone(), unique);
    }
    assigned
}

pub fn controller_module_name(controller_name: &str) -> String {
    let trimmed = controller_name
        .strip_suffix("Controller")
        .filter(|s| !s.is_empty())
        .unwrap_or(controller_name);
    to_snake_case(trimmed)
}

fn render_form_request(req: &FormRequestDef) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", req.file_path);
    let _ = writeln!(
        out,
        "// TODO(migrate): verify authorization logic (`authorize()`) from PHP FormRequest"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "#[laravel::input]");
    let _ = writeln!(out, "#[validate(anyone)]");
    let _ = writeln!(out, "pub struct {} {{", req.name);

    let mut seen_fields = BTreeSet::new();
    for (field, rules) in &req.rules {
        if field.contains('.') || field.contains('*') {
            let _ = writeln!(
                out,
                "    // TODO(migrate): nested/wildcard validation field `{field}`"
            );
            continue;
        }
        let rust_name = sanitize_ident(field);
        if !seen_fields.insert(rust_name.clone()) {
            continue;
        }
        let (rust_type, attrs, todo_notes) = map_validation_rules(rules);

        for note in todo_notes {
            let _ = writeln!(out, "    // TODO(migrate): {note}");
        }
        if !attrs.is_empty() {
            let _ = writeln!(out, "    #[validate({})]", attrs.join(", "));
        }
        if rust_name != *field {
            let _ = writeln!(out, "    #[serde(rename = {field:?})]");
        }
        let _ = writeln!(out, "    pub {rust_name}: {rust_type},");
    }

    let _ = writeln!(out, "}}");
    out
}

fn map_validation_rules(rules: &[String]) -> (String, Vec<String>, Vec<String>) {
    let is_required = rules.iter().any(|r| r == "required");
    let is_bool = rules.iter().any(|r| r == "boolean" || r == "bool");
    let is_int = rules.iter().any(|r| r == "integer" || r == "int");
    let is_float = rules.iter().any(|r| r == "numeric" || r == "float");
    let is_file = rules.iter().any(|r| {
        r == "file" || r == "image" || r.starts_with("mimes:") || r.starts_with("mimetypes:")
    });

    let base_type = if is_bool {
        "bool"
    } else if is_int {
        "i64"
    } else if is_float {
        "f64"
    } else {
        "String"
    };

    let rust_type = if is_required {
        base_type.to_string()
    } else {
        format!("Option<{base_type}>")
    };

    let mut attrs = Vec::new();
    let mut todos = Vec::new();

    for rule in rules {
        if rule == "required" {
            if base_type == "String" {
                attrs.push("required".to_string());
            }
        } else if rule == "email" && base_type == "String" {
            attrs.push("email".to_string());
        } else if rule == "url" && base_type == "String" {
            attrs.push("url".to_string());
        } else if rule == "uuid" && base_type == "String" {
            attrs.push("uuid".to_string());
        } else if let Some(val) = rule.strip_prefix("max:") {
            if is_file {
                todos.push(format!("file size rule `{rule}`"));
            } else if base_type == "String" {
                if let Ok(n) = val.parse::<u64>() {
                    attrs.push(format!("max_length({n})"));
                } else {
                    todos.push(format!("unmapped validation rule `{rule}`"));
                }
            } else if base_type == "i64" {
                if let Ok(n) = val.parse::<i64>() {
                    attrs.push(format!("max_value({n})"));
                } else {
                    todos.push(format!("unmapped validation rule `{rule}`"));
                }
            } else if base_type == "f64" {
                if let Ok(n) = val.parse::<f64>() {
                    attrs.push(format!("max_value({n})"));
                } else {
                    todos.push(format!("unmapped validation rule `{rule}`"));
                }
            }
        } else if let Some(val) = rule.strip_prefix("min:") {
            if is_file {
                todos.push(format!("file size rule `{rule}`"));
            } else if base_type == "String" {
                if let Ok(n) = val.parse::<u64>() {
                    attrs.push(format!("min_length({n})"));
                } else {
                    todos.push(format!("unmapped validation rule `{rule}`"));
                }
            } else if base_type == "i64" {
                if let Ok(n) = val.parse::<i64>() {
                    attrs.push(format!("min_value({n})"));
                } else {
                    todos.push(format!("unmapped validation rule `{rule}`"));
                }
            } else if base_type == "f64" {
                if let Ok(n) = val.parse::<f64>() {
                    attrs.push(format!("min_value({n})"));
                } else {
                    todos.push(format!("unmapped validation rule `{rule}`"));
                }
            }
        } else if matches!(
            rule.as_str(),
            "string" | "boolean" | "bool" | "integer" | "int" | "numeric" | "float" | "nullable"
        ) {
            // Enforced directly by the Rust field type / Option wrapper.
        } else {
            todos.push(format!("unmapped validation rule `{rule}`"));
        }
    }

    (rust_type, attrs, todos)
}

fn render_controller(
    ctrl: &ControllerDef,
    project: &LaravelProject,
    include_data: bool,
) -> (String, BTreeMap<String, usize>) {
    let route_params_by_action = collect_route_params_for_controller(&ctrl.name, project);
    let mut request_by_action: BTreeMap<String, &FormRequestDef> = BTreeMap::new();
    for req in &project.form_requests {
        if req.controller.as_deref() == Some(ctrl.name.as_str())
            && let Some(action) = &req.action
        {
            request_by_action.entry(action.clone()).or_insert(req);
        }
    }

    let pattern_by_action: BTreeMap<&str, &ActionPattern> = ctrl
        .action_defs
        .iter()
        .map(|d| (d.name.as_str(), &d.pattern))
        .collect();

    let model_exists = |m: &str| project.models.iter().any(|model| model.name == m);

    let resolve_crud =
        |action: &str, params_len: usize, has_valid: bool| -> Option<ActionPattern> {
            if !include_data || has_valid {
                return None;
            }
            let pat = pattern_by_action.get(action).copied()?;
            match pat {
                ActionPattern::ListModel { model } if params_len == 0 && model_exists(model) => {
                    Some((*pat).clone())
                }
                ActionPattern::ShowModel { model } if params_len == 1 && model_exists(model) => {
                    Some((*pat).clone())
                }
                ActionPattern::DeleteModel { model } if params_len == 1 && model_exists(model) => {
                    Some((*pat).clone())
                }
                _ => None,
            }
        };

    let mut uses_prelude = false;
    let mut imported_reqs = BTreeSet::new();
    let mut imported_models = BTreeSet::new();

    for action in &ctrl.actions {
        let params_len = route_params_by_action.get(action).map_or(0, Vec::len);
        let has_valid = request_by_action.contains_key(action);
        if params_len > 0 || has_valid {
            uses_prelude = true;
        }
        if let Some(req) = request_by_action.get(action) {
            imported_reqs.insert(req.name.as_str());
        }
        if let Some(crud) = resolve_crud(action, params_len, has_valid) {
            uses_prelude = true;
            match crud {
                ActionPattern::ListModel { model }
                | ActionPattern::ShowModel { model }
                | ActionPattern::DeleteModel { model } => {
                    imported_models.insert(model);
                }
                ActionPattern::Custom => {}
            }
        }
    }

    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", ctrl.file_path);

    if uses_prelude {
        let _ = writeln!(out, "use laravel::prelude::*;");
    }
    if !imported_reqs.is_empty() {
        let reqs: Vec<_> = imported_reqs.into_iter().collect();
        if reqs.len() == 1 {
            let _ = writeln!(out, "use crate::http::requests::{};", reqs[0]);
        } else {
            let _ = writeln!(out, "use crate::http::requests::{{{}}};", reqs.join(", "));
        }
    }
    if !imported_models.is_empty() {
        let models: Vec<_> = imported_models.into_iter().collect();
        if models.len() == 1 {
            let _ = writeln!(out, "use crate::models::{};", models[0]);
        } else {
            let _ = writeln!(out, "use crate::models::{{{}}};", models.join(", "));
        }
    }
    if uses_prelude {
        let _ = writeln!(out);
    }

    let mut emitted_counts = BTreeMap::new();
    let mut seen_fn_names = BTreeSet::new();

    for (idx, action) in ctrl.actions.iter().enumerate() {
        let fn_name = sanitize_ident(action);
        if !seen_fn_names.insert(fn_name.clone()) {
            continue;
        }
        if idx > 0 {
            let _ = writeln!(out);
        }
        let params = route_params_by_action
            .get(action)
            .cloned()
            .unwrap_or_default();
        emitted_counts.insert(action.clone(), params.len());

        let has_valid = request_by_action.contains_key(action);
        if let Some(crud) = resolve_crud(action, params.len(), has_valid) {
            let _ = writeln!(
                out,
                "// Migrated deterministically from {}::{}()",
                ctrl.file_path, action
            );
            match crud {
                ActionPattern::ListModel { model } => {
                    let _ = writeln!(
                        out,
                        "pub async fn {fn_name}() -> laravel::Result<Json<Vec<{model}>>> {{"
                    );
                    let _ = writeln!(out, "    let items = {model}::all().await?;");
                    let _ = writeln!(out, "    Ok(Json(items))");
                    let _ = writeln!(out, "}}");
                }
                ActionPattern::ShowModel { model } => {
                    let _ = writeln!(
                        out,
                        "pub async fn {fn_name}(Params(id): Params<i64>) -> laravel::Result<Json<{model}>> {{"
                    );
                    let _ = writeln!(
                        out,
                        "    let item = {model}::query().find_or_fail(id).await?;"
                    );
                    let _ = writeln!(out, "    Ok(Json(item))");
                    let _ = writeln!(out, "}}");
                }
                ActionPattern::DeleteModel { model } => {
                    let _ = writeln!(
                        out,
                        "pub async fn {fn_name}(Params(id): Params<i64>) -> laravel::Result<laravel::axum::http::StatusCode> {{"
                    );
                    let _ = writeln!(
                        out,
                        "    let item = {model}::query().find_or_fail(id).await?;"
                    );
                    let _ = writeln!(out, "    item.delete().await?;");
                    let _ = writeln!(out, "    Ok(laravel::axum::http::StatusCode::NO_CONTENT)");
                    let _ = writeln!(out, "}}");
                }
                ActionPattern::Custom => {}
            }
            continue;
        }

        let req_arg = request_by_action
            .get(action)
            .map(|req| format!("Valid(_input): Valid<{}>", req.name));

        let mut fn_args = Vec::new();
        let mut param_idents = Vec::new();
        if params.len() == 1 {
            let param_ident = sanitize_ident(&params[0]);
            fn_args.push(format!("Params({param_ident}): Params<String>"));
            param_idents.push(param_ident);
        } else if params.len() > 1 {
            let mut idents = Vec::new();
            let mut seen_idents = BTreeSet::new();
            for (i, p) in params.iter().enumerate() {
                let mut ident = sanitize_ident(p);
                if !seen_idents.insert(ident.clone()) {
                    ident = format!("{ident}_{i}");
                    seen_idents.insert(ident.clone());
                }
                idents.push(ident);
            }
            let types = vec!["String"; idents.len()].join(", ");
            fn_args.push(format!(
                "Params(({})): Params<({types})>",
                idents.join(", ")
            ));
            param_idents = idents;
        }
        if let Some(valid_arg) = req_arg {
            fn_args.push(valid_arg);
        }

        let _ = writeln!(
            out,
            "// TODO(migrate): port business logic from {}::{}()",
            ctrl.file_path, action
        );
        let _ = writeln!(
            out,
            "pub async fn {fn_name}({}) -> laravel::Result<String> {{",
            fn_args.join(", ")
        );
        if param_idents.len() == 1 {
            let p = &param_idents[0];
            let _ = writeln!(
                out,
                "    Ok(format!(\"TODO: {}.{} ({{{p}}})\"))",
                ctrl.name, action
            );
        } else if param_idents.len() > 1 {
            let _ = writeln!(out, "    let _ = ({});", param_idents.join(", "));
            let _ = writeln!(out, "    Ok(format!(\"TODO: {}.{}\"))", ctrl.name, action);
        } else {
            let _ = writeln!(out, "    Ok(format!(\"TODO: {}.{}\"))", ctrl.name, action);
        }
        let _ = writeln!(out, "}}");
    }

    (out, emitted_counts)
}

fn collect_route_params_for_controller(
    controller_name: &str,
    project: &LaravelProject,
) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    for route in &project.routes {
        if let Some((ctrl, action)) = route.handler.split_once('@')
            && ctrl == controller_name
        {
            let params = extract_uri_params(&route.uri);
            map.entry(action.to_string()).or_insert(params);
        }
    }
    map
}

fn extract_uri_params(uri: &str) -> Vec<String> {
    let mut params = Vec::new();
    for segment in uri.split('/') {
        if let Some(inner) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            let clean = inner.trim_start_matches('*').trim_end_matches('?');
            if !clean.is_empty() {
                params.push(clean.to_string());
            }
        }
    }
    params
}

fn render_routes_file(
    routes: &[&RouteDef],
    project: &LaravelProject,
    controller_mods: &BTreeMap<String, String>,
    handler_param_counts: &BTreeMap<(String, String), usize>,
) -> String {
    let mut used_mods = BTreeSet::new();
    let mut body_lines = Vec::new();

    for route in routes {
        if !route.middleware.is_empty() {
            body_lines.push(format!(
                "    // TODO(migrate): attach middleware {:?}",
                route.middleware
            ));
        }

        let verb = match route.method.as_str() {
            "GET" => "get",
            "POST" => "post",
            "PUT" => "put",
            "PATCH" => "patch",
            "DELETE" => "delete",
            "OPTIONS" => "options",
            other => {
                body_lines.push(format!(
                    "    // TODO(migrate): unsupported HTTP method `{other}` for {} -> {}",
                    route.uri, route.handler
                ));
                continue;
            }
        };

        if let Some((ctrl_name, action)) = route.handler.split_once('@')
            && let Some(ctrl) = project.controllers.iter().find(|c| c.name == ctrl_name)
            && ctrl.actions.iter().any(|a| a == action)
        {
            let route_param_count = extract_uri_params(&route.uri).len();
            let handler_params = handler_param_counts
                .get(&(ctrl.name.clone(), action.to_string()))
                .copied()
                .unwrap_or(0);

            if route_param_count != handler_params {
                body_lines.push(format!(
                    "    // TODO(migrate): parameter count mismatch ({route_param_count} vs {handler_params}) for {} {} -> {}",
                    route.method, route.uri, route.handler
                ));
                continue;
            }

            let mod_name = controller_mods
                .get(&ctrl.file_path)
                .expect("assigned controller module");
            let fn_name = sanitize_ident(action);
            used_mods.insert(mod_name.clone());
            body_lines.push(format!(
                "    route.{verb}({:?}, {mod_name}::{fn_name});",
                route.uri
            ));
        } else {
            body_lines.push(format!(
                "    // TODO(migrate): wire handler `{}` for {} {}",
                route.handler, route.method, route.uri
            ));
        }
    }

    let mut out = String::new();
    if let Some(first) = routes.first() {
        let _ = writeln!(out, "// Migrated from: {}", first.file_path);
    }
    let _ = writeln!(out, "use laravel::prelude::*;");

    if !used_mods.is_empty() {
        let _ = writeln!(out);
        let mods: Vec<_> = used_mods.into_iter().collect();
        if mods.len() == 1 {
            let _ = writeln!(out, "use crate::http::handlers::{};", mods[0]);
        } else {
            let _ = writeln!(out, "use crate::http::handlers::{{{}}};", mods.join(", "));
        }
    }

    let _ = writeln!(out);
    let route_param = if body_lines
        .iter()
        .any(|l| l.trim_start().starts_with("route."))
    {
        "route"
    } else {
        "_route"
    };
    let _ = writeln!(out, "pub fn routes({route_param}: &mut Router) {{");
    for line in body_lines {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "}}");
    out
}

#[cfg(test)]
mod tests {
    use super::map_validation_rules;

    #[test]
    fn maps_string_and_numeric_validation_bounds() {
        let (ty, attrs, todos) = map_validation_rules(&[
            "required".to_string(),
            "string".to_string(),
            "min:3".to_string(),
            "max:255".to_string(),
        ]);
        assert_eq!(ty, "String");
        assert_eq!(attrs, vec!["required", "min_length(3)", "max_length(255)"]);
        assert!(todos.is_empty());

        let (num_ty, num_attrs, num_todos) = map_validation_rules(&[
            "required".to_string(),
            "integer".to_string(),
            "min:-1".to_string(),
            "max:100".to_string(),
        ]);
        assert_eq!(num_ty, "i64");
        assert_eq!(num_attrs, vec!["min_value(-1)", "max_value(100)"]);
        assert!(num_todos.is_empty());
    }
}
