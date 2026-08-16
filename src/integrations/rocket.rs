use std::sync::Arc;

use rocket::{Build, Rocket};

use crate::Zenmanage;

/// Attaches the SDK to Rocket managed state.
pub fn manage_sdk(rocket: Rocket<Build>, sdk: Arc<Zenmanage>) -> Rocket<Build> {
    rocket.manage(sdk)
}
