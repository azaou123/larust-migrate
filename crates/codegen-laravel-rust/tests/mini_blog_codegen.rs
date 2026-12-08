use std::path::PathBuf;

use larust_migrate_codegen_laravel_rust::{
    DatabaseDriver, GenerateOptions, MigrationPhase, generate_laravel_rust,
};
use larust_migrate_php_analyzer::analyze_project;

fn mini_blog_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mini-blog")
}

#[test]
fn generates_laravel_rust_project_for_mini_blog() {
    let project = analyze_project(mini_blog_root()).expect("analyze mini-blog");
    let generated = generate_laravel_rust(
        &project,
        &GenerateOptions {
            phases: vec![MigrationPhase::Data, MigrationPhase::Http],
            db_driver: DatabaseDriver::Sqlite,
        },
    )
    .expect("generate laravel rust");

    let cargo_toml = generated
        .files
        .get(&PathBuf::from("Cargo.toml"))
        .expect("Cargo.toml");
    assert!(cargo_toml.contains("package = \"laravel-rust\""));
    assert!(cargo_toml.contains("database-sqlite"));
    assert!(cargo_toml.contains("name = \"app\""));

    let posts_mig = generated
        .files
        .get(&PathBuf::from(
            "database/migrations/2026_01_01_000002_create_posts_table.rs",
        ))
        .expect("posts migration");
    assert!(posts_mig.contains("tx.schema()"));
    assert!(posts_mig.contains(".create(\"posts\""));
    assert!(posts_mig.contains("table.foreign_id(\"user_id\").constrained();"));
    assert!(posts_mig.contains("table.boolean(\"published\").default(false);"));
    assert!(posts_mig.contains("table.timestamps();"));

    let post_model = generated
        .files
        .get(&PathBuf::from("src/models/post.rs"))
        .expect("Post model");
    assert!(post_model.contains("#[model]"));
    assert!(post_model.contains("#[belongs_to(foreign_key = \"user_id\")]"));
    assert!(post_model.contains("pub author: BelongsTo<User>,"));
    assert!(post_model.contains("#[default]\n    pub published: bool,"));

    let user_model = generated
        .files
        .get(&PathBuf::from("src/models/user.rs"))
        .expect("User model");
    assert!(user_model.contains("#[has_many]"));
    assert!(user_model.contains("pub posts: HasMany<Post>,"));

    let store_req = generated
        .files
        .get(&PathBuf::from("src/http/requests/store_post_request.rs"))
        .expect("StorePostRequest");
    assert!(store_req.contains("#[laravel::input]"));
    assert!(store_req.contains("#[validate(anyone)]"));
    assert!(store_req.contains("#[validate(required, max_length(255))]"));
    assert!(store_req.contains("pub published: Option<bool>,"));

    let api_routes = generated
        .files
        .get(&PathBuf::from("src/routes/api.rs"))
        .expect("api routes");
    assert!(api_routes.contains("route.get(\"/posts\", post::index);"));
    assert!(api_routes.contains("route.post(\"/posts\", post::store).middleware(Authenticate);"));
    assert!(api_routes.contains("route.get(\"/posts/{post}\", post::show);"));
    assert!(
        api_routes.contains("route.get(\"/v1/me/posts\", post::index).middleware(Authenticate);")
    );

    let report = generated
        .files
        .get(&PathBuf::from("MIGRATION_REPORT.md"))
        .expect("MIGRATION_REPORT.md");
    assert!(report.contains("## Composer Package Mappings"));
    assert!(report.contains("laravel/sanctum"));
    assert!(report.contains("n_plus_one"));

    let post_handler = generated
        .files
        .get(&PathBuf::from("src/http/handlers/post.rs"))
        .expect("post handler");
    assert!(post_handler.contains("Post::create()"));
    assert!(post_handler.contains("Post::query().find_or_fail(id).await?"));
    assert!(post_handler.contains("Ok(Json(item))"));
}
