use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Top-level Intermediate Representation (IR) of an analyzed Laravel PHP application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaravelProject {
    pub root_path: String,
    pub name: Option<String>,
    pub php_version: Option<String>,
    pub laravel_version: Option<String>,
    pub packages: Vec<ComposerPackage>,
    pub migrations: Vec<MigrationFile>,
    pub models: Vec<EloquentModel>,
    pub routes: Vec<RouteDef>,
    pub form_requests: Vec<FormRequestDef>,
    pub controllers: Vec<ControllerDef>,
    #[serde(default)]
    pub middleware: Vec<MiddlewareDef>,
    #[serde(default)]
    pub policies: Vec<PolicyDef>,
    pub blade_views: Vec<String>,
    pub diagnostics: Vec<MigrationDiagnostic>,
}

impl LaravelProject {
    /// Computes a deterministic migration readiness summary from the analyzed project IR.
    pub fn readiness_summary(&self) -> ReadinessSummary {
        let warnings_count = self
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count();
        let blockers_count = self
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Blocker)
            .count();

        let penalty = (warnings_count * 5)
            .saturating_add(blockers_count * 15)
            .saturating_add(self.blade_views.len().min(5) * 3);
        let score_percent = 100u8.saturating_sub(penalty.min(100) as u8);

        ReadinessSummary {
            score_percent,
            models_count: self.models.len(),
            migrations_count: self.migrations.len(),
            routes_count: self.routes.len(),
            form_requests_count: self.form_requests.len(),
            controllers_count: self.controllers.len(),
            middleware_count: self.middleware.len(),
            policies_count: self.policies.len(),
            blade_views_count: self.blade_views.len(),
            warnings_count,
            blockers_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComposerPackage {
    pub name: String,
    pub version_constraint: String,
    pub dev: bool,
    #[serde(default)]
    pub recommendation: Option<PackageRecommendation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PackageMappingStatus {
    Builtin,
    Crate,
    Guided,
    Manual,
    Unmapped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageRecommendation {
    pub status: PackageMappingStatus,
    pub target: Option<String>,
    pub feature: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrationFile {
    pub file_path: String,
    pub table_name: Option<String>,
    pub columns: Vec<ColumnDef>,
    pub has_raw_sql: bool,
    #[serde(default)]
    pub operations: Vec<SchemaOperation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SchemaOpKind {
    Create,
    Alter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaOperation {
    pub kind: SchemaOpKind,
    pub table_name: String,
    pub columns: Vec<ColumnDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ColumnDef {
    pub name: String,
    pub column_type: String,
    pub nullable: bool,
    pub unique: bool,
    pub constrained: bool,
    pub default_value: Option<String>,
    #[serde(default)]
    pub unsigned: bool,
    #[serde(default)]
    pub precision: Option<u32>,
    #[serde(default)]
    pub scale: Option<u32>,
    #[serde(default)]
    pub enum_values: Vec<String>,
    #[serde(default)]
    pub is_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EloquentModel {
    pub name: String,
    pub file_path: String,
    pub table_name: Option<String>,
    pub fillable: Vec<String>,
    pub casts: BTreeMap<String, String>,
    pub relations: Vec<ModelRelation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRelation {
    pub name: String,
    pub kind: RelationKind,
    pub target_model: String,
    pub foreign_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    BelongsTo,
    HasMany,
    HasOne,
    BelongsToMany,
    MorphTo,
    MorphMany,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RouteDef {
    pub method: String,
    pub uri: String,
    pub handler: String,
    pub middleware: Vec<String>,
    pub file_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FormRequestDef {
    pub name: String,
    pub file_path: String,
    pub rules: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub controller: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QueryFilterValue {
    String(String),
    Int(i64),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueryFilterDef {
    pub column: String,
    pub op: String,
    pub value: QueryFilterValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueryOrderDef {
    pub column: String,
    pub descending: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListQuerySpec {
    #[serde(default)]
    pub filters: Vec<QueryFilterDef>,
    #[serde(default)]
    pub orders: Vec<QueryOrderDef>,
    #[serde(default)]
    pub eager_loads: Vec<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub paginate: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionPattern {
    Custom,
    ListModel {
        model: String,
        #[serde(default)]
        query: ListQuerySpec,
    },
    ShowModel {
        model: String,
        #[serde(default)]
        eager_loads: Vec<String>,
    },
    CreateModel {
        model: String,
        #[serde(default)]
        request_type: Option<String>,
    },
    UpdateModel {
        model: String,
        #[serde(default)]
        request_type: Option<String>,
    },
    DeleteModel {
        model: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionDef {
    pub name: String,
    pub pattern: ActionPattern,
    #[serde(default)]
    pub request_type: Option<String>,
    #[serde(default)]
    pub source_snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ControllerDef {
    pub name: String,
    pub file_path: String,
    pub actions: Vec<String>,
    #[serde(default)]
    pub action_defs: Vec<ActionDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MiddlewareDef {
    pub name: String,
    pub file_path: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub source_snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyAbilityDef {
    pub name: String,
    pub accepts_model: bool,
    #[serde(default)]
    pub target_model: Option<String>,
    #[serde(default)]
    pub is_before: bool,
    #[serde(default)]
    pub source_snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyDef {
    pub name: String,
    pub file_path: String,
    #[serde(default)]
    pub target_model: Option<String>,
    #[serde(default)]
    pub abilities: Vec<PolicyAbilityDef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Blocker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrationDiagnostic {
    pub severity: DiagnosticSeverity,
    pub category: String,
    pub message: String,
    pub file_path: String,
    pub line: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadinessSummary {
    pub score_percent: u8,
    pub models_count: usize,
    pub migrations_count: usize,
    pub routes_count: usize,
    pub form_requests_count: usize,
    pub controllers_count: usize,
    #[serde(default)]
    pub middleware_count: usize,
    #[serde(default)]
    pub policies_count: usize,
    pub blade_views_count: usize,
    pub warnings_count: usize,
    pub blockers_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_project() -> LaravelProject {
        LaravelProject {
            root_path: "fixtures/mini-blog".to_string(),
            name: Some("acme/mini-blog".to_string()),
            php_version: Some("^8.2".to_string()),
            laravel_version: Some("^11.0".to_string()),
            packages: vec![ComposerPackage {
                name: "laravel/framework".to_string(),
                version_constraint: "^11.0".to_string(),
                dev: false,
                recommendation: None,
            }],
            migrations: vec![MigrationFile {
                file_path: "database/migrations/create_posts_table.php".to_string(),
                table_name: Some("posts".to_string()),
                columns: vec![ColumnDef {
                    name: "title".to_string(),
                    column_type: "string".to_string(),
                    nullable: false,
                    unique: false,
                    constrained: false,
                    default_value: None,
                    unsigned: false,
                    precision: None,
                    scale: None,
                    enum_values: vec![],
                    is_change: false,
                }],
                has_raw_sql: false,
                operations: vec![],
            }],
            models: vec![EloquentModel {
                name: "Post".to_string(),
                file_path: "app/Models/Post.php".to_string(),
                table_name: Some("posts".to_string()),
                fillable: vec!["title".to_string()],
                casts: BTreeMap::from([("published".to_string(), "boolean".to_string())]),
                relations: vec![ModelRelation {
                    name: "author".to_string(),
                    kind: RelationKind::BelongsTo,
                    target_model: "User".to_string(),
                    foreign_key: Some("user_id".to_string()),
                }],
            }],
            routes: vec![RouteDef {
                method: "GET".to_string(),
                uri: "/posts".to_string(),
                handler: "PostController@index".to_string(),
                middleware: vec![],
                file_path: "routes/api.php".to_string(),
            }],
            form_requests: vec![],
            controllers: vec![],
            middleware: vec![],
            policies: vec![],
            blade_views: vec!["resources/views/welcome.blade.php".to_string()],
            diagnostics: vec![MigrationDiagnostic {
                severity: DiagnosticSeverity::Warning,
                category: "raw_sql".to_string(),
                message: "DB::raw detected".to_string(),
                file_path: "app/Http/Controllers/PostController.php".to_string(),
                line: Some(15),
            }],
        }
    }

    #[test]
    fn ir_round_trip_and_readiness_summary() {
        let project = sample_project();
        let json = serde_json::to_string_pretty(&project).expect("serialize IR");
        let parsed: LaravelProject = serde_json::from_str(&json).expect("deserialize IR");
        assert_eq!(project, parsed);

        let summary = parsed.readiness_summary();
        assert_eq!(summary.score_percent, 92);
        assert_eq!(summary.warnings_count, 1);
        assert_eq!(summary.blockers_count, 0);
        assert_eq!(summary.blade_views_count, 1);
    }

    #[test]
    fn generates_json_schema() {
        let schema = schemars::schema_for!(LaravelProject);
        let value = serde_json::to_value(&schema).expect("serialize schema");
        assert!(value.get("$schema").is_some() || value.get("title").is_some());
    }
}
