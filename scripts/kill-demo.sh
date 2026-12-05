#!/usr/bin/env bash
# Kills the server replica that one client is connected to and prints what
# every client and every surviving replica sees.
#
# Start the stack first:  docker compose up -d --build
# Then run:               scripts/kill-demo.sh
# Bring the replica back: docker compose up -d
set -euo pipefail
cd "$(dirname "$0")/.."

ws_url=${FLING_WS_URL:-ws://localhost:8000/ws}
status_url=${ws_url/#ws/http}
status_url=${status_url%/ws}/status
kill_replica=${KILL_CMD:-docker kill}

cargo build --quiet -p fling-server --example probe
probe=target/debug/examples/probe
logs=$(mktemp -d)
clients=(alice bob carol)
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT

start_probe() {
	local name=$1
	shift
	FLING_WS_URL=$ws_url "$probe" "$name" "$@" >"$logs/$name.log" 2>&1 &
	sleep 0.5
}

replica_of() {
	grep -m1 -o 'Welcome { replica: "[^"]*"' "$logs/$1.log" | cut -d'"' -f2
}

replica_views() {
	for _ in 1 2 3 4 5 6; do
		curl --silent --max-time 2 "$status_url" || true
		echo
	done | sort -u | grep .
}

echo "== 1. Clients connect through the load balancer"
start_probe alice --reconnect
start_probe bob --reconnect
start_probe carol --reconnect

# The load balancer decides where a client lands, so start senders until one
# is on a different replica than bob. Its ticket then has to cross NATS.
sender=
for name in dave erin frank; do
	start_probe "$name" --reconnect --send bob "ticket-from-$name"
	clients+=("$name")
	if [ "$(replica_of "$name")" != "$(replica_of bob)" ]; then
		sender=$name
		break
	fi
done
if [ -z "$sender" ]; then
	echo "No sender landed on a different replica than bob. Are three replicas running?" >&2
	exit 1
fi

start_probe ghost
clients+=(ghost)
sleep 2
for name in "${clients[@]}"; do
	echo "$name is on replica $(replica_of "$name")"
done

echo
echo "== 2. Every replica reports the same users (GET /status)"
replica_views

echo
echo "== 3. A ticket from $sender ($(replica_of "$sender")) reaches bob ($(replica_of bob))"
grep "ticket-from-$sender" "$logs/bob.log"

victim=$(replica_of ghost)
echo
echo "== 4. $kill_replica $victim"
echo "ghost does not reconnect. It stands for a client that died with its replica."
$kill_replica "$victim" >/dev/null
sleep 6

echo
echo "== 5. What each client received (seconds since the client started)"
for name in "${clients[@]}"; do
	cat "$logs/$name.log"
done

echo
echo "== 6. The surviving replicas agree, and ghost is gone"
replica_views
