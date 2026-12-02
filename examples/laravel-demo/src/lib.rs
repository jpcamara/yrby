//! The smallest Laravel Rust app with collaborative documents: laravel-yrby's
//! provider, its channel, and a route that hands out grants.

use laravel::broadcast::Channels;
use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;
use laravel_yrby::{Yrby, YrbyServiceProvider};
use serde_json::json;

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(YrbyServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.web(web).api(api).channels(channels).health("/up");
        })
}

pub fn create() -> Application {
    configure().create()
}

fn web(route: &mut Router) {
    // A page visit starts the session and sets the XSRF-TOKEN cookie that
    // Echo's channel authorization (`POST /broadcasting/auth`) needs.
    route.get("/", async || "yrby on Laravel Rust");
}

fn api(route: &mut Router) {
    route.get("/demo/grant/{id}", grant);
}

fn channels(channel: &mut Channels) {
    channel.private("yrby.{token}", laravel_yrby::authorize_channel);
}

/// `GET /api/demo/grant/{id}`: a grant for post `id`'s body. A real app
/// checks that the user may edit the post first.
pub async fn grant(Params(id): Params<i64>, yrby: Inject<Yrby>) -> Json<serde_json::Value> {
    Json(json!({ "grant": yrby.grant(&format!("posts/{id}/body"), "body", 3600) }))
}
