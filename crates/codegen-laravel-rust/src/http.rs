use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{ControllerDef, FormRequestDef, LaravelProject, RouteDef};

use crate::naming::{sanitize_ident, to_snake_case};

pub struct HttpOutput {
    pub files: Vec<(PathBuf, String)>,
    pub has_web_routes: bool,
    pub has_api_routes: bool,
}

pub fn generate_http(project: &LaravelProject) -> HttpOutput {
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
    let mut handlers_mod = String::new();
    for ctrl in &project.controllers {
        let mod_name = controller_module_name(&ctrl.name);
        let _ = writeln!(handlers_mod, "pub mod {mod_name};");
        files.push((
            PathBuf::from(format!("src/http/handlers/{mod_name}.rs")),
            render_controller(ctrl, project),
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
            render_routes_file(&web_routes, project),
        ));
    }
    if has_api_routes {
        let _ = writeln!(routes_mod, "pub mod api;");
        files.push((
            PathBuf::from("src/routes/api.rs"),
            render_routes_file(&api_routes, project),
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

    for (field, rules) in &req.rules {
        let rust_name = sanitize_ident(field);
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
            attrs.push("required".to_string());
        } else if rule == "email" {
            attrs.push("email".to_string());
        } else if rule == "url" {
            attrs.push("url".to_string());
        } else if rule == "uuid" {
            attrs.push("uuid".to_string());
        } else if let Some(val) = rule.strip_prefix("max:") {
            if base_type == "String" {
                attrs.push(format!("max_length({val})"));
            } else {
                attrs.push(format!("max({val})"));
            }
        } else if let Some(val) = rule.strip_prefix("min:") {
            if base_type == "String" {
                attrs.push(format!("min_length({val})"));
            } else {
                attrs.push(format!("min({val})"));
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

fn render_controller(ctrl: &ControllerDef, project: &LaravelProject) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", ctrl.file_path);

    let route_params_by_action = collect_route_params_for_controller(&ctrl.name, project);
    let uses_params = route_params_by_action.values().any(|p| !p.is_empty());

    if uses_params {
        let _ = writeln!(out, "use laravel::prelude::*;");
        let _ = writeln!(out);
    }

    for (idx, action) in ctrl.actions.iter().enumerate() {
        if idx > 0 {
            let _ = writeln!(out);
        }
        let fn_name = sanitize_ident(action);
        let params = route_params_by_action
            .get(action)
            .cloned()
            .unwrap_or_default();

        let _ = writeln!(
            out,
            "// TODO(migrate): port business logic from {}::{}()",
            ctrl.file_path, action
        );
        if params.is_empty() {
            let _ = writeln!(
                out,
                "pub async fn {fn_name}() -> laravel::Result<String> {{"
            );
            let _ = writeln!(out, "    Ok(format!(\"TODO: {}.{}\"))", ctrl.name, action);
        } else if params.len() == 1 {
            let param_ident = sanitize_ident(&params[0]);
            let _ = writeln!(
                out,
                "pub async fn {fn_name}(Params({param_ident}): Params<String>) -> laravel::Result<String> {{"
            );
            let _ = writeln!(
                out,
                "    Ok(format!(\"TODO: {}.{} ({{{param_ident}}})\"))",
                ctrl.name, action
            );
        } else {
            let idents: Vec<_> = params.iter().map(|p| sanitize_ident(p)).collect();
            let types = vec!["String"; idents.len()].join(", ");
            let _ = writeln!(
                out,
                "pub async fn {fn_name}(Params(({})): Params<({types})>) -> laravel::Result<String> {{",
                idents.join(", ")
            );
            let _ = writeln!(out, "    let _ = ({});", idents.join(", "));
            let _ = writeln!(out, "    Ok(format!(\"TODO: {}.{}\"))", ctrl.name, action);
        }
        let _ = writeln!(out, "}}");
    }

    out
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

fn render_routes_file(routes: &[&RouteDef], project: &LaravelProject) -> String {
    let mut out = String::new();
    if let Some(first) = routes.first() {
        let _ = writeln!(out, "// Migrated from: {}", first.file_path);
    }
    let _ = writeln!(out, "use laravel::prelude::*;");

    let mut handler_mods = BTreeSet::new();
    for route in routes {
        if let Some((ctrl, _)) = route.handler.split_once('@')
            && project.controllers.iter().any(|c| c.name == ctrl)
        {
            handler_mods.insert(controller_module_name(ctrl));
        }
    }

    if !handler_mods.is_empty() {
        let _ = writeln!(out);
        let mods: Vec<_> = handler_mods.into_iter().collect();
        if mods.len() == 1 {
            let _ = writeln!(out, "use crate::http::handlers::{};", mods[0]);
        } else {
            let _ = writeln!(out, "use crate::http::handlers::{{{}}};", mods.join(", "));
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "pub fn routes(route: &mut Router) {{");

    for route in routes {
        if !route.middleware.is_empty() {
            let _ = writeln!(
                out,
                "    // TODO(migrate): attach middleware {:?}",
                route.middleware
            );
        }

        let verb = match route.method.as_str() {
            "GET" => "get",
            "POST" => "post",
            "PUT" => "put",
            "PATCH" => "patch",
            "DELETE" => "delete",
            "OPTIONS" => "options",
            other => {
                let _ = writeln!(
                    out,
                    "    // TODO(migrate): unsupported HTTP method `{other}` for {} -> {}",
                    route.uri, route.handler
                );
                continue;
            }
        };

        if let Some((ctrl, action)) = route.handler.split_once('@')
            && project.controllers.iter().any(|c| c.name == ctrl)
        {
            let mod_name = controller_module_name(ctrl);
            let fn_name = sanitize_ident(action);
            let _ = writeln!(
                out,
                "    route.{verb}({:?}, {mod_name}::{fn_name});",
                route.uri
            );
        } else {
            let _ = writeln!(
                out,
                "    // TODO(migrate): wire handler `{}` for {} {}",
                route.handler, route.method, route.uri
            );
        }
    }

    let _ = writeln!(out, "}}");
    out
}
