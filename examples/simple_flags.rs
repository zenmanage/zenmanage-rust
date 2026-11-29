use zenmanage::{ConfigBuilder, Zenmanage};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::var("ZENMANAGE_ENVIRONMENT_TOKEN")
        .unwrap_or_else(|_| "srv_your_server_key_here".to_owned());

    let sdk = Zenmanage::new(
        ConfigBuilder::create()
            .with_environment_token(token)
            .build()?,
    )?;

    let boolean_flag = sdk.flags().single("new-dashboard", Some(false)).await?;
    println!("new-dashboard enabled: {}", boolean_flag.is_enabled());

    let string_flag = sdk
        .flags()
        .single("welcome-message", Some("Welcome from Rust"))
        .await?;
    println!("welcome-message: {}", string_flag.as_string());

    let number_flag = sdk.flags().single("max-items", Some(100)).await?;
    println!("max-items: {}", number_flag.as_number());

    let json_flag = sdk
        .flags()
        .single(
            "feature-config",
            Some(serde_json::json!({"limit": 5, "beta_enabled": true})),
        )
        .await?;
    println!("feature-config: {}", json_flag.as_json());

    // Sends the last usage reports before the program exits.
    sdk.flags().flush_usage().await;

    Ok(())
}
