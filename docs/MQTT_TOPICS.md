# MQTT topics

The topics the bridge uses on your broker, for access control lists and for
driving it without Home Assistant. Home Assistant needs none of this: it learns
the topics by itself.

`<id>` is the device ID without colons, such as `AABBCCDDEEFF1122`. `<prefix>`
is the discovery prefix, `homeassistant` unless you changed it.

## Access control

A broker user for the bridge needs:

| Access | Topics |
|---|---|
| Read and write | `gv2mqtt/#` |
| Write | `<prefix>/#` |
| Read | `<prefix>/status`, `hass/status` |

If you have Govee devices that only report events through Govee's cloud, those
arrive over a separate connection to Govee and need nothing from your broker.

## Topics the bridge listens on

| Topic | Payload |
|---|---|
| `gv2mqtt/light/<id>/command` | Home Assistant JSON light command, such as `{"state":"ON","brightness":50}`, with optional `color`, `color_temp` (kelvin), `effect` and `transition` |
| `gv2mqtt/light/<id>/command/<segment>` | The same, for one segment |
| `gv2mqtt/light/<id>/zone/<zone>/command` | For a light with separate light sources; so far only the H2800 is described that way. The same JSON, for one light source: on the H2800 `ambient`, `wall` or `desk`. LAN only |
| `gv2mqtt/light/<id>/vibrant/<slot>/command` | Experimental: one of the five colours, `1` to `5`, that the Vibrant effect of an H16B0 blends. `{"state":"ON","color":{"r":255,"g":0,"b":0}}`; `OFF` leaves the colour out |
| `gv2mqtt/light/<id>/part/<part>/command` | Experimental: the same JSON as a zone light, for one part of an H16B0, H60B0 or H7025 |
| `gv2mqtt/switch/<id>/command/<instance>` | `ON` or `OFF`. `<instance>` is Govee's name, such as `powerSwitch` |
| `gv2mqtt/fan/<id>/command` | `ON` or `OFF` |
| `gv2mqtt/fan/<id>/set-percentage` | A speed step number. `0` is off |
| `gv2mqtt/number/<id>/command/<mode_name>/<work_mode>` | A whole number, the setting for that work mode |
| `gv2mqtt/humidifier/<id>/set-mode` | A work mode name |
| `gv2mqtt/humidifier/<id>/set-target` | A target humidity in percent |
| `gv2mqtt/<id>/set-work-mode` | A work mode name |
| `gv2mqtt/<id>/set-temperature/<instance>/<units>` | A temperature. `<units>` is the scale it is in, as advertised in discovery |
| `gv2mqtt/<id>/set-auto-stop` | `ON` or `OFF`. Retain it, so that it survives a restart |
| `gv2mqtt/<id>/set-power-memory` | `Previous Status`, `Stay On`, or `Stay Off` (H2800) |
| `gv2mqtt/<id>/set-brightness-pref` | `1` to `100` (H2800 ambient light brightness preference) |
| `gv2mqtt/<id>/onetap-adjust` | Anything (triggers H2800 ambient light calibration) |
| `gv2mqtt/<id>/set-motion-distance` | `80cm` or `1.5m` (H2800 mmWave radar sensing range) |
| `gv2mqtt/<id>/set-motion-timeout` | `30` to `900` seconds (H2800 mmWave radar delayed shut-off) |
| `gv2mqtt/<id>/set-mode-scene` | A scene name |
| `gv2mqtt/<id>/set-hdmi-source` | The name of an HDMI input the sync box lists, such as `HDMI 1` |
| `gv2mqtt/<id>/set-fan-speed` | The name of a speed the ceiling fan lists, such as `Speed 3` (H1310, H1370) |
| `gv2mqtt/<id>/set-screen-sync` | `Movie, Part`, `Movie, All`, `Game, Part` or `Game, All` (H6099 TV backlight) |
| `gv2mqtt/<id>/scene-next` | Anything |
| `gv2mqtt/<id>/scene-prev` | Anything |
| `gv2mqtt/<id>/set-music-sensitivity` | `0` to `100` |
| `gv2mqtt/<id>/clear-music-sensitivity` | Anything |
| `gv2mqtt/<id>/set-effect-speed` | `0` to `100`. `50` is the effect as Govee made it |
| `gv2mqtt/<id>/set-ripple-flow-rate` | `0` to `100`: how fast the Ripple Light of an H60B0 moves. LAN only |
| `gv2mqtt/<id>/set-music-palette` | See [music mode](MUSIC_MODE.md). Off unless enabled |
| `gv2mqtt/<id>/set-pixels` | Permanent outdoor lights (H706A/B/C) only. JSON such as `{"leds":"1-3:ff0000,5:00ff00","background":"000000","speed":0,"brightness":100}`. Light numbers start at 1, as in the Govee app. Lights not listed show `background`. `speed` 0 is still; higher values make the picture run |
| `gv2mqtt/<id>/set-group-white` | Permanent outdoor lights (H706A/B/C) only. JSON such as `{"groups":"5-8","kelvin":2700}`. Groups start at 1 and hold five lights each. Uses the white LEDs (2000-9000 K) |
| `gv2mqtt/<id>/request-platform-data` | Anything |
| `gv2mqtt/oneclick` | The name of a Tap-to-Run scene |
| `gv2mqtt/purge-caches` | Anything |
| `gv2mqtt/energy/<id>/counter` | The bridge's own saved energy counter |
| `<prefix>/status`, `hass/status` | `online` makes the bridge announce its entities again |

## Topics the bridge publishes

| Topic | Content |
|---|---|
| `<prefix>/<component>/<unique_id>/config` | Home Assistant discovery. Not retained |
| `gv2mqtt/availability` | `online` or `offline`, repeated every minute. Not retained |
| `gv2mqtt/<id>/availability` | The same for one device, only with `offline_unavailable` or `lan_offline_unavailable`. Retained |
| `gv2mqtt/light/<id>/state` | Light state as JSON |
| `gv2mqtt/light/<id>/state/<segment>` | Segment state as JSON |
| `gv2mqtt/light/<id>/zone/<zone>/state` | Zone light state as JSON. So far only the H2800 has zone lights |
| `gv2mqtt/light/<id>/vibrant/<slot>/state` | Experimental: one of the colours of the Vibrant effect, as JSON |
| `gv2mqtt/light/<id>/part/<part>/state` | Experimental part light state as JSON |
| `gv2mqtt/switch/<id>/<instance>/state` | `ON` or `OFF` |
| `gv2mqtt/fan/<id>/state` | Fan power |
| `gv2mqtt/fan/<id>/notify-percentage`, `notify-preset-mode`, `notify-oscillation`, `notify-direction` | Fan speed, preset, oscillation, and the direction of a ceiling fan |
| `gv2mqtt/humidifier/<id>/state`, `notify-mode`, `notify-target` | Humidifier state |
| `gv2mqtt/number/<id>/state/<mode_name>` | A work mode setting |
| `gv2mqtt/sensor/<unique_id>/state` | A sensor value |
| `gv2mqtt/sensor/<unique_id>/attributes` | A sensor's attributes as JSON |
| `gv2mqtt/binary_sensor/<unique_id>/state` | A binary sensor value |
| `gv2mqtt/event/<id>/<instance>/state` | A device event |
| `gv2mqtt/<id>/advise-set-temperature` | The target temperature |
| `gv2mqtt/<id>/auto-stop/state` | `ON` or `OFF` |
| `gv2mqtt/<id>/notify-work-mode` | The current work mode |
| `gv2mqtt/<id>/notify-mode-scene` | The current scene of a device that is not a light, or `None` |
| `gv2mqtt/<id>/notify-hdmi-source` | The HDMI input a sync box is on, by name |
| `gv2mqtt/<id>/notify-screen-sync` | The last screen sync choice made here for an H6099, by name |
| `gv2mqtt/<id>/notify-music-sensitivity` | The stored sensitivity, or `None` |
| `gv2mqtt/<id>/notify-effect-speed` | The speed of the effect playing, or `None` |
| `gv2mqtt/<id>/notify-power-memory` | The H2800 power-off memory mode |
| `gv2mqtt/<id>/notify-brightness-pref` | The H2800 ambient light brightness preference (`1` to `100`) |
| `gv2mqtt/<id>/notify-motion-distance` | The H2800 mmWave radar sensing distance (`80cm` or `1.5m`) |
| `gv2mqtt/<id>/notify-motion-timeout` | The H2800 mmWave radar delayed shut-off in seconds (`30` to `900`) |
| `gv2mqtt/<id>/scene-catalog` | The scenes by category, as JSON. Retained |
| `gv2mqtt/<id>/scene-applied` | `{"scene": "<name>", "via": "lan"}`, or `"account"` or `"platform"` for `"lan"`, sent once a scene has been applied. `lan` follows an answer from the light to a status query after the scene was sent; `account`, the scene being sent through the Govee account, which gets no answer; `platform`, Govee accepting the request. A light that does not answer gets no event. Not retained |
| `gv2mqtt/energy/<id>/counter` | The saved energy counter. Retained |
