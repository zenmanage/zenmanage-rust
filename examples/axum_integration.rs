#[cfg(feature = "axum")]
use std::{collections::HashMap, sync::Arc};

#[cfg(feature = "axum")]
use axum::{
    Router,
    extract::{Extension, Query},
    response::IntoResponse,
    routing::get,
};
#[cfg(feature = "axum")]
use zenmanage::{ConfigBuilder, Context, Zenmanage, integrations::axum::extension_layer};

#[cfg(feature = "axum")]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::var("ZENMANAGE_ENVIRONMENT_TOKEN")
        .unwrap_or_else(|_| "srv_your_server_key_here".to_owned());

    let sdk = Arc::new(Zenmanage::new(
        ConfigBuilder::create()
            .with_environment_token(token)
            .build()?,
    )?);

    let app = Router::new()
        .route("/", get(handler))
        .layer(extension_layer(sdk));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:4001").await?;
    println!("Axum example running on http://127.0.0.1:4001");
    axum::serve(listener, app).await?;

    Ok(())
}

#[cfg(feature = "axum")]
async fn handler(
    Extension(sdk): Extension<Arc<Zenmanage>>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    // Take the user from your own authentication; a query parameter keeps the
    // example short.
    let user = params.get("user").cloned().unwrap_or_default();
    let flags = sdk
        .flags()
        .with_context(Context::single("user", user, None::<String>));

    match flags.single("example-flag", Some(false)).await {
        Ok(flag) => format!("feature enabled: {}", flag.is_enabled()),
        Err(error) => format!("error: {error}"),
    }
}

#[cfg(not(feature = "axum"))]
fn main() {
    eprintln!("Enable the `axum` feature to run this example.");
}
