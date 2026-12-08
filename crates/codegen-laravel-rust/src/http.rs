use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use larust_migrate_ir::{
    ActionDef, ActionPattern, ControllerDef, FormRequestDef, LaravelProject, ListQuerySpec,
    MiddlewareDef, QueryFilterValue, RouteDef,
};

use crate::models::{ModelSchemaInfo, RenderedField, collect_model_schemas};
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
    let model_schemas = if include_data {
        collect_model_schemas(project)
    } else {
        BTreeMap::new()
    };
    let controller_mods = assign_controller_modules(&project.controllers);
    let mut handlers_mod = String::new();
    let mut handler_param_counts: BTreeMap<(String, String), usize> = BTreeMap::new();

    for ctrl in &project.controllers {
        let mod_name = controller_mods
            .get(&ctrl.file_path)
            .expect("assigned controller module");
        let _ = writeln!(handlers_mod, "pub mod {mod_name};");
        let (code, param_counts) = render_controller(ctrl, project, include_data, &model_schemas);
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

    // 2.5 Middleware -> src/http/middleware/
    let mw_fn_names = assign_middleware_functions(&project.middleware);
    let has_middleware = !project.middleware.is_empty();
    if has_middleware {
        let mut mw_mod = String::new();
        for mw in &project.middleware {
            let fn_name = mw_fn_names
                .get(&(mw.file_path.clone(), mw.name.clone()))
                .expect("assigned middleware function name");
            let _ = writeln!(mw_mod, "#[path = \"{fn_name}.rs\"]");
            let _ = writeln!(mw_mod, "mod {fn_name}_mod;");
            let _ = writeln!(mw_mod, "pub use {fn_name}_mod::{fn_name};");
            files.push((
                PathBuf::from(format!("src/http/middleware/{fn_name}.rs")),
                render_middleware_file(mw, fn_name),
            ));
        }
        files.push((PathBuf::from("src/http/middleware/mod.rs"), mw_mod));
    }

    // 3. src/http/mod.rs
    let http_mod = if has_middleware {
        "pub mod handlers;\npub mod middleware;\npub mod requests;\n"
    } else {
        "pub mod handlers;\npub mod requests;\n"
    };
    files.push((PathBuf::from("src/http/mod.rs"), http_mod.to_string()));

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
                &mw_fn_names,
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
                &mw_fn_names,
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

fn infer_validation_field_type(rules: &[String]) -> (&'static str, bool) {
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

    (base_type, is_required)
}

fn map_validation_rules(rules: &[String]) -> (String, Vec<String>, Vec<String>) {
    let (base_type, is_required) = infer_validation_field_type(rules);
    let is_file = rules.iter().any(|r| {
        r == "file" || r == "image" || r.starts_with("mimes:") || r.starts_with("mimetypes:")
    });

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
    model_schemas: &BTreeMap<String, ModelSchemaInfo>,
) -> (String, BTreeMap<String, usize>) {
    let route_params_by_action = collect_route_params_for_controller(&ctrl.name, project);
    let request_by_name: BTreeMap<&str, &FormRequestDef> = project
        .form_requests
        .iter()
        .map(|r| (r.name.as_str(), r))
        .collect();
    let mut request_by_ctrl_action: BTreeMap<String, &FormRequestDef> = BTreeMap::new();
    for req in &project.form_requests {
        if req.controller.as_deref() == Some(ctrl.name.as_str())
            && let Some(action) = &req.action
        {
            request_by_ctrl_action.entry(action.clone()).or_insert(req);
        }
    }

    let action_def_by_name: BTreeMap<&str, &ActionDef> = ctrl
        .action_defs
        .iter()
        .map(|d| (d.name.as_str(), d))
        .collect();

    let resolve_request = |action: &str| -> Option<&FormRequestDef> {
        action_def_by_name
            .get(action)
            .and_then(|d| d.request_type.as_deref())
            .and_then(|name| request_by_name.get(name).copied())
            .or_else(|| request_by_ctrl_action.get(action).copied())
    };

    let model_exists = |m: &str| project.models.iter().any(|model| model.name == m);

    let resolve_crud =
        |action: &str, params_len: usize, req: Option<&FormRequestDef>| -> Option<ActionPattern> {
            if !include_data {
                return None;
            }
            let pat = &action_def_by_name.get(action)?.pattern;
            match pat {
                ActionPattern::ListModel { model, .. }
                    if params_len == 0 && req.is_none() && model_exists(model) =>
                {
                    Some(pat.clone())
                }
                ActionPattern::ShowModel { model, .. }
                    if params_len == 1 && req.is_none() && model_exists(model) =>
                {
                    Some(pat.clone())
                }
                ActionPattern::DeleteModel { model }
                    if params_len == 1 && req.is_none() && model_exists(model) =>
                {
                    Some(pat.clone())
                }
                ActionPattern::CreateModel { model, .. }
                    if params_len == 0 && req.is_some() && model_exists(model) =>
                {
                    Some(pat.clone())
                }
                ActionPattern::UpdateModel { model, .. }
                    if params_len == 1 && req.is_some() && model_exists(model) =>
                {
                    Some(pat.clone())
                }
                _ => None,
            }
        };

    let mut uses_prelude = false;
    let mut uses_paginator = false;
    let mut imported_reqs = BTreeSet::new();
    let mut imported_models = BTreeSet::new();

    for action in &ctrl.actions {
        let params_len = route_params_by_action.get(action).map_or(0, Vec::len);
        let req = resolve_request(action);
        if params_len > 0 || req.is_some() {
            uses_prelude = true;
        }
        if let Some(r) = req {
            imported_reqs.insert(r.name.as_str());
        }
        if let Some(crud) = resolve_crud(action, params_len, req) {
            uses_prelude = true;
            match &crud {
                ActionPattern::ListModel { model, query } => {
                    if query.paginate.is_some() {
                        uses_paginator = true;
                    }
                    imported_models.insert(model.clone());
                }
                ActionPattern::ShowModel { model, .. }
                | ActionPattern::CreateModel { model, .. }
                | ActionPattern::UpdateModel { model, .. }
                | ActionPattern::DeleteModel { model } => {
                    imported_models.insert(model.clone());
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
    if uses_paginator {
        let _ = writeln!(out, "use laravel::pagination::Paginator;");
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

        let req = resolve_request(action);
        if let Some(crud) = resolve_crud(action, params.len(), req) {
            let _ = writeln!(
                out,
                "// Migrated deterministically from {}::{}()",
                ctrl.file_path, action
            );
            match crud {
                ActionPattern::ListModel { model, query } => {
                    render_list_handler(
                        &mut out,
                        &fn_name,
                        &model,
                        &query,
                        model_schemas.get(&model),
                    );
                }
                ActionPattern::ShowModel { model, eager_loads } => {
                    render_show_handler(
                        &mut out,
                        &fn_name,
                        &model,
                        &eager_loads,
                        model_schemas.get(&model),
                    );
                }
                ActionPattern::CreateModel { model, .. } => {
                    let req = req.expect("validated CreateModel request");
                    render_create_handler(
                        &mut out,
                        &fn_name,
                        &model,
                        req,
                        model_schemas.get(&model),
                    );
                }
                ActionPattern::UpdateModel { model, .. } => {
                    let req = req.expect("validated UpdateModel request");
                    render_update_handler(
                        &mut out,
                        &fn_name,
                        &model,
                        req,
                        model_schemas.get(&model),
                    );
                }
                ActionPattern::DeleteModel { model } => {
                    let _ = writeln!(
                        out,
                        "pub async fn {fn_name}(Params(id): Params<i64>) -> laravel::Result<StatusCode> {{"
                    );
                    let _ = writeln!(
                        out,
                        "    let item = {model}::query().find_or_fail(id).await?;"
                    );
                    let _ = writeln!(out, "    item.delete().await?;");
                    let _ = writeln!(out, "    Ok(StatusCode::NO_CONTENT)");
                    let _ = writeln!(out, "}}");
                }
                ActionPattern::Custom => {}
            }
            continue;
        }

        let req_arg = req.map(|r| format!("Valid(_input): Valid<{}>", r.name));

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

fn render_list_handler(
    out: &mut String,
    fn_name: &str,
    model: &str,
    query: &ListQuerySpec,
    schema: Option<&ModelSchemaInfo>,
) {
    let mut chain_steps = Vec::new();

    if let Some(info) = schema {
        for rel in &query.eager_loads {
            if let Some(rel_ident) = info.emitted_relations.get(rel) {
                chain_steps.push(format!(".with({model}::{rel_ident})"));
            }
        }
        for filter in &query.filters {
            if let Some(col) = info.columns.iter().find(|c| c.raw_name == filter.column)
                && let Some(cond) = render_filter_condition(model, col, filter)
            {
                chain_steps.push(format!(".filter({cond})"));
            }
        }
        for order in &query.orders {
            if let Some(col) = info.columns.iter().find(|c| c.raw_name == order.column) {
                if order.descending {
                    chain_steps.push(format!(".order_by({model}::{}.desc())", col.rust_name));
                } else {
                    chain_steps.push(format!(".order_by({model}::{})", col.rust_name));
                }
            }
        }
    }

    if let Some(per_page) = query.paginate {
        let _ = writeln!(
            out,
            "pub async fn {fn_name}() -> laravel::Result<Json<Paginator<{model}>>> {{"
        );
        if chain_steps.is_empty() {
            let _ = writeln!(
                out,
                "    let items = {model}::query().paginate({per_page}).await?;"
            );
        } else {
            let _ = writeln!(out, "    let items = {model}::query()");
            for step in chain_steps {
                let _ = writeln!(out, "        {step}");
            }
            let _ = writeln!(out, "        .paginate({per_page})");
            let _ = writeln!(out, "        .await?;");
        }
        let _ = writeln!(out, "    Ok(Json(items))");
        let _ = writeln!(out, "}}");
        return;
    }

    if let Some(limit) = query.limit {
        chain_steps.push(format!(".limit({limit})"));
    }

    let _ = writeln!(
        out,
        "pub async fn {fn_name}() -> laravel::Result<Json<Vec<{model}>>> {{"
    );
    if chain_steps.is_empty() {
        let _ = writeln!(out, "    let items = {model}::all().await?;");
    } else {
        let _ = writeln!(out, "    let items = {model}::query()");
        for step in chain_steps {
            let _ = writeln!(out, "        {step}");
        }
        let _ = writeln!(out, "        .get()");
        let _ = writeln!(out, "        .await?;");
    }
    let _ = writeln!(out, "    Ok(Json(items))");
    let _ = writeln!(out, "}}");
}

fn render_filter_condition(
    model: &str,
    col: &RenderedField,
    filter: &larust_migrate_ir::QueryFilterDef,
) -> Option<String> {
    let col_ref = format!("{model}::{}", col.rust_name);
    match &filter.value {
        QueryFilterValue::Null => match filter.op.as_str() {
            "is_null" if col.nullable => Some(format!("{col_ref}.is_null()")),
            "is_not_null" if col.nullable => Some(format!("{col_ref}.is_not_null()")),
            _ => None,
        },
        QueryFilterValue::String(s) if col.base_type == "String" => {
            let op_fn = map_cmp_op(&filter.op)?;
            Some(format!("{col_ref}.{op_fn}({s:?})"))
        }
        QueryFilterValue::Int(n) if col.base_type == "i64" => {
            let op_fn = map_cmp_op(&filter.op)?;
            Some(format!("{col_ref}.{op_fn}({n}_i64)"))
        }
        QueryFilterValue::Bool(b) if col.base_type == "bool" => match filter.op.as_str() {
            "=" => Some(format!("{col_ref}.eq({b})")),
            "!=" | "<>" => Some(format!("{col_ref}.ne({b})")),
            _ => None,
        },
        _ => None,
    }
}

fn map_cmp_op(op: &str) -> Option<&'static str> {
    match op {
        "=" => Some("eq"),
        "!=" | "<>" => Some("ne"),
        "<" => Some("lt"),
        "<=" => Some("le"),
        ">" => Some("gt"),
        ">=" => Some("ge"),
        _ => None,
    }
}

fn render_show_handler(
    out: &mut String,
    fn_name: &str,
    model: &str,
    eager_loads: &[String],
    schema: Option<&ModelSchemaInfo>,
) {
    let with_steps: Vec<String> = schema
        .map(|info| {
            eager_loads
                .iter()
                .filter_map(|rel| {
                    info.emitted_relations
                        .get(rel)
                        .map(|ident| format!(".with({model}::{ident})"))
                })
                .collect()
        })
        .unwrap_or_default();

    let _ = writeln!(
        out,
        "pub async fn {fn_name}(Params(id): Params<i64>) -> laravel::Result<Json<{model}>> {{"
    );
    let _ = writeln!(
        out,
        "    let item = {model}::query(){}.find_or_fail(id).await?;",
        with_steps.concat()
    );
    let _ = writeln!(out, "    Ok(Json(item))");
    let _ = writeln!(out, "}}");
}

struct FormAssignmentPlan {
    statements: Vec<String>,
    todo_comments: Vec<String>,
    missing_required: Vec<String>,
    mapped_count: usize,
}

fn plan_form_assignments(
    model: &str,
    req: &FormRequestDef,
    schema: Option<&ModelSchemaInfo>,
) -> FormAssignmentPlan {
    let mut statements = Vec::new();
    let mut todo_comments = Vec::new();
    let mut mapped_raw_cols = BTreeSet::new();
    let mut seen_fields = BTreeSet::new();
    let mut mapped_count = 0usize;

    for (field, rules) in &req.rules {
        if field.contains('.') || field.contains('*') {
            continue;
        }
        let req_ident = sanitize_ident(field);
        if !seen_fields.insert(req_ident.clone()) {
            continue;
        }
        let (req_base_type, is_required) = infer_validation_field_type(rules);
        if let Some(info) = schema
            && let Some(col) = info
                .columns
                .iter()
                .find(|c| c.raw_name == *field && c.base_type == req_base_type)
        {
            mapped_raw_cols.insert(col.raw_name.clone());
            mapped_count += 1;
            if is_required {
                statements.push(format!(
                    "    pending = pending.{}(input.{req_ident});",
                    col.rust_name
                ));
            } else {
                statements.push(format!(
                    "    if let Some(val) = input.{req_ident} {{\n        pending = pending.{}(val);\n    }}",
                    col.rust_name
                ));
            }
        } else {
            todo_comments.push(format!(
                "    // TODO(migrate): map validated field `{field}` to `{model}`"
            ));
        }
    }

    let mut missing_required = Vec::new();
    if let Some(info) = schema {
        for col in &info.columns {
            if !col.nullable
                && !col.has_default
                && col.raw_name != "id"
                && col.raw_name != "created_at"
                && col.raw_name != "updated_at"
                && !mapped_raw_cols.contains(&col.raw_name)
            {
                missing_required.push(col.raw_name.clone());
            }
        }
    }

    FormAssignmentPlan {
        statements,
        todo_comments,
        missing_required,
        mapped_count,
    }
}

fn render_create_handler(
    out: &mut String,
    fn_name: &str,
    model: &str,
    req: &FormRequestDef,
    schema: Option<&ModelSchemaInfo>,
) {
    let plan = plan_form_assignments(model, req, schema);
    let input_pat = if plan.mapped_count > 0 {
        "input"
    } else {
        "_input"
    };
    let mut_kw = if plan.mapped_count > 0 { "mut " } else { "" };

    let _ = writeln!(
        out,
        "pub async fn {fn_name}(Valid({input_pat}): Valid<{}>) -> laravel::Result<(StatusCode, Json<{model}>)> {{",
        req.name
    );
    let _ = writeln!(out, "    let {mut_kw}pending = {model}::create();");
    for stmt in plan.statements {
        let _ = writeln!(out, "{stmt}");
    }
    for comment in plan.todo_comments {
        let _ = writeln!(out, "{comment}");
    }
    if !plan.missing_required.is_empty() {
        let _ = writeln!(
            out,
            "    // TODO(migrate): supply required column(s) not in request: {}",
            plan.missing_required.join(", ")
        );
    }
    let _ = writeln!(out, "    let item = pending.await?;");
    let _ = writeln!(out, "    Ok((StatusCode::CREATED, Json(item)))");
    let _ = writeln!(out, "}}");
}

fn render_update_handler(
    out: &mut String,
    fn_name: &str,
    model: &str,
    req: &FormRequestDef,
    schema: Option<&ModelSchemaInfo>,
) {
    let plan = plan_form_assignments(model, req, schema);
    let input_pat = if plan.mapped_count > 0 {
        "input"
    } else {
        "_input"
    };
    let mut_kw = if plan.mapped_count > 0 { "mut " } else { "" };

    let _ = writeln!(
        out,
        "pub async fn {fn_name}(Params(id): Params<i64>, Valid({input_pat}): Valid<{}>) -> laravel::Result<Json<{model}>> {{",
        req.name
    );
    let _ = writeln!(
        out,
        "    let mut item = {model}::query().find_or_fail(id).await?;"
    );
    let _ = writeln!(out, "    let {mut_kw}pending = item.update();");
    for stmt in plan.statements {
        let _ = writeln!(out, "{stmt}");
    }
    for comment in plan.todo_comments {
        let _ = writeln!(out, "{comment}");
    }
    let _ = writeln!(out, "    pending.await?;");
    let _ = writeln!(out, "    Ok(Json(item))");
    let _ = writeln!(out, "}}");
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

pub(crate) fn assign_middleware_functions(
    middleware: &[MiddlewareDef],
) -> BTreeMap<(String, String), String> {
    let mut seen = BTreeSet::new();
    let mut assigned = BTreeMap::new();
    for mw in middleware {
        let base = sanitize_ident(&to_snake_case(&mw.name));
        let mut unique = base.clone();
        let mut suffix = 2;
        while !seen.insert(unique.clone()) {
            unique = format!("{base}_{suffix}");
            suffix += 1;
        }
        assigned.insert((mw.file_path.clone(), mw.name.clone()), unique);
    }
    assigned
}

fn render_middleware_file(mw: &MiddlewareDef, fn_name: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "// Migrated from: {}", mw.file_path);
    if let Some(alias) = &mw.alias {
        let _ = writeln!(out, "// Alias: `{alias}`");
    }
    if !mw.groups.is_empty() {
        let _ = writeln!(out, "// Groups: {}", mw.groups.join(", "));
    }
    let _ = writeln!(
        out,
        "use laravel::http::{{Next, Request, Response, middleware}};"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "// TODO(migrate): port middleware logic from {}",
        mw.file_path
    );
    let _ = writeln!(out, "#[middleware]");
    let _ = writeln!(
        out,
        "pub async fn {fn_name}(request: Request, next: Next) -> laravel::Result<Response> {{"
    );
    let _ = writeln!(out, "    Ok(next.run(request).await)");
    let _ = writeln!(out, "}}");
    out
}

fn render_routes_file(
    routes: &[&RouteDef],
    project: &LaravelProject,
    controller_mods: &BTreeMap<String, String>,
    handler_param_counts: &BTreeMap<(String, String), usize>,
    mw_fn_names: &BTreeMap<(String, String), String>,
) -> String {
    let mut mw_lookup: BTreeMap<String, String> = BTreeMap::new();
    for mw in &project.middleware {
        if let Some(fn_name) = mw_fn_names.get(&(mw.file_path.clone(), mw.name.clone())) {
            if let Some(alias) = &mw.alias {
                mw_lookup.insert(alias.clone(), fn_name.clone());
            }
            mw_lookup
                .entry(mw.name.clone())
                .or_insert_with(|| fn_name.clone());
        }
    }

    let mut used_mods = BTreeSet::new();
    let mut used_auth_imports = BTreeSet::new();
    let mut used_http_mw_imports = BTreeSet::new();
    let mut uses_custom_mw_mod = false;
    let mut body_lines = Vec::new();

    for route in routes {
        let verb = match route.method.as_str() {
            "GET" => "get",
            "POST" => "post",
            "PUT" => "put",
            "PATCH" => "patch",
            "DELETE" => "delete",
            "OPTIONS" => "options",
            other => {
                if !route.middleware.is_empty() {
                    body_lines.push(format!(
                        "    // TODO(migrate): attach middleware {:?}",
                        route.middleware
                    ));
                }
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
                if !route.middleware.is_empty() {
                    body_lines.push(format!(
                        "    // TODO(migrate): attach middleware {:?}",
                        route.middleware
                    ));
                }
                body_lines.push(format!(
                    "    // TODO(migrate): parameter count mismatch ({route_param_count} vs {handler_params}) for {} {} -> {}",
                    route.method, route.uri, route.handler
                ));
                continue;
            }

            let mut mw_chains = Vec::new();
            let mut unmapped_mw = Vec::new();

            for raw_mw in &route.middleware {
                match map_route_middleware(raw_mw, &mw_lookup) {
                    MappedMiddleware::BuiltinAuth { expr, import, note } => {
                        if let Some(comment) = note {
                            body_lines.push(format!("    // TODO(migrate): {comment}"));
                        }
                        used_auth_imports.insert(import);
                        if !mw_chains.contains(&expr) {
                            mw_chains.push(expr);
                        }
                    }
                    MappedMiddleware::BuiltinHttp { expr, import } => {
                        used_http_mw_imports.insert(import);
                        if !mw_chains.contains(&expr) {
                            mw_chains.push(expr);
                        }
                    }
                    MappedMiddleware::Custom(fn_name) => {
                        uses_custom_mw_mod = true;
                        let expr = format!("http_middleware::{fn_name}");
                        if !mw_chains.contains(&expr) {
                            mw_chains.push(expr);
                        }
                    }
                    MappedMiddleware::Unmapped => {
                        unmapped_mw.push(raw_mw.clone());
                    }
                }
            }

            if !unmapped_mw.is_empty() {
                body_lines.push(format!(
                    "    // TODO(migrate): attach unmapped middleware {:?}",
                    unmapped_mw
                ));
            }

            let mod_name = controller_mods
                .get(&ctrl.file_path)
                .expect("assigned controller module");
            let fn_name = sanitize_ident(action);
            used_mods.insert(mod_name.clone());

            let chain_suffix: String = mw_chains
                .into_iter()
                .map(|m| format!(".middleware({m})"))
                .collect();
            body_lines.push(format!(
                "    route.{verb}({:?}, {mod_name}::{fn_name}){chain_suffix};",
                route.uri
            ));
        } else {
            if !route.middleware.is_empty() {
                body_lines.push(format!(
                    "    // TODO(migrate): attach middleware {:?}",
                    route.middleware
                ));
            }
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
    if !used_auth_imports.is_empty() {
        let items: Vec<_> = used_auth_imports.into_iter().collect();
        if items.len() == 1 {
            let _ = writeln!(out, "use laravel::auth::{};", items[0]);
        } else {
            let _ = writeln!(out, "use laravel::auth::{{{}}};", items.join(", "));
        }
    }
    if !used_http_mw_imports.is_empty() {
        let items: Vec<_> = used_http_mw_imports.into_iter().collect();
        if items.len() == 1 {
            let _ = writeln!(out, "use laravel::http::middleware::{};", items[0]);
        } else {
            let _ = writeln!(
                out,
                "use laravel::http::middleware::{{{}}};",
                items.join(", ")
            );
        }
    }
    let _ = writeln!(out, "use laravel::prelude::*;");

    if uses_custom_mw_mod {
        let _ = writeln!(out);
        let _ = writeln!(out, "use crate::http::middleware as http_middleware;");
    }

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

enum MappedMiddleware {
    BuiltinAuth {
        expr: String,
        import: &'static str,
        note: Option<String>,
    },
    BuiltinHttp {
        expr: String,
        import: &'static str,
    },
    Custom(String),
    Unmapped,
}

fn map_route_middleware(raw: &str, custom_lookup: &BTreeMap<String, String>) -> MappedMiddleware {
    if raw == "auth" || raw == "auth:web" {
        return MappedMiddleware::BuiltinAuth {
            expr: "Authenticate".to_string(),
            import: "Authenticate",
            note: None,
        };
    }
    if raw == "auth:sanctum" || raw == "auth:api" {
        return MappedMiddleware::BuiltinAuth {
            expr: "Authenticate".to_string(),
            import: "Authenticate",
            note: Some(format!(
                "replace session `Authenticate` with stateless `Authenticate::via::<...>()` for `{raw}`"
            )),
        };
    }
    if raw == "guest" || raw.starts_with("guest:") {
        return MappedMiddleware::BuiltinAuth {
            expr: "RedirectIfAuthenticated".to_string(),
            import: "RedirectIfAuthenticated",
            note: None,
        };
    }
    if raw == "verified" {
        return MappedMiddleware::BuiltinAuth {
            expr: "RequireVerifiedEmail".to_string(),
            import: "RequireVerifiedEmail",
            note: None,
        };
    }
    if raw == "signed" {
        return MappedMiddleware::BuiltinHttp {
            expr: "ValidateSignature".to_string(),
            import: "ValidateSignature",
        };
    }
    if let Some(spec) = raw.strip_prefix("throttle:") {
        let mut parts = spec.split(',').map(str::trim);
        if let Some(max_str) = parts.next()
            && let Ok(max) = max_str.parse::<u32>()
            && max > 0
        {
            match parts.next() {
                None => {
                    if parts.next().is_none() {
                        return MappedMiddleware::BuiltinHttp {
                            expr: format!("Throttle::per_minute({max})"),
                            import: "Throttle",
                        };
                    }
                }
                Some(mins_str) => {
                    if parts.next().is_none()
                        && let Ok(mins) = mins_str.parse::<u64>()
                        && mins > 0
                    {
                        let expr = if mins == 1 {
                            format!("Throttle::per_minute({max})")
                        } else {
                            format!("Throttle::per({max}, {mins}.minutes())")
                        };
                        return MappedMiddleware::BuiltinHttp {
                            expr,
                            import: "Throttle",
                        };
                    }
                }
            }
        }
        return MappedMiddleware::Unmapped;
    }
    if let Some(fn_name) = custom_lookup.get(raw) {
        return MappedMiddleware::Custom(fn_name.clone());
    }
    MappedMiddleware::Unmapped
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use larust_migrate_ir::{
        ActionDef, ActionPattern, ControllerDef, EloquentModel, FormRequestDef, LaravelProject,
        ListQuerySpec, MiddlewareDef, ModelRelation, QueryFilterDef, QueryFilterValue,
        QueryOrderDef, RelationKind, RouteDef,
    };

    use crate::models::collect_model_schemas;

    use super::{generate_http, map_validation_rules, render_controller};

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

    #[test]
    fn renders_list_query_modifiers_create_and_update_handlers() {
        let project = LaravelProject {
            root_path: ".".to_string(),
            name: Some("acme/blog".to_string()),
            php_version: None,
            laravel_version: None,
            packages: vec![],
            migrations: vec![],
            models: vec![
                EloquentModel {
                    name: "User".to_string(),
                    file_path: "app/Models/User.php".to_string(),
                    table_name: Some("users".to_string()),
                    fillable: vec!["name".to_string()],
                    casts: BTreeMap::new(),
                    relations: vec![],
                },
                EloquentModel {
                    name: "Post".to_string(),
                    file_path: "app/Models/Post.php".to_string(),
                    table_name: Some("posts".to_string()),
                    fillable: vec!["title".to_string(), "published".to_string()],
                    casts: BTreeMap::from([("published".to_string(), "boolean".to_string())]),
                    relations: vec![ModelRelation {
                        name: "author".to_string(),
                        kind: RelationKind::BelongsTo,
                        target_model: "User".to_string(),
                        foreign_key: Some("title".to_string()),
                    }],
                },
            ],
            routes: vec![
                RouteDef {
                    method: "GET".to_string(),
                    uri: "/posts".to_string(),
                    handler: "PostController@index".to_string(),
                    middleware: vec![],
                    file_path: "routes/api.php".to_string(),
                },
                RouteDef {
                    method: "POST".to_string(),
                    uri: "/posts".to_string(),
                    handler: "PostController@store".to_string(),
                    middleware: vec![],
                    file_path: "routes/api.php".to_string(),
                },
                RouteDef {
                    method: "PUT".to_string(),
                    uri: "/posts/{post}".to_string(),
                    handler: "PostController@update".to_string(),
                    middleware: vec![],
                    file_path: "routes/api.php".to_string(),
                },
            ],
            form_requests: vec![FormRequestDef {
                name: "StorePostRequest".to_string(),
                file_path: "app/Http/Requests/StorePostRequest.php".to_string(),
                rules: BTreeMap::from([
                    (
                        "title".to_string(),
                        vec!["required".to_string(), "string".to_string()],
                    ),
                    ("published".to_string(), vec!["boolean".to_string()]),
                ]),
                controller: None,
                action: None,
            }],
            controllers: vec![ControllerDef {
                name: "PostController".to_string(),
                file_path: "app/Http/Controllers/PostController.php".to_string(),
                actions: vec![
                    "index".to_string(),
                    "store".to_string(),
                    "update".to_string(),
                ],
                action_defs: vec![
                    ActionDef {
                        name: "index".to_string(),
                        pattern: ActionPattern::ListModel {
                            model: "Post".to_string(),
                            query: ListQuerySpec {
                                filters: vec![QueryFilterDef {
                                    column: "published".to_string(),
                                    op: "=".to_string(),
                                    value: QueryFilterValue::Bool(true),
                                }],
                                orders: vec![QueryOrderDef {
                                    column: "id".to_string(),
                                    descending: true,
                                }],
                                eager_loads: vec!["author".to_string()],
                                limit: None,
                                paginate: Some(15),
                            },
                        },
                        request_type: None,
                        source_snippet: None,
                    },
                    ActionDef {
                        name: "store".to_string(),
                        pattern: ActionPattern::CreateModel {
                            model: "Post".to_string(),
                            request_type: Some("StorePostRequest".to_string()),
                        },
                        request_type: Some("StorePostRequest".to_string()),
                        source_snippet: None,
                    },
                    ActionDef {
                        name: "update".to_string(),
                        pattern: ActionPattern::UpdateModel {
                            model: "Post".to_string(),
                            request_type: Some("StorePostRequest".to_string()),
                        },
                        request_type: Some("StorePostRequest".to_string()),
                        source_snippet: None,
                    },
                ],
            }],
            middleware: vec![],
            policies: vec![],
            blade_views: vec![],
            diagnostics: vec![],
        };

        let schemas = collect_model_schemas(&project);
        let (code, _) = render_controller(&project.controllers[0], &project, true, &schemas);

        assert!(code.contains("use laravel::pagination::Paginator;"));
        assert!(code.contains("Json<Paginator<Post>>"));
        assert!(code.contains(".with(Post::author)"));
        assert!(code.contains(".filter(Post::published.eq(true))"));
        assert!(code.contains(".order_by(Post::id.desc())"));
        assert!(code.contains(".paginate(15)"));
        assert!(code.contains(
            "Valid(input): Valid<StorePostRequest>) -> laravel::Result<(StatusCode, Json<Post>)>"
        ));
        assert!(code.contains("let mut pending = Post::create();"));
        assert!(code.contains("pending = pending.title(input.title);"));
        assert!(code.contains("if let Some(val) = input.published"));
        assert!(code.contains("Params(id): Params<i64>, Valid(input): Valid<StorePostRequest>) -> laravel::Result<Json<Post>>"));
        assert!(code.contains("let mut pending = item.update();"));
    }

    #[test]
    fn wires_route_middleware_and_generates_custom_middleware_files() {
        let project = LaravelProject {
            root_path: ".".to_string(),
            name: Some("acme/app".to_string()),
            php_version: None,
            laravel_version: None,
            packages: vec![],
            migrations: vec![],
            models: vec![],
            routes: vec![
                RouteDef {
                    method: "GET".to_string(),
                    uri: "/dashboard".to_string(),
                    handler: "HomeController@index".to_string(),
                    middleware: vec![
                        "auth".to_string(),
                        "verified".to_string(),
                        "onboarding.completed".to_string(),
                    ],
                    file_path: "routes/web.php".to_string(),
                },
                RouteDef {
                    method: "POST".to_string(),
                    uri: "/login".to_string(),
                    handler: "HomeController@login".to_string(),
                    middleware: vec![
                        "guest".to_string(),
                        "signed".to_string(),
                        "throttle:6,1".to_string(),
                        "throttle:10,5".to_string(),
                        "unknown.mw".to_string(),
                    ],
                    file_path: "routes/web.php".to_string(),
                },
            ],
            form_requests: vec![],
            controllers: vec![ControllerDef {
                name: "HomeController".to_string(),
                file_path: "app/Http/Controllers/HomeController.php".to_string(),
                actions: vec!["index".to_string(), "login".to_string()],
                action_defs: vec![],
            }],
            middleware: vec![MiddlewareDef {
                name: "EnsureOnboardingCompleted".to_string(),
                file_path: "app/Http/Middleware/EnsureOnboardingCompleted.php".to_string(),
                alias: Some("onboarding.completed".to_string()),
                groups: vec![],
                source_snippet: None,
            }],
            policies: vec![],
            blade_views: vec![],
            diagnostics: vec![],
        };

        let out = generate_http(&project, false);
        let mw_file = out
            .files
            .iter()
            .find(|(p, _)| p.ends_with("src/http/middleware/ensure_onboarding_completed.rs"))
            .map(|(_, c)| c.as_str())
            .expect("custom middleware file");
        assert!(mw_file.contains("#[middleware]"));
        assert!(mw_file.contains("pub async fn ensure_onboarding_completed("));

        let routes_web = out
            .files
            .iter()
            .find(|(p, _)| p.ends_with("src/routes/web.rs"))
            .map(|(_, c)| c.as_str())
            .expect("web.rs");

        assert!(routes_web.contains(
            "use laravel::auth::{Authenticate, RedirectIfAuthenticated, RequireVerifiedEmail};"
        ));
        assert!(
            routes_web.contains("use laravel::http::middleware::{Throttle, ValidateSignature};")
        );
        assert!(routes_web.contains("use crate::http::middleware as http_middleware;"));
        assert!(routes_web.contains(
            "route.get(\"/dashboard\", home::index).middleware(Authenticate).middleware(RequireVerifiedEmail).middleware(http_middleware::ensure_onboarding_completed);"
        ));
        assert!(routes_web.contains(
            "route.post(\"/login\", home::login).middleware(RedirectIfAuthenticated).middleware(ValidateSignature).middleware(Throttle::per_minute(6)).middleware(Throttle::per(10, 5.minutes()));"
        ));
        assert!(
            routes_web.contains("// TODO(migrate): attach unmapped middleware [\"unknown.mw\"]")
        );
    }
}
