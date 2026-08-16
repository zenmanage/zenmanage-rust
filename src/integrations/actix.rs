use std::sync::Arc;

use actix_web::web;

use crate::Zenmanage;

/// Creates Actix app data containing a shared Zenmanage SDK instance.
pub fn app_data(sdk: Arc<Zenmanage>) -> web::Data<Arc<Zenmanage>> {
    web::Data::new(sdk)
}
