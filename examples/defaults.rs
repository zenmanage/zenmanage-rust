use zenmanage::{ConfigBuilder, DefaultsCollection, Zenmanage};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::var("ZENMANAGE_ENVIRONMENT_TOKEN")
        .unwrap_or_else(|_| "srv_your_server_key_here".to_owned());

    let sdk = Zenmanage::new(
        ConfigBuilder::create()
            .with_environment_token(token)
            .build()?,
    )?;

    let defaults = DefaultsCollection::new()
        .set("new-ui", true)
        .set("welcome-text", "Hello from defaults")
        .set("max-items", 25);

    let flag = sdk
        .flags()
        .with_defaults(defaults)
        .single("new-ui", Option::<bool>::None)
        .await?;

    println!("new-ui default enabled: {}", flag.is_enabled());
    // Sends the last usage reports before the program exits.
    sdk.flags().flush_usage().await;

    Ok(())
}
