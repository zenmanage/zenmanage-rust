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

    println!("=== Percentage Rollouts with Zenmanage (Rust) ===\n");

    for user_id in ["user-1", "user-2", "user-3", "user-4", "user-5"] {
        let context = Context::single("user", user_id, Option::<String>::None);
        let flag = sdk
            .flags()
            .with_context(context)
            .single("new-checkout-flow", Some(false))
            .await?;

        println!(
            "{} => {}",
            user_id,
            if flag.is_enabled() {
                "IN rollout"
            } else {
                "NOT in rollout"
            }
        );
    }

    let geo_context = Context::single("user", "user-us-1", Option::<String>::None)
        .add_attribute(Attribute::new("country", vec!["US"]));
    let geo_flag = sdk
        .flags()
        .with_context(geo_context)
        .single("premium-feature", Some(false))
        .await?;

    println!(
        "premium-feature with country=US => {}",
        geo_flag.is_enabled()
    );

    let deterministic_context = Context::single("user", "consistent-user", Option::<String>::None);
    let one = sdk
        .flags()
        .with_context(deterministic_context.clone())
        .single("rollout-flag", Some(false))
        .await?
        .is_enabled();
    let two = sdk
        .flags()
        .with_context(deterministic_context)
        .single("rollout-flag", Some(false))
        .await?
        .is_enabled();

    println!("deterministic result: {}", one == two);

    // Sends the last usage reports before the program exits.
    sdk.flags().flush_usage().await;

    Ok(())
}
