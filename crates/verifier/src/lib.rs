use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use larust_migrate_ir::{LaravelProject, RouteDef};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VerifierError {
    #[error("HTTP request to {url} failed: {message}")]
    Http { url: String, message: String },
}

#[derive(Debug, Clone)]
pub struct ParityOptions {
    pub php_base_url: String,
    pub rust_base_url: String,
    pub sample_params: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParityStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteParityResult {
    pub method: String,
    pub uri: String,
    pub resolved_path: Option<String>,
    pub status: ParityStatus,
    pub php_status: Option<u16>,
    pub rust_status: Option<u16>,
    pub details: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityReport {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub results: Vec<RouteParityResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyFormat {
    Caddy,
    Nginx,
}

#[derive(Debug, Clone)]
pub struct ProxyOptions {
    pub format: ProxyFormat,
    pub php_upstream: String,
    pub rust_upstream: String,
    pub listen_addr: String,
}

impl Default for ProxyOptions {
    fn default() -> Self {
        Self {
            format: ProxyFormat::Caddy,
            php_upstream: "127.0.0.1:8080".to_string(),
            rust_upstream: "127.0.0.1:8000".to_string(),
            listen_addr: ":80".to_string(),
        }
    }
}

/// Verifies HTTP status code and structural JSON key parity for GET routes between PHP and Rust.
pub fn verify_http_parity(
    project: &LaravelProject,
    options: &ParityOptions,
) -> Result<ParityReport, VerifierError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();

    let mut report = ParityReport::default();

    for route in &project.routes {
        if route.method != "GET" {
            report.skipped += 1;
            report.results.push(RouteParityResult {
                method: route.method.clone(),
                uri: route.uri.clone(),
                resolved_path: None,
                status: ParityStatus::Skipped,
                php_status: None,
                rust_status: None,
                details: "Only GET routes are probed automatically to avoid mutating state"
                    .to_string(),
            });
            continue;
        }

        let effective_uri = effective_route_uri(route);
        let Some(resolved) = substitute_params(&effective_uri, &options.sample_params) else {
            report.skipped += 1;
            report.results.push(RouteParityResult {
                method: route.method.clone(),
                uri: route.uri.clone(),
                resolved_path: None,
                status: ParityStatus::Skipped,
                php_status: None,
                rust_status: None,
                details: "Unresolved route parameters (supply values via --param key=val)"
                    .to_string(),
            });
            continue;
        };

        let php_url = format!("{}{}", options.php_base_url.trim_end_matches('/'), resolved);
        let rust_url = format!(
            "{}{}",
            options.rust_base_url.trim_end_matches('/'),
            resolved
        );

        let php_res = fetch_response(&agent, &php_url)?;
        let rust_res = fetch_response(&agent, &rust_url)?;

        let mut diffs = Vec::new();
        if php_res.status != rust_res.status {
            diffs.push(format!(
                "HTTP status mismatch (php={}, rust={})",
                php_res.status, rust_res.status
            ));
        }

        match (
            serde_json::from_str::<serde_json::Value>(&php_res.body),
            serde_json::from_str::<serde_json::Value>(&rust_res.body),
        ) {
            (Ok(php_json), Ok(rust_json)) => {
                compare_json_shape("$", &php_json, &rust_json, &mut diffs);
            }
            (Ok(_), Err(_)) => {
                diffs.push("PHP returned JSON while Rust returned non-JSON body".to_string());
            }
            (Err(_), Ok(_)) => {
                diffs.push("Rust returned JSON while PHP returned non-JSON body".to_string());
            }
            (Err(_), Err(_)) => {}
        }

        if diffs.is_empty() {
            report.passed += 1;
            report.results.push(RouteParityResult {
                method: route.method.clone(),
                uri: route.uri.clone(),
                resolved_path: Some(resolved),
                status: ParityStatus::Passed,
                php_status: Some(php_res.status),
                rust_status: Some(rust_res.status),
                details: "Status code and payload shape match".to_string(),
            });
        } else {
            report.failed += 1;
            report.results.push(RouteParityResult {
                method: route.method.clone(),
                uri: route.uri.clone(),
                resolved_path: Some(resolved),
                status: ParityStatus::Failed,
                php_status: Some(php_res.status),
                rust_status: Some(rust_res.status),
                details: diffs.join("; "),
            });
        }
    }

    Ok(report)
}

struct FetchedResponse {
    status: u16,
    body: String,
}

fn fetch_response(agent: &ureq::Agent, url: &str) -> Result<FetchedResponse, VerifierError> {
    let mut resp = agent.get(url).call().map_err(|e| VerifierError::Http {
        url: url.to_string(),
        message: e.to_string(),
    })?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| VerifierError::Http {
            url: url.to_string(),
            message: e.to_string(),
        })?;
    Ok(FetchedResponse { status, body })
}

fn effective_route_uri(route: &RouteDef) -> String {
    let raw = if route.uri.starts_with('/') {
        route.uri.clone()
    } else {
        format!("/{}", route.uri)
    };
    if route.file_path.contains("api.php") && !raw.starts_with("/api/") && raw != "/api" {
        format!("/api{raw}")
    } else {
        raw
    }
}

fn substitute_params(uri: &str, params: &BTreeMap<String, String>) -> Option<String> {
    let mut parts = Vec::new();
    for seg in uri.split('/') {
        if let Some(inner) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            let is_optional = inner.ends_with('?');
            let key = inner.trim_start_matches('*').trim_end_matches('?');
            if let Some(val) = params.get(key) {
                parts.push(val.clone());
            } else if is_optional {
                continue;
            } else {
                return None;
            }
        } else {
            parts.push(seg.to_string());
        }
    }
    let joined = parts.join("/");
    if joined.is_empty() {
        Some("/".to_string())
    } else {
        Some(joined)
    }
}

fn compare_json_shape(
    path: &str,
    php: &serde_json::Value,
    rust: &serde_json::Value,
    diffs: &mut Vec<String>,
) {
    use serde_json::Value;
    match (php, rust) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys() {
                if !b.contains_key(k) {
                    diffs.push(format!("missing key `{path}.{k}` in Rust response"));
                } else {
                    compare_json_shape(&format!("{path}.{k}"), &a[k], &b[k], diffs);
                }
            }
            for k in b.keys() {
                if !a.contains_key(k) {
                    diffs.push(format!("extra key `{path}.{k}` in Rust response"));
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if let (Some(first_a), Some(first_b)) = (a.first(), b.first()) {
                compare_json_shape(&format!("{path}[0]"), first_a, first_b, diffs);
            }
        }
        (Value::Null, _) | (_, Value::Null) => {}
        (a, b) if std::mem::discriminant(a) != std::mem::discriminant(b) => {
            diffs.push(format!(
                "type mismatch at `{path}` (php={}, rust={})",
                json_kind(a),
                json_kind(b)
            ));
        }
        _ => {}
    }
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Generates a Strangler Fig reverse-proxy manifest (Caddyfile or Nginx) for gradual cutover.
pub fn generate_strangler_proxy(project: &LaravelProject, options: &ProxyOptions) -> String {
    let mut unique_uris = BTreeSet::new();
    for route in &project.routes {
        unique_uris.insert(effective_route_uri(route));
    }

    match options.format {
        ProxyFormat::Caddy => render_caddyfile(&unique_uris, options),
        ProxyFormat::Nginx => render_nginx_conf(&unique_uris, options),
    }
}

fn render_caddyfile(uris: &BTreeSet<String>, options: &ProxyOptions) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Generated by larust-migrate (Strangler Fig Caddyfile)"
    );
    let _ = writeln!(out, "{} {{", options.listen_addr);
    if !uris.is_empty() {
        let matchers: Vec<String> = uris.iter().map(|u| to_caddy_matcher(u)).collect();
        let _ = writeln!(out, "    @migrated_to_rust {{");
        for m in matchers {
            let _ = writeln!(out, "        path {m}");
        }
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "    handle @migrated_to_rust {{");
        let _ = writeln!(out, "        reverse_proxy {}", options.rust_upstream);
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "    handle {{");
    let _ = writeln!(out, "        reverse_proxy {}", options.php_upstream);
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    out
}

fn to_caddy_matcher(uri: &str) -> String {
    uri.split('/')
        .map(|seg| {
            if seg.starts_with('{') && seg.ends_with('}') {
                "*"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn render_nginx_conf(uris: &BTreeSet<String>, options: &ProxyOptions) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Generated by larust-migrate (Strangler Fig Nginx config)"
    );
    let _ = writeln!(out, "server {{");
    let listen_port = options.listen_addr.trim_start_matches(':');
    let _ = writeln!(
        out,
        "    listen {};",
        if listen_port.is_empty() {
            "80"
        } else {
            listen_port
        }
    );
    let _ = writeln!(out);
    for uri in uris {
        let loc = to_nginx_location(uri);
        let _ = writeln!(out, "    location {loc} {{");
        let _ = writeln!(out, "        proxy_pass http://{};", options.rust_upstream);
        let _ = writeln!(out, "        proxy_set_header Host $host;");
        let _ = writeln!(out, "    }}");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "    location / {{");
    let _ = writeln!(out, "        proxy_pass http://{};", options.php_upstream);
    let _ = writeln!(out, "        proxy_set_header Host $host;");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    out
}

fn to_nginx_location(uri: &str) -> String {
    if uri.contains('{') {
        let pattern = uri
            .split('/')
            .map(|seg| {
                if seg.starts_with('{') && seg.ends_with('}') {
                    "[^/]+"
                } else {
                    seg
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        format!("~ ^{pattern}$")
    } else {
        format!("= {uri}")
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn spawn_mock_server(routes: Vec<(&'static str, &'static str, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let expected_requests = routes.len();

        thread::spawn(move || {
            for _ in 0..expected_requests {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");

                    let (status, body) = routes
                        .iter()
                        .find(|(p, _, _)| *p == path)
                        .map(|(_, s, b)| (*s, *b))
                        .unwrap_or(("404 Not Found", r#"{"error":"not found"}"#));

                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            }
        });

        format!("http://{addr}")
    }

    fn sample_project() -> LaravelProject {
        LaravelProject {
            root_path: ".".to_string(),
            name: Some("acme/mini-blog".to_string()),
            php_version: None,
            laravel_version: None,
            packages: vec![],
            migrations: vec![],
            models: vec![],
            routes: vec![
                RouteDef {
                    method: "GET".to_string(),
                    uri: "/posts".to_string(),
                    handler: "PostController@index".to_string(),
                    middleware: vec![],
                    file_path: "routes/api.php".to_string(),
                },
                RouteDef {
                    method: "GET".to_string(),
                    uri: "/posts/{post}".to_string(),
                    handler: "PostController@show".to_string(),
                    middleware: vec![],
                    file_path: "routes/api.php".to_string(),
                },
                RouteDef {
                    method: "GET".to_string(),
                    uri: "/users/{user}".to_string(),
                    handler: "UserController@show".to_string(),
                    middleware: vec![],
                    file_path: "routes/api.php".to_string(),
                },
            ],
            form_requests: vec![],
            controllers: vec![],
            middleware: vec![],
            policies: vec![],
            blade_views: vec![],
            diagnostics: vec![],
        }
    }

    #[test]
    fn verifies_http_parity_pass_fail_and_skip() {
        let php_url = spawn_mock_server(vec![
            ("/api/posts", "200 OK", r#"[{"id":1,"title":"Hello"}]"#),
            (
                "/api/posts/1",
                "200 OK",
                r#"{"id":1,"title":"Hello","author":"Alice"}"#,
            ),
        ]);
        let rust_url = spawn_mock_server(vec![
            ("/api/posts", "200 OK", r#"[{"id":99,"title":"Rust"}]"#),
            ("/api/posts/1", "200 OK", r#"{"id":1,"title":"Hello"}"#),
        ]);

        let mut sample_params = BTreeMap::new();
        sample_params.insert("post".to_string(), "1".to_string());

        let report = verify_http_parity(
            &sample_project(),
            &ParityOptions {
                php_base_url: php_url,
                rust_base_url: rust_url,
                sample_params,
            },
        )
        .expect("parity check");

        assert_eq!(report.passed, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.results[0].status, ParityStatus::Passed);
        assert_eq!(report.results[1].status, ParityStatus::Failed);
        assert!(report.results[1].details.contains("missing key `$.author`"));
        assert_eq!(report.results[2].status, ParityStatus::Skipped);
    }

    #[test]
    fn generates_caddy_and_nginx_strangler_manifests() {
        let project = sample_project();
        let caddy = generate_strangler_proxy(&project, &ProxyOptions::default());
        assert!(caddy.contains("path /api/posts"));
        assert!(caddy.contains("path /api/posts/*"));
        assert!(caddy.contains("reverse_proxy 127.0.0.1:8000"));
        assert!(caddy.contains("reverse_proxy 127.0.0.1:8080"));

        let nginx = generate_strangler_proxy(
            &project,
            &ProxyOptions {
                format: ProxyFormat::Nginx,
                ..Default::default()
            },
        );
        assert!(nginx.contains("location = /api/posts {"));
        assert!(nginx.contains("location ~ ^/api/posts/[^/]+$ {"));
        assert!(nginx.contains("proxy_pass http://127.0.0.1:8000;"));
    }
}
