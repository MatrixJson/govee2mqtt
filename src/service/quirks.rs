use crate::ble::ZoneToggle;
use crate::platform_api::DeviceType;
use crate::temperature::TemperatureUnits;
use once_cell::sync::Lazy;
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

/// Measured on the H607C, H60B0 and H60B2: a colour sent about a second
/// after the LAN power-on is accepted every time (revived#11).
const POWER_ON_COLOUR_SETTLE: Duration = Duration::from_millis(1000);

#[allow(unused)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HumidityUnits {
    RelativePercent,
    RelativePercentTimes100,
}

impl HumidityUnits {
    #[allow(clippy::wrong_self_convention)]
    pub fn from_reading_to_relative_percent(&self, value: f64) -> f64 {
        match self {
            Self::RelativePercent => value,
            Self::RelativePercentTimes100 => value / 100.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum LocalSegmentProtocol {
    /// Govee Glide Hexa (H6061/H6066) `ptReal` 20-byte frames:
    /// RGB bitmask at bytes 9..=10, brightness bitmask at bytes 5..=6.
    HexaPtReal,
    /// Common RGBIC 16-segment `ptReal` 20-byte frames (hardware-verified on
    /// H2800): RGB bitmask at bytes 12..=13, brightness bitmask at bytes 5..=6.
    RgbicPtReal,
    /// Govee permanent outdoor lights (H706A/B/C) `ptReal` frames with a
    /// little-endian group bitmask: colour `33 05 15 01 RGB .. <4-byte mask>`,
    /// brightness `33 05 15 02 <pct> <3-byte mask>`, real white
    /// `33 05 15 01 00 00 00 <K> <white point> <3-byte mask>`. Each group is
    /// five lights; the group count follows the installed length.
    GroupMaskPtReal,
}

impl LocalSegmentProtocol {
    /// Returns the 16-segment RGB frame layout for protocols that use the
    /// 2-byte segment bitmask (`HexaPtReal` and `RgbicPtReal`), or `None` for
    /// group-based protocols such as `GroupMaskPtReal`.
    pub fn segment_rgb_layout(self) -> Option<crate::ble::SegmentRgbLayout> {
        match self {
            Self::HexaPtReal => Some(crate::ble::SegmentRgbLayout::Hexa),
            Self::RgbicPtReal => Some(crate::ble::SegmentRgbLayout::Rgbic),
            Self::GroupMaskPtReal => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneLightKind {
    /// A colour group: `color` commands, no colour temperature
    Rgb,
    /// A white group: `color_temp` commands, clamped to this range
    White {
        min_kelvin: u32,
        max_kelvin: u32,
        /// The colour the device reports for the group at each colour
        /// temperature, which is how its kelvin is read back. Empty where
        /// it has not been measured.
        reported_colours: &'static [(u32, [u8; 3])],
    },
}

/// The kelvin whose reported colour is nearest to `colour`, if it is close:
/// a colour far from every white means the group shows something else
pub fn kelvin_from_reported_colour(table: &[(u32, [u8; 3])], colour: [u8; 3]) -> Option<u32> {
    let distance = |known: &[u8; 3]| -> u32 {
        known
            .iter()
            .zip(colour)
            .map(|(a, b)| u32::from(a.abs_diff(b)).pow(2))
            .sum()
    };
    table
        .iter()
        .min_by_key(|(_, known)| distance(known))
        .filter(|(_, known)| distance(known) <= 48)
        .map(|(kelvin, _)| *kelvin)
}

/// What the H2800 reports for its desk (segment position 16) at each colour
/// temperature: measured over LAN in 100 K steps (BLE 1.00.21, Wi-Fi 1.01.14)
pub const H2800_DESK_WHITES: &[(u32, [u8; 3])] = &crate::segment_frames::GOVEE_WHITES;

/// One zone light of a device: a group of segment positions shown as one
/// light in Home Assistant.
///
/// The table describes the layout only. The frames are the group-mask
/// `ptReal` frames and the status codec is the H2800's `aa a5` one. A device
/// whose frames or status differ needs its own codec first, and its behaviour
/// has to be measured on hardware before it gets an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneLightSpec {
    /// Last part of the topic and of the `unique_id`: `ambient`, `wall`, `desk`
    pub slug: &'static str,
    /// Entity name: `Ambient Light`
    pub name: &'static str,
    /// Segment positions `first..end`
    pub first: u32,
    pub end: u32,
    pub kind: ZoneLightKind,
    /// The zone's own on/off switch
    pub toggle: ZoneToggle,
}

impl ZoneLightSpec {
    pub fn positions(&self) -> std::ops::Range<u32> {
        self.first..self.end
    }
}

/// Measured on hardware: the H2800's three light sources
pub const H2800_ZONE_LIGHTS: &[ZoneLightSpec] = &[
    ZoneLightSpec {
        slug: "ambient",
        name: "Ambient Light",
        first: 0,
        end: 8,
        kind: ZoneLightKind::Rgb,
        toggle: ZoneToggle::Ambient,
    },
    ZoneLightSpec {
        slug: "wall",
        name: "Wall Light",
        first: 8,
        end: 16,
        kind: ZoneLightKind::Rgb,
        toggle: ZoneToggle::WallWash,
    },
    ZoneLightSpec {
        slug: "desk",
        name: "Desk Light",
        first: 16,
        end: 17,
        kind: ZoneLightKind::White {
            min_kelvin: 2700,
            max_kelvin: 6500,
            reported_colours: H2800_DESK_WHITES,
        },
        toggle: ZoneToggle::Desk,
    },
];

#[derive(Clone, Debug)]
pub struct Quirk {
    pub sku: Cow<'static, str>,
    pub icon: Cow<'static, str>,
    pub supports_rgb: bool,
    pub supports_brightness: bool,
    pub color_temp_range: Option<(u32, u32)>,
    pub avoid_platform_api: bool,
    pub ble_only: bool,
    pub lan_api_capable: bool,
    pub local_segment_protocol: Option<LocalSegmentProtocol>,
    pub default_segment_count: Option<u32>,
    /// Used instead of the segment count Govee reports, for a model where
    /// that count is known to be wrong. The `segment_counts` setting still
    /// wins over it.
    pub segment_count_override: Option<u32>,
    /// See `known_wide_segments_from`
    pub wide_segments_from: Option<u32>,
    pub device_type: DeviceType,
    pub platform_temperature_sensor_units: Option<TemperatureUnits>,
    pub platform_humidity_sensor_units: Option<HumidityUnits>,
    /// If true, we can correctly parse all appropriate
    /// packets from the MQTT subscription and apply
    /// their state.
    pub iot_api_supported: bool,
    pub show_as_preset_buttons: Option<&'static [&'static str]>,
    /// If true, the device reports electrical readings via IoT,
    /// but only when asked, so we poll it more often
    pub energy_monitoring: bool,
    /// If true, the device applies brightness, colour and effect commands
    /// while staying switched off, so it has to be switched on as well
    pub explicit_power_on: bool,
    /// With `explicit_power_on`, over the LAN: the brightness goes before the
    /// power-on for a brightness alone and for a fade too, not only with a
    /// scene, as the light would flash at its previous brightness. Only for
    /// models known to report a new brightness while off: the power-on waits
    /// for that, up to five seconds
    /// (fleshinachair/govee2mqtt-revived#75).
    pub brightness_before_power_on: bool,
    /// Over the LAN, a lamp that was off and whose last mode was a music
    /// mode or a scene wakes up resuming that mode and drops a colour or
    /// colour temperature that arrives in the same burst as the power-on
    /// (fleshinachair/govee2mqtt-revived#11). When set, a command that
    /// carries a colour for a lamp believed to be off sends the power-on
    /// first and waits this long before the colour frame.
    pub power_on_colour_settle: Option<Duration>,
    /// If true, the device exposes 3-zone (`0x36`) and gradient (`0xa3` /
    /// `0x05 0x15`) toggles over local LAN `ptReal` and AWS IoT `ptReal`,
    /// falling back to the Platform API when LAN is absent and IoT is
    /// unavailable or disabled via `GOVEE_NO_IOT_CONTROL`.
    pub zone_toggles: bool,
    /// If true, the device exposes hardware settings over `ptReal`
    /// (power-off memory `0x41`, ambient calibration `0x4b`, button
    /// indicator `0x48`, and mmWave radar `0x47`).
    pub hardware_settings: bool,
    /// The device is shown as one light per entry, built on its local
    /// segments and 3-zone toggles. Empty for a device without zone lights.
    pub zone_lights: &'static [ZoneLightSpec],
    /// If true, an ordinary scene is sent over LAN first when the device is
    /// reachable there, with the Platform API as the fallback. Only for
    /// models whose LAN scene frames have been checked on hardware.
    pub scenes_over_lan_first: bool,
}

impl Quirk {
    pub fn device<SKU: Into<Cow<'static, str>>>(
        sku: SKU,
        device_type: DeviceType,
        icon: &'static str,
    ) -> Self {
        Self {
            sku: sku.into(),
            supports_rgb: false,
            supports_brightness: false,
            color_temp_range: None,
            avoid_platform_api: false,
            ble_only: false,
            icon: icon.into(),
            lan_api_capable: false,
            local_segment_protocol: None,
            default_segment_count: None,
            segment_count_override: None,
            wide_segments_from: None,
            device_type,
            platform_temperature_sensor_units: None,
            platform_humidity_sensor_units: None,
            iot_api_supported: false,
            show_as_preset_buttons: None,
            energy_monitoring: false,
            explicit_power_on: false,
            brightness_before_power_on: false,
            power_on_colour_settle: None,
            zone_toggles: false,
            hardware_settings: false,
            zone_lights: &[],
            scenes_over_lan_first: false,
        }
    }

    pub fn light<SKU: Into<Cow<'static, str>>>(sku: SKU, icon: &'static str) -> Self {
        Self::device(sku, DeviceType::Light, icon)
            .with_rgb()
            .with_brightness()
            .with_color_temp()
            .with_iot_api_support(true)
    }

    pub fn ice_maker<SKU: Into<Cow<'static, str>>>(sku: SKU) -> Self {
        Self::device(sku, DeviceType::IceMaker, "mdi:snowflake")
    }

    pub fn space_heater<SKU: Into<Cow<'static, str>>>(sku: SKU) -> Self {
        Self::device(sku, DeviceType::Heater, "mdi:heat-wave")
    }

    pub fn humidifier<SKU: Into<Cow<'static, str>>>(sku: SKU) -> Self {
        Self::device(sku, DeviceType::Humidifier, "mdi:air-humidifier")
    }

    pub fn thermometer<SKU: Into<Cow<'static, str>>>(sku: SKU) -> Self {
        Self::device(sku, DeviceType::Thermometer, "mdi:thermometer")
    }

    pub fn air_quality_monitor<SKU: Into<Cow<'static, str>>>(sku: SKU) -> Self {
        Self::device(sku, DeviceType::AirQualityMonitor, "mdi:molecule-co2")
    }

    pub fn with_rgb(mut self) -> Self {
        self.supports_rgb = true;
        self
    }

    pub fn with_brightness(mut self) -> Self {
        self.supports_brightness = true;
        self
    }

    pub fn with_platform_temperature_sensor_units(mut self, units: TemperatureUnits) -> Self {
        self.platform_temperature_sensor_units = Some(units);
        self
    }

    pub fn with_platform_humidity_sensor_units(mut self, units: HumidityUnits) -> Self {
        self.platform_humidity_sensor_units = Some(units);
        self
    }

    pub fn with_iot_api_support(mut self, supported: bool) -> Self {
        self.iot_api_supported = supported;
        self
    }

    pub fn with_color_temp(mut self) -> Self {
        self.color_temp_range = Some(DEFAULT_COLOR_TEMP_RANGE);
        self
    }

    pub fn with_color_temp_range(mut self, min: u32, max: u32) -> Self {
        self.color_temp_range = Some((min, max));
        self
    }

    pub fn with_lan_api(mut self) -> Self {
        self.lan_api_capable = true;
        self
    }

    pub fn with_local_segments(
        mut self,
        protocol: LocalSegmentProtocol,
        default_segment_count: u32,
    ) -> Self {
        self.local_segment_protocol = Some(protocol);
        self.default_segment_count = Some(default_segment_count);
        self
    }

    pub fn with_segment_count_override(mut self, segment_count: u32) -> Self {
        self.segment_count_override = Some(segment_count);
        self
    }

    pub fn with_wide_segments_from(mut self, segment: u32) -> Self {
        self.wide_segments_from = Some(segment);
        self
    }

    pub fn with_show_as_preset_modes(mut self, modes: &'static [&'static str]) -> Self {
        self.show_as_preset_buttons.replace(modes);
        self
    }

    pub fn with_broken_platform(mut self) -> Self {
        self.avoid_platform_api = true;
        self
    }

    pub fn with_ble_only(mut self, ble_only: bool) -> Self {
        self.ble_only = ble_only;
        self
    }

    pub fn with_energy_monitoring(mut self) -> Self {
        self.energy_monitoring = true;
        self
    }

    pub fn with_explicit_power_on(mut self) -> Self {
        self.explicit_power_on = true;
        self
    }

    pub fn with_brightness_before_power_on(mut self) -> Self {
        self.brightness_before_power_on = true;
        self
    }

    pub fn with_power_on_colour_settle(mut self, settle: Duration) -> Self {
        self.power_on_colour_settle = Some(settle);
        self
    }

    pub fn with_zone_toggles(mut self) -> Self {
        self.zone_toggles = true;
        self
    }

    pub fn with_hardware_settings(mut self) -> Self {
        self.hardware_settings = true;
        self
    }

    pub fn with_scenes_over_lan_first(mut self) -> Self {
        self.scenes_over_lan_first = true;
        self
    }

    pub fn with_zone_lights(mut self, zones: &'static [ZoneLightSpec]) -> Self {
        self.zone_lights = zones;
        self
    }

    pub fn lan_api_capable_light(sku: &'static str, icon: &'static str) -> Self {
        Self::light(sku, icon).with_lan_api()
    }

    pub fn should_show_mode_as_preset(&self, mode: &str) -> bool {
        self.show_as_preset_buttons
            .as_ref()
            .map(|modes| modes.contains(&mode))
            .unwrap_or(false)
    }
}

static QUIRKS: Lazy<HashMap<String, Quirk>> = Lazy::new(load_quirks);

/// The color temperature range assumed for lights when nothing more
/// specific is known about the device.
pub const DEFAULT_COLOR_TEMP_RANGE: (u32, u32) = (2000, 9000);

const STRIP: &str = "mdi:led-strip-variant";
const STRIP_ALT: &str = "mdi:led-strip";
const FLOOD: &str = "mdi:light-flood-down";
const STRING: &str = "mdi:string-lights";
pub const BULB: &str = "mdi:lightbulb";
const FLOOR_LAMP: &str = "mdi:floor-lamp";
const TV_BACK: &str = "mdi:television-ambient-light";
const DESK: &str = "mdi:desk-lamp";
const HEX: &str = "mdi:hexagon-multiple";
const TRIANGLE: &str = "mdi:triangle";
const CEILING: &str = "mdi:ceiling-light";
const NIGHTLIGHT: &str = "mdi:lightbulb-night";
const WALL_SCONCE: &str = "mdi:wall-sconce";
const OUTDOOR_LAMP: &str = "mdi:outdoor-lamp";
const SPOTLIGHT: &str = "mdi:lightbulb-spot";

/// SKUs of Envisual/DreamView TV backlights whose camera "video" / screen-sync
/// mode is driven by a raw frame rather than an enumerable Platform-API
/// capability. These devices get an extra "Video Mode" switch. Only SKUs whose
/// frame has been captured and confirmed on hardware belong here.
const VIDEO_MODE_SKUS: &[&str] = &["H605C", "H6054", "H6098"];

/// True if this SKU should expose a camera "Video Mode" switch (see
/// [`VIDEO_MODE_SKUS`]).
pub fn sku_supports_video_mode(sku: &str) -> bool {
    VIDEO_MODE_SKUS.contains(&sku)
}

/// TV backlights that get a select for how they follow the screen (movie or
/// game, part of the picture or all of it), from a list of frames that is not
/// confirmed on a lamp here
const SCREEN_SYNC_SKUS: &[&str] = &["H6099"];

/// True if this SKU gets the screen sync select (see [`SCREEN_SYNC_SKUS`])
pub fn sku_has_screen_sync_modes(sku: &str) -> bool {
    SCREEN_SYNC_SKUS.contains(&sku)
}

fn load_quirks() -> HashMap<String, Quirk> {
    quirk_table()
        .into_iter()
        .map(|quirk| (quirk.sku.to_string(), quirk))
        .collect()
}

/// One entry per model: a second one would silently replace the first
fn quirk_table() -> Vec<Quirk> {
    vec![
        // Ceiling fan with a main light and an uplight ring. The Platform API
        // answers "" for the state of the fan and of both lights, which it
        // reports over AWS IoT instead (see `CEILING_FAN_SKUS`). The range is
        // from its metadata. It keeps the icon it had without an entry here.
        // The H1370 has none, as an entry would send its commands over AWS IoT
        // and nobody has tried that on one.
        Quirk::lan_api_capable_light("H1310", BULB).with_color_temp_range(2700, 6500),
        // H60A1 Govee Ceiling Light has a color temperature range of 2200K - 6500K
        // Without this quirk, the LAN API fallback reports (2000, 9000) which causes issues
        // <https://github.com/wez/govee2mqtt/pull/502>
        Quirk::lan_api_capable_light("H60A1", CEILING).with_color_temp_range(2200, 6500),
        // Color temperature is more restrictive than the fallback range
        // <https://github.com/wez/govee2mqtt/issues/511>
        Quirk::lan_api_capable_light("H6022", BULB).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H6020", DESK).with_color_temp_range(2700, 6500),
        // The H60A6 ceiling light clamps colour temperature to 2700K - 6500K.
        // With the LAN fallback range (2000, 9000), a request outside that is
        // never confirmed, so its state is only published after the 5 s
        // confirmation deadline. Otherwise the same as the LAN fallback.
        Quirk::lan_api_capable_light("H60A6", BULB).with_color_temp_range(2700, 6500),
        // The Platform API lists only power, brightness and scenes for the
        // H7073, but its AWS IoT status carries a colour, and a tester drove
        // the colour over IoT (lasswellt/govee-homeassistant, issue 240).
        // Colour temperature is left out: Govee lists none and no range is
        // known.
        Quirk::device("H7073", DeviceType::Light, BULB)
            .with_rgb()
            .with_brightness()
            .with_iot_api_support(true),
        // At the time of writing, the metadata
        // returned by Govee is completely bogus for this
        // device
        // <https://github.com/wez/govee2mqtt/issues/15>
        Quirk::light("H6141", STRIP).with_broken_platform(),
        // <https://github.com/wez/govee2mqtt/issues/152>
        Quirk::light("H6003", BULB).with_broken_platform(),
        // <https://github.com/wez/govee2mqtt/issues/40#issuecomment-1889726710>
        // indicates that this one doesn't work like the others with IoT
        Quirk::light("H6121", STRIP).with_iot_api_support(false),
        // <https://github.com/wez/govee2mqtt/issues/40>
        Quirk::light("H6154", STRIP).with_iot_api_support(false),
        // <https://github.com/wez/govee2mqtt/issues/49>
        Quirk::light("H6176", STRIP).with_iot_api_support(false),
        // Envisual TV Backlight T2: no LAN API. Without a quirk the IoT API is
        // never used and on/off goes via the much slower Platform API.
        Quirk::light("H605C", TV_BACK),
        // Flow Pro TV light bars: no LAN API. The Platform API answers a colour
        // or colour temperature command with "success" and does not apply it,
        // so they go over the IoT API, as the app's do.
        // <https://github.com/wez/govee2mqtt/issues/403>
        Quirk::light("H6054", BULB),
        // No LAN API. Without a quirk the IoT API is never used, and commands
        // go over the slow, rate limited Platform API.
        // <https://github.com/wez/govee2mqtt/issues/621>
        Quirk::light("H6006", BULB),
        Quirk::light("H600D", BULB),
        Quirk::light("H601B", BULB),
        // The same, reported by an owner running these bulbs and strips
        Quirk::light("H6004", BULB).with_color_temp_range(2700, 6500),
        Quirk::light("H6008", BULB),
        Quirk::light("H6009", BULB),
        Quirk::light("H612B", STRIP).with_color_temp_range(2700, 6500),
        // DreamView G1 Pro: commands over the Platform API are sometimes lost.
        // <https://github.com/wez/govee2mqtt/issues/740>
        Quirk::light("H604A", TV_BACK),
        // Not described by the Platform API, so without a quirk it has no type
        // and gets no entities. <https://github.com/wez/govee2mqtt/issues/191>
        Quirk::light("H600A", BULB),
        // As above. <https://github.com/wez/govee2mqtt/issues/515>
        Quirk::lan_api_capable_light("H61E6", STRIP),
        // <https://github.com/wez/govee2mqtt/issues/605>
        Quirk::lan_api_capable_light("H6039", WALL_SCONCE).with_color_temp_range(2700, 6500),
        // Not returned by the Platform API, so without a quirk it has no type
        // and gets no entities. <https://github.com/wez/govee2mqtt/issues/577>
        Quirk::lan_api_capable_light("H616D", STRIP),
        // Platform API probably shouldn't return this device (I suppose,
        // aside from letting us find out its name), and we need to know
        // that it is definitely BLE-only
        // <https://github.com/wez/govee2mqtt/issues/92>
        Quirk::light("H6102", STRIP)
            .with_broken_platform()
            .with_ble_only(true),
        // Another BLE-only device <https://github.com/wez/govee2mqtt/issues/77>
        Quirk::light("H6053", STRIP)
            .with_broken_platform()
            .with_ble_only(true),
        Quirk::light("H617C", STRIP)
            .with_broken_platform()
            .with_ble_only(true),
        Quirk::light("H617E", STRIP)
            .with_broken_platform()
            .with_ble_only(true),
        Quirk::light("H617F", STRIP)
            .with_broken_platform()
            .with_ble_only(true),
        Quirk::light("H6119", STRIP)
            .with_broken_platform()
            .with_ble_only(true),
        // Humidifer with mangled platform API data
        Quirk::humidifier("H7160")
            .with_broken_platform()
            .with_iot_api_support(true)
            .with_rgb()
            .with_brightness(),
        Quirk::space_heater("H7130")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        Quirk::space_heater("H7131")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_show_as_preset_modes(&["gearMode"])
            .with_rgb()
            .with_brightness(),
        Quirk::space_heater("H713A")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        Quirk::space_heater("H713B")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        // Reports Fahrenheit without saying so, like its siblings
        // <https://github.com/wez/govee2mqtt/issues/136>
        // <https://github.com/wez/govee2mqtt/issues/307>
        Quirk::space_heater("H713C")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        Quirk::space_heater("H7132")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        Quirk::space_heater("H7133")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_show_as_preset_modes(&["gearMode"])
            .with_rgb()
            .with_brightness(),
        Quirk::space_heater("H7134")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_show_as_preset_modes(&["gearMode"])
            .with_color_temp()
            .with_brightness(),
        Quirk::space_heater("H7135")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        // GoveeLife Smart Rice Cooker Pro. Only the undocumented account
        // API returns this device; Govee's documented Platform API does
        // not list H7180, so there is no capability metadata to map
        // controls from. Registering its identity stops the "Unknown
        // device type. Cannot map to Home Assistant." warning and the
        // default-to-Light fallback; `DeviceType::Other` also opts it out
        // of Platform API polling, which cannot work for this device.
        // No write controls are declared: the command direction has
        // never been captured. Read-only program/set-temperature
        // sensors are decoded from the device's account-topic reports
        // (see the rice cooker codecs in ble.rs). `iot_api_supported`
        // stays false: several report families are still undecoded,
        // and passive ingestion works without the flag.
        // Evidence: <https://github.com/wez/govee2mqtt/issues/173>, and
        // the captured account API entry in
        // <https://github.com/homebridge-plugins/homebridge-govee/issues/684>.
        Quirk::device(
            "H7180",
            DeviceType::Other("devices.types.rice_cooker".to_string()),
            "mdi:rice",
        ),
        // <https://github.com/wez/govee2mqtt/issues/343>
        Quirk::ice_maker("H7172").with_iot_api_support(false),
        Quirk::thermometer("H5051")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_platform_humidity_sensor_units(HumidityUnits::RelativePercent),
        Quirk::thermometer("H5100")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_platform_humidity_sensor_units(HumidityUnits::RelativePercent),
        Quirk::thermometer("H5103")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_platform_humidity_sensor_units(HumidityUnits::RelativePercent),
        Quirk::thermometer("H5179")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_platform_humidity_sensor_units(HumidityUnits::RelativePercent),
        // <https://github.com/wez/govee2mqtt/issues/634>
        Quirk::air_quality_monitor("H5140")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_platform_humidity_sensor_units(HumidityUnits::RelativePercent)
            .with_iot_api_support(true),
        // <https://github.com/wez/govee2mqtt/issues/561>
        // The H5106 is primarily a BLE device, but it answers on the Platform
        // API. Do not mark it ble_only: no entities would be created.
        Quirk::air_quality_monitor("H5106")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_platform_humidity_sensor_units(HumidityUnits::RelativePercent)
            .with_iot_api_support(true),
        Quirk::device("H5086", DeviceType::Socket, "mdi:power-socket-us").with_energy_monitoring(),
        Quirk::device("H7170", DeviceType::Kettle, "mdi:kettle")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit),
        Quirk::device("H7171", DeviceType::Kettle, "mdi:kettle")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_show_as_preset_modes(&["M1", "M2", "M3", "M4"]),
        Quirk::device("H7173", DeviceType::Kettle, "mdi:kettle")
            .with_platform_temperature_sensor_units(TemperatureUnits::Fahrenheit)
            .with_show_as_preset_modes(&["Tea", "Coffee", "DIY"]),
        // Govee Smart Monitor Light Bar (H2800): hardware-verified LAN API,
        // 2700-6500K color temperature range, 16 local RGBIC segments,
        // 3-zone/gradient toggles, and hardware settings over local ptReal
        // (FW BLE 1.00.21 / Wi-Fi 1.01.14;
        // fleshinachair/govee2mqtt-revived#9,
        // fleshinachair/govee2mqtt-revived#15).
        Quirk::lan_api_capable_light("H2800", DESK)
            .with_color_temp_range(2700, 6500)
            .with_local_segments(LocalSegmentProtocol::RgbicPtReal, 16)
            .with_zone_toggles()
            .with_hardware_settings()
            .with_zone_lights(H2800_ZONE_LIGHTS)
            // Over LAN a scene shows in about a second, and the lamp then
            // reports its own code, which names it again after a power cycle
            .with_scenes_over_lan_first(),
        // Lights from the list of LAN API enabled devices
        // at <https://app-h5.govee.com/user-manual/wlan-guide>
        Quirk::lan_api_capable_light("H6072", FLOOR_LAMP),
        Quirk::lan_api_capable_light("H619B", STRIP),
        Quirk::lan_api_capable_light("H619C", STRIP)
            .with_explicit_power_on()
            .with_brightness_before_power_on(),
        Quirk::lan_api_capable_light("H619Z", STRIP),
        Quirk::lan_api_capable_light("H7060", FLOOD),
        Quirk::lan_api_capable_light("H6046", TV_BACK),
        Quirk::lan_api_capable_light("H6047", TV_BACK),
        Quirk::lan_api_capable_light("H6051", DESK),
        Quirk::lan_api_capable_light("H6056", STRIP_ALT),
        Quirk::lan_api_capable_light("H6059", NIGHTLIGHT),
        Quirk::lan_api_capable_light("H6061", HEX)
            .with_local_segments(LocalSegmentProtocol::HexaPtReal, 10),
        Quirk::lan_api_capable_light("H6062", STRIP),
        Quirk::lan_api_capable_light("H6065", STRIP),
        // Same Glide Hexa protocol as H6061; not yet hardware-verified
        Quirk::lan_api_capable_light("H6066", HEX)
            .with_local_segments(LocalSegmentProtocol::HexaPtReal, 10),
        Quirk::lan_api_capable_light("H6067", TRIANGLE),
        Quirk::lan_api_capable_light("H6073", FLOOR_LAMP),
        // Over the Platform API this lamp took scenes without playing them, and
        // over the LAN it played them at once (Wi-Fi 1.00.34, BLE 1.04.11;
        // fleshinachair/govee2mqtt-revived#91)
        Quirk::lan_api_capable_light("H6076", FLOOR_LAMP).with_scenes_over_lan_first(),
        Quirk::lan_api_capable_light("H6078", FLOOR_LAMP),
        Quirk::lan_api_capable_light("H6087", WALL_SCONCE),
        // Woken over the LAN with a colour in the same burst, these resume
        // their last music mode or scene and drop the colour; the same
        // colour a second later is accepted (fleshinachair/govee2mqtt-revived#11)
        Quirk::lan_api_capable_light("H60B0", FLOOR_LAMP)
            .with_color_temp_range(2700, 6500)
            .with_power_on_colour_settle(POWER_ON_COLOUR_SETTLE),
        Quirk::lan_api_capable_light("H60B2", FLOOR_LAMP)
            .with_color_temp_range(2700, 6500)
            .with_power_on_colour_settle(POWER_ON_COLOUR_SETTLE),
        Quirk::lan_api_capable_light("H610A", STRIP),
        Quirk::lan_api_capable_light("H610B", STRIP),
        Quirk::lan_api_capable_light("H6117", STRIP),
        // Its Platform API metadata was once completely bogus
        // (<https://github.com/wez/govee2mqtt/issues/14#issuecomment-1880050091>).
        // An entry that said so was always replaced by this one, so the
        // Platform API has been used all along. That stays until an owner can
        // say whether it still is.
        Quirk::lan_api_capable_light("H6159", STRIP),
        Quirk::lan_api_capable_light("H615E", STRIP),
        Quirk::lan_api_capable_light("H6163", STRIP),
        Quirk::lan_api_capable_light("H6168", TV_BACK),
        Quirk::lan_api_capable_light("H6172", STRIP),
        Quirk::lan_api_capable_light("H6173", STRIP),
        Quirk::lan_api_capable_light("H618A", STRIP),
        Quirk::lan_api_capable_light("H618C", STRIP),
        Quirk::lan_api_capable_light("H618E", STRIP),
        Quirk::lan_api_capable_light("H618F", STRIP),
        Quirk::lan_api_capable_light("H619A", STRIP)
            .with_explicit_power_on()
            .with_brightness_before_power_on(),
        Quirk::lan_api_capable_light("H619D", STRIP),
        Quirk::lan_api_capable_light("H619E", STRIP),
        Quirk::lan_api_capable_light("H61A0", STRIP),
        Quirk::lan_api_capable_light("H61A1", STRIP),
        // 15 segments on the 5 m rope. Colour and brightness checked on the lamp
        // over the LAN (BLE 2.07.01, Wi-Fi 2.06.02): each segment changed its
        // power draw, and bits 15 and 16 did nothing.
        Quirk::lan_api_capable_light("H61A2", STRIP)
            .with_local_segments(LocalSegmentProtocol::RgbicPtReal, 15),
        Quirk::lan_api_capable_light("H61A3", STRIP),
        Quirk::lan_api_capable_light("H61A5", STRIP),
        Quirk::lan_api_capable_light("H61A8", STRIP),
        Quirk::lan_api_capable_light("H61A9", STRIP),
        Quirk::lan_api_capable_light("H61B2", TV_BACK),
        Quirk::lan_api_capable_light("H61E1", STRIP),
        Quirk::lan_api_capable_light("H7012", STRING),
        Quirk::lan_api_capable_light("H7013", STRING),
        Quirk::lan_api_capable_light("H7021", STRING),
        Quirk::lan_api_capable_light("H7025", STRING).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H7028", STRING),
        Quirk::lan_api_capable_light("H7041", STRING),
        Quirk::lan_api_capable_light("H7042", STRING),
        Quirk::lan_api_capable_light("H7050", BULB),
        Quirk::lan_api_capable_light("H7051", BULB),
        Quirk::lan_api_capable_light("H7052", STRING),
        Quirk::lan_api_capable_light("H7055", BULB),
        Quirk::lan_api_capable_light("H705A", OUTDOOR_LAMP),
        Quirk::lan_api_capable_light("H705B", OUTDOOR_LAMP),
        Quirk::lan_api_capable_light("H7061", FLOOD),
        Quirk::lan_api_capable_light("H7062", FLOOD),
        Quirk::lan_api_capable_light("H7065", SPOTLIGHT),
        // Seen answering on the LAN in logs attached to wez/govee2mqtt issues.
        // A narrower colour range is given where those logs showed the Platform
        // API reporting it, so that LAN-only setups do not exceed it.
        Quirk::lan_api_capable_light("H6038", WALL_SCONCE).with_color_temp_range(2700, 6500),
        // One owner's two lamps have no LAN Control switch and ignore commands over
        // AWS IoT. The publish still succeeds, so the Platform API was never
        // tried. LAN is still used first where the lamp has it.
        Quirk::lan_api_capable_light("H6052", DESK).with_iot_api_support(false),
        Quirk::lan_api_capable_light("H6063", WALL_SCONCE),
        // fleshinachair/govee2mqtt-revived#70: the lamp has 14 segments, and
        // reports them in four pages; the Platform API says 16. It takes
        // segment colours over the LAN, going by its owner and its own report.
        Quirk::lan_api_capable_light("H6079", FLOOR_LAMP)
            .with_local_segments(LocalSegmentProtocol::RgbicPtReal, 14)
            .with_segment_count_override(14),
        // See H60B0: same power-on behaviour (revived#11)
        Quirk::lan_api_capable_light("H607C", FLOOR_LAMP)
            .with_color_temp_range(2200, 6500)
            .with_power_on_colour_settle(POWER_ON_COLOUR_SETTLE),
        Quirk::lan_api_capable_light("H6088", WALL_SCONCE),
        Quirk::lan_api_capable_light("H608D", STRING),
        Quirk::lan_api_capable_light("H60C1", CEILING).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H612D", STRIP).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H6144", STRIP),
        Quirk::lan_api_capable_light("H6169", TV_BACK),
        Quirk::lan_api_capable_light("H61BE", STRIP),
        // Stays off when only given a brightness or colour. Diagnosed at
        // <https://github.com/jacobmattar-cloud/govee-h61c3-power-on-quirk>,
        // reported under <https://github.com/wez/govee2mqtt/issues/521>
        Quirk::lan_api_capable_light("H61C3", STRIP).with_explicit_power_on(),
        Quirk::lan_api_capable_light("H61D3", STRIP),
        Quirk::lan_api_capable_light("H61D4", STRIP),
        Quirk::lan_api_capable_light("H61E0", STRIP),
        // wez/govee2mqtt#567: the 3 m strip has 12 segments in the Govee app
        // while the Platform API reports more (15 or 16). Two owners; on one
        // strip segments 13-15 did nothing and 1-12 matched the app's.
        Quirk::lan_api_capable_light("H61E5", STRIP)
            .with_color_temp_range(2700, 6500)
            .with_segment_count_override(12),
        Quirk::lan_api_capable_light("H61F2", STRIP).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H61F5", STRIP).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H6811", STRING),
        // wez/govee2mqtt#733: a string of 30 bulbs. Through the Platform API,
        // bulb 17 and up colour the whole string. Its owner in
        // lasswellt/govee-homeassistant#208 reached bulbs 2, 15, 17 and 30 one
        // by one with the app's frame through the account.
        Quirk::lan_api_capable_light("H7026", BULB).with_wide_segments_from(16),
        Quirk::lan_api_capable_light("H7037", STRING),
        Quirk::lan_api_capable_light("H7039", STRING),
        Quirk::lan_api_capable_light("H7053", OUTDOOR_LAMP),
        Quirk::lan_api_capable_light("H7057", FLOOD).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H7058", FLOOD).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H8057", FLOOD).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H705E", OUTDOOR_LAMP).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H7066", SPOTLIGHT),
        Quirk::lan_api_capable_light("H7067", OUTDOOR_LAMP).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H7069", OUTDOOR_LAMP).with_color_temp_range(2700, 6500),
        // Permanent Outdoor Lights Pro. Group count follows the installed
        // length; 18 groups verified on a 90-light H706B.
        Quirk::lan_api_capable_light("H706A", OUTDOOR_LAMP)
            .with_local_segments(LocalSegmentProtocol::GroupMaskPtReal, 18),
        Quirk::lan_api_capable_light("H706B", OUTDOOR_LAMP)
            .with_local_segments(LocalSegmentProtocol::GroupMaskPtReal, 18),
        Quirk::lan_api_capable_light("H706C", OUTDOOR_LAMP)
            .with_local_segments(LocalSegmentProtocol::GroupMaskPtReal, 18),
        Quirk::lan_api_capable_light("H7075", WALL_SCONCE),
        Quirk::lan_api_capable_light("H7087", STRING).with_color_temp_range(2700, 6500),
        Quirk::lan_api_capable_light("H70B1", STRING),
        Quirk::lan_api_capable_light("H70B3", STRING),
        Quirk::lan_api_capable_light("H70C2", STRING),
    ]
}

/// Every model in the table
#[cfg(test)]
pub(crate) fn known_quirks() -> impl Iterator<Item = &'static Quirk> {
    QUIRKS.values()
}

pub fn resolve_quirk(sku: &str) -> Option<&'static Quirk> {
    QUIRKS.get(sku)
}

/// Segment counts for models that have no quirk, as a quirk would also change
/// which way their commands go
const SEGMENT_COUNTS: &[(&str, u32)] = &[
    // An up/down wall light. An owner tried all 15 that Govee reports: the top,
    // the bottom, part of the left side, the rest of both sides, and 11 that
    // did nothing (lasswellt/govee-homeassistant#160)
    ("H7076", 4),
];

/// The same as `Quirk::wide_segments_from`, for models that have no quirk
const WIDE_SEGMENTS_FROM: &[(&str, u32)] = &[
    // Two strands of 15 bulbs. The Platform API accepts a colour for the second
    // strand and does nothing. Its owner reached every bulb with the app's
    // frame through the account (lasswellt/govee-homeassistant#310)
    ("H7038", 15),
];

/// From this segment on, counted from 0, the Platform API is known not to set
/// a segment of this model by itself: it changes the whole light, or nothing.
/// These go out as the app's own frame, see `Device::needs_wide_mask`.
pub fn known_wide_segments_from(sku: &str) -> Option<u32> {
    let listed = || {
        WIDE_SEGMENTS_FROM
            .iter()
            .find(|(model, _)| *model == sku)
            .map(|(_, first)| *first)
    };
    resolve_quirk(sku)
        .and_then(|quirk| quirk.wide_segments_from)
        .or_else(listed)
}

/// The segments a model really has, where Govee is known to report another
/// number
pub fn known_segment_count(sku: &str) -> Option<u32> {
    let listed = || {
        SEGMENT_COUNTS
            .iter()
            .find(|(model, _)| *model == sku)
            .map(|(_, count)| *count)
    };
    resolve_quirk(sku)
        .and_then(|quirk| quirk.segment_count_override)
        .or_else(listed)
}

/// Models and their first and last Wi-Fi firmware on which switching the lamp
/// over the LAN restarts it
const RESTARTS_ON_LAN_POWER: &[(&str, [u32; 3], [u32; 3])] = &[
    // Off leaves it dark for some 20 seconds, then it is back on. For two of
    // the owners in wez/govee2mqtt#747, on does the same. 1.00.41 is fine there,
    // and 1.00.49 fixed it. Brightness and colour are not affected.
    ("H60A6", [1, 0, 42], [1, 0, 48]),
];

/// Whether switching this lamp over the LAN makes it restart, which may leave
/// it on. `firmware` is the Wi-Fi version from its LAN scan reply. An affected
/// model with a version that cannot be read counts as one that does.
pub fn restarts_on_lan_power(sku: &str, firmware: &str) -> bool {
    let Some((_, first, last)) = RESTARTS_ON_LAN_POWER
        .iter()
        .find(|(model, ..)| *model == sku)
    else {
        return false;
    };
    let numbers: Option<Vec<u32>> = firmware
        .trim()
        .split('.')
        .map(|part| part.parse().ok())
        .collect();
    let version = numbers.and_then(|numbers| <[u32; 3]>::try_from(numbers).ok());
    version.is_none_or(|version| (*first..=*last).contains(&version))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn only_the_faulty_firmware_restarts_on_lan_power() {
        for (firmware, restarts) in [
            ("1.00.41", false),
            ("1.00.42", true),
            ("1.00.48", true),
            ("1.00.49", false),
            ("1.01.00", false),
            ("2.00.10", false),
            ("", true),
            ("1.00", true),
            ("beta", true),
        ] {
            assert_eq!(
                restarts_on_lan_power("H60A6", firmware),
                restarts,
                "{firmware}"
            );
        }
        assert!(!restarts_on_lan_power("H60A1", "1.00.48"));
        assert!(!restarts_on_lan_power("H60A1", ""));
    }

    #[test]
    fn no_model_is_listed_twice() {
        let mut seen = std::collections::HashSet::new();
        for quirk in quirk_table() {
            assert!(seen.insert(quirk.sku.clone()), "{} twice", quirk.sku);
        }
    }

    #[test]
    fn narrow_white_range_applies_without_the_platform_api() {
        for sku in ["H60C1", "H61F5", "H705E"] {
            let range = resolve_quirk(sku).and_then(|q| q.color_temp_range);
            assert_eq!(range, Some((2700, 6500)), "{sku}");
        }
    }

    #[test]
    fn lights_confirmed_over_the_lan_carry_their_white_range() {
        // Ranges are what the Platform API declares for each model, checked
        // against daily LAN use on the real lights.
        for (sku, range) in [
            ("H6020", (2700, 6500)),
            ("H607C", (2200, 6500)),
            ("H60B0", (2700, 6500)),
            ("H60B2", (2700, 6500)),
            ("H7025", (2700, 6500)),
            ("H8057", (2700, 6500)),
        ] {
            let quirk = resolve_quirk(sku);
            assert_eq!(quirk.map(|q| q.lan_api_capable), Some(true), "{sku}");
            assert_eq!(quirk.and_then(|q| q.color_temp_range), Some(range), "{sku}");
        }
    }

    #[test]
    fn the_lamps_that_drop_a_colour_on_power_on_get_a_settle_delay() {
        let settle = |sku| resolve_quirk(sku).and_then(|q| q.power_on_colour_settle);
        for sku in ["H607C", "H60B0", "H60B2"] {
            assert_eq!(settle(sku), Some(POWER_ON_COLOUR_SETTLE), "{sku}");
        }
        assert_eq!(settle("H61C3"), None);
        assert_eq!(settle("H7025"), None);
    }

    /// Every zone table in the quirk list is usable as it stands
    #[test]
    fn zone_light_tables_are_well_formed() {
        let mut seen = 0;
        for quirk in QUIRKS.values() {
            let zones = quirk.zone_lights;
            let mut slugs = std::collections::HashSet::new();
            let mut toggles = vec![];
            for zone in zones {
                seen += 1;
                assert!(
                    !toggles.contains(&zone.toggle),
                    "{}: toggle of {} used twice",
                    quirk.sku,
                    zone.slug
                );
                toggles.push(zone.toggle);
                assert!(
                    slugs.insert(zone.slug),
                    "{}: slug {} twice",
                    quirk.sku,
                    zone.slug
                );
                assert!(
                    zone.first < zone.end,
                    "{}: {} is empty",
                    quirk.sku,
                    zone.slug
                );
                assert!(zone.end as usize <= crate::service::device::ZONE_LIGHT_POSITIONS);
                assert!(zone
                    .slug
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_'));
                if let ZoneLightKind::White {
                    min_kelvin,
                    max_kelvin,
                    ..
                } = zone.kind
                {
                    assert!(min_kelvin < max_kelvin);
                }
            }
        }
        assert_eq!(seen, 3, "only the H2800 has zone lights today");
    }

    #[test]
    fn the_h2800_zone_table_is_the_measured_layout() {
        let zones = resolve_quirk("H2800").unwrap().zone_lights;
        let row = |z: &ZoneLightSpec| (z.slug, z.name, z.first, z.end, z.kind, z.toggle);
        assert_eq!(
            zones.iter().map(row).collect::<Vec<_>>(),
            [
                (
                    "ambient",
                    "Ambient Light",
                    0,
                    8,
                    ZoneLightKind::Rgb,
                    ZoneToggle::Ambient
                ),
                (
                    "wall",
                    "Wall Light",
                    8,
                    16,
                    ZoneLightKind::Rgb,
                    ZoneToggle::WallWash
                ),
                (
                    "desk",
                    "Desk Light",
                    16,
                    17,
                    ZoneLightKind::White {
                        min_kelvin: 2700,
                        max_kelvin: 6500,
                        reported_colours: H2800_DESK_WHITES,
                    },
                    ZoneToggle::Desk
                ),
            ]
        );
        assert!(resolve_quirk("H6061").unwrap().zone_lights.is_empty());
    }

    #[test]
    fn a_reported_desk_colour_gives_its_kelvin() {
        let kelvin = |colour| kelvin_from_reported_colour(H2800_DESK_WHITES, colour);
        assert_eq!(kelvin([0xff, 0xd5, 0xa1]), Some(4000));
        assert_eq!(kelvin([0xff, 0xae, 0x54]), Some(2700));
        assert_eq!(kelvin([0xff, 0xf9, 0xfb]), Some(6500));
        // One off on two channels still reads as 3500 K
        assert_eq!(kelvin([0xfe, 0xc9, 0x88]), Some(3500));
        // What the lamp reports at 6300 K, which the app's table has as f7 f7
        assert_eq!(kelvin([0xff, 0xf7, 0xf5]), Some(6300));
        // Not one of the desk's whites
        assert_eq!(kelvin([0xff, 0x00, 0x00]), None);
        assert_eq!(kelvin_from_reported_colour(&[], [0xff, 0xd5, 0xa1]), None);
        // Every step has its own colour
        for pair in H2800_DESK_WHITES.windows(2) {
            assert_ne!(pair[0].1, pair[1].1);
            assert_eq!(kelvin(pair[0].1), Some(pair[0].0));
        }
    }

    #[test]
    fn explicit_power_on_for_h619a_h619c_and_h61c3() {
        let needs = |sku| resolve_quirk(sku).map(|q| q.explicit_power_on);
        assert_eq!(needs("H619A"), Some(true));
        assert_eq!(needs("H619C"), Some(true));
        assert_eq!(needs("H61C3"), Some(true));
        assert_eq!(needs("H61A0"), Some(false));
    }

    #[test]
    fn h60b0_is_a_lan_capable_floor_lamp() {
        let Some(quirk) = resolve_quirk("H60B0") else {
            panic!("H60B0 quirk must be registered");
        };

        assert_eq!(quirk.device_type, DeviceType::Light);
        assert_eq!(quirk.icon.as_ref(), FLOOR_LAMP);
        assert!(quirk.lan_api_capable);
    }

    #[test]
    fn reported_lights_use_the_faster_apis() {
        // wez/govee2mqtt#621, #605, #577
        for (sku, lan) in [
            ("H6006", false),
            ("H600D", false),
            ("H601B", false),
            ("H6004", false),
            ("H6008", false),
            ("H6009", false),
            ("H612B", false),
            ("H6039", true),
            ("H616D", true),
        ] {
            let quirk = resolve_quirk(sku).expect("quirk");
            assert_eq!(quirk.device_type, DeviceType::Light, "{sku}");
            assert!(quirk.iot_api_supported, "{sku}");
            assert_eq!(quirk.lan_api_capable, lan, "{sku}");
        }
    }

    #[test]
    fn more_reported_models_are_recognised() {
        // wez/govee2mqtt#740, #191, #515
        for (sku, lan) in [("H604A", false), ("H600A", false), ("H61E6", true)] {
            let quirk = resolve_quirk(sku).expect("quirk");
            assert_eq!(quirk.device_type, DeviceType::Light, "{sku}");
            assert!(quirk.iot_api_supported, "{sku}");
            assert_eq!(quirk.lan_api_capable, lan, "{sku}");
        }
        // wez/govee2mqtt#136, #307
        let heater = resolve_quirk("H713C").expect("quirk");
        assert_eq!(heater.device_type, DeviceType::Heater);
        assert_eq!(
            heater.platform_temperature_sensor_units,
            Some(TemperatureUnits::Fahrenheit)
        );
    }

    #[test]
    fn air_quality_monitors_are_recognised_and_get_entities() {
        let parsed: DeviceType =
            serde_json::from_str("\"devices.types.air_quality_monitor\"").unwrap();
        assert_eq!(parsed, DeviceType::AirQualityMonitor);

        for sku in ["H5140", "H5106"] {
            let quirk = resolve_quirk(sku).expect("quirk");
            assert_eq!(quirk.device_type, DeviceType::AirQualityMonitor, "{sku}");
            // ble_only would stop any entity from being created
            assert!(!quirk.ble_only, "{sku}");
        }
    }

    #[test]
    fn h7073_gets_colour_over_iot_but_no_colour_temperature() {
        let quirk = resolve_quirk("H7073").expect("H7073 quirk");
        assert_eq!(quirk.device_type, DeviceType::Light);
        assert!(quirk.supports_rgb);
        assert!(quirk.supports_brightness);
        assert!(quirk.iot_api_supported);
        assert_eq!(quirk.color_temp_range, None);
    }

    #[test]
    fn h60a6_is_the_lan_fallback_with_its_real_color_temp_range() {
        let quirk = resolve_quirk("H60A6").expect("H60A6 quirk");
        assert_eq!(quirk.color_temp_range, Some((2700, 6500)));

        // Everything else matches what an unknown LAN light gets
        // (Device::resolve_quirk), so only the range changes.
        let fallback = Quirk::light("H60A6", BULB).with_lan_api();
        assert_eq!(quirk.icon, fallback.icon);
        assert_eq!(quirk.device_type, fallback.device_type);
        assert_eq!(quirk.supports_rgb, fallback.supports_rgb);
        assert_eq!(quirk.supports_brightness, fallback.supports_brightness);
        assert_eq!(quirk.lan_api_capable, fallback.lan_api_capable);
        assert_eq!(quirk.iot_api_supported, fallback.iot_api_supported);
        assert_eq!(quirk.avoid_platform_api, fallback.avoid_platform_api);
        assert_eq!(quirk.ble_only, fallback.ble_only);
        assert_eq!(
            quirk.show_as_preset_buttons,
            fallback.show_as_preset_buttons
        );
    }

    #[test]
    fn h61a2_segments_go_over_the_lan() {
        let quirk = resolve_quirk("H61A2").expect("H61A2 quirk must be registered");
        assert!(quirk.lan_api_capable);
        assert_eq!(
            quirk.local_segment_protocol,
            Some(LocalSegmentProtocol::RgbicPtReal)
        );
        assert_eq!(quirk.default_segment_count, Some(15));
    }

    #[test]
    fn h2800_is_a_lan_capable_monitor_light_bar_with_local_segments() {
        let quirk = resolve_quirk("H2800").expect("H2800 quirk must be registered");
        assert_eq!(quirk.device_type, DeviceType::Light);
        assert_eq!(quirk.icon.as_ref(), DESK);
        assert!(quirk.lan_api_capable);
        assert!(quirk.iot_api_supported);
        assert_eq!(quirk.color_temp_range, Some((2700, 6500)));
        assert_eq!(
            quirk.local_segment_protocol,
            Some(LocalSegmentProtocol::RgbicPtReal)
        );
        assert_eq!(quirk.default_segment_count, Some(16));
        assert!(quirk.zone_toggles);
        assert!(quirk.hardware_settings);
    }

    /// <https://github.com/wez/govee2mqtt/issues/173>: the H7180 is
    /// account-API-only, so its quirk must claim nothing beyond its
    /// identity. Every capability assertion here is deliberate: there
    /// is no public evidence for any control, and a `true` sneaking in
    /// would fabricate one.
    #[test]
    fn h7180_is_a_recognized_rice_cooker_with_no_fabricated_controls() {
        let Some(quirk) = resolve_quirk("H7180") else {
            panic!("H7180 quirk must be registered");
        };

        assert_eq!(
            quirk.device_type,
            DeviceType::Other("devices.types.rice_cooker".to_string())
        );
        assert!(!quirk.supports_rgb);
        assert!(!quirk.supports_brightness);
        assert!(quirk.color_temp_range.is_none());
        assert!(!quirk.lan_api_capable);
        assert!(!quirk.ble_only);
        assert!(!quirk.iot_api_supported);
        assert!(quirk.show_as_preset_buttons.is_none());
    }

    #[test]
    fn h6052_is_controlled_over_lan_or_the_platform_api_but_not_iot() {
        let quirk = resolve_quirk("H6052").expect("H6052 quirk");
        assert_eq!(quirk.device_type, DeviceType::Light);
        assert!(quirk.lan_api_capable);
        assert!(!quirk.iot_api_supported);
        // The fallback when there is no LAN
        assert!(!quirk.avoid_platform_api);
    }

    #[test]
    fn h6054_is_controlled_over_iot() {
        // wez/govee2mqtt#403: the Platform API accepts its colour and drops it
        let quirk = resolve_quirk("H6054").expect("H6054 quirk");
        assert!(quirk.iot_api_supported);
        assert!(quirk.supports_rgb);
        assert!(!quirk.lan_api_capable);
    }

    #[test]
    fn video_mode_skus_include_h6054_and_h6098() {
        assert!(sku_supports_video_mode("H605C"));
        assert!(sku_supports_video_mode("H6054"));
        assert!(sku_supports_video_mode("H6098"));
        assert!(!sku_supports_video_mode("H6001"));
    }
}
