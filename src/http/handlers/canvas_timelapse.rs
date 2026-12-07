use laravel::prelude::*;
use laravel::time::civil;
use serde_json::json;

use crate::services::canvas_timelapse::CanvasTimelapse;

pub async fn index(timelapse: Inject<CanvasTimelapse>) -> laravel::Result<Response> {
    Ok(Json(json!({"days": timelapse.days().await?})).with_header("cache-control", "no-store"))
}

pub async fn day(timelapse: Inject<CanvasTimelapse>, Params(day): Params<String>) -> laravel::Result<Response> {
    let day = day.parse::<civil::Date>().map_err(|_| laravel::abort(404))?;
    Ok(Json(json!({"videos": timelapse.videos(day).await?})).with_header("cache-control", "no-store"))
}

pub async fn show(timelapse: Inject<CanvasTimelapse>, Params(started_at): Params<i64>) -> laravel::Result<Redirect> {
    Ok(Redirect::to(timelapse.video_url(started_at).await?).with_header("cache-control", "no-store"))
}
