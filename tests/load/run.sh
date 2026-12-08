#!/usr/bin/env bash
# Runs one load scenario against a server limited to 1 CPU and 512 MB.
# Usage: tests/load/run.sh <scenario> <connections> [seconds]
set -euo pipefail

scenario=${1:?scenario}
connections=${2:?connections}
seconds=${3:-60}
cpus=${CPUS:-1}
memory=${MEMORY:-512m}
server=dots-load-server

cd "$(dirname "$0")/../.."
docker build --quiet --tag dots-load --file tests/load/Dockerfile . >/dev/null
docker network inspect dots-load >/dev/null 2>&1 || docker network create dots-load >/dev/null
docker rm --force "$server" >/dev/null 2>&1 || true
trap 'docker rm --force "$server" >/dev/null 2>&1 || true' EXIT

docker run --detach --name "$server" --network dots-load \
    --cpus "$cpus" --memory "$memory" --memory-swap "$memory" --ulimit nofile=65536:65536 \
    --env APP_KEY="base64:$(openssl rand -base64 32)" --env APP_URL="http://$server:8000" --env LOG_LEVEL=warn --env SERVER_MAX_CONNECTIONS=12000 \
    dots-load dots serve --host 0.0.0.0 --port 8000 >/dev/null

# The load tool shares the server's process list, so it can read the server's CPU time and memory as process 1.
docker run --rm --network dots-load --pid "container:$server" --ulimit nofile=65536:65536 \
    dots-load sh -c "sleep 4 && load --url ws://$server:8000${ENDPOINT:-/ws/v4} --pid 1 \
        --scenario $scenario --connections $connections --seconds $seconds" || true

# The container's own counters also cover FFmpeg and the kernel's socket buffers.
echo "container: oom_killed=$(docker inspect --format '{{.State.OOMKilled}}' "$server")" \
    "memory_peak_mb=$(docker exec "$server" sh -c 'echo $(( $(cat /sys/fs/cgroup/memory.peak) / 1048576 ))' 2>/dev/null || echo unknown)" \
    "throttled_seconds=$(docker exec "$server" sh -c "awk '/throttled_usec/ { print \$2 / 1000000 }' /sys/fs/cgroup/cpu.stat" 2>/dev/null || echo unknown)"
