# Frequently Asked Questions

## Where is the "Govee to MQTT" device?

When Govee2MQTT starts, it creates a special device called **"Govee to MQTT"**
in Home Assistant (under the MQTT integration in Settings → Devices & Services).
This is the bridge itself — not one of your Govee devices. It contains:

- A **"Purge Caches"** button — forces Govee2MQTT to re-fetch device data from Govee's servers. Use this after adding new Tap-to-Run shortcuts or if devices seem stale. It keeps your Govee account sign-in, so it does not ask for a new two-step verification code.
- A **"Version"** sensor — shows which version of Govee2MQTT is running.
- **Tap-to-Run** scenes — if you've set up shortcuts in the Govee Home app, they appear here as Scene entities.

## What is MQTT?

MQTT is a messaging protocol — think of it as a shared mailbox that
Govee2MQTT and Home Assistant both use to communicate. You need an MQTT
"broker" (server) running for this to work. The easiest option is the
[Mosquitto app](https://www.home-assistant.io/integrations/mqtt/) for
Home Assistant.

## Why can't I turn off a Segment?

Govee's API only supports setting brightness and color for segments — not
power state. However, Home Assistant assumes every light entity has a power
toggle, so one appears in the UI even though it has no effect.

This is a Home Assistant limitation and cannot be removed from the light
entity UI.

An exception is the H6079 Floor Lamp Pro, whose app switches a segment off by
making it black: there, Off sends black and On brings a black segment back as
white, and the lamp's own report of its segments keeps the lights up to date.
Segments 1 to 9 are its pillar and 10 to 14 its base; while the lamp or that
part of it is off they show as off, and On switches the lamp or that part on.

## Why is my control over a Segment limited?

Govee2MQTT passes your control requests directly to the Govee device.
What happens after that depends on the device's firmware. Some devices are
more flexible than others — for example, some cannot set segment brightness
to 0, while others tie segment brightness to the main light's brightness.

Govee2MQTT has no way to override this device-specific behavior.

## How do I enable Video Effects for a Light?

Govee's API does not expose video effects directly. To make them available
in Home Assistant:

1. Open the **Govee Home** app and create a **Tap-to-Run** shortcut or a
   saved **Snapshot** that activates the desired video effect.
2. In Home Assistant, go to the **"Govee to MQTT"** device in the MQTT
   integration and click **"Purge Caches"**.

After purging:
* **Tap-to-Run** shortcuts appear as Scene entities in Home Assistant.
* **Snapshots** appear in the Effects list on the device itself.

## My devices appear greyed out / unavailable in Home Assistant

If this happens after Home Assistant restarts, and restarting the add-on clears
it, the bridge is probably not hearing Home Assistant come back. In the MQTT
integration's options, the birth message topic should be `homeassistant/status`
(or your discovery prefix followed by `/status`), with the payload `online`.
`hass/status` is also accepted, from the fourth pre-release.
When the bridge hears it, the add-on log says
`Home Assistant status changed: online`.

If that line never appears and you run your own MQTT broker with access rules,
check that the bridge's broker user may **read** `homeassistant/status` (or your
discovery prefix followed by `/status`). Write access to `homeassistant/#` is
not enough, and a broker such as Mosquitto drops the subscription without an
error ([wez#572](https://github.com/wez/govee2mqtt/issues/572)).

Otherwise this usually means Home Assistant had trouble registering the device entity
via MQTT. To troubleshoot:

1. Check the **Home Assistant logs** for entries mentioning `gv2mqtt` or
   `mqtt` — these often explain the root cause.
2. Try deleting the affected device(s) from the MQTT integration, then
   clicking **"Purge Caches"** on the "Govee to MQTT" device.

If the issue persists, please [file an issue](https://github.com/fleshinachair/govee2mqtt-revived/issues)
with the relevant log entries.

<img src="https://github.com/wez/govee2mqtt/assets/117777/565d8580-f068-4ec3-8c16-11d2808688bf" width="50%">

## Is my device supported?

See [Supported Devices](SKUS.md) for the full list.

## Can you add support for device HXXXX?

Govee2MQTT supports any device that Govee exposes through its APIs — there
is very little device-specific code in the bridge itself. If your device has
Wi-Fi and a Govee API, it should work automatically.

If it doesn't, [file an issue](https://github.com/fleshinachair/govee2mqtt-revived/issues) with
your device SKU and we can investigate whether a quirks entry is needed.
See [Supported Devices](SKUS.md) for more details.

## Can I control the separate lights of my lamp? (experimental)

For three models only, on the LAN API:

| Model | Parts |
|---|---|
| H60B0 | Ripple Light, Side Light, Lower Light |
| H16B0 | Bar, Upper Ring, Lower Ring; Segment 1 to Segment 17 |
| H7025 | Bulb 1 to Bulb 15 |

Each is a light called "... (experimental)", which starts **disabled**: enable
it on the device's page in Home Assistant. Nothing is sent to your lamp unless
you use one.

* The lamp does not report its parts, so what is shown is what was last asked
  for. A change made to the whole lamp, or in the Govee app, is not reflected.
* An H7025 bulb has no off switch: "off" dims it to 1%, and it stays dim until
  you switch that bulb on again. The same goes for a single segment of the
  H16B0.
* The segments of the H16B0 are what its three parts are made of, numbered
  down the lamp like the Vibrant colours: 1 to 8 on the Bar, counted from its
  top, 9 to 12 on the Upper Ring, 13 to 17 on the Lower Ring. Use either
  the parts or the segments; the lights of one do not follow changes made
  through the other.
* The H60B0 does not light all three of its lights at once. Switching on the
  Lower Light as the third switches the Ripple Light off, and switching on
  either of the others switches the Lower Light off. Setting a white for the
  whole lamp lights the Lower Light alone.
* The H60B0 also gets a **Ripple Flow Rate** number, 0 to 100%: how fast the
  Ripple Light moves, as in the Govee app. The lamp does not report it, so it
  shows as unknown until you set it.
* On the H16B0, the top section of the Bar takes the colour of the Upper Ring
  while the lamp's own Gradient setting is on, so the Bar covers its whole
  length only with Gradient off. The Govee app does the same. The **Gradient
  Toggle** switch of the lamp sets it; the lamp does not report the setting
  over the LAN, so the switch shows as unknown until you use it.

### The panel and the ring of the H60A1

One owner found that the lamp has two modes, and that the Govee app says so
itself (fleshinachair/govee2mqtt-revived#51):

* **A colour** lights the panel and the ring together, in the same colour.
* **A white temperature** lights the white panel alone.

So the white panel and the ring cannot be on together. To light both with
something close to white, choose a warm white with the **colour** picker instead
of the temperature slider. The 13 segments are all slices of the ring.

Pre-releases 86 and 87 had two experimental switches for the panel and the ring.
They did nothing on this lamp and are gone. If Home Assistant still lists them,
you can delete them there.

### The Vibrant effect of the H16B0

With LAN control, the effect list of the H16B0 has one more entry,
**Vibrant**: the bridge paints the lamp with a blend of up to five colours,
as the mode of that name in the Govee app does. The colours are the lights
**Vibrant Color 1** to **5 (experimental)**, from the top of the bar down to
the lower ring. Switching one of them off leaves it out of the blend.

* Changing a colour while Vibrant is showing repaints the lamp at once.
* The lamp does not report its painting, and the colours go back to the
  defaults when the bridge restarts.

The packets were worked out by kaisengit on their own lamps. Other models are
not offered, as a wrong packet can leave a lamp dark; if you have one and would
test it, open an issue.

## How do I change the speed of an effect?

Lights have an **Effect Speed** control, from 0% to 100%. 50% is the effect as
Govee made it.

* Pick an effect first. The control shows as unknown when the light is off, is
  showing a colour, or is playing an effect that has no speed. Many effects
  have none, and music modes do not.
* Changing the speed starts the effect again.
* Picking an effect puts the speed back to 50%.
* 0% and 100% go further than the Govee app does.

The control needs the LAN API, or else an AWS IoT connection (a Govee account
login). Govee's official API cannot set a speed, so the bridge sends the effect
itself. A light has no control if none of its effects has a speed.

## How do the Scene Next / Previous buttons work?

This fork adds **"Scene Next"** and **"Scene Previous"** buttons to
compatible light devices in Home Assistant. These are currently shown for
lights that support **RGB** or **color temperature** control. They let you cycle through all
available scenes for a device without opening the Govee app or picking
from a long list.

A **"Scene Info"** sensor reports the currently active scene. Its state is the
scene name (`None` when no scene is active); its attributes include `category`,
`index`/`total`, and `next_scene`/`prev_scene`, plus render-ready extras for
dashboards: `has_active_scene`, `thumbnail`, `hint`, and `is_on`.

The bridge tracks the scene it last applied: it keeps that scene through the
scene's own color animation and clears it when the light is turned off or set to
a solid color/temperature.

A scene picked in the Govee app shows up too, for a light that reports its scene
to Govee's cloud. This needs the Govee account login (`GOVEE_EMAIL` and
`GOVEE_PASSWORD`), and the app must have reached the light through the cloud:
with the phone's Bluetooth on, the app talks to a nearby light directly and
nothing is reported. A scene started through Govee's cloud API by something
other than the bridge, such as a voice assistant or another integration, is not
named either. It has been confirmed on the H2800 only. The H6602 sync box is
asked for its scene once a minute, so there the app may use Bluetooth. On a light
that does not report its scene, or reports it differently, a scene set from the app
stays unknown until the light is next changed through the bridge.

These buttons are not in the original `wez/govee2mqtt`; see the
[release notes](../RELEASE_NOTES.md).

## The device MAC addresses in the logs don't match my network MACs

Govee device IDs are **not** network MAC addresses. They are internal
identifiers that may include parts of the BLE MAC but are longer than a
standard MAC address. This is expected behavior.

## "This device should be available via the LAN API, but didn't respond to probing yet"

See [LAN API Troubleshooting](LAN.md) for common causes and solutions.

## "devices not belong you" error in logs

This error comes from Govee's Platform API when it encounters BLE-only
devices with no Wi-Fi support. Please [file an issue](https://github.com/fleshinachair/govee2mqtt-revived/issues)
with your device SKU so we can add it to the quirks database.

## "IoT disconnected with reason REASON code 7" keeps repeating

AWS IoT closes the connection of a client that publishes to a topic its policy
does not allow, and Govee's account API can go on listing the topic of a device
that the account can no longer write to, such as one in a house whose
sharing has ended. Each time the bridge asks that device for its status, the
connection drops and comes back a second or two later, and the replies of the
other devices asked in the same moment are lost.

The bridge now puts a drop down to the device asked just before it: it is not
asked over IoT again for six hours, one line in the log names it, and the others
are asked again soon, one at a time. To end the question for good, list the
device in `ignore_devices` (`GOVEE_IGNORE_DEVICES`). Found by peas in
[revived#61](https://github.com/fleshinachair/govee2mqtt-revived/issues/61).

## How do I get a reminder when my H7145 humidifier is out of water?

From the 73rd pre-release the H7145 has a **Tank Empty** sensor. It turns on
when the tank is empty and off once it holds water again, also while the
humidifier is off. The bridge asks the humidifier for it once a minute over
your Govee account's connection, so it needs the account sign-in
(fleshinachair/govee2mqtt-revived#69).

evilpig, who found the packet and tested the sensor on a real humidifier,
shares this automation. It shows a notification in Home Assistant when the tank
runs dry and dismisses it after a refill. Create an automation, choose **Edit
in YAML** and paste it. If your sensor has a different entity ID, replace
`binary_sensor.humidifier_tank_empty` in both triggers.

```yaml
alias: Humidifier tank empty reminder
description: Show a reminder when the tank runs dry and dismiss it after a refill.
triggers:
  - trigger: state
    entity_id: binary_sensor.humidifier_tank_empty
    to: "on"
    id: empty
  - trigger: state
    entity_id: binary_sensor.humidifier_tank_empty
    to: "off"
    id: refilled
actions:
  - choose:
      - conditions:
          - condition: trigger
            id: empty
        sequence:
          - action: persistent_notification.create
            data:
              title: Humidifier out of water
              message: Time to refill the humidifier.
              notification_id: humidifier_tank_empty
      - conditions:
          - condition: trigger
            id: refilled
        sequence:
          - action: persistent_notification.dismiss
            data:
              notification_id: humidifier_tank_empty
mode: queued
```

## A lamp on a network without internet keeps dropping off (H60A1)

One report so far (fleshinachair/govee2mqtt-revived#68): three H60A1 lamps, on
a network of their own that is blocked from the internet, stopped answering
after months. In the Govee app they would not stay connected to the Wi-Fi: the
lamp tries a Govee server on port 80 (TCP), and when that fails it leaves the
network.

This is the lamp's own behaviour, not the bridge's: the bridge only talks to a
lamp that is already on the network. What worked for the reporter: they moved
the three lamps for a couple of hours to a network that let them reach
api.govee.com on port 80 and Govee's cloud MQTT on port 8883, and then back to
the blocked one, where the lamps went on working without talking to Govee. They
do not know what the trigger was. If your lamps drop off a network that is
blocked from the internet, try the same, and tell us whether it helps and which
firmware you have. Other models may do the same.

## A light turns on or off by itself. What did it?

Look in the add-on's log at the time it happened:

* `Command for <light>`: Home Assistant asked for it. Look for an automation, a
  scene or an integration such as Adaptive Lighting.
* `<light> was switched on, but not by this bridge`: something else did it, and the
  bridge only heard about it. Think of the Govee app and its schedules, DreamView,
  Alexa or Google, a remote, or the power coming back.

The second line is there for lights only, and not when the change came within
25 seconds of a command. **Report a problem** on the web page counts these as
`not_by_this_bridge`.

* `<light> came back on after saying for 2.0 s that it was off`: a light with LAN
  control went off and came on again within seconds. The line says how long that was
  after the last "off", as the bridge sends "off" again to a light that still says it is
  on. Please report it. Counted as `came_back_on`.

To be sure, stop the add-on for a while. If it still happens, it is not the bridge.

## Why are there so many updates?

On purpose. This fork exists to get fixes to people quickly, so each fix is
released as soon as it is ready and tested, not held back for a larger release.

You do not have to keep up:

* **Home Assistant add-on:** an update is installed only when you press Update
  on the add-on's page, unless you have switched on that page's automatic
  update. Leave it off if you would rather not be offered each build.
* **Container:** use a fixed image tag, such as `standalone-2026.12.17.1327`,
  instead of `latest`, and change it when it suits you.
* [What changed](../RELEASE_NOTES.md) lists everything in between, newest
  first, so you can see what you skipped.
