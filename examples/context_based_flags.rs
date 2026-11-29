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

    let context = Context::single("user", "user-123", Some("Taylor"))
        .add_attribute(Attribute::new("country", vec!["US"]))
        .add_attribute(Attribute::new("plan", vec!["pro"]));

    let flag = sdk
        .flags()
        .with_context(context)
        .single("advanced-reports", Some(false))
        .await?;

    println!("advanced-reports enabled: {}", flag.is_enabled());
    // Sends the last usage reports before the program exits.
    sdk.flags().flush_usage().await;

    Ok(())
}
