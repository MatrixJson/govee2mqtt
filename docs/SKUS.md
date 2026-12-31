# Supported Devices

Govee2MQTT works with Govee devices that have **Wi-Fi** connectivity.
Bluetooth-only devices (no Wi-Fi chip) are not supported yet.

> **How to find your device's SKU:** Look on the device box, in the Govee
> Home app (device settings), or on the device label itself. It looks like
> `H6072`, `H7160`, etc.

## How control works

Govee2MQTT can talk to your devices in three ways. The more methods
available, the better your experience:

| Method | What it means for you |
|--------|----------------------|
| **LAN API** (local) | Control over your home network — fastest, works without internet. You must [enable it](https://app-h5.govee.com/user-manual/wlan-guide) per device in the Govee Home app. |
| **Platform API** (cloud) | Control via Govee's cloud servers — needed for scenes, effects, and devices without LAN support. Requires a [Govee API key](https://developer.govee.com/reference/apply-you-govee-api-key). |
| **Cloud IoT** (cloud) | Real-time status updates — your devices report changes (on/off, color) within seconds. Requires your Govee account email and password. |

Only devices with LAN API support can be controlled locally without
internet. Currently, only lights support the LAN API — appliances like
humidifiers and heaters require cloud access. This is a hardware
limitation, not a Govee2MQTT limitation.

## Device compatibility

|Device type|LAN API|Platform API (cloud)|Cloud IoT|
|-----------|-------|--------------------|---------|
|**Lights / LED Strips**|Newer Wi-Fi models — enable in the Govee Home app for local control of color, brightness, and power|Most Wi-Fi models — required for scenes and effects|Most Wi-Fi models — enables fast status updates|
|**Humidifiers**|Not supported|Most models work, but control may be limited. Some night lights can't be fully controlled due to Govee firmware bugs.|H7160 only (night light control)|
|**Kettles**|Not supported|Tested with H7171, H7173|Not supported|
|**Rice cookers**|Not supported|Not supported — Govee's Platform API does not list them|H7180 only, read-only: the active program, its set temperature, keep-warm duration and delayed finish. Needs your Govee account email and password, because the H7180 appears only in the account device list.|
|**Ceiling fans (H1310, H1370)**|Lights only|A `fan` entity with speed and direction. The fan and both lights are also switches, and the fan speed a select. They follow changes made in the Govee app once an account is configured. H1370 is untested|
|**H7129 purifier**|Not supported|A `fan` entity, nightlight and PM2.5 sensor, which follow changes made in the Govee app or on the unit once an account is configured|
|**Fans, Purifiers**|Not supported|Exposed as a Home Assistant `fan` entity. Power always; a speed slider and preset modes where the model's own work-mode metadata reports them; oscillation where the model has it. Speed detection is derived from that metadata rather than a per-SKU list, so untested models are expected to work. Verified against H7111, H7121 and H7124 metadata. H7101 and H7102 (Govee tower fans) were reported working before this fork added the `fan` platform.|Oscillation on the H7105 and H7107, and the display light of the H7124. Both need your Govee account email and password|
|**Air quality monitors**|Not supported|H5140, H5106: CO₂, temperature and humidity sensors where the device reports them. Not hardware tested in this fork.|Not supported|
|**Heaters**|Not supported|Tested with H7130, H7131, H713A, H7135|Not supported|
|**Plugs**|Not supported|Limited — Govee's API for plugs has known bugs|H5086 only: power, energy, voltage, current and power factor, polled every minute|

## My device isn't listed

Govee2MQTT works as a bridge to Govee's APIs — it doesn't contain much
device-specific code. If your device has Wi-Fi and connects to the Govee
Home app, there's a good chance it already works.

If it doesn't, [file an issue](https://github.com/fleshinachair/govee2mqtt-revived/issues)
with your device SKU and we can investigate.
