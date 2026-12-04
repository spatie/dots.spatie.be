use laravel::prelude::*;

use crate::http::handlers::{canvas, canvas_connections};

pub fn routes(route: &mut Router) {
    route.get("/", canvas::show);
    route.get("/canvas/config", canvas::config);
    route.get("/ws", canvas_connections::show);
}
