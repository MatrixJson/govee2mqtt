# Running govee2mqtt in Docker

To deploy in docker:

1. Ensure that you have configured the MQTT integration in Home Assistant.

    * [follow these steps](https://www.home-assistant.io/integrations/mqtt/#configuration)

2. Set up a `.env` file.  Here's a skeleton file; you will need to populate
   the values with things that make sense in your environment.
   See [CONFIG.md](CONFIG.md) for more details.

```bash
# Optional, but strongly recommended
GOVEE_EMAIL=user@example.com
GOVEE_PASSWORD=secret
# Optional, but recommended
GOVEE_API_KEY=UUID

GOVEE_MQTT_HOST=mqtt
GOVEE_MQTT_PORT=1883
# Uncomment if your mqtt broker requires authentication
#GOVEE_MQTT_USER=user
#GOVEE_MQTT_PASSWORD=password

# Specify the temperature scale to use, either C for Celsius
# or F for Fahrenheit
GOVEE_TEMPERATURE_SCALE=C

# Always use colorized output
RUST_LOG_STYLE=always

# If you are asked to set the debug level, uncomment the next line
#RUST_LOG=govee=trace

# Set the timezone for timestamps in the log
TZ=America/Phoenix

# Where the web page listens (default 0.0.0.0, port 8056)
#HTTP_ADDR=127.0.0.1
#HTTP_PORT=8057
```

3. Set up your `docker-compose.yml`:

```yaml
name: govee2mqtt
services:
  govee2mqtt:
    image: ghcr.io/fleshinachair/govee2mqtt-revived:latest
    container_name: govee2mqtt
    restart: unless-stopped
    env_file:
      - .env
    # Host networking is required
    network_mode: host
# By default, a Docker volume will be used to persist data. If you prefer to mount this on your host, you can do so as follows:
#    volumes:
#      - '/path/to/data:/data'
```

4. Launch it:

```console
$ docker compose up -d
```

5. If you need to review the logs:

```console
$ docker logs govee2mqtt --follow
```

## Health check

The image has a health check, so `docker ps` shows the container as `healthy` or
`unhealthy`. You do not have to set anything up. Every 30 seconds it runs
`govee health`, which asks the bridge itself, and three failures in a row make it
`unhealthy`:

* the bridge does not answer, or is stuck
* the connection to the MQTT broker is down

Waiting for a verification code from Govee counts as healthy, as a restart would
make the code useless. A lost connection to Govee's cloud is reported, but does
not count as unhealthy: lights on your network still work.

Docker itself only shows the result. To act on it, use something that watches for
it, such as Komodo or Portainer. If MQTT stays down for five minutes, the bridge
exits by itself, and `restart: unless-stopped` starts it again.

The check finds the web page through `HTTP_ADDR` and `HTTP_PORT`. If you set those
with `--http-addr` or `--http-port` instead, give the check the same, or turn it
off with `disable: true`:

```yaml
    healthcheck:
      test: ["CMD", "/app/govee", "health", "--http-port", "8057"]
```

To watch the bridge from elsewhere, open `http://<address>:8056/api/health`. It
answers with status 200 if all is well and 503 if not:

```json
{
  "healthy": true,
  "problem": null,
  "version": "2026.12.27.1800",
  "mqtt_connected": true,
  "govee_account_connected": true,
  "devices": 12
}
```

`govee_account_connected` is `false` if you have not set your Govee email and
password.

