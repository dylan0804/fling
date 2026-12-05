#[cfg(feature = "client")]
pub mod app_events;
pub mod app_state;
#[cfg(feature = "client")]
pub mod network;
#[cfg(feature = "client")]
pub mod ui_events;
pub mod websocket_messages;

#[macro_export]
macro_rules! try_or_continue {
    ($result:expr, $tx:expr, $msg:expr) => {
        match $result {
            Ok(val) => val,
            Err(e) => {
                #[cfg(target_arch = "wasm32")]
                {
                    $tx.unbounded_send(AppEvent::FatalError(anyhow!(e).context($msg)))
                        .ok();
                }

                #[cfg(not(target_arch = "wasm32"))]
                {
                    $tx.send(AppEvent::FatalError(anyhow!(e).context($msg)))
                        .ok();
                }
                continue;
            }
        }
    };
}
