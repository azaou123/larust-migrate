use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use larust_migrate_ir::{ControllerDef, LaravelProject};
use serde_json::json;
use thiserror::Error;

pub const LARAVEL_RUST_SYSTEM_PROMPT: &str = r#"You are an expert Laravel Rust (laravel-rust 0.2.0, Tokio + Axum) engineer.
Translate the TODO handler bodies in the provided Rust module using the original PHP controller snippets as specification.
Follow these strict rules:
1. Keep every public function name, parameter list, and route compatibility intact unless changing the return type to an idiomatic `laravel::Result<...>` (e.g. `laravel::Result<Json<...>>`, `laravel::Result<String>`, `laravel::Result<Redirect>`).
2. Use `use laravel::prelude::*;`, `#[model]` structs in `crate::models::*`, explicit `.with(...)` eager loading (never silent lazy loading), and `Valid<T>` request structs in `crate::http::requests::*`.
3. Output ONLY valid Rust source code for the complete file. Do NOT wrap output in markdown fences or add commentary outside Rust comments."#;

#[derive(Debug, Error)]
pub enum AiBridgeError {
    #[error("HTTP/API error calling {provider}: {message}")]
    Provider {
        provider: &'static str,
        message: String,
    },

    #[error("invalid response from {provider}: {message}")]
    InvalidResponse {
        provider: &'static str,
        message: String,
    },

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to invoke `cargo check`: {0}")]
    Cargo(#[from] std::io::Error),
}

pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn complete(&self, system_prompt: &str, user_prompt: &str) -> Result<String, AiBridgeError>;
}

/// OpenAI-compatible chat completions provider (supports OpenAI, Ollama `/v1`, OpenRouter, Gemini compat).
#[derive(Debug, Clone)]
pub struct OpenAiCompatibleProvider {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
}

impl OpenAiCompatibleProvider {
    pub fn openai(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: Some(api_key.into()),
            model: model.into(),
        }
    }

    pub fn ollama(model: impl Into<String>) -> Self {
        Self {
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            api_key: None,
            model: model.into(),
        }
    }
}

impl LlmProvider for OpenAiCompatibleProvider {
    fn name(&self) -> &'static str {
        "openai-compatible"
    }

    fn complete(&self, system_prompt: &str, user_prompt: &str) -> Result<String, AiBridgeError> {
        let endpoint = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let agent = build_http_agent();

        let payload = json!({
            "model": self.model,
            "temperature": 0.1,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        });

        let mut req = agent
            .post(&endpoint)
            .header("Content-Type", "application/json");
        if let Some(key) = &self.api_key
            && !key.is_empty()
        {
            req = req.header("Authorization", &format!("Bearer {key}"));
        }

        let mut resp = req
            .send_json(&payload)
            .map_err(|e| AiBridgeError::Provider {
                provider: self.name(),
                message: e.to_string(),
            })?;
        let status = resp.status().as_u16();
        let body: serde_json::Value =
            resp.body_mut()
                .read_json()
                .map_err(|e| AiBridgeError::InvalidResponse {
                    provider: self.name(),
                    message: format!("failed to decode JSON (HTTP {status}): {e}"),
                })?;

        if status >= 400 {
            return Err(AiBridgeError::Provider {
                provider: self.name(),
                message: format!("HTTP {status}: {body}"),
            });
        }

        body.pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .map(strip_code_fences)
            .ok_or_else(|| AiBridgeError::InvalidResponse {
                provider: self.name(),
                message: format!("missing choices[0].message.content in response: {body}"),
            })
    }
}

/// Anthropic Messages API provider.
#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    pub api_key: String,
    pub model: String,
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: model.into(),
        }
    }
}

impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn complete(&self, system_prompt: &str, user_prompt: &str) -> Result<String, AiBridgeError> {
        let agent = build_http_agent();
        let payload = json!({
            "model": self.model,
            "max_tokens": 4096,
            "system": system_prompt,
            "messages": [
                { "role": "user", "content": user_prompt }
            ]
        });

        let mut resp = agent
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("Content-Type", "application/json")
            .send_json(&payload)
            .map_err(|e| AiBridgeError::Provider {
                provider: self.name(),
                message: e.to_string(),
            })?;

        let status = resp.status().as_u16();
        let body: serde_json::Value =
            resp.body_mut()
                .read_json()
                .map_err(|e| AiBridgeError::InvalidResponse {
                    provider: self.name(),
                    message: format!("failed to decode JSON (HTTP {status}): {e}"),
                })?;

        if status >= 400 {
            return Err(AiBridgeError::Provider {
                provider: self.name(),
                message: format!("HTTP {status}: {body}"),
            });
        }

        body.pointer("/content/0/text")
            .and_then(|v| v.as_str())
            .map(strip_code_fences)
            .ok_or_else(|| AiBridgeError::InvalidResponse {
                provider: self.name(),
                message: format!("missing content[0].text in response: {body}"),
            })
    }
}

fn build_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(90)))
        .build()
        .into()
}

#[derive(Debug, Clone)]
pub struct AiTranslationConfig {
    pub max_fix_attempts: usize,
}

impl Default for AiTranslationConfig {
    fn default() -> Self {
        Self {
            max_fix_attempts: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTranslationOutcome {
    pub file_path: String,
    pub succeeded: bool,
    pub attempts: usize,
    pub last_errors: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiTranslationReport {
    pub translated_files: usize,
    pub rolled_back_files: usize,
    pub total_attempts: usize,
    pub details: Vec<FileTranslationOutcome>,
}

/// Strips optional markdown ```rust ... ``` fences from model output.
pub fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let body = match after_open.find('\n') {
            Some(idx) => &after_open[idx + 1..],
            None => after_open,
        };
        if let Some(stripped) = body.strip_suffix("```") {
            return stripped.trim().to_string() + "\n";
        }
    }
    trimmed.to_string() + "\n"
}

/// Extracts compiler error messages from `cargo check --message-format=json` stdout.
pub fn parse_cargo_check_errors(json_stdout: &str, target_rel_path: &str) -> Vec<String> {
    let mut target_errors = Vec::new();
    let mut other_errors = Vec::new();
    let norm_target = target_rel_path.replace('\\', "/");

    for line in json_stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(|v| v.as_str()) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = val.get("message") else {
            continue;
        };
        if msg.get("level").and_then(|v| v.as_str()) != Some("error") {
            continue;
        }
        let rendered = msg
            .get("rendered")
            .and_then(|v| v.as_str())
            .or_else(|| msg.get("message").and_then(|v| v.as_str()))
            .unwrap_or("compiler error")
            .trim()
            .to_string();

        let touches_target = msg
            .get("spans")
            .and_then(|s| s.as_array())
            .is_some_and(|spans| {
                spans.iter().any(|sp| {
                    sp.get("file_name")
                        .and_then(|f| f.as_str())
                        .is_some_and(|f| f.replace('\\', "/") == norm_target)
                })
            });

        if touches_target {
            target_errors.push(rendered);
        } else {
            other_errors.push(rendered);
        }
    }

    if !target_errors.is_empty() {
        target_errors
    } else {
        other_errors
    }
}

/// Translates a single Rust handler file using `provider`, iterating with `cargo check` and rolling
/// back to the deterministic original if compilation still fails after `max_attempts`.
pub fn translate_controller_file(
    project_dir: &Path,
    rel_path: &str,
    php_context: &str,
    provider: &dyn LlmProvider,
    max_attempts: usize,
) -> Result<FileTranslationOutcome, AiBridgeError> {
    let full_path = project_dir.join(rel_path);
    let original = std::fs::read_to_string(&full_path).map_err(|source| AiBridgeError::Io {
        path: full_path.clone(),
        source,
    })?;

    let attempts_limit = max_attempts.max(1);
    let mut last_errors: Vec<String> = Vec::new();
    let mut current_candidate = original.clone();

    for attempt in 1..=attempts_limit {
        let user_prompt = if attempt == 1 {
            format!(
                "Target file: `{rel_path}`\n\nOriginal PHP controller context:\n```php\n{php_context}\n```\n\nCurrent Rust skeleton:\n```rust\n{original}\n```\n\nReturn the complete updated Rust file."
            )
        } else {
            format!(
                "Target file: `{rel_path}`\n\nYour previous Rust output failed `cargo check` with these errors:\n{}\n\nPrevious Rust code:\n```rust\n{current_candidate}\n```\n\nOriginal PHP controller context:\n```php\n{php_context}\n```\n\nFix all compiler errors and return ONLY the complete corrected Rust file.",
                last_errors.join("\n---\n")
            )
        };

        let generated = provider.complete(LARAVEL_RUST_SYSTEM_PROMPT, &user_prompt)?;
        current_candidate = generated.clone();

        std::fs::write(&full_path, &current_candidate).map_err(|source| AiBridgeError::Io {
            path: full_path.clone(),
            source,
        })?;

        let output = Command::new("cargo")
            .arg("check")
            .arg("--message-format=json")
            .current_dir(project_dir)
            .output()?;

        if output.status.success() {
            return Ok(FileTranslationOutcome {
                file_path: rel_path.to_string(),
                succeeded: true,
                attempts: attempt,
                last_errors: vec![],
            });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        last_errors = parse_cargo_check_errors(&stdout, rel_path);
        if last_errors.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if !stderr.is_empty() {
                last_errors.push(stderr);
            }
        }
    }

    // Roll back cleanly so the generated project remains compilable.
    std::fs::write(&full_path, &original).map_err(|source| AiBridgeError::Io {
        path: full_path,
        source,
    })?;

    Ok(FileTranslationOutcome {
        file_path: rel_path.to_string(),
        succeeded: false,
        attempts: attempts_limit,
        last_errors,
    })
}

/// Translates handler files inside `out_dir` that still contain `TODO(migrate): port business logic`.
pub fn translate_project_handlers(
    out_dir: &Path,
    project: &LaravelProject,
    provider: &dyn LlmProvider,
    config: &AiTranslationConfig,
) -> Result<AiTranslationReport, AiBridgeError> {
    let handlers_dir = out_dir.join("src/http/handlers");
    if !handlers_dir.is_dir() {
        return Ok(AiTranslationReport::default());
    }

    let mut php_by_file: BTreeMap<String, &ControllerDef> = BTreeMap::new();
    for ctrl in &project.controllers {
        php_by_file.insert(ctrl.file_path.clone(), ctrl);
    }

    let mut handler_files = Vec::new();
    for entry in std::fs::read_dir(&handlers_dir).map_err(|source| AiBridgeError::Io {
        path: handlers_dir.clone(),
        source,
    })? {
        let entry = entry.map_err(|source| AiBridgeError::Io {
            path: handlers_dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.is_file()
            && path.extension().is_some_and(|e| e == "rs")
            && path.file_name().is_some_and(|n| n != "mod.rs")
        {
            handler_files.push(path);
        }
    }
    handler_files.sort();

    let mut report = AiTranslationReport::default();
    for full_path in handler_files {
        let content = std::fs::read_to_string(&full_path).map_err(|source| AiBridgeError::Io {
            path: full_path.clone(),
            source,
        })?;
        if !content.contains("TODO(migrate): port business logic") {
            continue;
        }

        let rel_path = full_path
            .strip_prefix(out_dir)
            .unwrap_or(&full_path)
            .to_string_lossy()
            .replace('\\', "/");

        let php_context = collect_php_snippets_for_handler(&content, &php_by_file);
        let outcome = translate_controller_file(
            out_dir,
            &rel_path,
            &php_context,
            provider,
            config.max_fix_attempts,
        )?;
        report.total_attempts += outcome.attempts;
        if outcome.succeeded {
            report.translated_files += 1;
        } else {
            report.rolled_back_files += 1;
        }
        report.details.push(outcome);
    }

    Ok(report)
}

fn collect_php_snippets_for_handler(
    rust_content: &str,
    php_by_file: &BTreeMap<String, &ControllerDef>,
) -> String {
    let mut snippets = Vec::new();
    for (file_path, ctrl) in php_by_file {
        if rust_content.contains(file_path) {
            for action in &ctrl.action_defs {
                if let Some(code) = &action.source_snippet {
                    snippets.push(code.clone());
                }
            }
        }
    }
    if snippets.is_empty() {
        "// Original PHP snippets unavailable.".to_string()
    } else {
        snippets.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct MockProvider {
        responses: Mutex<Vec<String>>,
    }

    impl MockProvider {
        fn new(mut responses: Vec<&str>) -> Self {
            responses.reverse();
            Self {
                responses: Mutex::new(responses.into_iter().map(ToString::to_string).collect()),
            }
        }
    }

    impl LlmProvider for MockProvider {
        fn name(&self) -> &'static str {
            "mock"
        }

        fn complete(&self, _system: &str, _user: &str) -> Result<String, AiBridgeError> {
            Ok(self
                .responses
                .lock()
                .expect("lock")
                .pop()
                .unwrap_or_default())
        }
    }

    #[test]
    fn strips_markdown_code_fences() {
        let fenced = "```rust\npub fn hello() -> i32 { 42 }\n```";
        assert_eq!(strip_code_fences(fenced), "pub fn hello() -> i32 { 42 }\n");
    }

    #[test]
    fn parses_cargo_check_json_errors() {
        let sample = r#"{"reason":"compiler-message","message":{"level":"error","rendered":"error[E0425]: cannot find value `x`\n","spans":[{"file_name":"src/handler.rs"}]}}"#;
        let errs = parse_cargo_check_errors(sample, "src/handler.rs");
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("E0425"));
    }

    fn create_temp_crate(name: &str, lib_rs: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "larust_ai_bridge_test_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"ai_bridge_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), lib_rs).unwrap();
        dir
    }

    #[test]
    fn heals_broken_candidate_on_second_attempt_and_rolls_back_on_failure() {
        let dir = create_temp_crate("heal", "pub fn answer() -> i32 { 0 }\n");

        // Attempt 1 has a syntax/type error; attempt 2 fixes it.
        let healing_provider = MockProvider::new(vec![
            "pub fn answer() -> i32 { undefined_symbol }",
            "pub fn answer() -> i32 { 42 }",
        ]);
        let outcome = translate_controller_file(&dir, "src/lib.rs", "// php", &healing_provider, 3)
            .expect("translate");
        assert!(outcome.succeeded);
        assert_eq!(outcome.attempts, 2);
        let updated = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(updated.contains("42"));

        // Failing provider exhausts attempts and restores `42`.
        let failing_provider = MockProvider::new(vec![
            "pub fn answer() -> i32 { bad_1 }",
            "pub fn answer() -> i32 { bad_2 }",
        ]);
        let fail_outcome =
            translate_controller_file(&dir, "src/lib.rs", "// php", &failing_provider, 2)
                .expect("rollback");
        assert!(!fail_outcome.succeeded);
        assert_eq!(fail_outcome.attempts, 2);
        assert!(!fail_outcome.last_errors.is_empty());
        let restored = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(restored.contains("42"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
