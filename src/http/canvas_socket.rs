use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use axum::Error;
use axum::extract::ws::{Message, WebSocket};
use futures_util::SinkExt;
use tokio::sync::broadcast;

use crate::services::{
    canvas::Canvas,
    moderation::Moderation,
    wire::{self, Position},
};

// A connection applies at most one cursor or profile update per interval; the latest one waits and is never dropped.
const PRESENCE_INTERVAL: Duration = Duration::from_millis(50);
// Acks ride along with the next broadcast. This is how long one waits when no broadcast comes.
const ACK_DELAY: Duration = Duration::from_millis(100);

pub async fn serve(socket: WebSocket, canvas: &Canvas, moderation: &Moderation, ip: IpAddr) {
    let visitor = canvas.join().await;
    tracing::info!(visitor, %ip, "Canvas connection joined");
    if let Err(error) = run(socket, canvas, visitor, moderation, ip).await {
        tracing::debug!(visitor, %error, "Canvas connection ended");
    }
    canvas.leave(visitor).await;
}

#[derive(Default)]
struct Presence {
    cursor: Option<Position>,
    profile: Option<(String, u32)>,
}

async fn run(
    mut socket: WebSocket,
    canvas: &Canvas,
    visitor: u32,
    moderation: &Moderation,
    ip: IpAddr,
) -> Result<(), Error> {
    let mut changes = synchronize(&mut socket, canvas, visitor).await?;

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    // Both timers are armed only while something waits, so an idle connection has no timer of its own.
    let presence_due = tokio::time::sleep(Duration::ZERO);
    let ack_due = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(presence_due, ack_due);
    let mut presence_allowed = tokio::time::Instant::now();
    let mut waiting: Option<Presence> = None;
    let mut acks = 0;
    let mut name = canvas.visitor_name(visitor).await;
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if last_seen.elapsed() > Duration::from_secs(20) || moderation.banned(ip) { break; }
                // A client that just sent something is alive, so it needs no ping.
                if last_seen.elapsed() > Duration::from_secs(4) {
                    send(&mut socket, Message::Ping(Vec::new().into())).await?;
                }
            }
            () = &mut presence_due, if waiting.is_some() => {
                if let Some(presence) = waiting.take() && !apply(canvas, visitor, presence, &mut name).await { break; }
                presence_allowed = tokio::time::Instant::now() + PRESENCE_INTERVAL;
            }
            () = &mut ack_due, if acks > 0 => {
                send(&mut socket, Message::Binary(wire::ack(std::mem::take(&mut acks)))).await?;
            }
            change = changes.recv() => {
                match change {
                    Ok(data) => {
                        // Buffered, so the ack leaves in the same write as the broadcast.
                        if acks > 0 {
                            socket.feed(Message::Binary(wire::ack(std::mem::take(&mut acks)))).await?;
                        }
                        send(&mut socket, Message::Binary(data)).await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        changes = synchronize(&mut socket, canvas, visitor).await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            message = socket.recv() => {
                last_seen = Instant::now();
                let data = match message {
                    Some(Ok(Message::Binary(data))) => data,
                    Some(Ok(Message::Pong(_) | Message::Ping(_))) => continue,
                    Some(Ok(Message::Close(_))) => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    _ => break,
                };
                let update = match data.split_first() {
                    Some((&wire::PIXELS, section)) => {
                        let Ok(entries) = wire::upload_entries(section) else { break };
                        if moderation.blocks(ip) {
                            moderation.record(visitor, ip, &name, &entries, false).await;
                            send(&mut socket, Message::Close(None)).await?;
                            break;
                        }
                        if canvas.place(&entries).await.is_err() { break; }
                        moderation.record(visitor, ip, &name, &entries, true).await;
                        if acks == 0 {
                            ack_due.as_mut().reset(tokio::time::Instant::now() + ACK_DELAY);
                        }
                        acks += 1;
                        continue;
                    }
                    Some((&wire::CURSOR, position)) => {
                        let Ok(position) = wire::read_position(position) else { break };
                        Presence { cursor: Some(position), profile: None }
                    }
                    Some((&wire::PROFILE, [red, green, blue, name @ ..])) => {
                        let Ok(name) = std::str::from_utf8(name) else { break };
                        let color = u32::from_be_bytes([0, *red, *green, *blue]);
                        Presence { cursor: None, profile: Some((name.to_owned(), color)) }
                    }
                    _ => break,
                };
                let now = tokio::time::Instant::now();
                match &mut waiting {
                    None if now >= presence_allowed => {
                        if !apply(canvas, visitor, update, &mut name).await { break; }
                        presence_allowed = now + PRESENCE_INTERVAL;
                    }
                    None => {
                        presence_due.as_mut().reset(presence_allowed);
                        waiting = Some(update);
                    }
                    Some(waiting) => {
                        waiting.cursor = update.cursor.or(waiting.cursor);
                        waiting.profile = update.profile.or(waiting.profile.take());
                    }
                }
            }
        }
    }
    Ok(())
}

/// Send the roster and the board, and return the broadcasts that follow them.
async fn synchronize(
    socket: &mut WebSocket,
    canvas: &Canvas,
    visitor: u32,
) -> Result<broadcast::Receiver<axum::body::Bytes>, Error> {
    let sync = canvas.subscribe(visitor).await;
    send(socket, Message::Binary(sync.hello)).await?;
    for part in sync.roster {
        send(socket, Message::Binary(part)).await?;
    }
    for part in sync.snapshot.iter() {
        send(socket, Message::Binary(part.clone())).await?;
    }
    Ok(sync.changes)
}

// `name` is the connection's copy of the visitor's stored name, which every pixel upload is recorded under.
async fn apply(canvas: &Canvas, visitor: u32, presence: Presence, name: &mut String) -> bool {
    if let Some((sent, color)) = presence.profile {
        let Some(stored) = canvas.update_profile(visitor, &sent, color).await else {
            return false;
        };
        *name = stored;
    }
    if let Some(position) = presence.cursor {
        canvas.move_cursor(visitor, position).await;
    }
    true
}

async fn send(socket: &mut WebSocket, message: Message) -> Result<(), Error> {
    tokio::time::timeout(Duration::from_secs(5), socket.send(message))
        .await
        .map_err(Error::new)?
}
