use laravel::prelude::*;

async fn home() -> &'static str {
    "SGU Exam Harness"
}

pub fn routes(route: &mut Router) {
    route.get("/", home);
}
