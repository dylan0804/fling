# fling

A peer-to-peer file transfer app written in Rust. The signaling server runs as three replicas behind a load balancer and stays usable when a replica dies.

Some stuffs were added for the Modern Distributed Systems PVL.

Demo: https://it-compiles.dev/fling

## What fling does

Two people open fling and see each other in a list. One picks a file and clicks **Send**. The file travels directly between the two clients over [iroh](https://github.com/n0-computer/iroh), which handles NAT traversal and hole punching.

The clients first have to find each other. That is the job of the signaling server, an [Axum](https://github.com/tokio-rs/axum) WebSocket server. It keeps the list of online users and forwards one small message per transfer, the iroh "ticket" that tells the receiver where to fetch the file. File data never passes through the server.

```
Sender                  Signaling server               Receiver
  |-------- register ------->|                             |
  |                          |<-------- register ----------|
  |<------- user list -------|-------- user list --------->|
  |-------- ticket --------->|-------- ticket ------------>|
  |<============ direct P2P connection (iroh) ============>|
  |=================== file transfer =====================>|
```

## The distributed problem

The original server kept its users in a map in memory. That design breaks as soon as there are two replicas:

- Users on different replicas do not see each other, because each replica knows only its own connections.
- A ticket for a user on another replica is dropped, because the sending replica cannot find the recipient.
- When a replica dies, nobody tells the others that its users are gone.

## Architecture

```mermaid
flowchart LR
    B1[Browser tab 1] -->|HTTP and WebSocket| T
    B2[Browser tab 2] -->|HTTP and WebSocket| T
    T["Traefik :8000"] -->|"/"| W["web: nginx with the wasm client"]
    T -->|"/ws, round robin"| S1[fling-server 1]
    T -->|"/ws, round robin"| S2[fling-server 2]
    T -->|"/ws, round robin"| S3[fling-server 3]
    S1 <--> N[(NATS)]
    S2 <--> N
    S3 <--> N
    B1 <-.->|file data, peer to peer over iroh| B2
```

| Service               | Image                                                       | Role                                                                                                                                       |
| --------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `traefik`             | `traefik:v3.7.9`                                            | Entry point on port 8000. Finds the server replicas through the Docker socket and removes a replica from the pool when its container dies. |
| `nats`                | `nats:2.12.5`                                               | Message bus between the replicas. Stores nothing.                                                                                          |
| `server` (3 replicas) | `dylan0804/fling-server:0.1.0`, from `Dockerfile`                                     | Signaling server. Each replica holds the WebSocket connections of its own clients.                                                         |
| `web`                 | `dylan0804/fling-web:0.1.0`, from `fling-wasm/Dockerfile` on `nginx:1.30.4-alpine` | Serves the browser client.                                                                                                                 |

| Package        | Description                                                                                                           |
| -------------- | --------------------------------------------------------------------------------------------------------------------- |
| `fling-server` | Signaling server. `presence.rs` is the user directory, `backplane.rs` is the NATS code, `main.rs` handles WebSockets. |
| `fling-wasm`   | Browser client, compiled to WebAssembly with [Trunk](https://trunkrs.dev/).                                           |
| `fling-native` | Desktop client.                                                                                                       |
| `ui`           | The egui interface that both clients share.                                                                           |
| `shared`       | Message types that the server and the clients share.                                                                  |

### How the replicas share the user list

Every replica publishes a **snapshot** on the NATS subject `fling.presence`. A snapshot is the full list of users connected to that replica:

```json
{ "replica": "3f2a9c1d0b7e", "users": ["happy-cat-12", "calm-fox-7"] }
```

A replica publishes its snapshot whenever a user connects or disconnects, and also once per second as a heartbeat. Every replica keeps the latest snapshot of every other replica. A user is online if any replica lists them. When that combined list changes, the replica tells its own clients with `user_joined` or `user_left`.

The replicas send full lists and not single join and leave events for three reasons:

- **Lost messages repair themselves.** Core NATS delivers a message at most once. If a join event were lost, the user would stay invisible. A lost snapshot is replaced by the next one a second later.
- **Applying a snapshot twice changes nothing.** The receiver replaces what it knew about the sender. No sequence numbers or deduplication are needed.
- **The heartbeat doubles as a failure detector.** A replica that sent no snapshot for 3 seconds is treated as dead, and its users are removed.

### How a ticket crosses replicas

If the recipient is connected to the replica that received the ticket, that replica delivers it directly. Otherwise the replica publishes the ticket on `fling.tickets`. Every replica receives it, and the one that holds the recipient's connection delivers it. The sender does not need to know where the recipient is, so a recipient who moved to another replica a moment ago still gets the ticket.

### What happens when a replica dies

1. The WebSocket connections of its clients break. The browser client shows "Connecting..." and opens a new connection after 1 second.
2. Traefik has removed the dead container from the pool, so the new connection lands on a surviving replica. The client registers again under the same nickname.
3. The surviving replica includes the user in its next snapshot. The other replicas now have two sources for this user, the dead replica's last snapshot and the new one. The user stays online for everybody the whole time, with no leave and rejoin.
4. Between 2 and 4 seconds after the kill, the surviving replicas notice the missing heartbeats and drop the dead replica's snapshot. Users that reconnected are still listed by their new replica. Users that did not come back disappear from every list.

A client reconnects under the nickname it already had. Registering twice has the same result as registering once.

## Why NATS

The replicas need to tell each other two things, "here are my users" and "deliver this ticket". Both are short-lived broadcasts, and old messages have no value. Core NATS pub/sub matches that need and nothing more.

| Option                                                  | Why not                                                                                                                                                                                                                                                        |
| ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Sticky sessions or a single replica                     | Does not solve the problem. Two users on different replicas still cannot see each other.                                                                                                                                                                       |
| Shared database (Postgres, Redis keys) as the user list | A replica that crashes cannot delete its rows, so the store needs TTLs and refresh writes. Clients also need to be told about changes, so pub/sub is needed on top anyway.                                                                                     |
| Redis Pub/Sub                                           | Would work the same way. NATS was chosen because pub/sub is its whole purpose, the server is one small binary without configuration, the Rust client reconnects and re-subscribes by itself, and NATS can be clustered later without changing the application. |
| Kafka, RabbitMQ, NATS JetStream                         | They persist and replay messages. Replaying an old user list is wrong, and the heartbeat already repairs lost messages.                                                                                                                                        |
| Replicas talk to each other directly (gossip)           | Each replica would need to discover the others. With NATS a replica needs one address.                                                                                                                                                                         |

## Guarantees and limits

- **Eventually consistent.** Two replicas can disagree about the user list for up to one heartbeat (1 second), and about a dead replica's users for up to 4 seconds. The system prefers answering with a slightly old list over not answering.
- **A wrong suspicion repairs itself.** If a live replica is declared dead because its heartbeats were delayed, its next snapshot brings its users back.
- **Tickets are sent once.** If a ticket is published while the recipient's replica is cut off from NATS, the ticket is lost and the sender has to click **Send** again.
- **NATS is a single point of failure in this setup.** While NATS is down, each replica keeps serving its own clients and shows only its own users. When NATS is back, the lists merge again. A production setup would run a NATS cluster of three nodes.
- **Nicknames are not checked for uniqueness.** Two clients with the same nickname appear as one user.
- **Traefik is also a single instance.**

## Run it

You need Docker with Compose. The two fling images are on Docker Hub, built for amd64 and arm64.

```bash
docker compose up
```

Then open http://localhost:8000 in two browser tabs.

| URL                          | What it shows                                                       |
| ---------------------------- | ------------------------------------------------------------------- |
| http://localhost:8000        | fling                                                               |
| http://localhost:8000/status | One replica's view of the system. Reload to reach the next replica. |
| http://localhost:8001        | Traefik dashboard. The `signaling` service lists the live replicas. |
| http://localhost:8222/connz  | NATS monitoring. Lists one connection per replica.                  |

Without `NATS_URL` the server runs as a single replica, as it did before. `cd fling-server && cargo run` and the Fly.io deployment use that mode.

### Build the images yourself

You need Rust and [Trunk](https://trunkrs.dev/) with the `wasm32-unknown-unknown` target.

1. Build the browser client. `FLING_WS_URL` is compiled into the client and points it at Traefik.

   ```bash
   cd fling-wasm
   FLING_WS_URL=ws://localhost:8000/ws trunk build --release
   cd ..
   ```

2. Build both images from this checkout and start the stack.

   ```bash
   docker compose -f docker-compose.yml -f docker-compose.build.yml up --build
   ```

## Test it

The unit tests and the demo script need Rust.

Unit tests for the user directory, including the failure cases (a replica dies, a user reconnects elsewhere, a stale connection closes late):

```bash
cargo test -p fling-server
```

Two tabs on different replicas:

1. Open http://localhost:8000 in two tabs. The header of each tab shows `via server <id>`. The id is the container id of the replica. Traefik alternates between replicas, so the two ids differ.
2. Each tab lists the other tab's nickname under **Online**.
3. Select a file in one tab and click **Send** next to the other nickname. The other tab downloads the file.
4. `docker compose logs server | grep ticket` shows that one replica published the ticket to NATS and another delivered it.

## Demo: kill a replica

In the browser:

1. Read the server id in the header of one tab, for example `3f2a9c1d0b7e`.
2. Kill that replica.

   ```bash
   docker kill 3f2a9c1d0b7e
   ```

3. The tab shows "Connecting..." for about a second and then comes back with a different server id. The other tab keeps showing the user the whole time.
4. `docker compose logs server | grep heartbeat` shows the two surviving replicas dropping the dead one.
5. `docker compose up -d` starts a third replica again.

### Screenshots

Two browser tabs connected to different replicas. Each header shows the id of its replica, and each tab lists the other under **Online**.

![Two tabs on different replicas](docs/two-tabs.png)

The Traefik dashboard lists three live servers for the `signaling` service.

![Traefik with three replicas](docs/traefik-3-replicas.png)

After `docker kill 94e055c597be`, the replica of the right tab, Traefik has removed the dead server and routes to the remaining two.

![Traefik after the kill](docs/traefik-after-kill.png)

`docker compose up -d` starts only the killed replica again. The other containers keep running.

![docker kill and docker compose up](docs/kill-and-restart.png)

Traefik lists three servers again.

![Traefik with three replicas again](docs/traefik-restored.png)

### From the terminal

`scripts/kill-demo.sh` runs the same experiment with headless clients and prints what each of them receives. The client `ghost` does not reconnect and stands for a client that died together with its replica.

```bash
docker compose up -d
scripts/kill-demo.sh
```

Output of one run against the Docker Compose stack. The replica names are container ids. `brave-cat-253` and `brave-dog-95` are two browser tabs that were open during the run.

```
== 1. Clients connect through the load balancer
alice is on replica deb632965169
bob is on replica 3e0416c96942
carol is on replica a5fc99f0141e
dave is on replica 3e0416c96942
erin is on replica a5fc99f0141e
ghost is on replica deb632965169

== 2. Every replica reports the same users (GET /status)
{"local_users":["alice","brave-cat-253","brave-dog-95","ghost"],"peer_users":{"3e0416c96942":["bob","dave"],"a5fc99f0141e":["carol","erin"]},"replica":"deb632965169"}
{"local_users":["bob","dave"],"peer_users":{"a5fc99f0141e":["carol","erin"],"deb632965169":["alice","brave-cat-253","brave-dog-95","ghost"]},"replica":"3e0416c96942"}
{"local_users":["carol","erin"],"peer_users":{"3e0416c96942":["bob","dave"],"deb632965169":["alice","brave-cat-253","brave-dog-95","ghost"]},"replica":"a5fc99f0141e"}

== 3. A ticket from erin (a5fc99f0141e) reaches bob (3e0416c96942)
[  1.6s] bob: ReceiveFile("ticket-from-erin")

== 4. docker kill deb632965169
ghost does not reconnect. It stands for a client that died with its replica.

== 5. What each client received (seconds since the client started)
[  0.0s] alice: Welcome { replica: "deb632965169" }
[  0.0s] alice: RegisterSuccess(["brave-cat-253", "brave-dog-95"])
[  0.1s] alice: UserJoined("alice")
[  0.4s] alice: UserJoined("bob")
[  0.9s] alice: UserJoined("carol")
[  1.4s] alice: UserJoined("dave")
[  2.0s] alice: UserJoined("erin")
[  2.5s] alice: UserJoined("ghost")
[  5.5s] alice: connection lost
[  6.5s] alice: Welcome { replica: "a5fc99f0141e" }
[  6.5s] alice: RegisterSuccess(["bob", "brave-cat-253", "brave-dog-95", "carol", "dave", "erin", "ghost"])
[  7.8s] alice: UserLeft("ghost")
[  0.0s] bob: Welcome { replica: "3e0416c96942" }
[  0.0s] bob: RegisterSuccess(["alice", "brave-cat-253", "brave-dog-95"])
[  0.1s] bob: UserJoined("bob")
[  0.5s] bob: UserJoined("carol")
[  1.1s] bob: UserJoined("dave")
[  1.1s] bob: ReceiveFile("ticket-from-dave")
[  1.6s] bob: UserJoined("erin")
[  1.6s] bob: ReceiveFile("ticket-from-erin")
[  2.1s] bob: UserJoined("ghost")
[  7.5s] bob: UserLeft("ghost")
[  0.0s] carol: Welcome { replica: "a5fc99f0141e" }
[  0.0s] carol: RegisterSuccess(["alice", "bob", "brave-cat-253", "brave-dog-95"])
[  0.1s] carol: UserJoined("carol")
[  0.5s] carol: UserJoined("dave")
[  1.1s] carol: UserJoined("erin")
[  1.6s] carol: UserJoined("ghost")
[  6.9s] carol: UserLeft("ghost")
[  0.0s] dave: Welcome { replica: "3e0416c96942" }
[  0.0s] dave: RegisterSuccess(["alice", "bob", "brave-cat-253", "brave-dog-95", "carol"])
[  0.0s] dave: sending ticket "ticket-from-dave" to bob
[  0.0s] dave: UserJoined("dave")
[  0.6s] dave: UserJoined("erin")
[  1.1s] dave: UserJoined("ghost")
[  6.5s] dave: UserLeft("ghost")
[  0.0s] erin: Welcome { replica: "a5fc99f0141e" }
[  0.0s] erin: RegisterSuccess(["alice", "bob", "brave-cat-253", "brave-dog-95", "carol", "dave"])
[  0.0s] erin: sending ticket "ticket-from-erin" to bob
[  0.0s] erin: UserJoined("erin")
[  0.6s] erin: UserJoined("ghost")
[  5.8s] erin: UserLeft("ghost")
[  0.0s] ghost: Welcome { replica: "deb632965169" }
[  0.0s] ghost: RegisterSuccess(["alice", "bob", "brave-cat-253", "brave-dog-95", "carol", "dave", "erin"])
[  0.1s] ghost: UserJoined("ghost")
[  3.0s] ghost: connection lost

== 6. The surviving replicas agree, and ghost is gone
{"local_users":["alice","brave-dog-95","carol","erin"],"peer_users":{"3e0416c96942":["bob","brave-cat-253","dave"]},"replica":"a5fc99f0141e"}
{"local_users":["bob","brave-cat-253","dave"],"peer_users":{"a5fc99f0141e":["alice","brave-dog-95","carol","erin"]},"replica":"3e0416c96942"}
```

What the output shows:

- Section 1. The load balancer put dave on the same replica as bob, so the script started erin, who landed on a different one.
- Section 3. erin and bob are on different replicas, and bob still receives erin's ticket.
- Section 5. alice was on the killed replica. She loses the connection at 5.5 s, reconnects to `a5fc99f0141e` one second later, and gets the full user list. No other client receives `UserLeft("alice")`.
- Section 5. alice receives `UserLeft("ghost")` at 7.8 s, which is 2.3 seconds after the kill.
- Section 6. Both browser tabs were also on the killed replica. Each reconnected to a surviving replica, and no client received a `UserLeft` for them.
- Section 6. Both surviving replicas list the same eight users.
