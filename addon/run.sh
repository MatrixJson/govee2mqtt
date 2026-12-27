#!/usr/bin/with-contenv bashio

export RUST_BACKTRACE=full
export RUST_LOG_STYLE=always
export XDG_CACHE_HOME=/data

wait_for_mqtt() {
  local max_attempts=30
  local attempt=1

  bashio::log.info "mqtt_host was not explicitly configured, waiting for the Mosquitto broker Add-on to become available"

  while [ $attempt -le $max_attempts ]; do
    if bashio::services.available mqtt ; then
      if timeout 2 bash -c "cat < /dev/null > /dev/tcp/$(bashio::services mqtt host)/$(bashio::services mqtt port)" 2>/dev/null; then
        bashio::log.info "MQTT broker is ready!"
        return 0
      fi
    fi

    bashio::log.info "MQTT broker not ready yet (attempt ${attempt}/${max_attempts}), waiting 2 seconds..."
    sleep 2
    attempt=$((attempt + 1))
  done

  bashio::log.error "MQTT broker did not become available after ${max_attempts} attempts"
  bashio::log.error "If Mosquitto broker is running, restart it, then start this app again. Home Assistant can lose the broker's details after a Supervisor restart."
  return 1
}

if bashio::config.has_value mqtt_host ; then
  export GOVEE_MQTT_HOST="$(bashio::config mqtt_host)"
else
  if ! wait_for_mqtt ; then
    bashio::exit.nok "Mosquitto MQTT broker is not available"
  fi
  export GOVEE_MQTT_HOST="$(bashio::services mqtt 'host')"
  export GOVEE_MQTT_PORT="$(bashio::services mqtt 'port')"
  export GOVEE_MQTT_USER="$(bashio::services mqtt 'username')"
  export GOVEE_MQTT_PASSWORD="$(bashio::services mqtt 'password')"
fi

if bashio::config.has_value mqtt_port ; then
  export GOVEE_MQTT_PORT="$(bashio::config mqtt_port)"
fi

if bashio::config.has_value mqtt_username ; then
  export GOVEE_MQTT_USER="$(bashio::config mqtt_username)"
fi

if bashio::config.has_value mqtt_password ; then
  export GOVEE_MQTT_PASSWORD="$(bashio::config mqtt_password)"
fi

if bashio::config.has_value hass_discovery_prefix ; then
  GOVEE_HASS_DISCOVERY_PREFIX="$(bashio::config hass_discovery_prefix)"
  export GOVEE_HASS_DISCOVERY_PREFIX
fi

if bashio::config.has_value debug_level ; then
  export RUST_LOG="$(bashio::config debug_level)"
fi

if bashio::config.has_value govee_email ; then
  export GOVEE_EMAIL="$(bashio::config govee_email)"
fi

if bashio::config.has_value govee_password ; then
  export GOVEE_PASSWORD="$(bashio::config govee_password)"
fi

if bashio::config.has_value govee_api_key ; then
  export GOVEE_API_KEY="$(bashio::config govee_api_key)"
fi

if bashio::config.has_value no_multicast ; then
  export GOVEE_LAN_NO_MULTICAST="$(bashio::config no_multicast)"
fi

if bashio::config.has_value broadcast_all ; then
  export GOVEE_LAN_BROADCAST_ALL="$(bashio::config broadcast_all)"
fi

if bashio::config.has_value global_broadcast ; then
  export GOVEE_LAN_BROADCAST_GLOBAL="$(bashio::config global_broadcast)"
fi

if bashio::config.has_value scan ; then
  export GOVEE_LAN_SCAN="$(bashio::config scan)"
fi

if bashio::config.has_value lan_query_attempts ; then
  export GOVEE_LAN_QUERY_ATTEMPTS="$(bashio::config lan_query_attempts)"
fi

if bashio::config.has_value lan_query_backoff_ms ; then
  export GOVEE_LAN_QUERY_BACKOFF_MS="$(bashio::config lan_query_backoff_ms)"
fi

if bashio::config.has_value lan_breaker_threshold ; then
  export GOVEE_LAN_BREAKER_THRESHOLD="$(bashio::config lan_breaker_threshold)"
fi

if bashio::config.has_value lan_breaker_cooldown ; then
  export GOVEE_LAN_BREAKER_COOLDOWN="$(bashio::config lan_breaker_cooldown)"
fi

if bashio::config.has_value temperature_scale ; then
  export GOVEE_TEMPERATURE_SCALE="$(bashio::config temperature_scale)"
fi

if bashio::config.has_value disable_effects ; then
  export GOVEE_DISABLE_EFFECTS="$(bashio::config disable_effects)"
fi

if bashio::config.has_value allowed_effects ; then
  export GOVEE_ALLOWED_EFFECTS="$(bashio::config allowed_effects)"
fi

if bashio::config.has_value music_palette ; then
  GOVEE_MUSIC_PALETTE="$(bashio::config music_palette)"
  export GOVEE_MUSIC_PALETTE
fi

if bashio::config.has_value offline_unavailable ; then
  GOVEE_OFFLINE_UNAVAILABLE="$(bashio::config offline_unavailable)"
  export GOVEE_OFFLINE_UNAVAILABLE
fi

if bashio::config.has_value lan_offline_unavailable ; then
  GOVEE_LAN_OFFLINE_UNAVAILABLE="$(bashio::config lan_offline_unavailable)"
  export GOVEE_LAN_OFFLINE_UNAVAILABLE
fi

if bashio::config.has_value show_unknown ; then
  GOVEE_SHOW_UNKNOWN="$(bashio::config show_unknown)"
  export GOVEE_SHOW_UNKNOWN
fi

if bashio::config.has_value extra_scene_models ; then
  GOVEE_EXTRA_SCENE_MODELS="$(bashio::config extra_scene_models)"
  export GOVEE_EXTRA_SCENE_MODELS
fi

if bashio::config.has_value prefer_lan_scenes ; then
  GOVEE_PREFER_LAN_SCENES="$(bashio::config prefer_lan_scenes)"
  export GOVEE_PREFER_LAN_SCENES
fi

if bashio::config.has_value lan_scenes_only ; then
  GOVEE_LAN_SCENES_ONLY="$(bashio::config lan_scenes_only)"
  export GOVEE_LAN_SCENES_ONLY
fi

if bashio::config.has_value disable_platform_mqtt ; then
  GOVEE_DISABLE_PLATFORM_MQTT="$(bashio::config disable_platform_mqtt)"
  export GOVEE_DISABLE_PLATFORM_MQTT
fi

if bashio::config.has_value mqtt_tls ; then
  GOVEE_MQTT_TLS="$(bashio::config mqtt_tls)"
  export GOVEE_MQTT_TLS
fi

if bashio::config.has_value mqtt_ca ; then
  GOVEE_MQTT_CA="$(bashio::config mqtt_ca)"
  export GOVEE_MQTT_CA
fi

if bashio::config.has_value ignore_devices ; then
  GOVEE_IGNORE_DEVICES="$(bashio::config ignore_devices)"
  export GOVEE_IGNORE_DEVICES
fi

if bashio::config.has_value repeat_missed_commands ; then
  GOVEE_REPEAT_MISSED_COMMANDS="$(bashio::config repeat_missed_commands)"
  export GOVEE_REPEAT_MISSED_COMMANDS
fi

if bashio::config.has_value no_iot_control ; then
  GOVEE_NO_IOT_CONTROL="$(bashio::config no_iot_control)"
  export GOVEE_NO_IOT_CONTROL
fi

if bashio::config.has_value segment_counts ; then
  GOVEE_SEGMENT_COUNTS="$(bashio::config segment_counts)"
  export GOVEE_SEGMENT_COUNTS
fi

if bashio::config.has_value lan_segments ; then
  GOVEE_LAN_SEGMENTS="$(bashio::config lan_segments)"
  export GOVEE_LAN_SEGMENTS
fi

if bashio::config.has_value sensor_poll_interval ; then
  GOVEE_SENSOR_POLL_INTERVAL="$(bashio::config sensor_poll_interval)"
  export GOVEE_SENSOR_POLL_INTERVAL
fi

if bashio::config.has_value http_addr ; then
  HTTP_ADDR="$(bashio::config http_addr)"
  export HTTP_ADDR
fi

if bashio::config.has_value http_port ; then
  HTTP_PORT="$(bashio::config http_port)"
  export HTTP_PORT
fi

# The port that Home Assistant's "Open web UI" button talks to. Newer base
# images renamed the helper and warn about the old name.
if declare -F bashio::app.ingress_port > /dev/null; then
  ingress_port="$(bashio::app.ingress_port || true)"
else
  ingress_port="$(bashio::addon.ingress_port || true)"
fi
if [[ "${ingress_port}" =~ ^[1-9][0-9]*$ ]]; then
  export GOVEE_INGRESS_PORT="${ingress_port}"
fi

env | grep GOVEE_ | sed -r 's/_(EMAIL|KEY|PASSWORD|2FA_CODE)=.*/_\1=REDACTED/'
set -x

cd /app
exec /app/govee serve
