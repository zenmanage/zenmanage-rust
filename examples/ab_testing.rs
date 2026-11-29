use zenmanage::{Attribute, ConfigBuilder, Context, Zenmanage};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::var("ZENMANAGE_ENVIRONMENT_TOKEN")
        .unwrap_or_else(|_| "srv_your_server_key_here".to_owned());

    let sdk = Zenmanage::new(
        ConfigBuilder::create()
            .with_environment_token(token)
            .build()?,
    )?;

    let context = Context::single("user", "user-4242", Some("Experiment User"))
        .add_attribute(Attribute::new("ab_bucket", vec!["42"]));

    let variant = sdk
        .flags()
        .with_context(context)
        .single("landing-page-variant", Some("control"))
        .await?;

    println!("A/B variant: {}", variant.as_string());
    // Sends the last usage reports before the program exits.
    sdk.flags().flush_usage().await;

    Ok(())
}
