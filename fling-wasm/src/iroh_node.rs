use anyhow::{anyhow, Result};
use bytes::Bytes;
use eframe::wasm_bindgen::JsCast;
use futures::{channel::mpsc::UnboundedSender, SinkExt, StreamExt};
use iroh::{protocol::Router, Endpoint};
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
    pub store: MemStore,
    _router: Router,
}

impl IrohNode {
    pub async fn new() -> Result<Self> {
        let endpoint = Endpoint::bind().await?;

        let store = MemStore::default();
        let blobs_protocol = BlobsProtocol::new(&store, None);
        let router = Router::builder(endpoint.clone())
            .accept(iroh_blobs::ALPN, blobs_protocol.clone())
            .spawn();

        Ok(Self {
            endpoint,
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
