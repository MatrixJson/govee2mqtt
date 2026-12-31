# LAN API: Local Device Control

The LAN API lets Govee2MQTT control your devices directly over your home
network — no internet required. This means faster response times and
continued operation even if your internet goes down.

**Not all devices support the LAN API.** Check
[Govee's LAN API guide](https://app-h5.govee.com/user-manual/wlan-guide)
for a list of supported devices.

## Prerequisites

Before troubleshooting, make sure you've done these:

1. **Enable LAN API on each device** — In the Govee Home app, go to
   the device's settings (gear icon) and turn on "LAN Control."
2. **Govee2MQTT must be on the same network** as your Govee devices.
3. **UDP ports 4001, 4002, and 4003** must not be blocked by your
   router or firewall.

## If your devices aren't found

Govee2MQTT discovers devices by sending a message to a special network
address (multicast). Some routers and Wi-Fi setups block this traffic.

**Try these in order:**

### 1. Enable "Broadcast to Each Network Interface"

This sends discovery messages to every network adapter on your system
instead of using multicast. In most cases, this solves the problem.

Set `broadcast_all` to `true` in the app config (or `GOVEE_LAN_BROADCAST_ALL=true`
in Docker).

### 2. Target specific device IPs

If broadcasting doesn't work, you can tell Govee2MQTT exactly where your
devices are:

1. Assign a **static IP address** to each Govee device in your router's
   DHCP settings (this prevents the IP from changing).
2. Enter those IPs in the `scan` field (comma-separated), e.g.
   `10.0.0.50,10.0.0.51`.

### 3. Check your router settings

- Some routers block multicast traffic between Wi-Fi and wired networks.
  Look for "multicast" or "IGMP" settings in your router's admin panel.
- If your Govee devices are on a separate network or VLAN, make sure
  your firewall allows UDP traffic on ports 4001-4003 between networks.
- Don't confuse "multicast DNS" (mDNS/Bonjour) with general multicast —
  having mDNS working doesn't guarantee other multicast traffic works.

## Technical details

For those who want the full picture:

- Govee devices with LAN API listen on **UDP port 4001** and join
  multicast group **239.255.255.250**.
- Govee2MQTT binds to **UDP port 4002** to receive responses.
- When a device responds, it sends to the **source IP** of the discovery
  packet but always uses **port 4002** (not the originating port).
  Your network must allow this return traffic.
- Status queries go to **UDP port 4003** with a bounded retry schedule
  (3 attempts, doubling backoff). Devices that repeatedly time out are
  suspended from background polling by a per-device circuit breaker.
  Any packet from a suspended device — for example a discovery
  response, sent within about a minute of it coming back — triggers an
  immediate status probe, and the first successful status reply lifts
  the suspension. Commands and their confirmation polls are never
  suspended. See
  [Configuration → Polling behavior on congested networks](CONFIG.md#polling-behavior-on-congested-networks)
  for tuning.
- If a device gives no answer to a power, brightness, color, or color
  temperature command, the bridge sends the same command through AWS IoT or
  the Platform API, whichever it can use for that device. That happens after
  about 2.5 seconds with the default retry schedule, or after a third of a
  second once the circuit breaker has suspended the device. It needs a Govee account
  or an API key, and the device still has to reach the internet. The steps of
  a fade stay on the LAN, except the last one. The cloud gets the command once:
  `repeat_missed_commands` does not repeat it, as the device may have taken it
  over the LAN already.
- **Unacknowledged `ptReal` writes (e.g. H2800 zones, gradient, hardware and
  motion settings):** Govee's LAN protocol has no acknowledgement or readback
  for these `ptReal` registers. When written over LAN, the bridge records the
  new value optimistically as unconfirmed so Home Assistant updates immediately;
  when AWS IoT is configured, the bridge keeps asking IoT for confirmation
  (every 300 s until an IoT status or readback reports the register), so a lost
  datagram or unpowered light bar is corrected once it comes back online. These
  reads also happen for devices listed in `GOVEE_NO_IOT_CONTROL`; only writes
  stay off AWS IoT for them.
- **H2800 settings without AWS IoT:** the zone, gradient, power-off memory, and
  ambient brightness preference entities remain `unknown` in Home Assistant
  until set from Home Assistant. `Button Indicator` and the motion entities
  (`Motion Mode`, `Motion Distance`, and `Motion Timeout`) are not offered:
  their registers also hold settings saved by the Govee app (the indicator
  schedule, and the motion schedule with the weekday of its next activation),
  and the bridge writes them only after reading them over AWS IoT. Until the
  first readback arrives, a change to them is refused with "retry shortly".
- **H2800 changes made in the Govee app over Bluetooth:** when the phone is
  close enough to talk to the light bar over Bluetooth, the app writes to it
  directly and nothing reaches AWS IoT, so Home Assistant keeps showing the old
  value until the bridge next reads that setting (a status push, its own write,
  or a restart). Changes the app sends over Wi-Fi are announced over AWS IoT,
  and the bridge reads them back within a few seconds. This matters most for
  writes from Home Assistant, which start from the bridge's copy:
  - A motion change rewrites the whole `aa 47 01` frame. The bridge reads it
    again first when its copy is more than 60 s old. When the copy is newer,
    or the new read gets no answer within 2 s, the copy is written, so a
    schedule changed over Bluetooth in the meantime is overwritten.
  - `Button Indicator` always writes from its last read copy, so an indicator
    schedule changed over Bluetooth since then is overwritten.
- **Brief flicker after a settings change:** a reply to an earlier query can
  arrive after a newer value and show the old value for a moment (for example
  80, then 100, then 80 again). The readback that follows the change corrects
  it. Govee's replies carry nothing that ties them to a request, so the bridge
  cannot tell such a late reply from a real change.

### H6046 left and right bar

With your Govee account signed in, the H6046 gets two switches, Left Bar and
Right Bar. The commands go over the LAN; the account is needed because only the
lamp's status report over AWS IoT says which bars are lit.

- Colour, brightness and scenes belong to the lamp, so both bars share them. A bar
  that is off stays off when they change.
- Switching the light off and on again brings back both bars.
- Switching one bar on while the light is off lights that bar alone. Switching off
  the last lit bar switches the light off.

### H2800 zone lights

The H2800 gets three lights in Home Assistant, Ambient, Wall and Desk, one for
each light source. Ambient and Wall take a colour and a brightness. Desk takes
a colour temperature from 2700 to 6500 K and a brightness. They need LAN
control: a lamp that is only known through the cloud does not get them. A lamp
that was first seen on the LAN gets its three lights at once. A lamp that was
already announced through the cloud gets them at the next registration, which
is a restart of the bridge. The layout of the zones (which segments, which
name, which kind of light) is part of the device table in
`src/service/quirks.rs`.

Where the zone lights exist, the 16 segment lights start disabled on new
installations, because the zone lights cover the same lamp. Enable them in Home
Assistant if you want them. An installation that already has them keeps them as
they are.

The Ambient, Wall and Desk switches stay, with the same IDs, so automations
that use them keep working. On new installations they also start disabled,
because the zone lights switch the same zones.

A colour or brightness change ends a running scene. Switching a light on or
off does not. The colour temperature of the desk light is shown only after the
bridge has set it or the lamp has reported a desk colour: the lamp reports no
kelvin, but the colour it computes from it, which the bridge maps back
through a table measured on an H2800 (2700-6500 K in 100 K steps). A change made in the
Govee app can take a while to show in Home Assistant.

A desk light change during a scene or a music style starts it again over LAN
about a second later, a scene from its beginning, a music style with automatic
colours. A colour zone change or any other command in that second cancels the
restart.

A scene picked in Home Assistant goes over LAN, where it shows in about a
second, and the lamp then reports which scene it plays, so its name comes back
after the lamp is switched off and on. A scene that cannot be sent over LAN
(not in Govee's scene library, or the library cannot be reached) goes through
the Platform API instead. The `Music:` effects go over LAN too, with the Music
Sensitivity applied (see [MUSIC_MODE.md](MUSIC_MODE.md)).

See [Configuration → LAN API Control](CONFIG.md#lan-api-control) for all
available settings.
