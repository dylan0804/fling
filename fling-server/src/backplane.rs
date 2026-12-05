use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use async_nats::Client;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use shared::websocket_messages::WebSocketMessage;
use tokio::time::{MissedTickBehavior, interval};

use crate::Replica;

const PRESENCE: &str = "fling.presence";
const TICKETS: &str = "fling.tickets";

const HEARTBEAT: Duration = Duration::from_secs(1);
const PEER_TIMEOUT: Duration = Duration::from_secs(3);

/// The full list of users connected to one replica. Replicas publish it on
/// every local change and once per `HEARTBEAT`, so a lost message is repaired
/// by the next one and a replica that stops publishing can be detected.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    replica: String,
    users: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Ticket {
    recipient: String,
    ticket: String,
}

pub async fn connect(url: &str, replica_id: &str) -> Result<Client> {
    let client = async_nats::ConnectOptions::new()
        .name(replica_id)
        .retry_on_initial_connect()
        .connect(url)
        .await?;
    Ok(client)
}

pub async fn publish_ticket(nats: &Client, recipient: String, ticket: String) -> Result<()> {
    let payload = serde_json::to_vec(&Ticket { recipient, ticket })?;
    nats.publish(TICKETS, payload.into()).await?;
    Ok(())
}

pub async fn run(replica: Arc<Replica>, nats: Client) -> Result<()> {
    let mut presence = nats.subscribe(PRESENCE).await?;
    let mut tickets = nats.subscribe(TICKETS).await?;

    let mut heartbeat = interval(HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                expire_peers(&replica);
                publish_snapshot(&replica, &nats).await;
            }
            _ = replica.local_changed.notified() => {
                publish_snapshot(&replica, &nats).await;
            }
            Some(message) = presence.next() => {
                match serde_json::from_slice::<Snapshot>(&message.payload) {
                    Ok(snapshot) if snapshot.replica != replica.id => apply_snapshot(&replica, snapshot),
                    Ok(_) => {}
                    Err(e) => replica.log(format_args!("ignoring malformed snapshot: {e}")),
                }
            }
            Some(message) = tickets.next() => {
                match serde_json::from_slice::<Ticket>(&message.payload) {
                    Ok(ticket) => deliver_ticket(&replica, ticket),
                    Err(e) => replica.log(format_args!("ignoring malformed ticket: {e}")),
                }
            }
        }
    }
}

async fn publish_snapshot(replica: &Replica, nats: &Client) {
    let snapshot = Snapshot {
        replica: replica.id.clone(),
        users: replica.directory.lock().unwrap().local_users(),
    };
    let payload = serde_json::to_vec(&snapshot).expect("a snapshot always serializes");
    if let Err(e) = nats.publish(PRESENCE, payload.into()).await {
        replica.log(format_args!("publishing snapshot failed: {e}"));
    }
}

fn apply_snapshot(replica: &Replica, snapshot: Snapshot) {
    replica.change(|directory| {
        let changes = directory.apply_snapshot(&snapshot.replica, snapshot.users, Instant::now());
        if !changes.is_empty() {
            replica.log(format_args!(
                "replica {} now reports {changes:?}",
                snapshot.replica
            ));
        }
        changes
    });
}

fn expire_peers(replica: &Replica) {
    replica.change(|directory| {
        let (expired, changes) = directory.expire_peers(Instant::now(), PEER_TIMEOUT);
        for peer in expired {
            replica.log(format_args!(
                "replica {peer} sent no heartbeat for {PEER_TIMEOUT:?}, dropped it: {changes:?}"
            ));
        }
        changes
    });
}

fn deliver_ticket(replica: &Replica, ticket: Ticket) {
    let outbox = replica
        .directory
        .lock()
        .unwrap()
        .local(&ticket.recipient)
        .cloned();
    if let Some(outbox) = outbox {
        outbox
            .try_send(WebSocketMessage::ReceiveFile(ticket.ticket))
            .ok();
        replica.log(format_args!(
            "ticket for {} arrived over NATS, delivered",
            ticket.recipient
        ));
    }
}
