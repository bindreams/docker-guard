#!/usr/bin/env bash
# Runs Traefik against the image built from this checkout, under the shipped Traefik policy, on this machine's Docker.
# Exits 0 when Traefik publishes every route, the proxy refuses nothing Traefik asks, and no environment gets through.
#
# No wait here has a cap: each repeats until what it looks for is so, or until a failure shows. The time limit of the
# job that runs this is the bound a person sees.
set -euxo pipefail
exec 2>&1
cd "$(dirname "${BASH_SOURCE[0]}")"

# The name in compose.yaml, which the names of the containers start with.
readonly project=docker-guard-traefik-test

# Helpers =====

compose() {
    docker compose --file compose.yaml "$@"
}

client() {
    compose exec -T client "$@"
}

random() {
    od -An -N8 -tx1 /dev/urandom | tr -d ' \n'
}

fail() {
    echo "FAILED: $*"
    exit 1
}

finish() {
    local status=$?
    if ((status != 0)); then
        compose logs --no-color --timestamps || true
    fi

    if ! compose down --volumes; then
        status=1
    fi
    exit "$status"
}

# The proxy's log -----

# A request line for the events stream, with or without an API version.
readonly jq_defs='def events: .event == "request" and (.path | test("^(/v[0-9.]+)?/events$"));'
# Where the marker's line is.
readonly before_marker='.[:(map(.path == $marker) | index(true))]'

# ask_log FILTER: succeeds when jq's FILTER holds of guard's log, an array of its lines. A line that is not JSON is read
# as one with that reason.
ask_log() {
    compose logs --no-color --no-log-prefix guard \
        | client jq --null-input --raw-input --exit-status --arg marker "$marker" \
            "$jq_defs [inputs | . as \$line | try fromjson catch {reason: \$line}] | $1" >/dev/null
}

# Fails when guard or traefik has stopped, or the proxy has refused or failed anything but the marker. A Traefik that
# is refused retries for ever and publishes nothing.
require_proxy_and_traefik() {
    local service
    for service in guard traefik; do
        if [[ "$(docker container inspect --format '{{.State.Running}}' "$project-$service")" != true ]]; then
            fail "$service is not running"
        fi
    done

    if ! ask_log 'all(.[]; .reason == null or .path == $marker)'; then
        fail "guard's log has a reason"
    fi
}

# Waits -----

# wait_until COMMAND...: repeats COMMAND until it succeeds.
wait_until() {
    while true; do
        require_proxy_and_traefik
        if "$@"; then
            return
        fi
        sleep 1
    done
}

route_listed() {
    client curl --silent --fail http://traefik:8080/api/http/routers \
        | client jq --exit-status --arg name "$1@docker" 'any(.[]; .name == $name)' >/dev/null
}

# Starts a service, and restarts it before each further look, until Traefik lists its route. Traefik subscribes to events
# after it has published its first routes, so a single start could fall before the subscription.
wait_for_route_of_a_new_container() {
    compose up -d "$1"
    while true; do
        require_proxy_and_traefik
        # Traefik holds a new configuration back for up to 2 s. A look that still comes too early only costs a restart.
        sleep 5
        if route_listed "$1"; then
            return
        fi
        compose restart "$1"
    done
}

# The events stream of the process that runs now has had Docker's head.
events_stream_open() {
    ask_log '.[(map(.event == "listening") | rindex(true)):]
        | (map(select(events) | .id)) as $streams
        | any(.[]; .event == "reply" and .status == 200 and ([.id] | inside($streams)))'
}

# Setup =====

SECRET="$(random)"
export SECRET
# Compose reads no command without a value. 0 stands until the socket's group is read.
export DOCKER_GID=0
marker="/marker-$(random)"

trap finish EXIT
# What an earlier run that was killed left.
compose down --volumes

compose build
# The group of the socket as a container sees it.
DOCKER_GID="$(compose run --rm --no-deps --volume /var/run/docker.sock:/var/run/docker.sock client \
    stat -c %g /var/run/docker.sock)"

# Checks =====

# 1. The proxy starts as the image's user, and its healthcheck passes.
compose up -d --wait guard traefik early
compose up -d client

# 2. Traefik lists the route of the container that ran before it.
wait_until route_listed early

# 3. Traefik lists the routes of containers started after it, one by one.
wait_for_route_of_a_new_container late
wait_for_route_of_a_new_container later

# 4. Both came through one events stream: had Traefik failed to read it, a later route would have needed a second
#    `/events` request, which the proxy logs before it sends it. The marker ends the part of the log this is asked of.
status="$(client curl --silent --output /dev/null --write-out '%{http_code}' "http://guard:2375$marker")"
if [[ "$status" != 403 ]]; then
    fail "the marker got $status, not 403"
fi
wait_until ask_log 'any(.[]; .path == $marker)'
if ! ask_log "$before_marker | map(select(events)) | length == 1"; then
    fail "guard's log has not exactly one request for /events before the marker"
fi

# 5. An inspect through the proxy has the labels and no environment, and neither it nor the list has a command line.
inspect="$(client curl --silent --fail "http://guard:2375/containers/$project-early/json")"
if ! client jq --exit-status \
    '.Config.Labels["traefik.enable"] == "true" and ([.. | objects | has("Env")] | any | not)' <<<"$inspect"; then
    fail "the inspect has no labels, or has an Env"
fi
if [[ "$inspect" == *"$SECRET"* ]]; then
    fail "the inspect holds the secret of the container's environment and command line"
fi
list="$(client curl --silent --fail "http://guard:2375/containers/json?all=1")"
if ! client jq --exit-status --argjson inspect "$inspect" 'any(.[]; .Id == $inspect.Id)' <<<"$list"; then
    fail "the list has no entry for early"
fi
if [[ "$list" == *"$SECRET"* ]]; then
    fail "the list holds the secret of the container's command line"
fi

# 6. Nothing was refused and nothing failed.
if ! ask_log "$before_marker | all(.[]; .reason == null)"; then
    fail "guard's log has a reason before the marker"
fi

# 7. Traefik comes back to a restarted proxy by itself.
compose restart guard
compose up -d --wait guard
wait_for_route_of_a_new_container after

# 8. With the events stream open, `docker stop` ends the proxy by SIGTERM: 137 would be SIGKILL.
wait_until events_stream_open
require_proxy_and_traefik
compose stop guard
code="$(docker container inspect --format '{{.State.ExitCode}}' "$project-guard")"
if [[ "$code" != 0 ]]; then
    fail "guard exited with $code"
fi
