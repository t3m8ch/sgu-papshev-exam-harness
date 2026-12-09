use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::routes;

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_routing(|routing, _| {
            routing.web(routes::web::routes).health("/up");
        })
}
