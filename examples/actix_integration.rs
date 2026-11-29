#[cfg(feature = "actix")]
use std::{collections::HashMap, sync::Arc};

#[cfg(feature = "actix")]
use actix_web::{App, HttpResponse, HttpServer, Responder, get, web};
#[cfg(feature = "actix")]
use zenmanage::{ConfigBuilder, Context, Zenmanage, integrations::actix::app_data};

#[cfg(feature = "actix")]
#[get("/")]
async fn index(
    sdk: web::Data<Arc<Zenmanage>>,
    params: web::Query<HashMap<String, String>>,
) -> impl Responder {
    // Take the user from your own authentication; a query parameter keeps the
    // example short.
    let user = params.get("user").cloned().unwrap_or_default();
    let flags = sdk
        .flags()
        .with_context(Context::single("user", user, None::<String>));

    match flags.single("example-flag", Some(false)).await {
        Ok(flag) => HttpResponse::Ok().body(format!("feature enabled: {}", flag.is_enabled())),
        Err(error) => HttpResponse::InternalServerError().body(error.to_string()),
    }
}

#[cfg(feature = "actix")]
#[actix_web::main]
async fn main() -> std::io::Result<()> {
    let token = std::env::var("ZENMANAGE_ENVIRONMENT_TOKEN")
        .unwrap_or_else(|_| "srv_your_server_key_here".to_owned());

    let sdk = Arc::new(
        Zenmanage::new(
            ConfigBuilder::create()
                .with_environment_token(token)
                .build()
                .map_err(|error| std::io::Error::other(error.to_string()))?,
        )
        .map_err(|error| std::io::Error::other(error.to_string()))?,
    );

    println!("Actix example running on http://127.0.0.1:4002");
    HttpServer::new(move || App::new().app_data(app_data(sdk.clone())).service(index))
        .bind(("127.0.0.1", 4002))?
        .run()
        .await
}

#[cfg(not(feature = "actix"))]
fn main() {
    eprintln!("Enable the `actix` feature to run this example.");
}
