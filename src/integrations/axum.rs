use std::sync::Arc;

use axum::Extension;

use crate::Zenmanage;

/// Creates an Axum extension layer containing a shared Zenmanage SDK instance.
pub fn extension_layer(sdk: Arc<Zenmanage>) -> Extension<Arc<Zenmanage>> {
    Extension(sdk)
}
