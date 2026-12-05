use std::str::FromStr;

use anyhow::{anyhow, Context, Result};
use eframe::wasm_bindgen::{self, prelude::wasm_bindgen, JsValue};
use futures::channel::mpsc::{self, UnboundedSender};
use futures_util::{SinkExt, StreamExt};
use gloo_net::websocket::{futures::WebSocket, Message};
use iroh_blobs::{
    api::{
        blobs::BlobStatus, proto::ExportRangesItem, remote::GetProgressItem, tags::DeleteOptions,
    },
    format::collection::Collection,
    get::request::get_hash_seq_and_sizes,
    ticket::BlobTicket,
};
use shared::{
    app_events::AppEvent, network::Network, try_or_continue, ui_events::UIEvent,
    websocket_messages::WebSocketMessage,
};
use ui::UI;
use wasm_bindgen_futures::spawn_local;
use web_sys::{
    console::{self},
    js_sys::{self, Uint8Array},
    window, Blob, HtmlAnchorElement, Window,
};

use crate::iroh_node::IrohNode;

mod iroh_node;

const WS_URL: &str = "wss://fling-server.fly.dev/ws";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = writeChunk)]
    async fn write_chunk_js(name: &str, bytes: &[u8], size: Option<u64>);
}

struct WasmNetwork {
    to_ws: mpsc::UnboundedSender<UIEvent>,
    tx: mpsc::UnboundedSender<AppEvent>,
    rx: mpsc::UnboundedReceiver<AppEvent>,
}

impl WasmNetwork {
    fn new() -> Self {
        let (to_ws, mut from_ui) = mpsc::unbounded::<UIEvent>();
        let (tx, rx) = mpsc::unbounded::<AppEvent>();

        let tx_clone = tx.clone();
        spawn_local(async move {
            let ws_init = async move {
                let ws = WebSocket::open(WS_URL).context("can't connect to ws")?;
                let (write, read) = ws.split();
                Ok::<_, anyhow::Error>((write, read))
            };
            let iroh_init = async move {
                let iroh_node = IrohNode::new().await?;
                Ok(iroh_node)
            };

            let mut tx_clone_1 = tx_clone.clone();
            let result = futures::try_join!(ws_init, iroh_init);
            match result {
                Ok(((mut write, mut read), iroh_node)) => {
                    let tx_clone_2 = tx_clone_1.clone();
                    spawn_local(async move {
                        loop {
                            match read.next().await {
                                Some(Ok(m)) => process_message(m, tx_clone_2.clone()).await,
                                Some(Err(e)) => {
                                    tx_clone_2
                                        .unbounded_send(AppEvent::FatalError(
                                            anyhow!(e).context("WebSocket error"),
                                        ))
                                        .ok();
                                    break;
                                }
                                None => {
                                    tx_clone_2
                                        .unbounded_send(AppEvent::FatalError(anyhow!(
                                            "WebSocket disconnected"
                                        )))
                                        .ok();
                                    break;
                                }
                            }
                        }
                    });

                    let mut tx_clone = tx_clone.clone();
                    let mut tx_clone_3 = tx_clone_1.clone();
                    spawn_local(async move {
                        while let Some(msg) = from_ui.next().await {
                            match msg {
                                UIEvent::PrepareFile { recipient, files } => {
                                    let blobs = files
                                        .into_iter()
                                        .map(|f| {
                                            (Blob::from(f.inner().to_owned()), f.inner().name())
                                        })
                                        .collect::<Vec<_>>();

                                    tx_clone_3.unbounded_send(AppEvent::ImportStart).ok();
                                    let tt = match iroh_node.import(blobs, tx_clone.clone()).await {
                                        Ok(tt) => tt,
                                        Err(e) => {
                                            tx_clone_3
                                                .unbounded_send(AppEvent::FatalError(
                                                    e.context("Failed to import file(s)"),
                                                ))
                                                .ok();
                                            continue;
                                        }
                                    };
                                    tx_clone_3.unbounded_send(AppEvent::ImportDone).ok();

                                    // In iroh 1.x, addr() may not contain a relay URL yet. A ticket without one
                                    // can't be dialed from a browser, so wait until we're connected to a relay.
                                    if n0_future::time::timeout(
                                        std::time::Duration::from_secs(10),
                                        iroh_node.endpoint.online(),
                                    )
                                    .await
                                    .is_err()
                                    {
                                        // Not connected to a relay: show iroh's own view of why.
                                        let statuses = iroh::Watcher::get(&mut iroh_node.endpoint.home_relay_status());
                                        let detail = if statuses.is_empty() {
                                            "no home relay selected yet".to_string()
                                        } else {
                                            statuses
                                                .iter()
                                                .map(|st| {
                                                    format!(
                                                        "{} connected={} incompatible={} error={}",
                                                        st.url(),
                                                        st.is_connected(),
                                                        st.is_protocol_incompatible(),
                                                        st.last_error().map(|e| format!("{e:#}")).unwrap_or_else(|| "none".into())
                                                    )
                                                })
                                                .collect::<Vec<_>>()
                                                .join("; ")
                                        };
                                        console::log_1(&format!("relay status: {detail}").into());
                                        tx_clone_3
                                            .unbounded_send(AppEvent::FatalError(anyhow!(
                                                "Not connected to a relay after 10s: {detail}"
                                            )))
                                            .ok();
                                        continue;
                                    }
                                    let my_addr = iroh_node.endpoint.addr();
                                    console::log_1(&format!("sender addr in ticket: {:?}", my_addr).into());

                                    let ticket = BlobTicket::new(
                                        my_addr,
                                        tt.hash(),
                                        iroh_blobs::BlobFormat::HashSeq,
                                    )
                                    .to_string();

                                    let json =
                                        WebSocketMessage::SendFile { recipient, ticket }.to_json();

                                    if let Err(e) = write.send(Message::Text(json.into())).await {
                                        tx_clone_3
                                            .unbounded_send(AppEvent::FatalError(
                                                anyhow!(e).context("Websocket send failed"),
                                            ))
                                            .ok();
                                    }
                                    console::log_1(&"sent".into());
                                }
                                UIEvent::DownloadFile(ticket) => {
                                    let ticket = match BlobTicket::from_str(&ticket) {
                                        Ok(ticket) => ticket,
                                        Err(e) => {
                                            tx_clone
                                                .send(AppEvent::FatalError(
                                                    anyhow!(e)
                                                        .context("Failed parsing to blob ticket"),
                                                ))
                                                .await
                                                .ok();
                                            continue;
                                        }
                                    };

                                    match iroh_node.store.tags().list().await {
                                        Ok(mut c) => {
                                            while let Some(d) = c.next().await {
                                                match d {
                                                    Ok(t) => {
                                                        console::log_1(
                                                            &format!(
                                                                "TAG IS {} WITH HASH {}",
                                                                t.name, t.hash
                                                            )
                                                            .into(),
                                                        );
                                                    }
                                                    Err(e) => {
                                                        console::log_1(
                                                            &format!("TAG ERROR {:?}", e).into(),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            console::log_1(
                                                &format!("Failed to list tags: {:?}", e).into(),
                                            );
                                        }
                                    }

                                    // The ticket carries the sender's full address (relay URL etc.);
                                    // register it so we don't depend on a DNS lookup to find the sender.
                                    iroh_node
                                        .address_book
                                        .add_endpoint_info(crate::iroh_node::without_relay_dots(ticket.addr()));

                                    console::log_1(&format!("ticket addr: {:?}", ticket.addr()).into());

                                    // Connect ourselves (instead of the Downloader, which swallows the
                                    // real error) so a failure shows *why* it failed.
                                    let connection = match iroh_node
                                        .endpoint
                                        .connect(crate::iroh_node::without_relay_dots(ticket.addr()), iroh_blobs::ALPN)
                                        .await
                                    {
                                        Ok(c) => c,
                                        Err(e) => {
                                            tx_clone
                                                .send(AppEvent::FatalError(
                                                    anyhow!(e).context("Failed to connect to sender"),
                                                ))
                                                .await
                                                .ok();
                                            continue;
                                        }
                                    };

                                    // fetch the collection blob (raw hash) over that connection
                                    match iroh_node
                                        .store
                                        .remote()
                                        .fetch(connection.clone(), ticket.hash())
                                        .await
                                    {
                                        Ok(_) => {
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
                                                let connection = connection.clone();
                                                let (_, size) = try_or_continue!(
                                                    get_hash_seq_and_sizes(
                                                        &connection,
                                                        &ticket.hash(),
                                                        // limiting this to 100 mb since WASM only
                                                        // supports in memory store and GC doesn't
                                                        // seem to be working. fk
                                                        1024 * 1024 * 100,
                                                        None
                                                    )
                                                    .await,
                                                    tx_clone,
                                                    "Failed to get file(s) size"
                                                );

                                                // skip the 1st index, bcs its the collection blob and obv we don't need it
                                                let actual_size = size.iter().skip(1).sum::<u64>();
                                                let get = iroh_node
                                                    .store
                                                    .remote()
                                                    .execute_get(connection, local_info.missing());
                                                let mut stream = get.stream();
                                                tx_clone.send(AppEvent::DownloadStart).await.ok();
                                                while let Some(item) = stream.next().await {
                                                    match item {
                                                        GetProgressItem::Progress(b) => {
                                                            let value =
                                                                b as f32 / actual_size as f32;
                                                            tx_clone
                                                                .send(
                                                                    AppEvent::UpdateProgressValue(
                                                                        value,
                                                                    ),
                                                                )
                                                                .await
                                                                .ok();
                                                        }
                                                        GetProgressItem::Done(_) => {
                                                            tx_clone
                                                                .send(AppEvent::DownloadDone)
                                                                .await
                                                                .ok();
                                                            break;
                                                        }
                                                        GetProgressItem::Error(e) => {
                                                            tx_clone.send(AppEvent::FatalError(anyhow!(e).context("Error downloading one of the files"))).await.ok();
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
                                                        let mut stream = iroh_node
                                                            .store
                                                            .blobs()
                                                            .export_ranges(h, 0..u64::MAX)
                                                            .stream();

                                                        let size = iroh_node
                                                            .store
                                                            .blobs()
                                                            .status(h)
                                                            .await
                                                            .ok()
                                                            .and_then(|b| {
                                                                if let BlobStatus::Complete {
                                                                    size,
                                                                } = b
                                                                {
                                                                    Some(size)
                                                                } else {
                                                                    None
                                                                }
                                                            });

                                                        while let Some(item) = stream.next().await {
                                                            match item {
                                                                ExportRangesItem::Data(leaf) => {
                                                                    write_chunk_js(
                                                                        &f, &leaf.data, size,
                                                                    )
                                                                    .await;
                                                                }
                                                                ExportRangesItem::Error(e) => {
                                                                    tx_clone.send(AppEvent::FatalError(anyhow!(e).context("Error exporting file(s)")))
                                                                        .await
                                                                        .ok();
                                                                }
                                                                _ => {}
                                                            }
                                                        }

                                                        // download done
                                                        write_chunk_js(&f, &[0u8; 0], None).await;
                                                    }
                                                }
                                                Err(e) => {
                                                    tx_clone
                                                        .send(AppEvent::FatalError(
                                                            anyhow!(e).context("Error loading collection"),
                                                        ))
                                                        .await
                                                        .ok();
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            tx_clone
                                                .send(AppEvent::FatalError(
                                                    anyhow!(e).context("Download failed"),
                                                ))
                                                .await
                                                .ok();
                                        }
                                    }
                                    if let Err(e) = iroh_node.store.tags().delete_all().await {
                                        console::log_1(
                                            &format!("Failed to delete tags: {:?}", e).into(),
                                        );
                                    } else {
                                        console::log_1(&"Tags deleted".into());
                                    }
                                }
                                _ => {
                                    let json = msg.to_ws().expect("shouldn't happen");
                                    let json = json.to_json();
                                    if let Err(e) = write.send(Message::Text(json)).await {
                                        tx_clone_3
                                            .unbounded_send(AppEvent::FatalError(
                                                anyhow!(e).context("Websocket send failed"),
                                            ))
                                            .ok();
                                    }
                                }
                            }
                        }
                    });

                    tx_clone_1.send(AppEvent::ReadyToPublishUser).await.ok();
                }
                Err(e) => {
                    tx_clone_1
                        .unbounded_send(AppEvent::FatalError(e.context("Initialization failed")))
                        .ok();
                }
            }
        });

        Self { to_ws, tx, rx }
    }
}

impl Network for WasmNetwork {
    fn send(&self, event: shared::app_events::AppEvent) {
        self.tx.unbounded_send(event).ok();
    }

    fn send_ws(&self, ws_msg: shared::ui_events::UIEvent) -> Result<()> {
        self.to_ws
            .unbounded_send(ws_msg)
            .map_err(|e| anyhow!(e.to_string()).context("websocket send failed"))
    }

    fn try_recv(&mut self) -> Option<shared::app_events::AppEvent> {
        self.rx.try_next().ok().flatten()
    }

    fn open_file_dialog(&mut self) {
        let mut tx = self.tx.clone();
        spawn_local(async move {
            use rfd::AsyncFileDialog;

            let files = AsyncFileDialog::new().pick_files().await;
            if let Some(file_handles) = files {
                tx.send(AppEvent::ReceivedFile(file_handles)).await.ok();
            }
        });
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use eframe::wasm_bindgen::JsCast as _;

    eframe::WebLogger::init(log::LevelFilter::Debug).ok();

    let web_options = eframe::WebOptions::default();

    spawn_local(async {
        let window = web_sys::window().expect("no window");
        let document = window.document().expect("no document");

        let canvas = document
            .get_element_by_id("the_canvas_id")
            .expect("failed to get canvas id")
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .expect("canvas id isn't an HtmlCanvasElement");

        let nickname = get_nickname(&window);
        let wasm_network = WasmNetwork::new();

        let start_result = eframe::WebRunner::new()
            .start(
                canvas,
                web_options,
                Box::new(|cc| Ok(Box::new(UI::new(cc, nickname, wasm_network)))),
            )
            .await;

        if let Some(loading_text) = document.get_element_by_id("loading_text") {
            match start_result {
                Ok(_) => loading_text.remove(),
                Err(e) => {
                    panic!("app crashed {e:?}");
                }
            }
        }
    });
}

fn get_nickname(window: &Window) -> String {
    let mut arr = [0u8; 3];
    let crypto = window.crypto().expect("no crypto");
    crypto.get_random_values_with_u8_array(&mut arr).unwrap();

    let adjectives = ["happy", "lucky", "brave", "calm", "bright"];
    let nouns = ["cat", "dog", "fox", "bear", "wolf"];

    let adj = adjectives[arr[0] as usize % adjectives.len()];
    let noun = nouns[arr[1] as usize % nouns.len()];
    let num = (arr[2] as usize % 1000) as u8;
    let name = format!("{}-{}-{}", adj, noun, num);

    name
}

async fn process_message(message: Message, tx: UnboundedSender<AppEvent>) {
    if let Message::Text(s) = message {
        match serde_json::from_str::<WebSocketMessage>(&s) {
            Ok(msg) => match msg {
                WebSocketMessage::RegisterSuccess(current_users) => {
                    tx.unbounded_send(AppEvent::RegisterSuccess(current_users))
                        .ok();
                }
                WebSocketMessage::UserJoined(nickname) => {
                    tx.unbounded_send(AppEvent::AddNewUser(nickname)).ok();
                }
                WebSocketMessage::UserLeft(nickname) => {
                    tx.unbounded_send(AppEvent::RemoveUser(nickname)).ok();
                }
                WebSocketMessage::ReceiveFile(ticket) => {
                    tx.unbounded_send(AppEvent::DownloadFile(ticket)).ok();
                }
                WebSocketMessage::ErrorDeserializingJson(e) => {
                    tx.unbounded_send(AppEvent::FatalError(
                        anyhow!(e).context("Server JSON error"),
                    ))
                    .ok();
                }
                _ => {}
            },
            Err(e) => {
                tx.unbounded_send(AppEvent::FatalError(
                    anyhow!(e).context("Message parse failed"),
                ))
                .ok();
            }
        }
    }
}
