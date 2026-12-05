//! A headless signaling client for demos and tests.
//!
//!     cargo run -p fling-server --example probe -- <nickname> [--reconnect] [--send <recipient> <ticket>]
//!
//! It registers `<nickname>` and prints every message the server sends.
//! `--reconnect` makes it behave like the browser client when its replica dies.
//! `--send` sends one ticket as soon as `<recipient>` is online.
//! The server URL comes from `FLING_WS_URL` (default `ws://localhost:8000/ws`).

use std::{
    env,
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use shared::websocket_messages::WebSocketMessage;
use tokio_tungstenite::{connect_async, tungstenite::Message};

const USAGE: &str = "usage: probe <nickname> [--reconnect] [--send <recipient> <ticket>]";

#[tokio::main]
async fn main() {
    let mut args = env::args().skip(1);
    let nickname = args.next().expect(USAGE);
    let mut reconnect = false;
    let mut pending_ticket: Option<(String, String)> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--reconnect" => reconnect = true,
            "--send" => {
                pending_ticket = Some((args.next().expect(USAGE), args.next().expect(USAGE)))
            }
            _ => panic!("{USAGE}"),
        }
    }
    let url = env::var("FLING_WS_URL").unwrap_or_else(|_| "ws://localhost:8000/ws".to_string());

    let start = Instant::now();
    let say = |line: String| {
        println!(
            "[{:5.1}s] {nickname}: {line}",
            start.elapsed().as_secs_f32()
        )
    };

    loop {
        match connect_async(url.as_str()).await {
            Ok((mut socket, _)) => {
                let register = WebSocketMessage::Register(nickname.clone()).to_json();
                socket.send(Message::Text(register.into())).await.ok();

                loop {
                    let message = match socket.next().await {
                        Some(Ok(Message::Text(text))) => {
                            serde_json::from_str::<WebSocketMessage>(text.as_str())
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(_)) | None => break,
                    };
                    let Ok(message) = message else { continue };
                    say(format!("{message:?}"));

                    let recipient_online = match (&pending_ticket, &message) {
                        (Some((recipient, _)), WebSocketMessage::RegisterSuccess(users)) => {
                            users.contains(recipient)
                        }
                        (Some((recipient, _)), WebSocketMessage::UserJoined(user)) => {
                            user == recipient
                        }
                        _ => false,
                    };
                    if recipient_online && let Some((recipient, ticket)) = pending_ticket.take() {
                        say(format!("sending ticket {ticket:?} to {recipient}"));
                        let send_file = WebSocketMessage::SendFile { recipient, ticket }.to_json();
                        socket.send(Message::Text(send_file.into())).await.ok();
                    }
                }
                say("connection lost".to_string());
            }
            Err(e) => say(format!("connect failed: {e}")),
        }

        if !reconnect {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
