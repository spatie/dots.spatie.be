use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::Response;
use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub fn configure() -> ApplicationBuilder {
    Application::configure().with_routing(|routing, _| {
        routing
            .routes(|route| {
                route.get("/", async || "Dots: WebSocket deployment probe");
                route.get("/ws", websocket);
            })
            .health("/up");
    })
}

pub fn create() -> Application {
    configure().create()
}

async fn websocket(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(async |mut socket| {
        if socket
            .send(Message::Binary(b"dots-probe".to_vec().into()))
            .await
            .is_err()
        {
            return;
        }
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                Message::Text(_) | Message::Binary(_) => {
                    if socket.send(message).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    })
}
