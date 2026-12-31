# Music Mode with Colour Palettes

Govee's music mode makes a light react to sound picked up by the device's
own microphone. Two things control how it looks: the **style** (the motion
pattern, e.g. "Rhythm" or "Hopping") and the **palette** (which colours the
reactive points use).

The official APIs only get you half-way there:

- The **Platform API** can pick a style and a sensitivity, but its
  `musicMode.rgb` field is a single packed integer — one colour. There is
  no way to express a multi-colour palette through it, and `autoColor: 0`
  does not unlock one.
- The **LAN API**'s documented commands don't cover music mode at all.

This feature closes the gap: a command topic that programs music mode with
an arbitrary palette by speaking the device's internal protocol over LAN
(`ptReal` frames on UDP port 4003).

## Platform API controls

Platform-backed lights already expose each style as a `Music: <style>` effect
and a **Music Sensitivity** number in Home Assistant. To select the Platform
API's one fixed colour, include `rgb_color` with the effect:

```yaml
service: light.turn_on
target:
  entity_id: light.your_govee
data:
  effect: "Music: Rhythm"
  rgb_color: [18, 52, 86]
```

The colour makes the bridge send `autoColor: 0`; omitting it sends
`autoColor: 1` and lets the device choose colours. This path needs no opt-in,
but it carries only one colour. Use the LAN command below for a real palette.

A device that declares `rgb` required (the H2800, for one) gets `rgb: 0` with
`autoColor: 1`, which it does not use: without the field Govee refuses the
command with "Missing parameter".

## Enabling it (opt-in)

The topic only acts when the bridge runs with:

```sh
GOVEE_MUSIC_PALETTE=true
```

In the Home Assistant add-on, set the **Music Mode Palettes (LAN)**
(`music_palette`) option instead; the add-on exports the environment variable
for you. See the [configuration reference](CONFIG.md#music-mode).

It is off by default because the frames below are reverse-engineered and
only mapped for a handful of SKUs; see [Supported devices](#supported-devices).
The device must also be reachable over LAN ("LAN Control" enabled in the
Govee Home app — see [LAN.md](LAN.md)).

## Usage

Publish JSON to `gv2mqtt/<device-id>/set-music-palette`:

```json
{"style": "Rhythm", "colors": ["#ff7a00", "#1400c8", "#4a00e0"], "sensitivity": 99}
```

- `style`: one of the styles mapped for your SKU (Govee app spelling,
  case-insensitive).
- `colors`: 1 to 7 `#rrggbb` entries (1 to 8 on the fragmented dialect
  below). The device cycles its reactive points through them.
- `sensitivity`: 0–100, optional (default 100).
- `background`: one `#rrggbb` colour, optional. Only for the styles marked
  *background* in the table below (Hopping and Star): the colour of the
  points that are not reacting, shown at a fixed low brightness. Omitted
  means off, which is what the app sends by default. Other styles reject
  it.
- `calm`: `true` or `false`, optional (default `false`). Only for the
  styles marked *inline* below: the app's Soft (`true`) versus Dynamic
  switch. Ignored elsewhere.

Example with Home Assistant:

```yaml
service: mqtt.publish
data:
  topic: gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/set-music-palette
  payload: '{"style": "Hopping", "colors": ["#ff0000", "#0000ff"], "sensitivity": 80}'
```

To leave music mode, set a colour or colour temperature on the light as
usual — a plain colour command exits music mode on every SKU tested.

Notes:

- The frames are sent **twice**, 300ms apart, like the Govee app does:
  the transport is UDP without acknowledgement, and the sequence is
  idempotent.
- Brightness is deliberately not part of the payload — use the light's
  normal brightness control. On the fragmented dialect the app always
  opens the write with a brightness frame, so the bridge sends one too,
  carrying the brightness it last read from the device (100 if it has
  none).
- `sensitivity` here writes the device's LAN/BLE slot — the one the
  `aa 05 13` read-back reports. The Platform API's `musicMode.sensitivity`
  (used by the `Music: <style>` effects and any HA sensitivity preference
  built on it) is a different slot; the two do not reflect each other, and
  this topic is deliberately not bound to that entity.
- The LAN `devStatus` poll keeps reporting the last static colour while
  the device dances; the reliable "am I in music mode?" signal is the
  `mode` field from AWS IoT status pushes (see the `mode` attribute of the
  device's Status sensor; it carries no times, which would make Home Assistant
  record a new set of attributes on every poll).

## Reading the playing style

A light in music mode reports `aa 05 13 <style id> <sensitivity> …` in its
AWS IoT status, whichever way the style was picked: in the Govee app, through
the Platform API or over LAN. The Platform API's own device state leaves
`musicMode` empty, so this report is the only way to know a style picked in the
app. Where the style id is in the table below and the device offers that style
as a `Music: <style>` effect, Home Assistant shows it as the light's effect,
like a scene picked in the app.

A model marked *read-back only* has its style ids mapped from this report but
no palette frames tried, so `set-music-palette` refuses it.

## Styles over LAN without a palette

Some models switch to a style with the activation frame alone, with no `a3`
upload:

```text
33 05 13 <style> <sensitivity> <parameter> 00            automatic colours
33 05 13 <style> <sensitivity> <parameter> 01 <R G B>    one fixed colour
```

On these models (*styles over LAN* in the table) a `Music: <style>` effect from
Home Assistant goes over LAN first, with the stored Music Sensitivity, and the
Platform API is the fallback when the LAN send fails. LAN is UDP without an
answer, as for scenes over LAN: a light that is listed on the LAN but does not
take the frame is not switched, and the Platform API is not tried. A colour
given with the effect (`rgb_color`)
becomes the fixed colour. While the light plays such a style, a Music
Sensitivity change is sent at once, with automatic colours. The bridge never
sends anything about the sound source: the light listens with its own
microphone.

The `parameter` byte is the one the Govee app leaves for the style, `01` for
most; its meaning is not known. On the H2800 (BLE 1.00.21, Wi-Fi 1.01.14) all
ten styles switched this way and looked like the app's by eye; `01 01 00 ff 00`
made Energic react in green only. Sway switches over LAN, though the Platform
API answers success and leaves the light on its previous style.

The H6022 and H612F take the same kind of frame, and theirs goes through the Govee
account first, as that is how owners tried it
([lasswellt/govee-homeassistant#186](https://github.com/lasswellt/govee-homeassistant/issues/186),
[#215](https://github.com/lasswellt/govee-homeassistant/issues/215)). Without the
account it goes over LAN, and otherwise the Platform API is asked as before. The
`parameter` byte is `00` on these. The id of Spectrum and Rolling on the H6022 is
the one in Govee's own list for the lamp; another source has them the other way
round.

## Supported devices

Music styles are selected on the wire by a **profile id** that is
SKU-specific: the same style name maps to different bytes on different
SKUs, and ids are not portable. The mapped SKUs live in
[`src/music.rs`](../src/music.rs); at the time of writing:

| SKU | Device | Dialect | Styles |
|-----|--------|---------|--------|
| H607C | Floor lamp | classic | Touching, Rhythm, Splash, Stippling, Hopping, Luminous, Blend, Fantasy, Spring |
| H6020 | Table lamp | classic | Rhythm, Beat A, Gridding, Energic, Dandelion, Drifting |
| H60B0 | Uplighter floor lamp | classic | Stippling, Hopping, Luminous, Rhythm, Flowing Light, Sprouting, Shiny |
| H60B2 | Floor lamp, three sections | classic | Bloom, Rhythm, Stippling |
| H7025 | Outdoor string light, 15 bulbs | fragmented, 8 | Rhythm (inline), Hopping (background), Star (background), Sway, Rolling, Piano Keys, Flow, Twinkle, Day and Night, Separation |
| H61E5 | COB strip, 36 ICs | fragmented, 17 | Rhythm, Spectrum, Energic, Rolling (all inline), Sprouting, Shiny, Separation, Hopping (background), Piano Keys, Fountain, Day and Night |
| H8057 | Flood lights, four heads | fragmented, 17 | Waves, Shiny, Hopping (background), Flow, Colorful |
| H2800 | Monitor light bar | read-back only, styles over LAN | Rhythm, Rolling, Smudge, Wave, MusicSurround, Hopping, Energic, Gradient Movement, Cover, Sway |
| H6022 | Table lamp | styles through the account or LAN, no palette | Rhythm, Rolling, Energic, Spectrum |
| H612F | LED strip | styles through the account or LAN, no palette; not confirmed | Rhythm, Sprouting, Shiny |

The style ids above were captured from app traffic and visually verified
on these SKUs, except the H6022 and H612F. The palette frames themselves have live runtime
verification on H607C only (2- and 5-colour writes, confirmed by the
device's IoT echo and `aa 05 13` read-back — see `proof/`); on H6020 and
H60B0 they rely on the shared classic dialect and golden tests against
the Python reference the styles were validated with. On the H60B2 a Bloom
palette sent as these frames lit all three sections. Rhythm and Stippling sent
through `set-music-palette` on `2026.11.27.1931` showed their colours and
reacted to sound (LAN only, firmware 1.00.07).
### The fragmented dialect (H7025, H61E5, H8057)

These three speak a different dialect, selected per SKU in
[`src/music.rs`](../src/music.rs) and encoded by
`SetMusicPaletteFragmented` and `SetMusicInline` in
[`src/ble.rs`](../src/ble.rs). The palette and the style's parameters form
one flow that is cut into `a3` fragments:

```text
33 04 <brightness>
a3 00 01 <nfrags> <flow[0..15]>
a3 01 <flow[15..32]>               only when more than tail_max bytes remain
a3 ff <rest>                       at most tail_max bytes
33 05 13 <profile> <sensitivity>

flow = 41 <profile> <ncolors> <R G B>*ncolors <tail>
```

`nfrags` counts every `a3` frame, the `a3 ff` included. `tail_max` is the
number after "fragmented" in the table: 8 on the H7025, which is how its
app slices (the light also accepted a two-fragment write with 10 bytes in
`a3 ff`, so the bridge keeps the app's habit for fidelity, not out of
need), and 17 on the H61E5 and H8057. With up to four colours and no tail
the bytes are the same as the classic dialect's.

The **tail** is the part that makes these models different: each style
expects its own parameter bytes after the colours, and the light depends
on them. On the H7025, sending one style's tail with another style
switched the light off or hung it until it was power-cycled. The tails are
fixed per style in the table (direction, group count, key count, speeds,
piece counts), except for the *background* styles, Hopping and Star, whose
tail is the `background` colour followed by a fixed relative brightness and,
on the H61E5, geometry bytes.

The **inline** styles take no palette at all. Their one colour travels in
the activation frame, and no `a3` frame is sent:

```text
33 04 <brightness>
33 05 13 <profile> <sensitivity> <calm 0|1> 01 <R G B>
```

Only the first entry of `colors` is used; the H61E5 read-back showed that a
second colour is dropped.

Evidence, by model:

- **H7025** (firmware 1.00.x, 2026-08): every style's frames reproduce an
  app capture byte for byte, and each capture was replayed to the light
  over the LAN. One, three, four and eight colours, with and without a
  background colour, were seen in captures. Rhythm's inline form comes
  from captures with the Soft switch on and off.
- **H61E5** (firmware 1.00.10, 2026-11-20): no app capture. The ids come
  from the cloud's `a3 41 <id>` echo and the `aa 05 13` read-back, which
  on this family reflects both Platform API and LAN writes, and they match
  the H6099/H61F5 family described in teh-hippo/ha-govee-led-ble except
  Piano Keys. The tails are that family's parameter templates with the
  geometry worked out for 36 ICs (the count the strip reports to `aa 40`).
  All eleven styles were accepted over the LAN with these bytes (upload
  ack, read-back returning the first tail byte, light still on). Hopping
  was confirmed by eye; the other tails are hypotheses that the strip
  accepted and stored.
- **H8057** (firmware 3.00.05, 2026-11-24): ids from the cloud echo and
  the read-back; none coincides with any other light here. Waves with two
  colours was accepted over the LAN and read back with the first colour.
  The Shiny and Hopping tails follow the H705A description in
  teh-hippo/ha-govee-led-ble and are hypotheses. Rolling is left out: the
  Platform API accepts it and the light does nothing.

Most of the evidence above comes from a standalone script on the same
network. The topic itself was then tried on 2026-12-02, with a build of the
code that added this dialect:

- **H61E5:** Hopping with two colours and a background reacted to claps along
  the whole strip.
- **H8057:** Waves with three colours reacted to sound, and Shiny with two
  colours looked and reacted differently, so the Shiny tail works on that lamp.
- **H7025:** not tried through the bridge. It is covered by the byte-for-byte
  tests only.

## Mapping a new SKU

Contributions to the table are welcome. State the SKU, the firmware
version, how you captured the ids, and which style/palette combinations
you verified visually.

The read-back procedure:

1. Put the device in the target music style — use the Govee Home app, or
   this feature's own topic on a mapped SKU.
2. Watch the bridge's debug log for the next AWS IoT status push from the
   device. It carries an `op.command` frame of the form
   `aa 05 13 <profile> <sensitivity>` — that `<profile>` byte is the id
   for the active style.
3. Repeat per style, then verify each entry by sending a palette to it
   and checking the device visually.

For a model on the fragmented dialect the id is not enough: find the
style's tail too, from an app capture (the gold standard, it carries the
whole write with checksums) or from a family already described in
teh-hippo/ha-govee-led-ble together with the IC count the device reports
to `aa 40`. On that dialect the `aa 05 13` read-back also returns the
first tail byte and the first colour, which confirms delivery without
looking at the light.

Caveats learned the hard way:

- Setting the style via the **app** reliably updates the read-back frame.
  Setting it via the **Platform API** did not update `aa 05 13` on the
  H607C we tested — treat Platform-set read-back as unconfirmed and
  prefer the app when mapping.
- A wrong profile id is usually ignored silently, but on some dialects a
  malformed sequence can hang the light until it is power-cycled. Verify
  on hardware you can reach.
