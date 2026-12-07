use std::collections::BTreeMap;
use std::path::PathBuf;

use larust_migrate_ir::{DiagnosticSeverity, PackageMappingStatus, RelationKind};
use larust_migrate_php_analyzer::analyze_project;

fn mini_blog_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mini-blog")
}

#[test]
fn analyzes_mini_blog_fixture_accurately() {
    let project = analyze_project(mini_blog_root()).expect("analyze mini-blog");

    assert_eq!(project.name.as_deref(), Some("acme/mini-blog"));
    assert_eq!(project.php_version.as_deref(), Some("^8.2"));
    assert_eq!(project.laravel_version.as_deref(), Some("^11.0"));
    assert_eq!(project.packages.len(), 4);
    let sanctum = project
        .packages
        .iter()
        .find(|p| p.name == "laravel/sanctum")
        .expect("sanctum package");
    assert_eq!(
        sanctum.recommendation.as_ref().map(|r| r.status),
        Some(PackageMappingStatus::Builtin)
    );
    let spatie_perm = project
        .packages
        .iter()
        .find(|p| p.name == "spatie/laravel-permission")
        .expect("spatie permission package");
    assert_eq!(
        spatie_perm.recommendation.as_ref().map(|r| r.status),
        Some(PackageMappingStatus::Guided)
    );

    // Migrations
    assert_eq!(project.migrations.len(), 2);
    let users_mig = &project.migrations[0];
    assert_eq!(users_mig.table_name.as_deref(), Some("users"));
    assert!(
        users_mig
            .columns
            .iter()
            .any(|c| c.name == "email" && c.column_type == "string" && c.unique)
    );

    let posts_mig = &project.migrations[1];
    assert_eq!(posts_mig.table_name.as_deref(), Some("posts"));
    assert!(
        posts_mig
            .columns
            .iter()
            .any(|c| c.name == "user_id" && c.column_type == "foreignId" && c.constrained)
    );
    assert!(posts_mig.columns.iter().any(|c| c.name == "published"
        && c.column_type == "boolean"
        && c.default_value.as_deref() == Some("false")));
    assert!(
        posts_mig
            .columns
            .iter()
            .any(|c| c.name == "published_at" && c.column_type == "timestamp" && c.nullable)
    );

    // Models
    assert_eq!(project.models.len(), 2);
    let post = project.models.iter().find(|m| m.name == "Post").unwrap();
    assert_eq!(post.table_name.as_deref(), Some("posts"));
    assert_eq!(post.fillable, vec!["user_id", "title", "body", "published"]);
    assert_eq!(
        post.casts,
        BTreeMap::from([
            ("published".to_string(), "boolean".to_string()),
            ("published_at".to_string(), "datetime".to_string()),
        ])
    );
    assert_eq!(post.relations.len(), 1);
    assert_eq!(post.relations[0].name, "author");
    assert_eq!(post.relations[0].kind, RelationKind::BelongsTo);
    assert_eq!(post.relations[0].target_model, "User");
    assert_eq!(post.relations[0].foreign_key.as_deref(), Some("user_id"));

    let user = project.models.iter().find(|m| m.name == "User").unwrap();
    assert_eq!(user.relations.len(), 1);
    assert_eq!(user.relations[0].name, "posts");
    assert_eq!(user.relations[0].kind, RelationKind::HasMany);
    assert_eq!(user.relations[0].target_model, "Post");

    // Routes
    assert_eq!(project.routes.len(), 4);
    assert!(
        project
            .routes
            .iter()
            .any(|r| r.method == "GET" && r.uri == "/posts" && r.handler == "PostController@index")
    );
    assert!(project.routes.iter().any(|r| {
        r.method == "POST"
            && r.uri == "/posts"
            && r.handler == "PostController@store"
            && r.middleware == vec!["auth:sanctum"]
    }));
    assert!(project.routes.iter().any(|r| {
        r.method == "GET" && r.uri == "/posts/{post}" && r.handler == "PostController@show"
    }));
    assert!(project.routes.iter().any(|r| {
        r.method == "GET"
            && r.uri == "/v1/me/posts"
            && r.handler == "PostController@index"
            && r.middleware == vec!["auth:sanctum"]
    }));

    // Form Requests
    assert_eq!(project.form_requests.len(), 1);
    let req = &project.form_requests[0];
    assert_eq!(req.name, "StorePostRequest");
    assert_eq!(
        req.rules.get("title").unwrap(),
        &vec!["required", "string", "max:255"]
    );
    assert_eq!(req.rules.get("body").unwrap(), &vec!["required", "string"]);
    assert_eq!(req.rules.get("published").unwrap(), &vec!["boolean"]);

    // Controllers
    assert_eq!(project.controllers.len(), 1);
    assert_eq!(project.controllers[0].name, "PostController");
    assert_eq!(
        project.controllers[0].actions,
        vec!["index", "store", "show"]
    );

    // Blade views & Diagnostics
    assert_eq!(
        project.blade_views,
        vec!["resources/views/welcome.blade.php"]
    );
    assert!(
        !project
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Blocker),
        "unexpected blocker diagnostics: {:?}",
        project.diagnostics
    );
    assert!(project.diagnostics.iter().any(|d| {
        d.severity == DiagnosticSeverity::Warning
            && d.category == "raw_sql"
            && d.file_path == "app/Http/Controllers/PostController.php"
            && d.line.is_some()
    }));
    assert!(project.diagnostics.iter().any(|d| {
        d.severity == DiagnosticSeverity::Warning
            && d.category == "n_plus_one"
            && d.file_path == "app/Http/Controllers/PostController.php"
            && d.line.is_some()
    }));
    assert!(
        project
            .diagnostics
            .iter()
            .any(|d| d.category == "blade_views")
    );
}
