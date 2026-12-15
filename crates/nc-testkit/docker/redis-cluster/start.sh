#!/bin/sh
# TEST-ONLY: starts three cluster-enabled Redis nodes on ports 7000-7002,
# joins them into one cluster (no replicas) and prints
# "nc-redis-cluster ready" once CLUSTER INFO reports cluster_state:ok.
# Nodes announce the container IP, so clients outside the container must be
# able to route to it (a Linux Docker host).
set -eu

ip="$(hostname -i | awk '{print $1}')"
ports="7000 7001 7002"

for port in $ports; do
  mkdir -p "/data/$port"
  redis-server \
    --port "$port" \
    --bind 0.0.0.0 \
    --protected-mode no \
    --cluster-enabled yes \
    --cluster-config-file "/data/$port/nodes.conf" \
    --cluster-node-timeout 5000 \
    --cluster-announce-ip "$ip" \
    --save '' \
    --appendonly no \
    --dir "/data/$port" \
    --logfile "/data/$port/redis.log" \
    --daemonize yes
done

for port in $ports; do
  until redis-cli -p "$port" ping >/dev/null 2>&1; do sleep 0.1; done
done

redis-cli --cluster create "$ip:7000" "$ip:7001" "$ip:7002" \
  --cluster-replicas 0 --cluster-yes

until redis-cli -p 7000 cluster info | grep -q '^cluster_state:ok'; do
  sleep 0.2
done
echo "nc-redis-cluster ready"

# Stay in the foreground; exit promptly on docker stop.
trap 'exit 0' TERM INT
while :; do sleep 1; done
