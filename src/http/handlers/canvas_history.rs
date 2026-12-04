use axum::response::Html;

pub async fn index() -> Html<&'static str> {
    Html(include_str!("../../../resources/views/history.html"))
}
