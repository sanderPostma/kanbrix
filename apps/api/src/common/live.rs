use crate::common::error::AppError;
use axum::{
    extract::ws::{Message, WebSocketUpgrade},
    http::{header, HeaderMap},
    response::Response,
};
use serde::Serialize;
use sqlx::{postgres::PgListener, PgPool};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::{
    sync::broadcast,
    time::{interval_at, sleep, Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize)]
pub struct PresenceUser {
    pub id: Uuid,
    pub name: String,
    pub avatar_url: Option<String>,
}

type RoomMembers = HashMap<Uuid, (PresenceUser, usize)>;

#[derive(Default)]
pub struct PresenceRegistry {
    rooms: Mutex<HashMap<Uuid, RoomMembers>>,
}

impl PresenceRegistry {
    fn sorted_users(members: &RoomMembers) -> Vec<PresenceUser> {
        let mut list: Vec<PresenceUser> = members.values().map(|(u, _)| u.clone()).collect();
        list.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    pub fn join(&self, room: Uuid, user: PresenceUser) -> Vec<PresenceUser> {
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        let members = rooms.entry(room).or_default();
        members
            .entry(user.id)
            .and_modify(|(existing, count)| {
                *existing = user.clone();
                *count += 1;
            })
            .or_insert((user, 1));
        Self::sorted_users(members)
    }

    pub fn leave(&self, room: Uuid, user_id: Uuid) -> Vec<PresenceUser> {
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(members) = rooms.get_mut(&room) {
            if let Some((_, count)) = members.get_mut(&user_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    members.remove(&user_id);
                }
            }
            let remaining = Self::sorted_users(members);
            if members.is_empty() {
                rooms.remove(&room);
            }
            return remaining;
        }
        Vec::new()
    }

    pub fn users(&self, room: Uuid) -> Vec<PresenceUser> {
        let rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        rooms.get(&room).map(Self::sorted_users).unwrap_or_default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LiveEvent {
    Board(Uuid),
    Presence(Uuid),
    Notifications(Uuid),
    Development(Uuid),
    RefreshAll,
}

pub async fn listen(pool: PgPool, events: broadcast::Sender<LiveEvent>) {
    loop {
        if let Ok(mut listener) = PgListener::connect_with(&pool).await {
            if listener
                .listen_all([
                    "kanbrix_board",
                    "kanbrix_notifications",
                    "kanbrix_development",
                ])
                .await
                .is_ok()
            {
                let _ = events.send(LiveEvent::RefreshAll);
                while let Ok(Some(message)) = listener.try_recv().await {
                    if let Ok(id) = message.payload().parse() {
                        let event = match message.channel() {
                            "kanbrix_board" => LiveEvent::Board(id),
                            "kanbrix_notifications" => LiveEvent::Notifications(id),
                            "kanbrix_development" => LiveEvent::Development(id),
                            _ => continue,
                        };
                        let _ = events.send(event);
                    }
                }
            }
        }
        sleep(Duration::from_secs(2)).await;
    }
}

pub fn require_origin(
    headers: &HeaderMap,
    configured: &str,
    development: bool,
) -> Result<(), AppError> {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let configured = configured.trim_end_matches('/');
    if origin == Some(configured) {
        return Ok(());
    }
    if development {
        let loopback = |value: &str| {
            let url = reqwest::Url::parse(value).ok()?;
            (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
            .then(|| url.port_or_known_default())
            .flatten()
        };
        if origin
            .and_then(loopback)
            .is_some_and(|port| loopback(configured) == Some(port))
        {
            return Ok(());
        }
    }
    Err(AppError::Forbidden("Invalid live update origin".into()))
}

pub fn refresh_socket(
    ws: WebSocketUpgrade,
    mut events: broadcast::Receiver<LiveEvent>,
    scope: LiveEvent,
) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        // Reauthenticate on reconnect. Send invalidations without exposing IDs or data.
        let expiry = sleep(Duration::from_secs(60));
        tokio::pin!(expiry);
        let heartbeat_period = Duration::from_secs(25);
        let mut heartbeat = interval_at(Instant::now() + heartbeat_period, heartbeat_period);
        if socket.send(Message::Text("refresh".into())).await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                _ = &mut expiry => {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                _ = heartbeat.tick() => {
                    if socket.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                message = socket.recv() => {
                    if !matches!(message, Some(Ok(Message::Pong(_) | Message::Ping(_)))) {
                        break;
                    }
                }
                result = events.recv() => {
                    match result {
                        Ok(event) if event != scope && event != LiveEvent::RefreshAll => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                    if socket.send(Message::Text("refresh".into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    })
}

pub fn board_socket(
    ws: WebSocketUpgrade,
    tx: broadcast::Sender<LiveEvent>,
    presence: Arc<PresenceRegistry>,
    project_id: Uuid,
    viewer: PresenceUser,
) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        let mut events = tx.subscribe();
        let viewer_id = viewer.id;
        let users = presence.join(project_id, viewer);
        let _ = tx.send(LiveEvent::Presence(project_id));

        let expiry = sleep(Duration::from_secs(60));
        tokio::pin!(expiry);
        let heartbeat_period = Duration::from_secs(25);
        let mut heartbeat = interval_at(Instant::now() + heartbeat_period, heartbeat_period);

        let initial_presence = serde_json::json!({ "type": "presence", "users": users }).to_string();
        if socket.send(Message::Text("refresh".into())).await.is_err()
            || socket
                .send(Message::Text(initial_presence.into()))
                .await
                .is_err()
        {
            presence.leave(project_id, viewer_id);
            let _ = tx.send(LiveEvent::Presence(project_id));
            return;
        }

        loop {
            tokio::select! {
                _ = &mut expiry => {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                _ = heartbeat.tick() => {
                    if socket.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                message = socket.recv() => {
                    if !matches!(message, Some(Ok(Message::Pong(_) | Message::Ping(_)))) {
                        break;
                    }
                }
                result = events.recv() => {
                    match result {
                        Ok(LiveEvent::Board(id)) if id == project_id => {
                            if socket.send(Message::Text("refresh".into())).await.is_err() {
                                break;
                            }
                        }
                        Ok(LiveEvent::RefreshAll) => {
                            if socket.send(Message::Text("refresh".into())).await.is_err() {
                                break;
                            }
                        }
                        Ok(LiveEvent::Presence(id)) if id == project_id => {
                            let current = presence.users(project_id);
                            let msg = serde_json::json!({ "type": "presence", "users": current }).to_string();
                            if socket.send(Message::Text(msg.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
            }
        }

        presence.leave(project_id, viewer_id);
        let _ = tx.send(LiveEvent::Presence(project_id));
    })
}
