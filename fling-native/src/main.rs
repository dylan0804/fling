use std::{path::PathBuf, str::FromStr};

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use iroh::protocol::Router;
use iroh_blobs::{
    api::remote::GetProgressItem, format::collection::Collection,
    get::request::get_hash_seq_and_sizes, hashseq::HashSeq, ticket::BlobTicket, BlobFormat,
    HashAndFormat,
};
use names::{Generator, Name};
use rfd::AsyncFileDialog;
use serde_json::{self};
use shared::{
    app_events::AppEvent, network::Network, try_or_continue, ui_events::UIEvent,
    websocket_messages::WebSocketMessage,
};
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use ui::UI;

use crate::iroh_node::IrohNode;

mod iroh_node;

const WS_URL: &str = "wss://fling-server.fly.dev/ws";

pub struct NativeNetwork {
    tx: mpsc::UnboundedSender<AppEvent>,
    rx: mpsc::UnboundedReceiver<AppEvent>,
    to_ws: mpsc::UnboundedSender<UIEvent>,
}

impl NativeNetwork {
    fn new(nickname: String, download_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::unbounded_channel::<AppEvent>();
        let (to_ws, mut from_ui) = mpsc::unbounded_channel::<UIEvent>();

        let tx_clone = tx.clone();
        let tx_clone_1 = tx.clone();
        tokio::spawn(async move {
            let ws_init = async {
                let ws_stream = connect_async(WS_URL)
                    .await
                    .context("WebSocket connection failed")?;

                let (sender, receiver) = ws_stream.0.split();
                Ok::<_, anyhow::Error>((sender, receiver))
            };

            let tx_clone = tx_clone.clone();
            let download_dir_1 = download_dir.clone();
            let iroh_init = async {
                let iroh_node = IrohNode::new(download_dir_1, nickname)
                    .await
                    .context("Iroh node initialization failed")?;
                Ok(iroh_node)
            };

            tokio::spawn(async move {
                match tokio::try_join!(ws_init, iroh_init) {
                    Ok(((mut sender, mut receiver), iroh_node)) => {
                        // get ws msg
                        let tx_clone_1 = tx_clone.clone();
                        tokio::spawn(async move {
                            loop {
                                match receiver.next().await {
                                    Some(Ok(msg)) => process_message(msg, tx_clone_1.clone()).await,
                                    Some(Err(e)) => {
                                        tx_clone_1
                                            .send(AppEvent::FatalError(
                                                anyhow!(e).context("WebSocket error"),
                                            ))
                                            .ok();
                                        break;
                                    }
                                    None => {
                                        tx_clone_1
                                            .send(AppEvent::FatalError(anyhow!(
                                                "WebSocket disconnected"
                                            )))
                                            .ok();
                                        break;
                                    }
                                }
                            }
                        });

                        // send ws msg
                        let tx_clone = tx_clone.clone();
                        let download_dir = download_dir.clone();
                        tokio::spawn(async move {
                            while let Some(ui_event) = from_ui.recv().await {
                                match ui_event {
                                    UIEvent::PrepareFile { recipient, files } => {
                                        let files = files
                                            .into_iter()
                                            .map(|f| f.path().to_owned())
                                            .collect::<Vec<_>>();

                                        tx_clone.send(AppEvent::ImportStart).ok();
                                        let tt = try_or_continue!(
                                            iroh_node.import(files, tx_clone.clone()).await,
                                            tx_clone,
                                            "Failed to import file(s)"
                                        );
                                        tx_clone.send(AppEvent::ImportDone).ok();
                                        let ticket = BlobTicket::new(
                                            iroh_node.endpoint.addr(),
                                            tt.hash(),
                                            BlobFormat::HashSeq,
                                        )
                                        .to_string();

                                        let json = WebSocketMessage::SendFile { recipient, ticket }
                                            .to_json();

                                        if let Err(e) = sender
                                            .send(Message::Text(json.into()))
                                            .await
                                            .context("Websocket send failed")
                                        {
                                            tx_clone.send(AppEvent::FatalError(e)).ok();
                                        }
                                    }
                                    UIEvent::DownloadFile(ticket) => {
                                        let ticket = match BlobTicket::from_str(&ticket) {
                                            Ok(ticket) => ticket,
                                            Err(e) => {
                                                tx_clone
                                                    .send(AppEvent::FatalError(
                                                        anyhow!(e).context(
                                                            "Failed parsing to blob ticket",
                                                        ),
                                                    ))
                                                    .ok();
                                                continue;
                                            }
                                        };
                                        let mut c = iroh_node.store.tags().list().await.unwrap();
                                        while let Some(d) = c.next().await {
                                            match d {
                                                Ok(t) => {
                                                    println!("got tag {} {}", t.name, t.hash);
                                                }
                                                Err(e) => {
                                                    println!("tag error {e:?}");
                                                }
                                            }
                                        }

                                        // The ticket carries the sender's full address (relay URL etc.);
                                        // register it so we don't depend on a DNS lookup to find the sender.
                                        iroh_node
                                            .address_book
                                            .add_endpoint_info(ticket.addr().clone());

                                        let downloader =
                                            iroh_node.store.downloader(&iroh_node.endpoint);
                                        match downloader
                                            .download(ticket.hash(), Some(ticket.addr().id))
                                            .await
                                        {
                                            Ok(_) => {
                                                let download_dir = download_dir.clone();
                                                let local_info = try_or_continue!(
                                                    iroh_node
                                                        .store
                                                        .remote()
                                                        .local(ticket.hash_and_format())
                                                        .await,
                                                    tx_clone,
                                                    "Failed to get local info"
                                                );

                                                if !local_info.is_complete() {
                                                    let connection = try_or_continue!(
                                                        iroh_node
                                                            .endpoint
                                                            .connect(
                                                                ticket.addr().clone(),
                                                                iroh_blobs::ALPN
                                                            )
                                                            .await,
                                                        tx_clone,
                                                        "Failed to connect to sender"
                                                    );
                                                    let (_, size) = try_or_continue!(
                                                        get_hash_seq_and_sizes(
                                                            &connection,
                                                            &ticket.hash(),
                                                            1024 * 1024 * 1024 * 5, // 5gb
                                                            None
                                                        )
                                                        .await,
                                                        tx_clone,
                                                        "Failed to get file(s) size"
                                                    );

                                                    // skip the 1st index, bcs its the collection blob and obv we don't need it
                                                    let actual_size =
                                                        size.iter().skip(1).sum::<u64>();
                                                    let get = iroh_node.store.remote().execute_get(
                                                        connection,
                                                        local_info.missing(),
                                                    );
                                                    let mut stream = get.stream();
                                                    tx_clone.send(AppEvent::DownloadStart).ok();
                                                    while let Some(item) = stream.next().await {
                                                        match item {
                                                            GetProgressItem::Progress(b) => {
                                                                let value =
                                                                    b as f32 / actual_size as f32;
                                                                tx_clone.send(AppEvent::UpdateProgressValue(value)).ok();
                                                            }
                                                            GetProgressItem::Done(_) => {
                                                                tx_clone
                                                                    .send(AppEvent::DownloadDone)
                                                                    .ok();
                                                                break;
                                                            }
                                                            GetProgressItem::Error(e) => {
                                                                tx_clone.send(AppEvent::FatalError(anyhow!(e).context("Error downloading one of the files"))).ok();
                                                            }
                                                        }
                                                    }
                                                }

                                                match Collection::load(
                                                    ticket.hash(),
                                                    iroh_node.store.as_ref(),
                                                )
                                                .await
                                                {
                                                    Ok(c) => {
                                                        for (f, h) in c.into_iter() {
                                                            let p = download_dir.join(f);

                                                            if let Err(e) = iroh_node
                                                                .store
                                                                .blobs()
                                                                .export(h, p)
                                                                .await
                                                            {
                                                                tx_clone.send(AppEvent::FatalError(anyhow!(e).context("Error downloading file {p}: {e:?}")))
                                                                    .ok();
                                                            }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        tx_clone
                                                            .send(AppEvent::FatalError(anyhow!(e).context(
                                                                "Error loading collection",
                                                            )))
                                                            .ok();
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                tx_clone
                                                    .send(AppEvent::FatalError(
                                                        anyhow!(e).context("Download failed"),
                                                    ))
                                                    .ok();
                                            }
                                        }

                                        let s = iroh_node.store.tags().delete_all().await.unwrap();
                                        println!("{} was deleted", s);
                                    }
                                    _ => {
                                        let websocket_msg =
                                            ui_event.to_ws().expect("shouldn't happen");
                                        let json = websocket_msg.to_json();
                                        if let Err(e) = sender
                                            .send(Message::Text(json.into()))
                                            .await
                                            .context("Websocket send failed")
                                        {
                                            tx_clone.send(AppEvent::FatalError(e)).ok();
                                        }
                                    }
                                }
                            }
                        });
                    }
                    Err(e) => {
                        let context = format!("Join handle error {:?}", e);
                        tx_clone.send(AppEvent::FatalError(e.context(context))).ok();
                    }
                }

                tx_clone_1.send(AppEvent::ReadyToPublishUser).ok();
            });
        });

        Self { tx, rx, to_ws }
    }
}

impl Network for NativeNetwork {
    fn send(&self, event: AppEvent) {
        self.tx.send(event).ok();
    }

    fn send_ws(&self, ws_msg: UIEvent) -> Result<()> {
        self.to_ws.send(ws_msg).context("ws receiver is closed")
    }

    fn try_recv(&mut self) -> Option<AppEvent> {
        self.rx.try_recv().ok()
    }

    fn open_file_dialog(&mut self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let files = AsyncFileDialog::new().pick_files().await;
            if let Some(file_handles) = files {
                tx.send(AppEvent::ReceivedFile(file_handles)).ok();
            };
        });
    }
}

#[tokio::main]
async fn main() -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_resizable(true)
            .with_active(true)
            .with_inner_size([400.0, 500.0]),
        ..Default::default()
    };

    let mut generator = Generator::with_naming(Name::Numbered);
    let nickname = generator.next().unwrap_or("Guest".into());
    let download_dir = dirs::download_dir().unwrap_or_else(|| PathBuf::from("."));

    let native_network = NativeNetwork::new(nickname.clone(), download_dir.clone());

    eframe::run_native(
        "Fling",
        native_options,
        Box::new(|cc| {
            Ok(Box::new(UI::new(
                cc,
                nickname,
                download_dir,
                native_network,
            )))
        }),
    )
}

async fn process_message(msg: Message, tx: mpsc::UnboundedSender<AppEvent>) {
    if let Message::Text(bytes) = msg {
        match serde_json::from_str::<WebSocketMessage>(bytes.as_str()) {
            Ok(websocket_msg) => match websocket_msg {
                WebSocketMessage::RegisterSuccess(current_users) => {
                    tx.send(AppEvent::RegisterSuccess(current_users)).ok();
                }
                WebSocketMessage::UserJoined(nickname) => {
                    tx.send(AppEvent::AddNewUser(nickname)).ok();
                }
                WebSocketMessage::UserLeft(nickname) => {
                    tx.send(AppEvent::RemoveUser(nickname)).ok();
                }
                WebSocketMessage::ReceiveFile(ticket) => {
                    tx.send(AppEvent::DownloadFile(ticket)).ok();
                }
                WebSocketMessage::ErrorDeserializingJson(e) => {
                    tx.send(AppEvent::FatalError(
                        anyhow!(e).context("Server JSON error"),
                    ))
                    .ok();
                }
                _ => {}
            },
            Err(e) => {
                tx.send(AppEvent::FatalError(
                    anyhow!(e).context("Message parse failed"),
                ))
                .ok();
            }
        }
    }
}
