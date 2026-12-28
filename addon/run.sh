#!/bin/sh
# Start script of the Home Assistant add-on: turns the add-on options into a
# configuration file for Föhn and starts it. Arguments are passed on to foehn.
set -eu

options=${FOEHN_ADDON_OPTIONS:-/data/options.json}
config=${FOEHN_ADDON_CONFIG:-/tmp/foehn.toml}

log() {
    echo "foehn add-on: $*" >&2
}

# Value of an option, empty when it is not set.
opt() {
    jq -r --arg key "$1" '.[$key] // empty' "$options"
}

port=$(opt port)
[ -n "$port" ] || port=$(opt device)
if [ -z "$port" ]; then
    log "no serial port: choose one under 'device', or set 'port' (tcp://host:port or sim://)"
    exit 1
fi
if [ -z "$(opt firmware)" ]; then
    log "no firmware: choose the one of your heat pump under 'firmware'"
    exit 1
fi

api_token=$(opt api_token)
if [ "$(jq -r '.read_only' "$options")" = "false" ] && [ -z "$api_token" ]; then
    log "writing is enabled (read_only is off): set 'api_token' to protect the REST API"
    exit 1
fi

# MQTT: the broker from the options, otherwise the one Home Assistant knows about.
mqtt_host=$(opt mqtt_host)
mqtt_port=$(opt mqtt_port)
mqtt_username=$(opt mqtt_username)
mqtt_password=$(opt mqtt_password)
if [ -z "$mqtt_host" ] && [ -n "${SUPERVISOR_TOKEN:-}" ]; then
    if service=$(curl -fsS -m 10 -H "Authorization: Bearer $SUPERVISOR_TOKEN" \
        http://supervisor/services/mqtt 2>/dev/null); then
        mqtt_host=$(echo "$service" | jq -r '.data.host // empty')
        mqtt_port=$(echo "$service" | jq -r '.data.port // empty')
        mqtt_username=$(echo "$service" | jq -r '.data.username // empty')
        mqtt_password=$(echo "$service" | jq -r '.data.password // empty')
        if [ "$(echo "$service" | jq -r '.data.ssl')" = "true" ]; then
            log "the broker of Home Assistant wants TLS, which Föhn does not speak yet"
        fi
    fi
fi
if [ -z "$mqtt_host" ]; then
    log "no MQTT broker found, MQTT stays off: install the Mosquitto add-on or set 'mqtt_host'"
fi

jq -r \
    --arg port "$port" \
    --arg mqtt_host "$mqtt_host" \
    --arg mqtt_port "${mqtt_port:-1883}" \
    --arg mqtt_username "$mqtt_username" '
    # A JSON string is also a valid TOML string.
    "[device]",
    "port = \($port | tojson)",
    "baud = \(.baud // 115200)",
    "firmware = \(.firmware | tojson)",
    "read_only = \(.read_only != false)",
    "timeout_ms = \(.timeout_ms // 1000)",
    "request_gap_ms = \(.request_gap_ms // 500)",
    "",
    "[poll]",
    "status = \(.poll_status // 60)",
    "energy = \(.poll_energy // 900)",
    "slow = \(.poll_slow // 3600)",
    "parameters = \(.poll_parameters // 21600)",
    "programs = \(.poll_programs // 0)",
    "exclude = \(.poll_exclude // [] | tojson)",
    "",
    "[poll.registers]",
    (.poll_registers // [] | .[] | "\(.name | tojson) = \(.seconds)"),
    "",
    "[api]",
    "listen = \"0.0.0.0:8580\"",
    "",
    "[mqtt]",
    if $mqtt_host == "" then
        "enabled = false"
    else
        "enabled = true",
        "host = \($mqtt_host | tojson)",
        "port = \($mqtt_port | tonumber)",
        (if $mqtt_username == "" then empty else "username = \($mqtt_username | tojson)" end),
        "base_topic = \(.base_topic // "foehn" | tojson)",
        "device_name = \(.device_name // "Heat pump" | tojson)"
    end
' "$options" > "$config"

# Secrets go through the environment, not into the file.
if [ -n "$mqtt_password" ]; then
    export FOEHN_MQTT_PASSWORD="$mqtt_password"
fi
if [ -n "$api_token" ]; then
    export FOEHN_API_TOKEN="$api_token"
fi
case "$(opt log_level)" in
    debug) export FOEHN_LOG="foehn=debug,info" ;;
    trace) export FOEHN_LOG="foehn=trace,info" ;;
esac

exec foehn --config "$config" "$@"
