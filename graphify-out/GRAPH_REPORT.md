# Graph Report - fling  (2026-10-15)

## Corpus Check
- Corpus is ~5,043 words - fits in a single context window. You may not need a graph.

## Summary
- 226 nodes · 372 edges · 11 communities (6 shown, 5 thin omitted)
- Extraction: 99% EXTRACTED · 1% INFERRED · 0% AMBIGUOUS · INFERRED: 4 edges (avg confidence: 0.82)
- Token cost: 42,925 input · 0 output

## Community Hubs (Navigation)
- Network Message Channels
- Signaling Server
- Client Entry Points
- egui UI Widgets
- WASM Iroh Node
- Native Iroh Node
- Web Shell & PWA
- App Update Loop
- Connection State Machine
- Workspace Crates
- Shared Macros

## God Nodes (most connected - your core abstractions)
1. `AppEvent` - 31 edges
2. `WebSocketMessage` - 16 edges
3. `UIEvent` - 14 edges
4. `NativeNetwork` - 11 edges
5. `WasmNetwork` - 11 edges
6. `Network` - 11 edges
7. `ws_handler()` - 10 edges
8. `AppState` - 8 edges
9. `UI` - 8 edges
10. `IrohNode` - 7 edges

## Surprising Connections (you probably didn't know these)
- `process_message()` --references--> `AppEvent`  [EXTRACTED]
  fling-wasm/src/main.rs → shared/src/app_events.rs
- `fling-native` --depends_on--> `shared`  [EXTRACTED]
  fling-native/Cargo.toml → shared/Cargo.toml
- `fling-native` --depends_on--> `ui`  [EXTRACTED]
  fling-native/Cargo.toml → ui/Cargo.toml
- `NativeNetwork` --references--> `AppEvent`  [EXTRACTED]
  fling-native/src/main.rs → shared/src/app_events.rs
- `NativeNetwork` --implements--> `Network`  [EXTRACTED]
  fling-native/src/main.rs → shared/src/network.rs

## Import Cycles
- None detected.

## Hyperedges (group relationships)
- **WASM App Bootstrap (Trunk binary, canvas, loading spinner)** — fling_wasm_index_trunk_rust_link, fling_wasm_index_the_canvas_id, fling_wasm_index_loading_text [INFERRED 0.85]
- **PWA Offline Support** — fling_wasm_index_service_worker_registration, fling_wasm_index_pwa_manifest, fling_wasm_index_dev_cache_bypass [INFERRED 0.75]

## Communities (11 total, 5 thin omitted)

### Community 0 - "Network Message Channels"
Cohesion: 0.06
Nodes (22): main(), NativeNetwork, process_message(), WasmNetwork, AppEvent, AddNewUser, DownloadDone, DownloadFile (+14 more)

### Community 1 - "Signaling Server"
Cohesion: 0.09
Nodes (15): AppState, broadcast_read(), handle_socket(), main(), read(), write(), ws_handler(), WebSocketMessage (+7 more)

### Community 2 - "Client Entry Points"
Cohesion: 0.07
Nodes (6): WS_URL, get_nickname(), main(), process_message(), write_chunk_js(), WS_URL

### Community 6 - "Web Shell & PWA"
Cohesion: 0.25
Nodes (9): Fling Web Entry (index.html), egui, loading_text Spinner, PWA manifest.json, Service Worker Registration (sw.js, PWA), the_canvas_id (egui canvas), Trunk Public URL Base, Trunk Rust WASM Link (wasm-opt z) (+1 more)

### Community 8 - "Connection State Machine"
Cohesion: 0.33
Nodes (5): AppState, Connecting, PublishUser, Ready, WaitForRegisterConfirmation

### Community 9 - "Workspace Crates"
Cohesion: 0.60
Nodes (5): fling-native, fling-server, fling-wasm, shared, ui

## Knowledge Gaps
- **28 isolated node(s):** `fling-server`, `ReadyToPublishUser`, `RegisterSuccess`, `AddNewUser`, `RemoveUser` (+23 more)
  These have ≤1 connection - possible missing edges. (Counts symbols only; 96 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **5 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `AppEvent` connect `Network Message Channels` to `Client Entry Points`, `WASM Iroh Node`, `Native Iroh Node`?**
  _High betweenness centrality (0.184) - this node is a cross-community bridge._
- **What connects `fling-server`, `ReadyToPublishUser`, `RegisterSuccess` to the rest of the system?**
  _28 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `Network Message Channels` be split into smaller, more focused modules?**
  _Cohesion score 0.06376811594202898 - nodes in this community are weakly interconnected._
- **Why does `WebSocketMessage` connect `Signaling Server` to `Network Message Channels`?**
  _High betweenness centrality (0.091) - this node is a cross-community bridge._
- **Should `Signaling Server` be split into smaller, more focused modules?**
  _Cohesion score 0.08974358974358974 - nodes in this community are weakly interconnected._
- **Why does `Network` connect `Network Message Channels` to `Client Entry Points`, `egui UI Widgets`?**
  _High betweenness centrality (0.080) - this node is a cross-community bridge._
- **Should `Client Entry Points` be split into smaller, more focused modules?**
  _Cohesion score 0.0746031746031746 - nodes in this community are weakly interconnected._