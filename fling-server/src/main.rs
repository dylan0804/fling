use std::{
    env,
    fmt::Display,
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::IntoResponse,
    routing::{any, get},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use shared::websocket_messages::WebSocketMessage;
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc},
};

use crate::presence::{Change, ConnId, Directory};

mod backplane;
mod presence;

type Outbox = mpsc::Sender<WebSocketMessage>;

pub struct Replica {
    id: String,
    directory: Mutex<Directory<Outbox>>,
    /// Wakes the backplane task to publish a fresh snapshot.
    local_changed: Notify,
    nats: Option<async_nats::Client>,
    next_conn: AtomicU64,
}

impl Replica {
    fn log(&self, line: impl Display) {
        println!("[{}] {line}", self.id);
    }

    /// Runs `f` on the directory and tells this replica's clients what
    /// changed. The lock is held across both, so every client receives its
    /// user list and the changes after it in the order they happened.
    fn change(&self, f: impl FnOnce(&mut Directory<Outbox>) -> Vec<Change>) {
        let mut directory = self.directory.lock().unwrap();
        for change in f(&mut directory) {
            let event = match change {
                Change::Joined(nickname) => WebSocketMessage::UserJoined(nickname),
                Change::Left(nickname) => WebSocketMessage::UserLeft(nickname),
            };
            for outbox in directory.local_handles() {
                outbox.try_send(event.clone()).ok();
            }
        }
    }

    fn register(&self, nickname: &str, conn: ConnId, outbox: &Outbox) {
        self.change(|directory| {
            let changes = directory.register(nickname.to_string(), conn, outbox.clone());
            let mut others = directory.visible();
            others.remove(nickname);
            outbox
                .try_send(WebSocketMessage::RegisterSuccess(
                    others.into_iter().collect(),
                ))
                .ok();
            changes
        });
        self.local_changed.notify_one();
        self.log(format_args!("registered user={nickname}"));
    }

    fn unregister(&self, nickname: &str, conn: ConnId) {
        self.change(|directory| directory.unregister(nickname, conn));
        self.local_changed.notify_one();
        self.log(format_args!("disconnected user={nickname}"));
    }

    async fn route_ticket(&self, recipient: String, ticket: String) {
        let local = self.directory.lock().unwrap().local(&recipient).cloned();
        match (local, &self.nats) {
            (Some(outbox), _) => {
                outbox.try_send(WebSocketMessage::ReceiveFile(ticket)).ok();
                self.log(format_args!("ticket for {recipient} delivered locally"));
            }
            (None, Some(nats)) => {
                match backplane::publish_ticket(nats, recipient.clone(), ticket).await {
                    Ok(()) => self.log(format_args!("ticket for {recipient} published to NATS")),
                    Err(e) => self.log(format_args!("ticket for {recipient} lost: {e}")),
                }
            }
            (None, None) => self.log(format_args!("ticket for unknown user {recipient} dropped")),
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let id = env::var("REPLICA_ID")
        .or_else(|_| env::var("HOSTNAME"))
        .unwrap_or_else(|_| format!("pid-{}", process::id()));

    let nats = match env::var("NATS_URL") {
        Ok(url) => Some(backplane::connect(&url, &id).await?),
        Err(_) => None,
    };

    let replica = Arc::new(Replica {
        id,
        directory: Mutex::new(Directory::new()),
        local_changed: Notify::new(),
        nats: nats.clone(),
        next_conn: AtomicU64::new(0),
    });

    match nats {
        Some(nats) => {
            replica.log("backplane: NATS");
            let replica = replica.clone();
            tokio::spawn(async move {
                if let Err(e) = backplane::run(replica.clone(), nats).await {
                    replica.log(format_args!("backplane stopped: {e:#}"));
                    process::exit(1);
                }
            });
        }
        None => replica.log("backplane: none (NATS_URL is not set), running as a single replica"),
    }

    let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    let listener = TcpListener::bind(format!("{host}:{port}")).await?;
    replica.log(format_args!("listening on {}", listener.local_addr()?));

    let app = Router::new()
        .route("/ws", any(ws_handler))
        .route("/status", get(status))
        .with_state(replica);
    axum::serve(listener, app).await?;

    Ok(())
}

/// This replica's view of the system, for demos and tests.
async fn status(State(replica): State<Arc<Replica>>) -> impl IntoResponse {
    let directory = replica.directory.lock().unwrap();
    Json(json!({
        "replica": replica.id,
        "local_users": directory.local_users(),
        "peer_users": directory.peer_users(),
    }))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(replica): State<Arc<Replica>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, replica))
}

async fn handle_socket(socket: WebSocket, replica: Arc<Replica>) {
    let (mut sink, mut stream) = socket.split();
    let (outbox, mut outgoing) = mpsc::channel::<WebSocketMessage>(100);
    let conn: ConnId = replica.next_conn.fetch_add(1, Ordering::Relaxed);
    let mut nickname: Option<String> = None;

    outbox
        .try_send(WebSocketMessage::Welcome {
            replica: replica.id.clone(),
        })
        .ok();

    loop {
        let message = tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<WebSocketMessage>(text.as_str()) {
                        Ok(WebSocketMessage::Register(new)) => {
                            if let Some(old) = nickname.replace(new.clone()).filter(|old| *old != new) {
                                replica.unregister(&old, conn);
                            }
                            replica.register(&new, conn, &outbox);
                        }
                        Ok(WebSocketMessage::SendFile { recipient, ticket }) => {
                            replica.route_ticket(recipient, ticket).await;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            outbox.try_send(WebSocketMessage::ErrorDeserializingJson(e.to_string())).ok();
                        }
                    }
                    continue;
                }
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => break,
            },
            Some(message) = outgoing.recv() => message,
        };

        if sink
            .send(Message::Text(message.to_json().into()))
            .await
            .is_err()
        {
            break;
        }
    }

    if let Some(nickname) = nickname {
        replica.unregister(&nickname, conn);
    }
}
