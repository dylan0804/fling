use anyhow::{anyhow, Result};
use bytes::Bytes;
use eframe::wasm_bindgen::JsCast;
use futures::{channel::mpsc::UnboundedSender, SinkExt, StreamExt};
use iroh::{
    address_lookup::MemoryLookup, defaults::prod, endpoint::presets, protocol::Router, Endpoint,
    EndpointAddr, RelayMap, RelayMode, RelayUrl, TransportAddr,
};
use iroh_blobs::{
    api::{blobs::AddProgressItem, TempTag},
    format::collection::Collection,
    store::{
        mem::{MemStore, Options},
        GcConfig,
    },
    BlobsProtocol,
};
use shared::app_events::AppEvent;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    console,
    js_sys::{Reflect, Uint8Array},
    Blob, ReadableStreamDefaultReader,
};

pub struct IrohNode {
    pub endpoint: Endpoint,
    /// Peer addresses we learned out-of-band (from blob tickets).
    pub address_book: MemoryLookup,
    pub store: MemStore,
    _router: Router,
}

impl IrohNode {
    pub async fn new() -> Result<Self> {
        let endpoint = Endpoint::builder(presets::N0)
            .relay_mode(RelayMode::Custom(dotless_default_relays()))
            .bind()
            .await?;
        let address_book = MemoryLookup::new();
        endpoint
            .address_lookup()
            .map_err(|e| anyhow!(e))?
            .add(address_book.clone());

        let store = MemStore::default();
        let blobs_protocol = BlobsProtocol::new(&store, None);
        let router = Router::builder(endpoint.clone())
            .accept(iroh_blobs::ALPN, blobs_protocol.clone())
            .spawn();

        Ok(Self {
            endpoint,
            address_book,
            store,
            _router: router,
        })
    }

    pub async fn import(
        &self,
        blobs: Vec<(Blob, String)>,
        tx: UnboundedSender<AppEvent>,
    ) -> Result<TempTag> {
        let infos = futures::stream::iter(blobs)
            .map(|(blob, name)| {
                let store = self.store.clone();
                let tx_clone = tx.clone();
                let (chunk_tx, chunk_rx) =
                    futures::channel::mpsc::unbounded::<Result<Bytes, std::io::Error>>();

                async move {
                    chunk_blob(blob, chunk_tx).await;
                    let progress = store.add_stream(chunk_rx).await;
                    let mut stream = progress.stream().await;
                    let mut temp_tag = None;
                    while let Some(item) = stream.next().await {
                        match item {
                            AddProgressItem::Done(tt) => {
                                temp_tag = Some(tt);
                            }
                            AddProgressItem::Error(e) => {
                                let context = format!("Error importing {}", name);
                                tx_clone
                                    .unbounded_send(AppEvent::FatalError(
                                        anyhow!(e).context(context),
                                    ))
                                    .ok();
                            }
                            _ => {}
                        }
                    }
                    (name, temp_tag)
                }
            })
            .buffer_unordered(num_cpus::get())
            .filter_map(|(name, tag)| async move { tag.map(|t| (name, t)) })
            .collect::<Vec<_>>()
            .await;

        let (collection, tags) = infos
            .into_iter()
            .map(|(name, tag)| ((name, tag.hash()), tag))
            .unzip::<_, _, Collection, Vec<_>>();

        let tt = collection.clone().store(&self.store).await?;
        drop(tags);

        Ok(tt)
    }
}

async fn chunk_blob(blob: Blob, mut tx: UnboundedSender<Result<Bytes, std::io::Error>>) {
    let stream = blob.stream();
    let reader = stream
        .get_reader()
        .dyn_into::<ReadableStreamDefaultReader>()
        .unwrap();

    loop {
        let promise = reader.read();
        match JsFuture::from(promise).await {
            Ok(result) => {
                let done = Reflect::get(&result, &"done".into())
                    .unwrap()
                    .as_bool()
                    .unwrap_or(true);
                if done {
                    break;
                }

                let value = Reflect::get(&result, &"value".into()).unwrap();
                let vec = Uint8Array::from(value).to_vec();
                let bytes = Bytes::from(vec);
                if let Err(_) = tx.send(Ok(bytes)).await {
                    break;
                }
            }
            Err(e) => {
                let _ = tx
                    .send(Err(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("{:?}", e),
                    )))
                    .await;
                break;
            }
        }
    }
}

/// Removes a trailing root dot from the host of a relay URL
/// ("https://euc1-1.relay.n0.iroh.link./" -> "https://euc1-1.relay.n0.iroh.link/").
///
/// WebKit (Safari, and every browser on iOS) fails the TLS handshake to
/// hosts written with a trailing dot, which iroh's default relay URLs use.
/// See https://github.com/n0-computer/iroh/issues/4550
fn strip_host_dot(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let host_start = scheme_end + 3;
    let host_end = url[host_start..]
        .find(|c| c == '/' || c == ':')
        .map(|i| host_start + i)
        .unwrap_or(url.len());
    if host_end > host_start && url[..host_end].ends_with('.') {
        format!("{}{}", &url[..host_end - 1], &url[host_end..])
    } else {
        url.to_string()
    }
}

/// iroh's default (n0) relays, without the trailing dot.
fn dotless_default_relays() -> RelayMap {
    [
        prod::NA_EAST_RELAY_HOSTNAME,
        prod::NA_WEST_RELAY_HOSTNAME,
        prod::EU_RELAY_HOSTNAME,
        prod::AP_RELAY_HOSTNAME,
    ]
    .into_iter()
    .map(|host| {
        format!("https://{}/", host.trim_end_matches('.'))
            .parse::<RelayUrl>()
            .expect("valid relay url")
    })
    .collect()
}

/// Same address, with trailing dots removed from relay URLs, so a ticket made
/// by an older build (or the native app) can still be dialed from WebKit.
pub fn without_relay_dots(addr: &EndpointAddr) -> EndpointAddr {
    let addrs = addr
        .addrs
        .iter()
        .map(|a| match a {
            TransportAddr::Relay(url) => strip_host_dot(url.as_str())
                .parse::<RelayUrl>()
                .map(TransportAddr::Relay)
                .unwrap_or_else(|_| a.clone()),
            other => other.clone(),
        })
        .collect();
    EndpointAddr { id: addr.id, addrs }
}
