use crate::ble::{
    ButtonIndicatorConfig, H2800RadarConfig, LightModeReport, NotifyElementState,
    NotifyEnergyMonitoring, NotifyFanState, NotifyFloorLampLights,
    NotifyHumidifierNightlightParams, NotifyKettleBaseStatus, NotifyKettleHeatingState,
    NotifyKettleKeepWarm, NotifyOscillation, NotifyRiceCookerProgramParams, NotifySegmentColors,
    NotifyTankWater, NotifyZoneState, SegmentColor, SegmentRgbLayout, ZoneToggle, CEILING_FAN_SKUS,
    GRADIENT_TOGGLE_INSTANCE,
};
use crate::commands::serve::POLL_INTERVAL;
use crate::frame_switches::OSCILLATION_INSTANCE;
use crate::lamp_painting::{VibrantSlot, DEFAULT_SLOTS, VIBRANT_SLOTS};
use crate::lamp_parts::PartState;
use crate::lan_api::{DeviceColor, DeviceStatus as LanDeviceStatus, LanDevice};
use crate::light_bars::{LightBar, LitBars};
use crate::music::{DirectStyle, StyleRoute};
use crate::platform_api::{
    DeviceCapability, DeviceCapabilityState, DeviceParameters, DeviceType, HttpDeviceInfo,
    HttpDeviceState,
};
use crate::service::account_commands::{AccountCommands, Remedy, API_KEY_FOR};
use crate::service::command_check::{CommandChecks, Route, Setting};
use crate::service::off_watch::{OffWatch, Seen};
use crate::service::outside_changes::OutsideChanges;
use crate::service::quirks::{
    known_segment_count, known_wide_segments_from, resolve_quirk, LocalSegmentProtocol, Quirk,
    ZoneLightSpec, BULB, DEFAULT_COLOR_TEMP_RANGE,
};
use crate::service::segment_batch::{SegmentRequest, SegmentSetting};
use crate::service::segment_resend::{MissedSegments, SentSegments};
use crate::service::state::SceneCatalogCache;
use crate::service::toggle_requests::{Request, ToggleRequests};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// How long after the bridge sets or clears a scene a status report may still
/// describe the light as it was before. Shorter than
/// `State::MODE_CHANGE_SETTLE`, so that the status asked for after the light
/// announces the change is not skipped as well.
const SCENE_COMMAND_SETTLE: Duration = Duration::from_secs(2);

/// The mode a light reports (`aa 05 15`) while it shows a solid colour or
/// colour temperature. Seen on the H2800, H607C and H7020.
pub(crate) const SOLID_COLOUR_MODE: u8 = 0x15;

/// How many of the H6079's segments are on its pillar; the rest are its base
const FLOOR_LAMP_PILLAR_SEGMENTS: u32 = 9;

/// How many segments of a light the Platform API can set one by one, going by
/// the lights it failed on, see `Device::needs_wide_mask`
const PLATFORM_SEGMENTS: u32 = 16;

/// What keeps a segment dark, see `Device::segment_wake`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentWake {
    /// The whole lamp is off
    Lamp,
    /// The part of the lamp that this Platform API toggle switches is off
    Part(&'static str),
}

/// How many positions the zone lights cover: ambient 0..8, wall 8..16 and
/// the desk at 16.
pub const ZONE_LIGHT_POSITIONS: usize = 17;

/// Devices the user asks us not to control over AWS IoT, listed by model
/// (such as H6159) or device ID, separated by commas. Some older lights
/// accept those commands and ignore them.
const NO_IOT_CONTROL_ENV_VAR: &str = "GOVEE_NO_IOT_CONTROL";

/// Where the log sends the owner of a light that ignores commands
const LIGHT_SETTINGS_URL: &str = "https://github.com/fleshinachair/govee2mqtt-revived/\
     blob/main/docs/CONFIG.md#lights-that-ignore-commands";

/// How a lamp that does not report its brightness as a percentage does so, to
/// both the Platform API and AWS IoT
#[derive(Clone, Copy, Debug)]
struct BrightnessScale {
    /// What it reports at 1%
    low: u32,
    /// What it reports at 100%
    high: u32,
    /// Whether every lamp of the model does. Where some report a percentage
    /// instead, the scale is only used for a lamp that has reported more than
    /// 100.
    every_lamp: bool,
}

/// For a light of any other model that turns out not to report a percentage.
/// Its lowest value is not known, which makes a dim light a few percent out.
const UNLISTED_BRIGHTNESS_SCALE: BrightnessScale = BrightnessScale {
    low: 1,
    high: 254,
    every_lamp: false,
};

/// A light of an unlisted model has to report more than this before its
/// brightness is converted, so that one that says 101 at full is left alone
const UNLISTED_OVER_100: u32 = 110;

/// Where a brightness was reported. A light of a listed model uses one scale
/// for both; any other is judged by each, as it may report a percentage to one
/// and not to the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrightnessSource {
    Platform,
    Iot,
}

impl BrightnessScale {
    fn of_model(sku: &str) -> Option<Self> {
        let (low, high, every_lamp) = match sku {
            // wez/govee2mqtt#756: 1% reads as 20, 50% as 136, 100% as 254
            "H6104" => (20, 254, true),
            // One owner's reads the same as the H6104
            // (lasswellt/govee-homeassistant, issue 307), another's as a
            // percentage (fleshinachair/govee2mqtt-revived#73)
            "H6054" => (20, 254, false),
            // 70% reads as 179 and 15% as 40
            // (fleshinachair/govee2mqtt-revived#79). Others report a
            // percentage (teh-hippo/ha-govee-led-ble, issue 931)
            "H6117" => (6, 254, false),
            _ => return None,
        };
        Some(Self {
            low,
            high,
            every_lamp,
        })
    }

    /// Zero stays zero
    fn percent(self, reported: u32) -> u8 {
        if reported == 0 {
            return 0;
        }
        let above = reported.clamp(self.low, self.high) - self.low;
        let span = self.high - self.low;
        (1 + (above * 99 + span / 2) / span) as u8
    }

    /// Zero stays zero
    fn as_reported(self, percent: u8) -> u8 {
        if percent == 0 {
            return 0;
        }
        let above = u32::from(percent.min(100)) - 1;
        (self.low + (above * (self.high - self.low) + 49) / 99) as u8
    }
}

/// Where `cache::remember` keeps the lamps that reported more than 100
const BRIGHTNESS_SCALE_TOPIC: &str = "brightness-scale";

fn is_listed_device(list: &str, sku: &str, id: &str) -> bool {
    let id = id.replace(':', "");
    list.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            entry.eq_ignore_ascii_case(sku) || entry.replace(':', "").eq_ignore_ascii_case(&id)
        })
}

/// Seconds between Platform API reads of thermometers and other sensors
const SENSOR_POLL_INTERVAL_ENV_VAR: &str = "GOVEE_SENSOR_POLL_INTERVAL";

/// No faster than once a minute, as each read counts against Govee's request
/// limit, and no slower than the usual interval, which is also when the
/// Status sensor starts to say "Missing".
fn sensor_poll_interval(setting: Option<&str>) -> chrono::Duration {
    let usual = *POLL_INTERVAL;
    let Some(setting) = setting.map(str::trim).filter(|s| !s.is_empty()) else {
        return usual;
    };
    match setting.parse::<i64>() {
        Ok(seconds) => chrono::Duration::seconds(seconds.clamp(60, usual.num_seconds())),
        Err(err) => {
            log::warn!("ignoring {SENSOR_POLL_INTERVAL_ENV_VAR}={setting:?}: {err}");
            usual
        }
    }
}

/// Devices to leave out of Home Assistant, listed by device ID, model or name,
/// separated by commas. Govee goes on listing groups and devices that no
/// longer exist, so deleting them in Home Assistant alone doesn't last.
const IGNORE_DEVICES_ENV_VAR: &str = "GOVEE_IGNORE_DEVICES";

/// Send every scene that has a LAN form over the LAN first, as the models with
/// `scenes_over_lan_first` do, even when an API key is set. Off by default:
/// some scenes do not play right over the LAN on every model.
const PREFER_LAN_SCENES_ENV_VAR: &str = "GOVEE_PREFER_LAN_SCENES";

fn prefer_lan_scenes() -> bool {
    prefer_lan_scenes_setting(std::env::var(PREFER_LAN_SCENES_ENV_VAR).ok().as_deref())
}

/// `newest` when the state it stamps has become Missing and Home Assistant was
/// not already told about that very state. A device that answers again has a
/// newer state, so its next silence is reported too.
fn missing_report_due(
    newest: DateTime<Utc>,
    reported_for: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    (crate::hass_mqtt::sensor::is_missing(newest, now) && reported_for != Some(newest))
        .then_some(newest)
}

/// A value that is not a yes leaves the setting off
fn prefer_lan_scenes_setting(value: Option<&str>) -> bool {
    value.is_some_and(|value| crate::lan_api::truthy(value.trim()).unwrap_or(false))
}

/// Never send a scene that is in Govee's scene library through Govee's cloud
/// to a light that is on the LAN: send it over the LAN, and fail if that does
/// not work. Implies `GOVEE_PREFER_LAN_SCENES`. Off by default, as a cloud copy
/// of a scene can arrive late and overwrite a newer one, but it is also what
/// plays a scene the LAN could not.
const LAN_SCENES_ONLY_ENV_VAR: &str = "GOVEE_LAN_SCENES_ONLY";

fn lan_scenes_only() -> bool {
    prefer_lan_scenes_setting(std::env::var(LAN_SCENES_ONLY_ENV_VAR).ok().as_deref())
}

/// Whether scenes are sent over the LAN before anything else, because of
/// either setting. This is also when a built-in effect with scene code 0, such
/// as Sunrise on an H6871, is sent over the LAN.
pub fn lan_scenes_wanted() -> bool {
    prefer_lan_scenes() || lan_scenes_only()
}

/// Models (such as H60A1) or device IDs, separated by commas, whose segments
/// are to be sent over the LAN in the common RGBIC form, although the model
/// is not known to take it. Off for every device not listed, which keeps
/// using Govee's cloud for its segments.
const LAN_SEGMENTS_ENV_VAR: &str = "GOVEE_LAN_SEGMENTS";

/// How many segments chosen devices really have, as `model-or-device=count`
/// entries separated by commas. Govee reports the wrong number for some.
const SEGMENT_COUNTS_ENV_VAR: &str = "GOVEE_SEGMENT_COUNTS";

/// More than any Govee light has, and few enough that a typing slip cannot
/// flood Home Assistant with entities
const MAX_SEGMENT_COUNT: u32 = 128;

/// Replace the number of segments with the user's own, keeping the first index.
/// A device with no segment support gains none: there would be no way to
/// command them.
fn with_segment_count(
    reported: Option<std::ops::Range<u32>>,
    wanted: Option<u32>,
) -> Option<std::ops::Range<u32>> {
    let reported = reported?;
    match wanted {
        None => Some(reported),
        Some(0) => None,
        Some(count) => Some(reported.start..reported.start.saturating_add(count)),
    }
}

/// A control request the Platform API reported as successful
#[derive(Clone, Debug)]
pub struct PendingPlatformControl {
    pub instance: String,
    pub value: serde_json::Value,
    pub issued: DateTime<Utc>,
}

/// How long a successful control request wins over a contradicting poll.
/// The Platform API state can lag a control request by several seconds
/// (wez/govee2mqtt#695).
const PENDING_CONTROL_WINDOW_SECS: i64 = 25;

/// Whether a Platform API state reply calls the device offline
fn says_offline(state: &HttpDeviceState) -> bool {
    state
        .capability_by_instance("online")
        .is_some_and(|cap| cap.state.pointer("/value") == Some(&false.into()))
}

/// Per-zone on/off state for 3-zone fixtures such as the H2800.
///
/// Each zone is tracked independently as `Option<bool>` so an optimistic LAN
/// toggle of one zone does not fabricate states for the other two zones when
/// AWS IoT is not connected.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ZoneState {
    pub ambient: Option<bool>,
    pub wall_wash: Option<bool>,
    pub desk: Option<bool>,
}

impl ZoneState {
    pub fn get(&self, zone: ZoneToggle) -> Option<bool> {
        match zone {
            ZoneToggle::Ambient => self.ambient,
            ZoneToggle::WallWash => self.wall_wash,
            ZoneToggle::Desk => self.desk,
        }
    }

    pub fn set(&mut self, zone: ZoneToggle, on: bool) {
        match zone {
            ZoneToggle::Ambient => self.ambient = Some(on),
            ZoneToggle::WallWash => self.wall_wash = Some(on),
            ZoneToggle::Desk => self.desk = Some(on),
        }
    }

    pub fn clear(&mut self, zone: ZoneToggle) {
        match zone {
            ZoneToggle::Ambient => self.ambient = None,
            ZoneToggle::WallWash => self.wall_wash = None,
            ZoneToggle::Desk => self.desk = None,
        }
    }

    pub fn is_incomplete(&self) -> bool {
        self.ambient.is_none() || self.wall_wash.is_none() || self.desk.is_none()
    }
}

/// Cached hardware settings and radar state reported over AWS IoT or written
/// optimistically over LAN `ptReal`.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareSettingsState {
    /// Power-Off Memory mode (`0` = previous status, `1` = stay on, `2` = stay off)
    pub power_memory: Option<u8>,
    /// True once `power_memory` has been confirmed by an IoT `aa 41` report
    pub power_memory_confirmed: bool,
    /// Ambient Brightness Preference (`1..=100`)
    pub brightness_pref: Option<u8>,
    /// True once `brightness_pref` has been confirmed by an IoT `aa 4b` report
    pub brightness_pref_confirmed: bool,
    /// Physical button indicator LED config (`aa 48` / `33 48`), including opaque schedule bytes
    pub button_indicator: Option<ButtonIndicatorConfig>,
    /// True once `button_indicator` has been confirmed by an IoT `aa 48` report
    pub button_indicator_confirmed: bool,
    /// Monotonic counter incremented on every `aa 48` IoT readback (not on local writes)
    pub button_indicator_read_seq: u64,
    /// H2800 Motion Mode / mmWave radar config (`aa 47 01` / `33 47 01`)
    pub radar_config: Option<H2800RadarConfig>,
    /// True once `radar_config` has been confirmed by an IoT `aa 47 01` report
    pub radar_config_confirmed: bool,
    /// Monotonic counter incremented on every `aa 47 01` IoT readback (not on local writes)
    pub radar_config_read_seq: u64,
    /// Timestamp of the last genuine `aa 47 01` IoT readback
    pub radar_config_read_at: Option<DateTime<Utc>>,
}

/// Something the bridge has just asked a group to show
#[derive(Debug, Clone, Copy)]
pub enum GroupLight {
    Colour(DeviceColor),
    Kelvin(u32),
    Brightness(u8),
}

/// What a group was last asked to show
#[derive(Default, Clone, Debug)]
struct AssumedGroupLight {
    color: DeviceColor,
    /// 0 while the group shows a colour
    kelvin: u32,
    brightness: Option<u8>,
}

#[derive(Default, Clone, Debug)]
pub struct Device {
    pub sku: String,
    pub id: String,

    /// Probed LAN device information, found either via discovery
    /// or explicit probing by IP address
    pub lan_device: Option<LanDevice>,
    pub last_lan_device_update: Option<DateTime<Utc>>,

    pub lan_device_status: Option<LanDeviceStatus>,
    pub last_lan_device_status_update: Option<DateTime<Utc>>,

    pub http_device_info: Option<HttpDeviceInfo>,
    pub last_http_device_update: Option<DateTime<Utc>>,

    pub http_device_state: Option<HttpDeviceState>,
    pub last_http_device_state_update: Option<DateTime<Utc>>,

    /// Whether this light has reported a brightness that can't be a
    /// percentage, unless every lamp of its model does. None until its first
    /// report.
    reported_over_100: Option<bool>,
    /// The same for what a light of an unlisted model reports over AWS IoT
    iot_reported_over_100: Option<bool>,

    /// Whether this light did what it was told
    pub command_checks: CommandChecks,
    /// Whether something else than the bridge switched this light
    pub outside_changes: OutsideChanges,
    /// What it says after "off" over the LAN
    pub off_watch: OffWatch,
    /// The same as `command_checks` for what is sent through the Govee account, and what is done
    /// about it
    pub account_commands: AccountCommands,
    /// What its extra switches were last told
    toggle_requests: ToggleRequests,

    /// A control request the Platform API accepted that its state endpoint
    /// may not show yet (see `apply_platform_control`)
    pub pending_platform_control: Option<PendingPlatformControl>,
    /// For a group, which Govee reports no status for: whether the last
    /// command from this bridge turned it on or off, and when
    assumed_group_power: Option<(bool, DateTime<Utc>)>,
    assumed_group_light: AssumedGroupLight,

    pub undoc_device_info: Option<UndocDeviceInfo>,
    pub last_undoc_device_info_update: Option<DateTime<Utc>>,

    pub iot_device_status: Option<LanDeviceStatus>,
    pub last_iot_device_status_update: Option<DateTime<Utc>>,

    /// When an IoT packet last carried an explicit `state.mode`.
    /// `last_iot_device_status_update` is re-stamped by every light-state-bearing
    /// IoT packet, including mode-less ones whose merge carries the cached mode
    /// forward, so it cannot serve as the mode observation time.
    /// Stamped by the IoT subscriber merge (see service/iot.rs).
    pub last_iot_mode_update: Option<DateTime<Utc>>,

    pub nightlight_state: Option<NotifyHumidifierNightlightParams>,

    /// Last reported main-panel / halo-ring state, for fixtures that
    /// have independently switchable elements
    pub element_state: Option<NotifyElementState>,
    /// Last reported base and pillar lights of an H6079
    pub floor_lamp_lights: Option<NotifyFloorLampLights>,
    /// Which bars a pair of light bars last reported as lit
    pub lit_bars: Option<LitBars>,
    /// Last reported or optimistically toggled 3-zone states (`aa 36`)
    pub zone_state: ZoneState,
    /// True once `zone_state` has been confirmed by an IoT `aa 36` report
    pub zone_state_confirmed: bool,
    /// Last reported or optimistically toggled gradient state (`aa 05 15` / `aa a3`)
    pub gradient_state: Option<bool>,
    /// True once `gradient_state` has been confirmed by an IoT `aa 05 15` / `aa a3` report
    pub gradient_state_confirmed: bool,
    /// Last reported or written hardware settings (power-off memory, ambient
    /// calibration, button indicator, and radar schedule)
    pub hardware_settings: HardwareSettingsState,
    /// Last known colour of each zone light position (`aa a5` reports, or what
    /// the bridge itself last set)
    segment_colors: [Option<SegmentColor>; ZONE_LIGHT_POSITIONS],
    /// The colours of the segments that take no brightness of their own, before
    /// they were dimmed, and when the bridge set them. See `needs_wide_mask`.
    wide_segments: BTreeMap<u32, (SegmentColor, Option<Instant>)>,
    /// Segment commands sent through Govee's cloud that the lamp's own report
    /// has not confirmed yet, see `take_missed_segments`
    sent_segments: SentSegments,
    /// Colour temperature last set on each white zone light, by slug. The lamp
    /// never reports it.
    zone_kelvin: Vec<(&'static str, u32)>,
    pub target_humidity_percent: Option<u8>,
    /// The oscillation of a tower fan, as it last reported it over AWS IoT,
    /// and when
    oscillation: Option<(NotifyOscillation, Instant)>,
    /// The fan of an H1310/H1370, as it last reported it over AWS IoT
    pub fan_state: Option<NotifyFanState>,
    /// The speed a ceiling fan was last told, until it confirms it
    fan_speed_request: Option<Request<u8>>,
    last_ceiling_fan_poll: Option<DateTime<Utc>>,

    /// PM2.5 in ug/m3, as an H7129 last reported it over AWS IoT
    pub pm25: Option<u32>,

    pub humidifier_work_mode: Option<u8>,
    /// When an H7129 last reported its work mode over AWS IoT, or was told one
    purifier_work_mode_updated: Option<DateTime<Utc>>,
    pub humidifier_param_by_mode: HashMap<u8, u8>,
    /// What a leak sensor's last event said
    pub water_detected: Option<bool>,
    pub kettle_base_status: Option<NotifyKettleBaseStatus>,
    /// Whether an H7145's tank is empty, as its last status report said
    pub tank_water: Option<NotifyTankWater>,
    pub last_tank_water_poll: Option<DateTime<Utc>>,
    pub last_scene_poll: Option<DateTime<Utc>>,
    /// When the kettle was last seen going from off its base to on it.
    /// Only known once that transition has been observed while running.
    pub kettle_placed_on_base: Option<DateTime<Utc>>,
    pub kettle_heating_state: Option<NotifyKettleHeatingState>,
    pub kettle_keep_warm: Option<NotifyKettleKeepWarm>,

    /// The most recent energy monitoring readings and when they arrived
    pub energy_monitoring: Option<(DateTime<Utc>, NotifyEnergyMonitoring)>,
    pub energy_counter: Option<EnergyCounterState>,
    /// Whether any energy counter state saved by a previous run
    /// has been restored, see restore_energy_counter
    pub energy_counter_restored: bool,
    pub last_energy_monitoring_poll: Option<DateTime<Utc>>,
    pub last_pt_real_status_poll: Option<DateTime<Utc>>,

    /// Rice cooker (H7180) state decoded from its account-topic
    /// multiSync reports; see the rice cooker codecs in ble.rs.
    /// `rice_cooker_program` is `Some(0)` in standby.
    pub rice_cooker_program: Option<u8>,
    pub rice_cooker_phase: Option<u8>,
    pub rice_cooker_params: Option<NotifyRiceCookerProgramParams>,

    pub last_polled: Option<DateTime<Utc>>,

    /// The time of the state that Home Assistant was last told was Missing, so
    /// that a device that stays silent is reported once
    pub missing_reported_for: Option<DateTime<Utc>>,

    /// How many times the light has announced a change of mode
    mode_change_count: u64,

    /// The scene this device is believed to be playing: the one the bridge last
    /// applied, or the one a light named in an IoT status report (see
    /// `set_reported_light_mode`). Lights that send no such report leave this as
    /// the bridge's own record, cleared when the bridge itself sets a solid
    /// color/temperature (see the command paths in state.rs).
    active_scene: Option<String>,
    /// Cached scene catalog to avoid repeated API calls during state notifications
    scene_catalog_cache: Option<SceneCatalogCache>,
    /// The scenes of the catalog, by the code a light reports while playing one
    scene_names_by_code: HashMap<u16, String>,
    /// Whether `active_scene` was named by the light, not set by the bridge
    scene_from_report: bool,
    /// The scene that was playing when the light was switched off, and its
    /// `scene_from_report`. See `follow_scene_through_power`.
    scene_before_off: Option<(String, bool)>,
    /// The speed picked for the active effect, if one has been
    effect_speed: Option<u8>,
    /// The offered effects whose speed can be set
    effects_with_speed: HashSet<String>,
    /// What was last asked of each part of a lamp, see `lamp_parts`
    lamp_parts: HashMap<&'static str, PartState>,
    /// The colours chosen for the Vibrant effect, see `lamp_painting`. None
    /// until one is set; they are not kept across a restart.
    vibrant_slots: Option<[VibrantSlot; VIBRANT_SLOTS]>,
    /// What the light last said it is showing, kept for a catalog that loads
    /// later. A scene command from the bridge discards it.
    reported_light_mode: Option<LightModeReport>,
    /// When the bridge last set or cleared the scene itself
    scene_commanded: Option<Instant>,
    /// When the bridge started a scene, until the light is switched off. See
    /// `keep_scene_through_late_off`.
    scene_started: Option<Instant>,
    /// Whether the last Platform API state contradicted that scene
    awaits_scene_power: bool,
    /// A scene to start again, when that was decided, and the control
    /// generation of the command that decided it. See
    /// `State::restore_scene_after_zone_change`.
    pending_scene_restore: Option<(String, Instant, u64)>,

    /// Sensitivity applied the next time a `Music:` effect is selected.
    ///
    /// This is a stored preference, not device state. Govee never reports the
    /// live value: the Platform API answers `""` for `musicMode` on lights, and
    /// the `aa 05 13` BLE read-back only tracks values written over BLE or LAN,
    /// not ones set through `music_setting` (measured on H607C, see #39).
    ///
    /// It cannot be pushed on its own either. `musicMode` is `required: true`
    /// in the capability struct, so Govee rejects a sensitivity-only call with
    /// 400 `Missing parameter`, and including the style would switch the light
    /// into music mode and power it on — an unacceptable side effect of moving
    /// a slider. So the value is held here and applied on the next style change.
    music_sensitivity: Option<u8>,

    /// Whether to ask for auto stop along with a target temperature, as set
    /// by the Auto Stop switch. A preference, not device state.
    pub auto_stop: bool,
}

/// Tracks the energy counter of a plug with energy monitoring, so that
/// Home Assistant can tell real resets of the counter from reboots.
///
/// The plug's counter covers the current day: it resets at local midnight,
/// and also when the plug reboots, but then the plug restores a saved copy
/// of it shortly after. The energy sensor uses the `total` state class, for
/// which Home Assistant only starts a new cycle when `last_reset` changes,
/// and books any other change, including the dip and restore of a reboot,
/// as a plain difference. So we only need to move `last_reset` when the
/// counter drops while the plug didn't reboot, or when it rebooted but
/// doesn't restore its counter, eg. after losing power over its reset time.
///
/// This is persisted in a retained MQTT message, see energy_counter_topic,
/// as `last_reset` must not change when govee2mqtt restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnergyCounterState {
    pub last_reset: DateTime<Utc>,
    /// When the last reading was tracked
    pub updated: DateTime<Utc>,
    /// The last energy reading, in units of 0.1Wh
    pub energy_deciwatt_hours: u32,
    /// The last on-time reading, in seconds
    pub on_time_seconds: u32,
    /// The last uptime reported by the plug, in seconds
    pub uptime_seconds: u64,
    /// When we first saw the counter drop after a reboot, while we're
    /// waiting for the plug to restore it. The readings until then
    /// aren't tracked, so that nothing goes out with the wrong last_reset.
    pub reboot_seen: Option<DateTime<Utc>>,
}

impl EnergyCounterState {
    /// Drops of up to 1Wh or 5 minutes of on-time are noise, not resets.
    /// A reset sets both back to zero, and on-time catches resets after
    /// days with little energy use, as long as the outlet was on.
    const ENERGY_NOISE_DECIWATT_HOURS: u32 = 10;
    const ON_TIME_NOISE_SECONDS: u32 = 300;

    /// Plugs restore their counters within about a minute of coming online
    const RESTORE_TIMEOUT: chrono::Duration = chrono::Duration::minutes(10);

    pub fn new(
        now: DateTime<Utc>,
        energy_deciwatt_hours: u32,
        on_time_seconds: u32,
        uptime_seconds: u64,
    ) -> Self {
        Self {
            last_reset: now,
            updated: now,
            energy_deciwatt_hours,
            on_time_seconds,
            uptime_seconds,
            reboot_seen: None,
        }
    }

    /// The plug's uptime runs about 6% slow, in steps of 10 seconds. If it
    /// grew clearly less than the time that passed since the last reading,
    /// the plug must have rebooted in between, even if it has been up for
    /// longer than it was at the last reading.
    fn rebooted(&self, now: DateTime<Utc>, uptime_seconds: u64) -> bool {
        let elapsed = (now - self.updated).num_seconds().max(0) as u64;
        uptime_seconds + 30 < self.uptime_seconds + elapsed * 9 / 10
    }

    /// Whether the plug has restored its counters after a reboot. On-time
    /// only counts while the plug is up, so without a restore it can't be
    /// well above the uptime, nor grow faster than it. Both come from the
    /// plug's clock, so this holds even if readings reach us delayed.
    fn restored(&self, on_time_seconds: u32, uptime_seconds: u64) -> bool {
        let on_time = on_time_seconds as u64;
        let uptime_growth = uptime_seconds.saturating_sub(self.uptime_seconds);
        on_time > uptime_seconds * 3 / 2 + 300
            || on_time > self.on_time_seconds as u64 + uptime_growth * 6 / 5 + 30
    }

    pub fn update(
        &mut self,
        now: DateTime<Utc>,
        energy_deciwatt_hours: u32,
        on_time_seconds: u32,
        uptime_seconds: u64,
    ) {
        let dropped = energy_deciwatt_hours + Self::ENERGY_NOISE_DECIWATT_HOURS
            < self.energy_deciwatt_hours
            || on_time_seconds + Self::ON_TIME_NOISE_SECONDS < self.on_time_seconds;
        if let Some(reboot_seen) = self.reboot_seen {
            if self.restored(on_time_seconds, uptime_seconds) {
                self.reboot_seen = None;
            } else if now - reboot_seen >= Self::RESTORE_TIMEOUT {
                // No restore came, so the reboot was a real reset
                self.reboot_seen = None;
                self.last_reset = reboot_seen;
            }
        } else if dropped {
            if !self.rebooted(now, uptime_seconds) {
                self.last_reset = now;
            } else if !self.restored(on_time_seconds, uptime_seconds) {
                self.reboot_seen = Some(now);
            }
        }
        // While waiting for a restore, keep the energy from before the
        // reboot, so that the readings until then aren't published
        if self.reboot_seen.is_none() {
            self.energy_deciwatt_hours = energy_deciwatt_hours;
        }
        self.updated = now;
        self.on_time_seconds = on_time_seconds;
        self.uptime_seconds = uptime_seconds;
    }
}

const ENERGY_MONITORING_POLL_INTERVAL: chrono::Duration = chrono::Duration::seconds(60);

/// How long an H7129 may be silent before the Platform API is believed instead.
/// It reports about every two minutes.
const PURIFIER_REPORT_OUTDATED: chrono::Duration = chrono::Duration::minutes(10);
const PT_REAL_STATUS_POLL_INTERVAL: chrono::Duration = chrono::Duration::seconds(300);
/// Govee's service does not carry an H7145's tank report, so the device itself
/// is asked this often
const TANK_WATER_POLL_INTERVAL: chrono::Duration = chrono::Duration::seconds(60);
/// A scene picked in the Govee app over Bluetooth is not announced, and the
/// Platform API does not name it, so the light itself is asked this often
const SCENE_POLL_INTERVAL: chrono::Duration = chrono::Duration::seconds(60);
/// How long a motion settings (`aa 47 01`) readback is trusted before a write
/// from Home Assistant reads the frame again. A change made in the Govee app
/// over Bluetooth never reaches the bridge, so this bounds how old a copy can
/// be written back. Each bridge write is confirmed by a readback, so a burst of
/// edits stays inside the window and does not wait.
const RADAR_CONFIG_FRESH_FOR: chrono::Duration = chrono::Duration::seconds(60);

/// How long a LAN device may go without answering before it counts as gone.
/// It is asked about every 30 seconds, so one lost reply is not enough.
const LAN_SILENCE_LIMIT: chrono::Duration = chrono::Duration::seconds(120);

impl std::fmt::Display for Device {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(fmt, "{} ({} {})", self.name(), self.id, self.sku)
    }
}

/// Represents the device state; synthesized from the various
/// sources of facts that we have in the Device
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceState {
    /// Whether the device is powered on
    pub on: bool,
    /// False if the source left out whether it is, so that `on` is only a guess
    #[serde(skip_serializing, default)]
    pub on_known: bool,
    /// Whether the light function of the device is powered on
    pub light_on: Option<bool>,

    /// Whether the device is connected to the Govee cloud
    pub online: Option<bool>,

    /// The color temperature in kelvin
    pub kelvin: u32,

    /// The color
    pub color: crate::lan_api::DeviceColor,

    /// The brightness in percent (0-100)
    pub brightness: u8,

    /// The active effect mode, if known
    pub scene: Option<String>,

    /// The active work mode number as reported by the device via
    /// the AWS IoT status message, when known. SKU-specific meaning
    /// (eg: H607C reports 5 for manual color and 4 for music mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<i64>,

    /// When `mode` was learned from the AWS IoT status message. The LAN and
    /// Platform API projections carry the last IoT mode forward, so their
    /// `updated` stamp says nothing about the mode's age; this field keeps
    /// the original observation time so consumers can judge staleness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_updated: Option<DateTime<Utc>>,

    /// Where the information came from
    pub source: &'static str,
    pub updated: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UndocDeviceInfo {
    pub room_name: Option<String>,
    pub entry: crate::undoc_api::DeviceEntry,
}

impl Device {
    /// Create a new device given just its sku and id.
    /// No other facts are known or reflected by it at this time;
    /// they will need to be added by the caller.
    pub fn new<S: Into<String>, I: Into<String>>(sku: S, id: I) -> Self {
        Self {
            sku: sku.into(),
            id: id.into(),
            account_commands: AccountCommands::from_settings(),
            ..Self::default()
        }
    }

    /// Returns the device name; either the name defined in the Govee App,
    /// or, if we don't have the information for some reason, then we compute
    /// a name from the SKU and the last couple of bytes from the device id,
    /// similar to the device name that would show up in a BLE scan, or
    /// the default name for the device if not otherwise configured in the
    /// Govee App.
    pub fn name(&self) -> String {
        if let Some(name) = self.govee_name() {
            return name.to_string();
        }
        self.computed_name()
    }

    /// Returns the name defined for the device in the Govee App
    pub fn govee_name(&self) -> Option<&str> {
        if let Some(info) = &self.http_device_info {
            return Some(&info.device_name);
        }
        None
    }

    pub fn room_name(&self) -> Option<&str> {
        if let Some(info) = &self.undoc_device_info {
            return info.room_name.as_deref();
        }
        None
    }

    /// compute a name from the SKU and the last couple of bytes from the
    /// device id, similar to the device name that would show up in a BLE
    /// scan, or the default name for the device if not otherwise configured
    /// in the Govee App.
    pub fn computed_name(&self) -> String {
        // The id is usually "XX:XX:XX:XX:XX:XX:XX:XX" but some devices
        // report it without colons, and in lowercase.  Normalize it.
        let mut id = String::new();
        for c in self.id.chars() {
            if c == ':' {
                continue;
            }
            id.push(c.to_ascii_uppercase());
        }

        format!("{}_{}", self.sku, &id[id.len().saturating_sub(4)..])
    }

    /// The battery level from the account's device list. The Platform, LAN
    /// and IoT APIs don't report it.
    pub fn battery_percent(&self) -> Option<u8> {
        let settings = &self
            .undoc_device_info
            .as_ref()?
            .entry
            .device_ext
            .device_settings;
        settings
            .battery
            .and_then(|level| u8::try_from(level).ok())
            .filter(|level| *level <= 100)
    }

    pub fn preferred_poll_interval(&self) -> chrono::Duration {
        match self.device_type() {
            // If the kettle is on, read its temperature more frequently
            DeviceType::Kettle => {
                if self.device_state().map(|s| s.on).unwrap_or(false) {
                    chrono::Duration::seconds(60)
                } else {
                    *POLL_INTERVAL
                }
            }
            DeviceType::Thermometer | DeviceType::Sensor | DeviceType::AirQualityMonitor => {
                sensor_poll_interval(std::env::var(SENSOR_POLL_INTERVAL_ENV_VAR).ok().as_deref())
            }
            _ => *POLL_INTERVAL,
        }
    }

    pub fn ip_addr(&self) -> Option<IpAddr> {
        self.lan_device.as_ref().map(|device| device.ip)
    }

    /// Records that the light announced a change of mode, and returns the
    /// running count, so that only the last of a burst is followed up.
    pub fn note_mode_change(&mut self) -> u64 {
        self.mode_change_count = self.mode_change_count.wrapping_add(1);
        self.mode_change_count
    }

    pub fn mode_change_count(&self) -> u64 {
        self.mode_change_count
    }

    pub fn set_last_polled(&mut self) {
        self.last_polled.replace(Utc::now());
    }

    /// Records a poll that failed, so that the next one comes after `retry`
    /// instead of at the next pass of the poll loop, every 30 seconds. A
    /// device whose polls keep failing would otherwise spend the account's
    /// daily quota of Platform API requests.
    pub fn note_failed_poll(&mut self, retry: chrono::Duration) {
        self.note_failed_poll_at(Utc::now(), retry);
    }

    fn note_failed_poll_at(&mut self, now: DateTime<Utc>, retry: chrono::Duration) {
        let wait_less = (self.preferred_poll_interval() - retry).max(chrono::Duration::zero());
        self.last_polled.replace(now - wait_less);
    }

    /// The time of the state that has gone old enough for the Status sensor to
    /// show Missing, if Home Assistant has not been told yet. A silent device
    /// changes nothing, so nothing else would republish its Status.
    pub fn missing_report_due(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        missing_report_due(self.device_state()?.updated, self.missing_reported_for, now)
    }

    pub fn is_ceiling_fan(&self) -> bool {
        CEILING_FAN_SKUS.contains(&self.sku.as_str())
    }

    /// Notes what a switch, other than the main power, was just told. That is
    /// shown until the device confirms it, see `ToggleRequests`.
    pub fn note_toggle_request(&mut self, instance: &str, on: bool) {
        self.toggle_requests.asked(instance, on, Instant::now());
    }

    fn note_toggle_report(&mut self, instance: &str, on: bool) {
        self.toggle_requests.reported(instance, on, Instant::now());
    }

    /// What a switch was told, while that counts for more than its reports
    pub fn requested_toggle(&self, instance: &str) -> Option<bool> {
        self.toggle_requests.shown(instance, Instant::now())
    }

    /// Whether the device kept reporting something else than what the switch
    /// was last told
    pub fn is_toggle_request_overruled(&self, instance: &str) -> bool {
        self.toggle_requests.is_overruled(instance, Instant::now())
    }

    /// Whether another report is needed to tell if a switch followed
    pub fn has_unsettled_toggle(&self) -> bool {
        self.toggle_requests.is_any_unsettled(Instant::now())
    }

    /// Records what a tower fan reports about its oscillation. The arc of a
    /// report that has none is kept, to be given back with the next "on".
    pub fn set_oscillation(&mut self, mut report: NotifyOscillation) {
        self.note_toggle_report(OSCILLATION_INSTANCE, report.on);
        if report.arc == [0; 4] {
            report.arc = self.oscillation_arc().unwrap_or_default();
        }
        self.oscillation = Some((report, Instant::now()));
    }

    /// The Platform API also says whether a fan oscillates, but late. It counts
    /// once the fan's own report is older than that delay, as after a change
    /// made while the account connection was down.
    fn note_platform_oscillation(&mut self, on: bool, now: Instant) {
        if let Some((report, at)) = self.oscillation.as_mut() {
            let age = now.saturating_duration_since(*at);
            if age.as_secs() >= PENDING_CONTROL_WINDOW_SECS.unsigned_abs() {
                report.on = on;
            }
        }
    }

    /// `None` until the fan has reported it over AWS IoT
    pub fn oscillation(&self) -> Option<bool> {
        self.oscillation.map(|(report, _)| report.on)
    }

    pub fn oscillation_arc(&self) -> Option<[u8; 4]> {
        self.oscillation
            .map(|(report, _)| report.arc)
            .filter(|arc| *arc != [0; 4])
    }

    pub fn set_fan_state(&mut self, report: NotifyFanState) {
        self.note_toggle_report("fanToggle", report.on);
        self.note_toggle_report("reverseAirflowToggle", report.reverse);
        self.fan_state.replace(report);
        self.fan_speed_request = self
            .fan_speed_request
            .and_then(|request| request.after_report(report.speed, Instant::now()));
    }

    /// Notes the speed that a ceiling fan was just told. That is shown until
    /// the fan confirms it, as a switch is, see `ToggleRequests`.
    pub fn note_fan_speed_request(&mut self, speed: u8) {
        self.fan_speed_request = Some(Request::new(speed, Instant::now()));
    }

    /// Whether the fan kept reporting another speed than it was last told
    pub fn is_fan_speed_request_overruled(&self) -> bool {
        self.fan_speed_request
            .is_some_and(|request| request.is_overruled(Instant::now()))
    }

    pub fn fan_speed(&self) -> Option<u8> {
        self.fan_speed_request
            .and_then(|request| request.shown(Instant::now()))
            .or_else(|| self.fan_state.map(|fan| fan.speed))
    }

    /// A ceiling fan only pushes its reports when something changes, and the
    /// LAN API keeps its state fresh, so nothing else would ask for them
    /// after a restart
    pub fn ceiling_fan_poll_due(&self) -> bool {
        self.is_ceiling_fan()
            && (self.fan_state.is_none() || self.element_state.is_none())
            && self
                .last_ceiling_fan_poll
                .is_none_or(|last| Utc::now() - last > *POLL_INTERVAL)
    }

    pub fn set_last_ceiling_fan_poll(&mut self) {
        self.last_ceiling_fan_poll.replace(Utc::now());
    }

    /// Assumes what a ceiling fan was just told to do, so that the value of
    /// its last report is not published again while the next is on its way
    pub fn assume_ceiling_fan_toggle(&mut self, instance: &str, on: bool) {
        if !self.is_ceiling_fan() {
            return;
        }
        match instance {
            "mainLightToggle" => self.set_element_toggle(0, on),
            "backgroundLightToggle" => self.set_element_toggle(1, on),
            "fanToggle" => {
                self.note_toggle_request(instance, on);
                if let Some(fan) = self.fan_state.as_mut() {
                    fan.on = on;
                }
            }
            "reverseAirflowToggle" => {
                self.note_toggle_request(instance, on);
                if let Some(fan) = self.fan_state.as_mut() {
                    fan.reverse = on;
                }
            }
            _ => {}
        }
    }

    /// The air purifier whose fan and nightlight reports are decoded
    pub fn is_h7129(&self) -> bool {
        self.sku == "H7129"
    }

    /// Records a work mode report. Mode 0 names the active mode; any other
    /// is that mode's parameter. Outside gearMode the purifier overwrites the
    /// gearMode speed with the one it is running at (4 or 5), which is not a
    /// speed that can be chosen, so that is left out.
    pub fn set_purifier_work_mode(&mut self, mode: u8, param: u8) {
        self.purifier_work_mode_updated.replace(Utc::now());
        match mode {
            0 => {
                self.humidifier_work_mode.replace(param);
            }
            1 if !(1..=3).contains(&param) => {}
            _ => {
                self.humidifier_param_by_mode.insert(mode, param);
            }
        }
    }

    /// The active work mode as reported over AWS IoT. `None` leaves it to the
    /// Platform API: an H7129 repeats its report about every two minutes, so
    /// once it has been silent for longer and the Platform API has answered
    /// since, the account connection is down and the report out of date.
    pub fn iot_work_mode(&self) -> Option<u8> {
        if self.is_h7129() {
            let reported = self.purifier_work_mode_updated?;
            let silent = Utc::now() - reported > PURIFIER_REPORT_OUTDATED;
            if silent && self.last_http_device_state_update > Some(reported) {
                return None;
            }
        }
        self.humidifier_work_mode
    }

    /// The name of a nightlight scene that was reported by its number
    pub fn nightlight_scene_name(&self, value: u8) -> Option<String> {
        let cap = self
            .http_device_info
            .as_ref()?
            .capability_by_instance("nightlightScene")?;
        match &cap.parameters {
            Some(DeviceParameters::Enum { options }) => options
                .iter()
                .find(|opt| opt.value.as_u64() == Some(value.into()))
                .map(|opt| opt.name.to_string()),
            _ => None,
        }
    }

    pub fn set_element_state(&mut self, params: NotifyElementState) {
        self.note_toggle_report("mainLightToggle", params.main);
        self.note_toggle_report("backgroundLightToggle", params.background);
        self.element_state.replace(params);
    }

    /// Whether the lamp tells us the colour of each segment in its status
    /// report, and its app switches a segment off by making it black
    pub fn reports_segment_colors_as_state(&self) -> bool {
        self.sku == "H6079"
    }

    /// What has to be switched on before a segment of such a lamp can light up,
    /// or `None` if nothing is known to be off. The first nine segments of an
    /// H6079 are its pillar and the other five its base, and each of those two
    /// has a switch of its own (fleshinachair/govee2mqtt-revived#70).
    pub fn segment_wake(&self, segment: u32) -> Option<SegmentWake> {
        if !self.reports_segment_colors_as_state() {
            return None;
        }
        if !self.device_state()?.on {
            return Some(SegmentWake::Lamp);
        }
        let lights = self.floor_lamp_lights?;
        // A lamp that is on has at least one of the two lit, so this report is
        // from before it was switched on
        if !lights.base && !lights.pillar {
            return None;
        }
        let (lit, instance) = if segment < FLOOR_LAMP_PILLAR_SEGMENTS {
            (lights.pillar, "pillarLightToggle")
        } else {
            (lights.base, "baseLightToggle")
        };
        (!lit).then_some(SegmentWake::Part(instance))
    }

    /// The colour to send for a command to one segment of such a lamp.
    /// `explicit` is the colour the command names. "Off" is black, and not
    /// sent to a segment that is dark because the lamp, or its part of the
    /// lamp, is off, as it could wake it. "On" without a colour brings a
    /// segment that is black back as white.
    pub fn segment_color_to_send(
        &self,
        segment: u32,
        wants_on: bool,
        explicit: Option<(u8, u8, u8)>,
    ) -> Option<(u8, u8, u8)> {
        if !self.reports_segment_colors_as_state() {
            return explicit;
        }
        if !wants_on {
            let lamp_is_on = self.device_state().is_some_and(|state| state.on);
            return (lamp_is_on && self.segment_wake(segment).is_none()).then_some((0, 0, 0));
        }
        explicit.or_else(|| {
            self.segment_color(segment)
                .filter(|color| color.r == 0 && color.g == 0 && color.b == 0)
                .map(|_| (255, 255, 255))
        })
    }

    pub fn set_floor_lamp_lights(&mut self, lights: NotifyFloorLampLights) {
        self.note_toggle_report("baseLightToggle", lights.base);
        self.note_toggle_report("pillarLightToggle", lights.pillar);
        self.floor_lamp_lights.replace(lights);
    }

    /// Record a base or pillar toggle as sent. With no reported state there
    /// is nothing to amend: the other light is unknown.
    pub fn set_floor_lamp_toggle(&mut self, instance: &str, on: bool) {
        if matches!(instance, "baseLightToggle" | "pillarLightToggle") {
            self.note_toggle_request(instance, on);
        }
        if let Some(lights) = self.floor_lamp_lights.as_mut() {
            match instance {
                "baseLightToggle" => lights.base = on,
                "pillarLightToggle" => lights.pillar = on,
                _ => {}
            }
        }
    }

    /// Record a main/halo command as sent, so that a status packet arriving
    /// before the device's own `aa 30` report does not republish the old
    /// value. Without a reported state there is nothing to amend: the other
    /// element's state is unknown, and inventing it would be worse.
    pub fn set_element_toggle(&mut self, element: u8, on: bool) {
        match element {
            0 => self.note_toggle_request("mainLightToggle", on),
            1 => self.note_toggle_request("backgroundLightToggle", on),
            _ => {}
        }
        if let Some(state) = self.element_state.as_mut() {
            match element {
                0 => state.main = on,
                1 => state.background = on,
                _ => {}
            }
        }
    }

    pub fn set_lit_bars(&mut self, bars: LitBars) {
        for bar in LightBar::ALL {
            self.note_toggle_report(bar.instance(), bars.get(bar));
        }
        self.lit_bars = Some(bars);
    }

    /// Which bars to light so that `bar` goes on or off and the other one stays
    /// as it is
    pub fn lit_bars_after(&self, bar: LightBar, on: bool) -> LitBars {
        if self.device_state().is_some_and(|state| !state.on) {
            return LitBars::default().with(bar, on);
        }
        let mut now = self.lit_bars.unwrap_or(LitBars::BOTH);
        for bar in LightBar::ALL {
            if let Some(on) = self.requested_toggle(bar.instance()) {
                now = now.with(bar, on);
            }
        }
        // A lamp that is on has something lit: this is from before it was
        // switched on, which lights both
        if now.is_dark() {
            now = LitBars::BOTH;
        }
        now.with(bar, on)
    }

    pub fn set_zone_state(&mut self, zones: NotifyZoneState) {
        for (zone, on) in [
            (ZoneToggle::Ambient, zones.ambient),
            (ZoneToggle::WallWash, zones.wall_wash),
            (ZoneToggle::Desk, zones.desk),
        ] {
            self.note_toggle_report(zone.instance(), on);
        }
        self.zone_state = ZoneState {
            ambient: Some(zones.ambient),
            wall_wash: Some(zones.wall_wash),
            desk: Some(zones.desk),
        };
        self.zone_state_confirmed = true;
    }

    pub fn set_zone_toggle(&mut self, zone: ZoneToggle, on: bool) {
        self.note_toggle_request(zone.instance(), on);
        self.zone_state.set(zone, on);
        self.zone_state_confirmed = false;
    }

    pub fn clear_zone_toggle(&mut self, zone: ZoneToggle) {
        self.toggle_requests.forget(zone.instance());
        self.zone_state.clear(zone);
        self.zone_state_confirmed = false;
    }

    pub fn segment_color(&self, position: u32) -> Option<SegmentColor> {
        *self.segment_colors.get(usize::try_from(position).ok()?)?
    }

    /// Stores a status page. Positions past the zone lights are dropped.
    ///
    /// A status requested by an earlier command can arrive after a later
    /// command and briefly overwrite the colours that command assumed, until
    /// the status that command asked for arrives.
    pub fn set_segment_colors(&mut self, report: &NotifySegmentColors) {
        for (position, color) in report.positions() {
            if let Some(slot) = usize::try_from(position)
                .ok()
                .and_then(|index| self.segment_colors.get_mut(index))
            {
                *slot = Some(color);
            }
            if self.needs_wide_mask(position) {
                self.note_reported_wide_segment(position, color, Instant::now());
            }
        }
        // Only a zone this page reports: another page leaves an older colour
        // in place, which must not undo a kelvin the bridge has set since
        let reported: Vec<u32> = report.positions().map(|(position, _)| position).collect();
        self.read_white_zone_kelvins(&reported);
    }

    /// A white zone's colour temperature, read from the colour the device
    /// reports for it, so a change made in the Govee app shows too. A value
    /// within 50 K is kept: the bridge may have set one between the
    /// measured steps.
    fn read_white_zone_kelvins(&mut self, reported: &[u32]) {
        for zone in self.zone_lights() {
            if !reported.contains(&zone.first) {
                continue;
            }
            let crate::service::quirks::ZoneLightKind::White {
                reported_colours, ..
            } = zone.kind
            else {
                continue;
            };
            let Some(color) = self.segment_color(zone.first) else {
                continue;
            };
            let Some(kelvin) = crate::service::quirks::kelvin_from_reported_colour(
                reported_colours,
                [color.r, color.g, color.b],
            ) else {
                continue;
            };
            if self
                .zone_kelvin(zone.slug)
                .is_none_or(|known| known.abs_diff(kelvin) > 50)
            {
                self.set_zone_kelvin(zone.slug, kelvin);
            }
        }
    }

    /// Records a request that was sent over the LAN, or that Govee's cloud
    /// accepted, for a lamp that reports its segments. `generation` is the
    /// control generation it was sent with.
    /// If `is_checked`, the lamp's next report is compared with it.
    pub fn note_sent_segments(
        &mut self,
        request: &SegmentRequest,
        generation: u64,
        is_checked: bool,
        now: Instant,
    ) {
        if !self.reports_segment_colors_as_state() {
            return;
        }
        let setting = request.setting();
        self.sent_segments.follow(generation);
        if is_checked {
            for segment in request.segments() {
                let known = self.segment_color(*segment);
                self.sent_segments.note(*segment, setting, known, now);
            }
        }
        self.assume_sent_segments(request.segments(), setting);
    }

    fn assume_sent_segments(&mut self, segments: &[u32], setting: SegmentSetting) {
        match setting {
            SegmentSetting::Colour(rgb) => self.assume_sent_segments_rgb(segments, rgb),
            SegmentSetting::Brightness(percent) => {
                self.assume_sent_segments_brightness(segments, percent)
            }
        }
    }

    /// The segment commands that were sent but that the lamp did not carry
    /// out, going by its own report, which must have been stored already. Each
    /// is returned once, to be sent once more, and until then the segments
    /// keep showing what was asked for. A segment that is dark because the
    /// lamp, or its part of it, was switched off since is left alone: a command
    /// could wake it.
    pub fn take_missed_segments(
        &mut self,
        reported: &[(u32, SegmentColor)],
        now: Instant,
    ) -> Option<MissedSegments> {
        let mut missed = self.sent_segments.take_missed(reported, now);
        let lamp_is_on = self.device_state().is_some_and(|state| state.on);
        missed
            .settings
            .retain(|(segment, _)| lamp_is_on && self.segment_wake(*segment).is_none());
        for (segment, setting) in &missed.settings {
            self.assume_sent_segments(&[*segment], *setting);
        }
        (!missed.settings.is_empty()).then_some(missed)
    }

    /// Whether the Platform API cannot set this segment alone: it changes the
    /// whole light, or does nothing. Such a segment is given a colour with a
    /// frame that has room for 32 of them, and its brightness by dimming the
    /// colour, as the frame for a brightness has not been tried on it.
    pub fn needs_wide_mask(&self, segment: u32) -> bool {
        known_wide_segments_from(&self.sku)
            .or_else(|| self.expected_wide_segments_from())
            .is_some_and(|first| segment >= first)
    }

    /// Every light with more than 16 segments that somebody reported on has
    /// this fault (H7026, H7038, H702B and H705D: wez/govee2mqtt#733, #473 and
    /// #701), so the others are expected to have it as well. Not one that
    /// has its own way over the LAN, or more segments than the frame can name.
    /// Nor one where Govee's two numbers disagree, as it is not known how many
    /// segments that has.
    fn expected_wide_segments_from(&self) -> Option<u32> {
        if self.local_segment_protocol().is_some() {
            return None;
        }
        let info = self.http_device_info.as_ref()?;
        let count = info.supports_segmented_rgb()?.end;
        let is_listed = info.last_listed_segment()?.checked_add(1)? == count;
        let fits = (PLATFORM_SEGMENTS + 1..=crate::ble::WIDE_MASK_SEGMENTS).contains(&count);
        (is_listed && fits).then_some(PLATFORM_SEGMENTS)
    }

    /// The colour of such a segment, before it was dimmed. `None` until it was
    /// set or reported.
    pub fn wide_segment(&self, segment: u32) -> Option<SegmentColor> {
        self.wide_segments.get(&segment).map(|(color, _)| *color)
    }

    pub fn note_sent_wide_segment(&mut self, segment: u32, color: SegmentColor, now: Instant) {
        self.wide_segments.insert(segment, (color, Some(now)));
    }

    /// The light reports the dimmed colour, which must not be dimmed again, and
    /// for a moment perhaps the one from before the last command
    fn note_reported_wide_segment(&mut self, segment: u32, reported: SegmentColor, now: Instant) {
        if let Some((color, sent)) = self.wide_segments.get(&segment) {
            let is_ours = color.dimmed() == (reported.r, reported.g, reported.b);
            let is_early =
                sent.is_some_and(|at| now.saturating_duration_since(at) < SCENE_COMMAND_SETTLE);
            if is_ours || is_early {
                return;
            }
        }
        let color = SegmentColor {
            brightness: 100,
            ..reported
        };
        self.wide_segments.insert(segment, (color, None));
    }

    /// The whole light was given something else to show
    pub fn forget_wide_segments(&mut self) {
        self.wide_segments.clear();
    }

    /// Records what a segment request set, for a lamp whose segments are shown
    /// from what we know: its own report comes some seconds later,
    /// and until then the older colours would be shown again
    pub fn assume_sent_segments_rgb(&mut self, segments: &[u32], (r, g, b): (u8, u8, u8)) {
        if self.reports_segment_colors_as_state() {
            for segment in segments {
                self.assume_segment_rgb(*segment..segment.saturating_add(1), r, g, b);
            }
        }
    }

    pub fn assume_sent_segments_brightness(&mut self, segments: &[u32], percent: u8) {
        if self.reports_segment_colors_as_state() {
            for segment in segments {
                self.assume_segment_brightness(*segment..segment.saturating_add(1), percent);
            }
        }
    }

    /// Records a colour the bridge set. A position not seen yet gets full brightness.
    pub fn assume_segment_rgb(&mut self, positions: std::ops::Range<u32>, r: u8, g: u8, b: u8) {
        self.update_segments(positions, |color| {
            let brightness = color.map_or(100, |c| c.brightness);
            SegmentColor {
                brightness,
                r,
                g,
                b,
            }
        });
    }

    /// Records a brightness the bridge set. A position not seen yet is white.
    pub fn assume_segment_brightness(&mut self, positions: std::ops::Range<u32>, percent: u8) {
        self.update_segments(positions, |color| {
            let (r, g, b) = color.map_or((255, 255, 255), |c| (c.r, c.g, c.b));
            SegmentColor {
                brightness: percent,
                r,
                g,
                b,
            }
        });
    }

    fn update_segments(
        &mut self,
        positions: std::ops::Range<u32>,
        update: impl Fn(Option<SegmentColor>) -> SegmentColor,
    ) {
        let end = positions.end.min(ZONE_LIGHT_POSITIONS as u32);
        for position in positions.start..end {
            if let Some(slot) = usize::try_from(position)
                .ok()
                .and_then(|index| self.segment_colors.get_mut(index))
            {
                *slot = Some(update(*slot));
            }
        }
    }

    pub fn zone_kelvin(&self, slug: &str) -> Option<u32> {
        self.zone_kelvin
            .iter()
            .find(|(known, _)| *known == slug)
            .map(|(_, kelvin)| *kelvin)
    }

    pub fn set_zone_kelvin(&mut self, slug: &'static str, kelvin: u32) {
        match self
            .zone_kelvin
            .iter_mut()
            .find(|(known, _)| *known == slug)
        {
            Some(entry) => entry.1 = kelvin,
            None => self.zone_kelvin.push((slug, kelvin)),
        }
    }

    pub fn set_gradient_state(&mut self, on: bool) {
        self.note_toggle_request(GRADIENT_TOGGLE_INSTANCE, on);
        self.gradient_state.replace(on);
        self.gradient_state_confirmed = false;
    }

    pub fn set_gradient_state_from_iot(&mut self, on: bool) {
        self.note_toggle_report(GRADIENT_TOGGLE_INSTANCE, on);
        self.gradient_state.replace(on);
        self.gradient_state_confirmed = true;
    }

    pub fn clear_gradient_state(&mut self) {
        self.toggle_requests.forget(GRADIENT_TOGGLE_INSTANCE);
        self.gradient_state = None;
        self.gradient_state_confirmed = false;
    }

    pub fn set_power_memory(&mut self, mode: u8) {
        self.hardware_settings.power_memory.replace(mode);
        self.hardware_settings.power_memory_confirmed = false;
    }

    pub fn set_power_memory_from_iot(&mut self, mode: u8) {
        self.hardware_settings.power_memory.replace(mode);
        self.hardware_settings.power_memory_confirmed = true;
    }

    pub fn set_brightness_pref(&mut self, pref: u8) {
        self.hardware_settings.brightness_pref.replace(pref);
        self.hardware_settings.brightness_pref_confirmed = false;
    }

    pub fn set_brightness_pref_from_iot(&mut self, pref: u8) {
        self.hardware_settings.brightness_pref.replace(pref);
        self.hardware_settings.brightness_pref_confirmed = true;
    }

    pub fn set_button_indicator(&mut self, cfg: ButtonIndicatorConfig) {
        self.hardware_settings.button_indicator.replace(cfg);
        self.hardware_settings.button_indicator_confirmed = false;
    }

    pub fn set_button_indicator_from_iot(&mut self, cfg: ButtonIndicatorConfig) {
        self.note_toggle_report("buttonIndicator", cfg.on);
        self.hardware_settings.button_indicator.replace(cfg);
        self.hardware_settings.button_indicator_confirmed = true;
        self.hardware_settings.button_indicator_read_seq = self
            .hardware_settings
            .button_indicator_read_seq
            .wrapping_add(1);
    }

    pub fn set_radar_config(&mut self, cfg: H2800RadarConfig) {
        self.hardware_settings.radar_config.replace(cfg);
        self.hardware_settings.radar_config_confirmed = false;
    }

    pub fn set_radar_config_from_iot(&mut self, cfg: H2800RadarConfig) {
        self.note_toggle_report("motionMode", cfg.enabled);
        self.hardware_settings.radar_config.replace(cfg);
        self.hardware_settings.radar_config_confirmed = true;
        self.hardware_settings.radar_config_read_seq =
            self.hardware_settings.radar_config_read_seq.wrapping_add(1);
        self.hardware_settings
            .radar_config_read_at
            .replace(Utc::now());
    }

    pub fn set_nightlight_state(&mut self, params: NotifyHumidifierNightlightParams) {
        self.nightlight_state.replace(params);
    }

    pub fn set_target_humidity(&mut self, percent: u8) {
        self.target_humidity_percent.replace(percent);
    }

    pub fn set_tank_water(&mut self, tank: NotifyTankWater) {
        self.tank_water.replace(tank);
    }

    /// An H7145 reports whether its tank is empty, but only when it is asked
    pub fn reports_tank_water(&self) -> bool {
        self.sku == "H7145"
    }

    pub fn tank_water_poll_due(&self) -> bool {
        self.reports_tank_water()
            && self
                .last_tank_water_poll
                .is_none_or(|last| Utc::now() - last >= TANK_WATER_POLL_INTERVAL)
    }

    pub fn set_last_tank_water_poll(&mut self) {
        self.last_tank_water_poll.replace(Utc::now());
    }

    /// Whether this light only says which scene it is playing when it is asked
    /// for its status over AWS IoT. Seen on an H6602: its regular poll goes to
    /// the Platform API, which leaves the scene out.
    pub fn reports_scene_when_asked(&self) -> bool {
        self.sku == "H6602"
    }

    pub fn scene_poll_due(&self) -> bool {
        self.reports_scene_when_asked()
            && self
                .last_scene_poll
                .is_none_or(|last| Utc::now() - last >= SCENE_POLL_INTERVAL)
    }

    pub fn set_last_scene_poll(&mut self) {
        self.last_scene_poll.replace(Utc::now());
    }

    /// The age of this decides when the regular poll is due. For most devices
    /// it is the newest state of any source. One that is itself asked every
    /// minute always has a new state, which would put off the Platform API
    /// poll for good, and with it all that only that API reports. There the
    /// Platform API's own state counts.
    pub fn regular_poll_updated(&self) -> Option<DateTime<Utc>> {
        let is_asked_every_minute = self.reports_tank_water() || self.reports_scene_when_asked();
        if is_asked_every_minute && self.needs_platform_poll() {
            return self.last_http_device_state_update;
        }
        self.device_state().map(|state| state.updated)
    }

    pub fn set_kettle_base_status(&mut self, status: NotifyKettleBaseStatus) {
        let was_off_base = self
            .kettle_base_status
            .map(|prior| !prior.is_on_base())
            .unwrap_or(false);
        if was_off_base && status.is_on_base() {
            self.kettle_placed_on_base.replace(Utc::now());
        }
        self.kettle_base_status.replace(status);
    }

    pub fn set_kettle_heating_state(&mut self, state: NotifyKettleHeatingState) {
        self.kettle_heating_state.replace(state);
    }

    pub fn set_kettle_keep_warm(&mut self, keep_warm: NotifyKettleKeepWarm) {
        self.kettle_keep_warm.replace(keep_warm);
    }

    /// Minutes of keep-warm left, while the kettle is keeping warm.
    pub fn kettle_keep_warm_remaining(&self) -> Option<u8> {
        if !self.kettle_heating_state?.is_keeping_warm() {
            return None;
        }
        Some(self.kettle_keep_warm?.remaining_minutes)
    }

    pub fn set_energy_monitoring(&mut self, report: NotifyEnergyMonitoring) {
        self.energy_monitoring.replace((Utc::now(), report));
    }

    /// Tracks the energy counter of the report. This is only done once any
    /// state saved by a previous run has been restored, as otherwise
    /// last_reset would change.
    pub fn update_energy_counter(&mut self, report: &NotifyEnergyMonitoring, uptime_seconds: u64) {
        if !self.energy_counter_restored {
            return;
        }
        let now = Utc::now();
        let energy = report.energy_deciwatt_hours.0;
        let on_time = report.on_time_seconds.0;
        self.energy_counter
            .get_or_insert_with(|| EnergyCounterState::new(now, energy, on_time, uptime_seconds))
            .update(now, energy, on_time, uptime_seconds);
    }

    pub fn restore_energy_counter(&mut self, saved: EnergyCounterState) {
        self.energy_counter.get_or_insert(saved);
    }

    pub fn energy_monitoring_report(&self) -> Option<&NotifyEnergyMonitoring> {
        self.energy_monitoring.as_ref().map(|(_, report)| report)
    }

    pub fn set_last_energy_monitoring_poll(&mut self) {
        self.last_energy_monitoring_poll.replace(Utc::now());
    }

    pub fn set_last_pt_real_status_poll(&mut self) {
        self.last_pt_real_status_poll.replace(Utc::now());
    }

    pub fn supports_energy_monitoring(&self) -> bool {
        resolve_quirk(&self.sku).is_some_and(|quirk| quirk.energy_monitoring)
    }

    pub fn supports_zone_toggles(&self) -> bool {
        resolve_quirk(&self.sku).is_some_and(|quirk| quirk.zone_toggles)
    }

    /// The gradient switch goes with the zone switches, and is also offered
    /// alone for the lamps that `lamp_parts` lists
    pub fn supports_gradient_toggle(&self) -> bool {
        self.supports_zone_toggles() || crate::lamp_parts::has_gradient_switch(&self.sku)
    }

    pub fn supports_hardware_settings(&self) -> bool {
        resolve_quirk(&self.sku).is_some_and(|quirk| quirk.hardware_settings)
    }

    pub fn has_iot_topic(&self) -> bool {
        self.undoc_device_info
            .as_ref()
            .is_some_and(|info| info.entry.device_topic().is_ok())
    }

    /// AWS IoT can read this device's `ptReal` registers (`aa ...` queries
    /// and change-ACK readbacks). Reads are not control, so devices listed in
    /// `GOVEE_NO_IOT_CONTROL` keep them.
    pub fn pt_real_readable(&self) -> bool {
        self.has_iot_topic()
    }

    /// A `ptReal` write has a transport: LAN, or AWS IoT unless the device
    /// is listed in `GOVEE_NO_IOT_CONTROL`.
    pub fn pt_real_writable(&self) -> bool {
        self.lan_device.is_some() || (self.has_iot_topic() && self.iot_api_supported())
    }

    /// The zone lights of this model, empty when it has none
    pub fn zone_lights(&self) -> &'static [ZoneLightSpec] {
        resolve_quirk(&self.sku).map_or(&[], |quirk| quirk.zone_lights)
    }

    /// Whether this scene goes over LAN before the Platform API: where the
    /// model's quirk says so, or for every LAN light when `prefer_lan_scenes`
    /// is on. `Music:` effects carry settings that only the Platform API path
    /// sends. A scene that has no LAN form, such as a DIY scene or a
    /// snapshot, still goes to the Platform API.
    pub fn scene_goes_over_lan_first(&self, scene: &str) -> bool {
        self.scene_goes_over_lan_first_with(scene, lan_scenes_wanted())
    }

    /// Whether a library scene that fails over the LAN is to fail, not go to
    /// the Platform API: the setting is on, the light is on the LAN, and the
    /// scene is not a `Music:` effect, which only the Platform API sends
    pub fn scene_is_lan_only(&self, scene: &str) -> bool {
        self.scene_is_lan_only_with(scene, lan_scenes_only())
    }

    fn scene_is_lan_only_with(&self, scene: &str, lan_only: bool) -> bool {
        lan_only && self.lan_device.is_some() && !scene.starts_with("Music: ")
    }

    fn scene_goes_over_lan_first_with(&self, scene: &str, prefer_lan: bool) -> bool {
        self.lan_device.is_some()
            && !scene.starts_with("Music: ")
            && (prefer_lan
                || resolve_quirk(&self.sku).is_some_and(|quirk| quirk.scenes_over_lan_first))
    }

    pub fn supports_zone_lights(&self) -> bool {
        !self.zone_lights().is_empty()
    }

    pub fn zone_light(&self, slug: &str) -> Option<&'static ZoneLightSpec> {
        self.zone_lights().iter().find(|zone| zone.slug == slug)
    }

    /// Whether the zone lights exist as entities: the model has them and
    /// their frames can go out over LAN. The enumerator creates the lights
    /// and the segment lights start disabled by this one test, so the two
    /// must never be decided apart.
    pub fn has_zone_light_entities(&self) -> bool {
        self.supports_zone_lights() && self.lan_device.is_some()
    }

    /// Whether a zone light also switches the zone of the switch with this
    /// instance name. Such a switch is kept, with the same unique_id, but
    /// starts disabled on new installations.
    pub fn zone_light_covers_switch(&self, instance: &str) -> bool {
        self.has_zone_light_entities()
            && crate::ble::ZoneToggle::from_instance(instance)
                .is_some_and(|toggle| self.zone_lights().iter().any(|zone| zone.toggle == toggle))
    }

    pub fn energy_monitoring_poll_due(&self) -> bool {
        self.last_energy_monitoring_poll
            .is_none_or(|last| Utc::now() - last >= ENERGY_MONITORING_POLL_INTERVAL)
    }

    pub fn zone_status_hydration_needed(&self) -> bool {
        self.supports_zone_toggles()
            && (self.zone_state.is_incomplete()
                || !self.zone_state_confirmed
                || self.gradient_state.is_none()
                || !self.gradient_state_confirmed)
    }

    pub fn pt_real_status_poll_due(&self) -> bool {
        self.last_pt_real_status_poll
            .is_none_or(|last| Utc::now() - last >= PT_REAL_STATUS_POLL_INTERVAL)
    }

    pub fn radar_config_refresh_due(&self) -> bool {
        self.hardware_settings
            .radar_config_read_at
            .is_none_or(|last| Utc::now() - last >= RADAR_CONFIG_FRESH_FOR)
    }

    /// Discards the energy monitoring readings once they are too old
    /// to reflect the current state of the plug, which happens when
    /// it stops answering our polls.
    /// Returns true if readings were discarded.
    pub fn expire_energy_monitoring(&mut self) -> bool {
        self.energy_monitoring
            .take_if(|(updated, _)| Utc::now() - *updated > ENERGY_MONITORING_POLL_INTERVAL * 5)
            .is_some()
    }

    pub fn set_rice_cooker_program(&mut self, program: u8) {
        if self.rice_cooker_program != Some(program) {
            // A program change invalidates the phase until the next
            // AA 19 report for the new program arrives.
            self.rice_cooker_phase = None;
        }
        self.rice_cooker_program.replace(program);
    }

    pub fn set_rice_cooker_program_phase(&mut self, program: u8, phase: u8) {
        self.rice_cooker_program.replace(program);
        self.rice_cooker_phase.replace(phase);
    }

    pub fn set_rice_cooker_params(&mut self, params: NotifyRiceCookerProgramParams) {
        self.rice_cooker_params.replace(params);
    }

    pub fn set_humidifier_work_mode_and_param(&mut self, mode: u8, param: u8) {
        self.humidifier_work_mode.replace(mode);
        self.humidifier_param_by_mode.insert(mode, param);
    }

    /// Update the LAN device information
    pub fn set_lan_device(&mut self, device: LanDevice) {
        self.lan_device.replace(device);
        self.last_lan_device_update.replace(Utc::now());
    }

    /// Whether this device used to answer LAN status requests and no longer
    /// does. A device that never answered is unknown rather than gone.
    pub fn lan_stopped_answering(&self, now: DateTime<Utc>) -> bool {
        self.lan_device.is_some()
            && self
                .last_lan_device_status_update
                .is_some_and(|last| now - last > LAN_SILENCE_LIMIT)
    }

    /// Notes a command on its way to a light, to compare it with what the
    /// light reports next. Groups report nothing, and the brightness of any
    /// other device is not always its own.
    pub fn note_command(&mut self, route: Route, setting: Setting) {
        let now = Utc::now();
        self.outside_changes.commanded(now);
        if setting == Setting::Power(false) {
            self.off_watch.sent(now);
        } else {
            self.off_watch.stop();
        }
        if self.device_type() == DeviceType::Light {
            self.command_checks.sent(route, setting, Instant::now());
        }
        if matches!(setting, Setting::Power(false) | Setting::Brightness(0)) {
            self.scene_started = None;
        }
        // Switching the lamp changes both of its bars, whatever they were told
        if matches!(setting, Setting::Power(_)) {
            for bar in LightBar::ALL {
                self.toggle_requests.forget(bar.instance());
            }
        }
    }

    /// Says so in the log when something else than the bridge has switched the
    /// light. Call this with what the light reports before that is stored.
    pub(crate) fn note_power_report(&mut self, on: bool, route: Route) {
        if self.device_type() != DeviceType::Light {
            return;
        }
        if route == Route::Lan {
            self.watch_after_off(on);
        }
        let Some(before) = self.device_state().filter(|state| state.on_known) else {
            return;
        };
        let before = (before.on, before.updated);
        if self.outside_changes.reported(on, before, Utc::now()) {
            log::info!(
                "{self} was switched {}, but not by this bridge (reported over {route})",
                if on { "on" } else { "off" }
            );
        }
    }

    /// Says in the log when a lamp went off that needed more than one "off", and
    /// when one came back on soon after
    fn watch_after_off(&mut self, on: bool) {
        let seconds = |time: chrono::TimeDelta| time.num_milliseconds() as f64 / 1000.;
        match self.off_watch.reported(on, Utc::now()) {
            Some(Seen::WentOff {
                sends,
                after_first,
                after_last,
            }) if sends > 1 => log::info!(
                "{self} says it is off, {:.1} s after the first \"off\" and {:.1} s after \
                 the last of {sends}",
                seconds(after_first),
                seconds(after_last)
            ),
            Some(Seen::CameBackOn {
                sends,
                was_off_for,
                after_last,
            }) => log::warn!(
                "{self} came back on after saying for {:.1} s that it was off. That is {:.1} s \
                 after the last \"off\", of {sends} in all",
                seconds(was_off_for),
                seconds(after_last)
            ),
            Some(Seen::WentOff { .. }) | None => {}
        }
    }

    /// Compares what the light itself just reported with the last commands
    pub(crate) fn check_commands(&mut self, on: Option<bool>, percent: Option<u8>) {
        let now = Instant::now();
        let mut missed_by_account = false;
        for missed in self.command_checks.reported(on, percent, now) {
            missed_by_account |= missed.route == Route::Iot;
            log::info!(
                "{self} was told {} over {}, but reports {}. If nothing else changed it \
                 since, the light ignored the command",
                missed.wanted,
                missed.route,
                missed.reported
            );
        }
        if missed_by_account {
            self.remedy_account_misses(now);
        }
    }

    fn remedy_account_misses(&mut self, now: Instant) {
        let in_a_row = self.command_checks.account_misses_in_a_row();
        let tally = self.command_checks.account_tally();
        let has_api_key = self.http_device_info.is_some();
        match self
            .account_commands
            .missed(in_a_row, tally, has_api_key, now)
        {
            Some(Remedy::UseApiKey) => log::warn!(
                "{self} did not follow {in_a_row} commands in a row that went through the \
                 Govee account. Its commands use the API key for the next {} hours",
                API_KEY_FOR.as_secs() / 3600
            ),
            Some(Remedy::SuggestSetting) => log::warn!(
                "{self} did not follow {} of {} commands that went through the Govee \
                 account. If it does not react at times, turn on the setting \
                 repeat_missed_commands (GOVEE_REPEAT_MISSED_COMMANDS=true): {LIGHT_SETTINGS_URL}",
                tally.not_followed,
                tally.followed.saturating_add(tally.not_followed)
            ),
            Some(Remedy::SuggestApiKey) => log::warn!(
                "{self} did not follow {in_a_row} commands in a row that went through the \
                 Govee account. With a Govee API key they could go another way: \
                 {LIGHT_SETTINGS_URL}"
            ),
            None => {}
        }
    }

    /// Takes note of a message from the device over the Govee account.
    /// `says_what_it_shows` is whether it has its power, brightness or colour.
    pub(crate) fn note_account_report(
        &mut self,
        transaction: Option<&str>,
        says_what_it_shows: bool,
    ) {
        self.account_commands
            .reported(&self.id, transaction, says_what_it_shows);
    }

    /// Whether this light goes on missing what is sent through the Govee
    /// account, so that the API key is used for now
    pub fn uses_api_key_for_now(&self) -> bool {
        self.account_commands.prefers_api_key(Instant::now())
    }

    /// Update the LAN device status information with what the device reported
    pub fn set_lan_device_status(&mut self, status: LanDeviceStatus) -> bool {
        self.check_commands(Some(status.on), Some(status.brightness));
        self.note_power_report(status.on, Route::Lan);
        self.store_lan_device_status(status)
    }

    fn store_lan_device_status(&mut self, status: LanDeviceStatus) -> bool {
        let changed = self
            .lan_device_status
            .as_ref()
            .map(|prior| *prior != status)
            .unwrap_or(true);
        self.lan_device_status.replace(status);
        self.last_lan_device_status_update.replace(Utc::now());
        self.follow_scene_through_power(self.compute_lan_device_state());
        changed
    }

    /// Records that a command turned the lamp on without a power frame (an
    /// H2800 zone-on frame does that). The newest known status is kept, with
    /// only `on` changed, and stamped now so that `device_state` returns it.
    /// Nothing is made up for the main light: the status request that
    /// follows the command replaces this.
    ///
    /// The cached IoT status is marked on as well, without a new time. The
    /// lamp echoes the command over IoT before it reports its status, and
    /// the echo re-stamps that cache: left at "off" it would be the newest
    /// state until the status arrived.
    pub fn assume_lamp_on(&mut self) {
        if let Some(iot) = self.iot_device_status.as_mut() {
            iot.on = true;
        }
        let status = match self.device_state() {
            Some(newest) => LanDeviceStatus {
                on: true,
                brightness: newest.brightness,
                color: newest.color,
                color_temperature_kelvin: newest.kelvin,
                mode: newest.mode,
            },
            None => LanDeviceStatus {
                on: true,
                brightness: 0,
                color: DeviceColor::default(),
                color_temperature_kelvin: 0,
                mode: None,
            },
        };
        self.store_lan_device_status(status);
    }

    pub fn set_iot_device_status(&mut self, status: LanDeviceStatus) {
        self.iot_device_status.replace(status);
        self.last_iot_device_status_update.replace(Utc::now());
        self.follow_scene_through_power(self.compute_iot_device_state());
    }

    pub fn set_http_device_info(&mut self, info: HttpDeviceInfo) {
        let first = self.http_device_info.replace(info).is_none();
        self.last_http_device_update.replace(Utc::now());
        // A music style reported before the Platform API's styles were known
        // can be named now. Only now: the device list is fetched again every
        // few minutes, and an old report must not come back with it
        if !first {
            return;
        }
        if let Some(report @ LightModeReport::Music { .. }) = self.reported_light_mode {
            self.apply_light_mode_report(report);
        }
    }

    /// The scale of a listed model
    fn brightness_scale(&self) -> Option<BrightnessScale> {
        BrightnessScale::of_model(&self.sku)
            .filter(|scale| scale.every_lamp || self.reported_over_100 == Some(true))
    }

    /// Takes note of a brightness as the light reported it, which may tell on
    /// which scale it does. Call this before converting it.
    pub(crate) fn note_reported_brightness(&mut self, reported: u32, source: BrightnessSource) {
        let (limit, key, noted) = match BrightnessScale::of_model(&self.sku) {
            Some(scale) if scale.every_lamp => return,
            Some(_) => (100, self.id.clone(), &mut self.reported_over_100),
            None if self.device_type() != DeviceType::Light => return,
            None => (
                UNLISTED_OVER_100,
                format!("{} {source:?}", self.id),
                match source {
                    BrightnessSource::Platform => &mut self.reported_over_100,
                    BrightnessSource::Iot => &mut self.iot_reported_over_100,
                },
            ),
        };
        if *noted == Some(true) {
            return;
        }
        if reported > limit {
            *noted = Some(true);
            crate::cache::remember(BRIGHTNESS_SCALE_TOPIC, &key);
            log::info!(
                "{self} reported a brightness of {reported}, so it is not a percentage. \
                 It is converted from now on"
            );
        } else if noted.is_none() {
            *noted = Some(crate::cache::is_remembered(BRIGHTNESS_SCALE_TOPIC, &key));
        }
    }

    /// A brightness reported by the Platform API or AWS IoT as the percentage
    /// that sets it
    pub(crate) fn reported_brightness_percent(
        &self,
        reported: u32,
        source: BrightnessSource,
    ) -> u8 {
        let unlisted = || {
            let over_100 = match source {
                BrightnessSource::Platform => self.reported_over_100,
                BrightnessSource::Iot => self.iot_reported_over_100,
            };
            (BrightnessScale::of_model(&self.sku).is_none() && over_100 == Some(true))
                .then_some(UNLISTED_BRIGHTNESS_SCALE)
        };
        match self.brightness_scale().or_else(unlisted) {
            Some(scale) => scale.percent(reported),
            None => reported.min(100) as u8,
        }
    }

    /// The number to send over AWS IoT for a brightness in percent. The
    /// Platform API takes a percentage from every lamp; over AWS IoT, a lamp of
    /// a listed model is taken to use the scale it reports. For any other this
    /// stays a percentage, whatever it reports, as nobody has tried it.
    pub(crate) fn iot_brightness_to_send(&self, percent: u8) -> u8 {
        match self.brightness_scale() {
            Some(scale) => scale.as_reported(percent),
            None => percent,
        }
    }

    /// Whether to set the brightness through the Platform API although AWS IoT
    /// could be used. It takes a percentage from every lamp, and nobody has
    /// confirmed what a lamp with a scale of its own takes over AWS IoT. That
    /// goes for every H6054, as one that has only been dim since the bridge
    /// first saw it can't be told apart.
    pub(crate) fn prefers_platform_brightness(&self) -> bool {
        self.sku == "H6054" || self.brightness_scale().is_some()
    }

    pub fn set_http_device_state(&mut self, mut state: HttpDeviceState) {
        if let Some(reported) = state
            .capabilities
            .iter()
            .find(|cap| cap.instance == "brightness")
            .and_then(|cap| cap.state.pointer("/value")?.as_u64())
        {
            self.note_reported_brightness(
                reported.try_into().unwrap_or(u32::MAX),
                BrightnessSource::Platform,
            );
        }
        // Before the value of a pending command stands in for a late report
        let reported = |instance: &str| {
            state
                .capabilities
                .iter()
                .find(|cap| cap.instance == instance)
                .and_then(|cap| cap.state.pointer("/value")?.as_u64())
        };
        let on = reported("powerSwitch").map(|value| value != 0);
        let percent = reported("brightness").map(|value| {
            let value = value.try_into().unwrap_or(u32::MAX);
            self.reported_brightness_percent(value, BrightnessSource::Platform)
        });
        self.check_commands(on, percent);
        // A light that reports by itself is not judged by this late answer
        let reports_itself = self.lan_device_status.is_some() || self.iot_device_status.is_some();
        if let Some(on) = on.filter(|_| !reports_itself && !says_offline(&state)) {
            self.note_power_report(on, Route::Platform);
        }
        for cap in &state.capabilities {
            if let Some(value) = cap.state.pointer("/value").and_then(|v| v.as_i64()) {
                self.note_toggle_report(&cap.instance, value != 0);
                if cap.instance == OSCILLATION_INSTANCE {
                    self.note_platform_oscillation(value != 0, Instant::now());
                }
            }
        }
        if let Some(pending) = self.pending_platform_control.clone() {
            let fresh = Utc::now()
                .signed_duration_since(pending.issued)
                .num_seconds()
                < PENDING_CONTROL_WINDOW_SECS;
            let cap = state
                .capabilities
                .iter_mut()
                .find(|c| c.instance.eq_ignore_ascii_case(&pending.instance));
            match cap {
                Some(cap) if fresh && cap.state.pointer("/value") != Some(&pending.value) => {
                    // Stale: keep showing the value the control request set
                    log::info!(
                        "Platform API state for {} {} lags the last command; keeping {}",
                        self.id,
                        pending.instance,
                        pending.value
                    );
                    cap.state = serde_json::json!({ "value": pending.value });
                }
                _ => {
                    self.pending_platform_control.take();
                }
            }
        }
        self.keep_scene_through_late_off(&mut state);
        if self.leaves_out_known_power(&state) {
            log::info!("The Platform API state for {self} leaves out whether it is on");
            self.merge_http_device_state(state);
            return;
        }
        self.http_device_state.replace(state);
        self.last_http_device_state_update.replace(Utc::now());
        self.follow_scene_through_power(self.compute_http_device_state());
    }

    /// Whether a state reply of the Platform API is incomplete: it does not
    /// mention the power, which an earlier one did. A power that is not known
    /// is shown as off, so taking such a reply as the whole state would switch
    /// a lit light off in Home Assistant. A device that Govee calls offline
    /// goes on being shown as off.
    fn leaves_out_known_power(&self, state: &HttpDeviceState) -> bool {
        let was_known = self
            .get_state_capability_by_instance("powerSwitch")
            .is_some_and(|cap| cap.state.pointer("/value").is_some_and(|v| v.is_u64()));
        was_known && !says_offline(state) && state.capability_by_instance("powerSwitch").is_none()
    }

    /// A scene switches the light on, which the Platform API can take several
    /// seconds to report. Its "off" just after the bridge started one is taken
    /// for such a late answer: it would end the scene, whose name no later
    /// report brings back. Not once the light has been switched off since, by
    /// the bridge or as far as the LAN or AWS IoT tell.
    fn keep_scene_through_late_off(&mut self, state: &mut HttpDeviceState) {
        let just_started = self.device_type() == DeviceType::Light
            && self
                .scene_started
                .is_some_and(|at| at.elapsed().as_secs() < PENDING_CONTROL_WINDOW_SECS as u64);
        let is_offline = says_offline(state);
        let Some(power) = state
            .capabilities
            .iter_mut()
            .find(|cap| cap.instance == "powerSwitch")
        else {
            return;
        };
        let is_off = power.state.pointer("/value").and_then(|v| v.as_u64()) == Some(0);
        self.awaits_scene_power = just_started && is_off && !is_offline;
        if self.awaits_scene_power {
            log::info!(
                "Platform API state for {self} says it is off, but a scene has just been \
                 started; keeping it on until a later answer"
            );
            power.state = serde_json::json!({ "value": 1 });
        }
    }

    /// Whether another Platform API state is needed to tell if the light is on
    /// after a scene was started
    pub fn awaits_scene_power(&self) -> bool {
        self.awaits_scene_power
    }

    /// Takes over what an incomplete reply does mention. The rest keeps its
    /// last known value, and the state its time, so that a newer report over
    /// the LAN or AWS IoT still counts for more.
    fn merge_http_device_state(&mut self, state: HttpDeviceState) {
        let Some(known) = &mut self.http_device_state else {
            return;
        };
        for cap in state.capabilities {
            let known_cap = known
                .capabilities
                .iter_mut()
                .find(|c| c.instance.eq_ignore_ascii_case(&cap.instance));
            match known_cap {
                Some(known_cap) => *known_cap = cap,
                None => known.capabilities.push(cap),
            }
        }
    }

    /// Apply a control request that the Platform API reported as
    /// successful to the cached Platform API state, so the new state is
    /// reported at once instead of after the follow-up poll. Returns true
    /// when the cached state changed.
    pub fn apply_platform_control(&mut self, instance: &str, value: serde_json::Value) -> bool {
        let Some(state) = self.http_device_state.as_mut() else {
            return false;
        };
        let Some(cap) = state
            .capabilities
            .iter_mut()
            .find(|c| c.instance.eq_ignore_ascii_case(instance))
        else {
            return false;
        };
        cap.state = serde_json::json!({ "value": value.clone() });
        self.last_http_device_state_update.replace(Utc::now());
        self.pending_platform_control
            .replace(PendingPlatformControl {
                instance: instance.to_string(),
                value,
                issued: Utc::now(),
            });
        true
    }

    /// True while a recent control request still waits for the Platform
    /// API state to agree with it
    pub fn has_pending_platform_control(&self) -> bool {
        self.pending_platform_control.as_ref().is_some_and(|p| {
            Utc::now().signed_duration_since(p.issued).num_seconds() < PENDING_CONTROL_WINDOW_SECS
        })
    }

    pub fn set_undoc_device_info(
        &mut self,
        entry: crate::undoc_api::DeviceEntry,
        room_name: Option<&str>,
    ) {
        self.undoc_device_info.replace(UndocDeviceInfo {
            entry,
            room_name: room_name.map(|s| s.to_string()),
        });
        self.last_undoc_device_info_update.replace(Utc::now());
    }

    pub fn compute_iot_device_state(&self) -> Option<DeviceState> {
        let updated = self.last_iot_device_status_update?;
        let status = self.iot_device_status.as_ref()?;

        Some(DeviceState {
            on: status.on,
            on_known: true,
            light_on: if self.device_type() == DeviceType::Light {
                Some(status.on)
            } else {
                self.nightlight_state.as_ref().map(|s| s.on)
            },
            online: None,
            brightness: status.brightness,
            color: status.color,
            kelvin: status.color_temperature_kelvin,
            scene: self.shown_scene_name().map(str::to_string),
            mode: status.mode,
            mode_updated: status.mode.and(self.last_iot_mode_update),
            source: "AWS IoT API",
            updated,
        })
    }

    pub fn compute_lan_device_state(&self) -> Option<DeviceState> {
        let updated = self.last_lan_device_status_update?;
        let status = self.lan_device_status.as_ref()?;

        // The LAN devStatus response doesn't carry a mode field; carry over
        // the last mode learned via AWS IoT, if any. Keep the original IoT
        // observation time in `mode_updated`: this projection's `updated` is
        // the LAN poll time, which would present an hours-old mode as fresh.
        let (mode, mode_updated) = match status.mode {
            Some(mode) => (Some(mode), Some(updated)),
            None => match self.iot_device_status.as_ref().and_then(|s| s.mode) {
                Some(mode) => (Some(mode), self.last_iot_mode_update),
                None => (None, None),
            },
        };

        Some(DeviceState {
            on: status.on,
            on_known: true,
            light_on: Some(status.on), // assumption: LAN API == light
            online: None,
            brightness: status.brightness,
            color: status.color,
            kelvin: status.color_temperature_kelvin,
            scene: self.shown_scene_name().map(str::to_string),
            mode,
            mode_updated,
            source: "LAN API",
            updated,
        })
    }

    pub fn compute_http_device_state(&self) -> Option<DeviceState> {
        let updated = self.last_http_device_state_update?;
        let state = self.http_device_state.as_ref()?;

        let mut online = None;
        let mut on = false;
        let mut on_known = false;
        let mut light_on = None;
        let mut brightness = 0;
        let mut color = DeviceColor::default();
        let mut kelvin = 0;

        #[derive(serde::Deserialize)]
        struct IntegerValueState {
            value: u32,
        }
        #[derive(serde::Deserialize)]
        struct BoolValueState {
            value: bool,
        }

        let light_instance = self.get_light_power_toggle_instance_name();

        for cap in &state.capabilities {
            if let Ok(value) = serde_json::from_value::<IntegerValueState>(cap.state.clone()) {
                if light_instance
                    .map(|inst| inst == cap.instance.as_str())
                    .unwrap_or(false)
                {
                    light_on.replace(value.value != 0);
                }

                match cap.instance.as_str() {
                    "powerSwitch" => {
                        on = value.value != 0;
                        on_known = true;
                    }
                    "colorRgb" => {
                        color = DeviceColor {
                            r: ((value.value >> 16) & 0xff) as u8,
                            g: ((value.value >> 8) & 0xff) as u8,
                            b: (value.value & 0xff) as u8,
                        };
                    }
                    "brightness" => {
                        brightness = self
                            .reported_brightness_percent(value.value, BrightnessSource::Platform);
                    }
                    "colorTemperatureK" => {
                        kelvin = value.value;
                    }
                    _ => {}
                }
            } else if cap.instance == "online" {
                if let Ok(value) = serde_json::from_value::<BoolValueState>(cap.state.clone()) {
                    online.replace(value.value);
                }
            }
        }

        // The Platform API doesn't report a work mode for lights; carry over
        // the last mode learned via AWS IoT, if any, keeping the original IoT
        // observation time (see compute_lan_device_state).
        let mode = self.iot_device_status.as_ref().and_then(|s| s.mode);
        let mode_updated = mode.and(self.last_iot_mode_update);

        Some(DeviceState {
            on,
            on_known,
            light_on,
            online,
            brightness,
            color,
            kelvin,
            scene: self.shown_scene_name().map(str::to_string),
            mode,
            mode_updated,
            source: "PLATFORM API",
            updated,
        })
    }

    /// Records that the bridge has just turned a group on or off. Govee
    /// reports no status for a group, so this is all there is to go on.
    /// Returns false for any other device, which reports its own state.
    pub fn assume_group_power(&mut self, on: bool) -> bool {
        if !self.is_group() {
            return false;
        }
        self.assumed_group_power.replace((on, Utc::now()));
        true
    }

    /// Records what the bridge has just asked a group to show
    pub fn assume_group_light(&mut self, light: GroupLight) {
        if !self.is_group() {
            return;
        }
        let assumed = &mut self.assumed_group_light;
        match light {
            GroupLight::Colour(color) => {
                assumed.color = color;
                assumed.kelvin = 0;
            }
            GroupLight::Kelvin(kelvin) => {
                assumed.color = DeviceColor::default();
                assumed.kelvin = kelvin;
            }
            GroupLight::Brightness(percent) => assumed.brightness = Some(percent),
        }
    }

    /// What the bridge last asked a group to do, standing in for its state.
    /// Until a brightness has been asked for, it is taken to be full.
    fn compute_assumed_group_state(&self) -> Option<DeviceState> {
        let (on, updated) = self.assumed_group_power?;
        if !self.is_group() {
            return None;
        }
        Some(DeviceState {
            on,
            on_known: true,
            light_on: Some(on),
            online: None,
            brightness: if on {
                self.assumed_group_light.brightness.unwrap_or(100)
            } else {
                0
            },
            color: self.assumed_group_light.color,
            kelvin: self.assumed_group_light.kelvin,
            scene: self.shown_scene_name().map(str::to_string),
            mode: None,
            mode_updated: None,
            source: "ASSUMED",
            updated,
        })
    }

    /// Returns the most recently received state information
    pub fn device_state(&self) -> Option<DeviceState> {
        let mut candidates = vec![];

        if let Some(state) = self.compute_assumed_group_state() {
            candidates.push(state);
        }

        if let Some(state) = self.compute_lan_device_state() {
            candidates.push(state);
        }
        if let Some(state) = self.compute_http_device_state() {
            candidates.push(state);
        }
        if let Some(state) = self.compute_iot_device_state() {
            candidates.push(state);
        }

        candidates.sort_by_key(|a| a.updated);

        candidates.pop()
    }

    /// Returns the active scene name, if any
    pub fn active_scene_name(&self) -> Option<&str> {
        self.active_scene.as_deref()
    }

    /// The scene name to publish: the active scene, or else a scene that is
    /// about to be started again, so that Home Assistant does not see the
    /// scene end for the moment in between. Logic must use
    /// `active_scene_name`.
    pub fn shown_scene_name(&self) -> Option<&str> {
        self.active_scene_name().or_else(|| {
            self.pending_scene_restore(3 * crate::hass_mqtt::zone_light::ZONE_SCENE_RESTORE_DELAY)
        })
    }

    /// The name of the scene to start again, while it is younger than
    /// `max_age`. A second zone command inside the delay finds the scene
    /// here; an old leftover is never returned.
    pub fn pending_scene_restore(&self, max_age: Duration) -> Option<&str> {
        self.pending_scene_restore
            .as_ref()
            .filter(|(_, at, _)| at.elapsed() < max_age)
            .map(|(name, _, _)| name.as_str())
    }

    /// `generation` is the control generation of the command that sets it,
    /// whose restore task owns the value
    pub fn set_pending_scene_restore(&mut self, scene: &str, generation: u64) {
        self.pending_scene_restore = Some((scene.to_string(), Instant::now(), generation));
    }

    /// Drops the pending restore if the task of `generation` owns it. A later
    /// command that chained from it has set its own and keeps it.
    pub fn withdraw_pending_scene_restore(&mut self, generation: u64) -> bool {
        let owned = self
            .pending_scene_restore
            .as_ref()
            .is_some_and(|(_, _, owner)| *owner == generation);
        if owned {
            self.pending_scene_restore = None;
        }
        owned
    }

    /// Removes and returns it, whatever its age
    pub fn take_pending_scene_restore(&mut self) -> Option<String> {
        self.pending_scene_restore.take().map(|(name, _, _)| name)
    }

    /// Returns the full cached scene catalog metadata, if available
    pub fn scene_catalog_cache(&self) -> Option<&SceneCatalogCache> {
        self.scene_catalog_cache.as_ref()
    }

    /// Caches the scene catalog for this device
    pub fn set_scene_catalog(&mut self, catalog: SceneCatalogCache) {
        self.scene_catalog_cache = Some(catalog);
    }

    /// Drops the cached scene catalog so the next request refetches it. Used by the
    /// MQTT cache-purge button, which otherwise only clears the on-disk cache.
    pub fn clear_scene_catalog(&mut self) {
        self.scene_catalog_cache = None;
    }

    /// Records the active scene name the bridge just applied, or clears it.
    /// We do NOT clear based on observed color changes: Govee scenes animate their
    /// colors, so a poll-time color diff is not a reliable "scene ended" signal and
    /// caused the bridge to forget scenes it had correctly set. The scene is cleared
    /// by the explicit command paths that move the light to a solid color/temperature,
    /// and by `follow_scene_through_power` when the device reports the light off.
    pub fn set_active_scene(&mut self, scene: Option<&str>) {
        if scene.is_some() {
            self.command_checks.forget_brightness();
        }
        self.active_scene = scene.map(|s| s.to_string());
        self.scene_before_off = None;
        self.effect_speed = None;
        self.scene_from_report = false;
        self.reported_light_mode = None;
        let now = Instant::now();
        self.scene_commanded = Some(now);
        self.scene_started = scene.is_some().then_some(now);
        self.pending_scene_restore = None;
    }

    /// Stores which scene each reported code stands for, and names the scene
    /// of a report that arrived before the first catalog did. A refreshed
    /// catalog does not bring an old report back.
    pub fn set_scene_names_by_code(&mut self, names: HashMap<u16, String>) {
        let first = self.scene_names_by_code.is_empty();
        self.scene_names_by_code = names;
        if !first {
            return;
        }
        if let Some(report) = self.reported_light_mode {
            self.apply_light_mode_report(report);
        }
    }

    /// Takes the scene from what a light says it is showing, so that a scene
    /// picked in the Govee app is known here too.
    ///
    /// A status report can be older than a command the bridge has just sent,
    /// so a report that closely follows one is skipped. The light announces
    /// the change that the command made, and the status asked for then (see
    /// `State::request_status_after_mode_change`) arrives after this window.
    pub fn set_reported_light_mode(&mut self, report: LightModeReport) {
        let just_commanded = self
            .scene_commanded
            .is_some_and(|at| at.elapsed() < SCENE_COMMAND_SETTLE);
        if just_commanded {
            return;
        }
        // On a light whose styles the bridge switches over LAN, the reported
        // sensitivity is the one the bridge writes, so the Music Sensitivity
        // entity shows the light's own value, a change made in the Govee app
        // included. Taken as the report arrives: applying a report again, to
        // name its style, must not undo a value set since
        if let LightModeReport::Music { sensitivity, .. } = report {
            if crate::music::reports_written_sensitivity(&self.sku) && sensitivity <= 100 {
                self.music_sensitivity = Some(sensitivity);
            }
        }
        self.reported_light_mode = Some(report);
        self.apply_light_mode_report(report);
    }

    fn apply_light_mode_report(&mut self, report: LightModeReport) {
        match report {
            LightModeReport::Scene(code) => match self.scene_names_by_code.get(&code).cloned() {
                Some(name) => {
                    if self.active_scene.as_ref() != Some(&name) {
                        self.effect_speed = None;
                    }
                    self.active_scene = Some(name);
                    self.scene_from_report = true;
                }
                // Not in this model's catalog, or the model reports its scenes
                // some other way. A scene the bridge set stays, as a light
                // reports a code of its own for those. A scene named from an
                // earlier report is over.
                None => {
                    log::debug!("{self} reports scene code {code}, which has no known name");
                    if self.scene_from_report {
                        self.forget_reported_scene();
                    }
                }
            },
            LightModeReport::Music { style, .. } => match self.offered_music_effect(style) {
                Some(name) => {
                    self.active_scene = Some(name);
                    self.scene_from_report = true;
                }
                // As for a scene code with no name: a style the bridge set
                // stays, an effect named from an earlier report is over
                None => {
                    log::debug!("{self} reports music style {style:#04x}, which has no known name");
                    if self.scene_from_report {
                        self.forget_reported_scene();
                    }
                }
            },
            LightModeReport::Other(mode) => {
                if self.scene_from_report {
                    self.forget_reported_scene();
                    return;
                }
                // For a scene the bridge set, only the mode known to mean a
                // solid colour ends it: what other models report while
                // playing such a scene has not been seen. Music modes, DIY
                // scenes and snapshots have no code and are left alone.
                let playing_catalog_scene = self.active_scene.as_ref().is_some_and(|active| {
                    self.scene_names_by_code.values().any(|name| name == active)
                });
                if mode == SOLID_COLOUR_MODE && playing_catalog_scene {
                    self.active_scene = None;
                }
            }
        }
    }

    /// `None` if nothing has been asked of the part since the bridge started
    pub fn lamp_part_state(&self, slug: &str) -> Option<PartState> {
        self.lamp_parts.get(slug).copied()
    }

    pub fn set_lamp_part_state(&mut self, slug: &'static str, state: PartState) {
        self.lamp_parts.insert(slug, state);
    }

    /// The colours that the Vibrant effect blends
    pub fn vibrant_slots(&self) -> [VibrantSlot; VIBRANT_SLOTS] {
        self.vibrant_slots.unwrap_or(DEFAULT_SLOTS)
    }

    /// Sets one of the colours, counted from 0, or switches it. Without a
    /// colour it keeps the one it has. A slot that does not exist is ignored.
    pub fn set_vibrant_slot(&mut self, slot: usize, rgb: Option<(u8, u8, u8)>, on: bool) {
        let mut slots = self.vibrant_slots();
        if let Some(entry) = slots.get_mut(slot) {
            if let Some(rgb) = rgb {
                entry.rgb = rgb;
            }
            entry.on = on;
            self.vibrant_slots = Some(slots);
        }
    }

    pub fn set_effects_with_speed(&mut self, effects: HashSet<String>) {
        self.effects_with_speed = effects;
    }

    /// Whether any offered effect has a speed to set
    pub fn has_effect_speed(&self) -> bool {
        !self.effects_with_speed.is_empty()
    }

    /// The speed of the active effect; `None` when no effect with a speed is
    /// playing
    pub fn effect_speed(&self) -> Option<u8> {
        let active = self.active_scene.as_ref()?;
        self.effects_with_speed.contains(active).then(|| {
            self.effect_speed
                .unwrap_or(crate::scene_speed::NORMAL_SPEED)
        })
    }

    pub fn set_effect_speed(&mut self, percent: u8) {
        self.effect_speed = Some(percent.min(100));
    }

    /// The music style that an effect name (`Music: <style>`) stands for, if
    /// this device takes it without the Platform API and can be reached that way
    pub fn direct_music_style(&self, effect: &str) -> Option<DirectStyle> {
        let found = crate::music::direct_music_style(&self.sku, effect.strip_prefix("Music: ")?)?;
        let has_account = self.has_iot_topic() && self.iot_control_allowed();
        let is_reachable =
            self.lan_device.is_some() || (found.route == StyleRoute::AccountFirst && has_account);
        is_reachable.then_some(found)
    }

    /// The `Music: <style>` effect this device offers for a reported style
    /// id, spelt as the Platform API offers it
    fn offered_music_effect(&self, style: u8) -> Option<String> {
        let name = crate::music::music_style_name(&self.sku, style)?;
        let option = self
            .http_device_info
            .as_ref()?
            .capability_by_instance("musicMode")?
            .music_mode_options()?
            .iter()
            .find(|option| option.name.eq_ignore_ascii_case(name))?;
        Some(format!("Music: {}", option.name))
    }

    fn forget_reported_scene(&mut self) {
        self.active_scene = None;
        self.effect_speed = None;
        self.scene_from_report = false;
    }

    /// Sensitivity to apply on the next `Music:` effect selection. The fallback
    /// is the Platform API's own default, so an untouched install sends exactly
    /// what it sent before the preference existed.
    pub fn music_sensitivity(&self) -> u8 {
        self.music_sensitivity
            .unwrap_or(crate::platform_api::DEFAULT_MUSIC_SENSITIVITY)
    }

    /// The user's stored preference, if one has been chosen. Keeping the raw
    /// `Option` separate from [`Self::music_sensitivity`] lets Home Assistant
    /// report "unknown" instead of presenting the fallback as observed state.
    pub fn music_sensitivity_value(&self) -> Option<u8> {
        self.music_sensitivity
    }

    /// Store the sensitivity for the next `Music:` effect selection. Values are
    /// clamped rather than rejected: Govee's own range is 0-100 and HA can send
    /// anything the user types into the number box.
    pub fn set_music_sensitivity(&mut self, value: u8) {
        self.music_sensitivity = Some(value.min(100));
    }

    /// Forget the stored preference, returning the entity to "unknown" and the
    /// next `Music:` effect to the historical default. Driven by the Clear
    /// Music Sensitivity button; Home Assistant cannot reach "unset" through a
    /// number entity, because it reads `payload_reset` on the state topic and
    /// never publishes it to the command topic.
    pub fn clear_music_sensitivity(&mut self) {
        self.music_sensitivity = None;
    }

    /// Clears the remembered scene if the device reports the light powered off.
    /// "Off" is an unambiguous, non-animating signal that no scene is playing, so it
    /// recovers the common case where the light is turned off outside the bridge
    /// (Govee app, physical button, another integration) without the animation
    /// false-positives the old color-diff check produced. Color changes while the
    /// light stays on remain "last applied by the bridge" until a bridge command
    /// moves it off the scene.
    ///
    /// A light that is switched on again goes back to the scene it was playing.
    /// Some, such as the H7076, never report which one, so the scene is kept
    /// while the light is off. A colour or scene command discards it, and a
    /// light that does report its mode has the last word.
    fn follow_scene_through_power(&mut self, source_state: Option<DeviceState>) {
        let Some(is_light_on) = source_state.map(|s| s.light_on.unwrap_or(s.on)) else {
            return;
        };
        if is_light_on {
            if let Some((scene, from_report)) = self.scene_before_off.take() {
                if self.active_scene.is_none() {
                    self.active_scene = Some(scene);
                    self.scene_from_report = from_report;
                    // The light can report its mode just before it is known to
                    // be on, often as a scene code that names no scene
                    if let Some(report) = self.reported_light_mode {
                        self.apply_light_mode_report(report);
                    }
                }
            }
        } else {
            if let Some(scene) = self.active_scene.take() {
                if self.device_type() == DeviceType::Light {
                    self.scene_before_off = Some((scene, self.scene_from_report));
                }
            }
            self.effect_speed = None;
            self.pending_scene_restore = None;
            self.scene_from_report = false;
            self.scene_started = None;
            // A light goes on reporting its last scene while it is off
            self.reported_light_mode.take();
        }
    }

    pub fn device_type(&self) -> DeviceType {
        if let Some(info) = &self.http_device_info {
            info.device_type.clone()
        } else if let Some(q) = resolve_quirk(&self.sku) {
            q.device_type.clone()
        } else {
            DeviceType::Light
        }
    }

    /// Indicate whether we require the platform API data in order
    /// to correctly report the device
    pub fn needs_platform_poll(&self) -> bool {
        if !self.iot_api_supported() || self.uses_api_key_for_now() {
            return true;
        }

        let device_type = self.device_type();
        match (device_type, self.sku.as_str()) {
            (_, "H7160") => false,
            (DeviceType::Humidifier, _) => true,
            (DeviceType::Light, _) => false,
            (DeviceType::Kettle, _) => true,
            _ => true,
        }
    }

    pub fn pollable_via_lan(&self) -> bool {
        self.lan_device.is_some()
    }

    pub fn pollable_via_iot(&self) -> bool {
        if !self.iot_api_supported() || self.uses_api_key_for_now() {
            return false;
        }
        let device_type = self.device_type();
        matches!(
            (device_type, self.sku.as_str()),
            (_, "H7160") | (DeviceType::Light, _)
        )
    }

    pub fn avoid_platform_api(&self) -> bool {
        if let Some(quirk) = self.resolve_quirk() {
            if quirk.avoid_platform_api {
                return true;
            }
            if self.lan_device.is_some()
                && !self
                    .http_device_info
                    .as_ref()
                    .map(|info| info.supports_rgb())
                    .unwrap_or(false)
            {
                // Conflicting information:
                // Platform API says that this device isn't
                // a light, but the LAN API support suggests
                // that it is a light!
                // Therefore we will not trust the Platform API
                return true;
            }
        }
        false
    }

    pub fn resolve_quirk(&self) -> Option<Quirk> {
        match resolve_quirk(&self.sku) {
            Some(q) => Some(q.clone()),
            None => {
                // It's an unknown device, but since it showed up via LAN disco,
                // we can assume that it is a light
                if self.lan_device.is_some() {
                    Some(Quirk::light(Cow::Owned(self.sku.to_string()), BULB).with_lan_api())
                } else {
                    None
                }
            }
        }
    }

    pub fn get_capability_by_instance(&self, instance: &str) -> Option<&DeviceCapability> {
        self.http_device_info
            .as_ref()
            .and_then(|info| info.capability_by_instance(instance))
    }

    pub fn get_state_capability_by_instance(
        &self,
        instance: &str,
    ) -> Option<&DeviceCapabilityState> {
        self.http_device_state
            .as_ref()
            .and_then(|info| info.capability_by_instance(instance))
    }

    pub fn get_light_power_toggle_instance_name(&self) -> Option<&'static str> {
        match self.device_type() {
            DeviceType::Light => Some("powerSwitch"),
            _ => {
                // If the device's primary function is not a light,
                // then we need to avoid powering on its other function
                // here.  If it has a nightlight capability, that is
                // probably what we are controlling.
                // We may need to expand this to other power toggles
                // in the future.
                if self
                    .get_capability_by_instance("nightlightToggle")
                    .is_some()
                {
                    Some("nightlightToggle")
                } else {
                    None
                }
            }
        }
    }

    pub fn get_color_temperature_range(&self) -> Option<(u32, u32)> {
        let quirk = self.resolve_quirk();

        // The range reported by the Platform API reflects what the
        // device actually supports, unless the quirk tells us that the
        // platform metadata for this SKU is unreliable.
        let platform_range = if quirk.as_ref().is_some_and(|q| q.avoid_platform_api) {
            None
        } else {
            self.http_device_info
                .as_ref()
                .and_then(|info| info.get_color_temperature_range())
                // An empty or inverted range is not usable
                .filter(|(min, max)| *min > 0 && min < max)
        };

        if let Some(quirk) = quirk {
            return match quirk.color_temp_range {
                None => None,
                // The generic default is just a guess; prefer the real
                // range when Govee tells us what it is. Sending a value
                // outside the supported range can leave some devices
                // (eg: H60C1) on but emitting no light.
                Some(range) if range == DEFAULT_COLOR_TEMP_RANGE => platform_range.or(Some(range)),
                // An explicit per-SKU range always wins
                Some(range) => Some(range),
            };
        }

        if self.lan_device.is_some() {
            // LAN API support suggests that it is a light
            return platform_range.or(Some(DEFAULT_COLOR_TEMP_RANGE));
        }

        platform_range
    }

    pub fn supports_brightness(&self) -> bool {
        if let Some(quirk) = self.resolve_quirk() {
            return quirk.supports_brightness;
        }

        if self.lan_device.is_some() {
            // LAN API support suggests that it is a light
            return true;
        }

        self.http_device_info
            .as_ref()
            .map(|info| info.supports_brightness())
            .unwrap_or(false)
    }

    pub fn is_ignored(&self) -> bool {
        std::env::var(IGNORE_DEVICES_ENV_VAR).is_ok_and(|list| self.is_named_in(&list))
    }

    fn is_named_in(&self, list: &str) -> bool {
        let name = self.name();
        is_listed_device(list, &self.sku, &self.id)
            || list
                .split(',')
                .any(|entry| entry.trim().to_lowercase() == name.to_lowercase())
    }

    /// Whether the user lets the bridge control this device through the Govee
    /// account
    pub fn iot_control_allowed(&self) -> bool {
        !std::env::var(NO_IOT_CONTROL_ENV_VAR)
            .is_ok_and(|list| is_listed_device(&list, &self.sku, &self.id))
    }

    pub fn iot_api_supported(&self) -> bool {
        if !self.iot_control_allowed() {
            return false;
        }

        if let Some(quirk) = self.resolve_quirk() {
            return quirk.iot_api_supported;
        }

        false
    }

    pub fn supports_rgb(&self) -> bool {
        if let Some(quirk) = self.resolve_quirk() {
            return quirk.supports_rgb;
        }

        if self.lan_device.is_some() {
            // LAN API support suggests that it is a light
            return true;
        }

        self.http_device_info
            .as_ref()
            .map(|info| info.supports_rgb())
            .unwrap_or(false)
    }

    pub fn is_ble_only_device(&self) -> Option<bool> {
        if let Some(quirk) = self.resolve_quirk() {
            return Some(quirk.ble_only);
        }

        if self.http_device_info.is_some() {
            // truly BLE-only devices are not returned via the Platform API,
            // unless we have a quirk to say otherwise
            return Some(false);
        }

        self.undoc_device_info
            .as_ref()
            .map(|info| info.entry.device_ext.device_settings.wifi_name.is_none())
    }

    /// A group made in the Govee app, which only the Platform API lists. Govee
    /// reports no status for one, over any route.
    pub fn is_group(&self) -> bool {
        matches!(self.sku.as_str(), "GeneralGroup" | "SameModeGroup")
    }

    pub fn is_controllable(&self) -> bool {
        !matches!(self.is_ble_only_device(), Some(true))
    }

    /// Whether this device gets any entities in Home Assistant
    pub fn is_announceable(&self) -> bool {
        self.is_controllable() && self.is_described() && !self.is_ignored()
    }

    /// Whether anything says what this device is. A Govee gateway can send
    /// account messages of its own while no list of devices has it, and there
    /// is nothing to offer for one.
    fn is_described(&self) -> bool {
        self.resolve_quirk().is_some()
            || self.http_device_info.is_some()
            || self.undoc_device_info.is_some()
            || self.lan_device.is_some()
    }

    pub fn local_segment_protocol(&self) -> Option<LocalSegmentProtocol> {
        self.local_segment_protocol_with(std::env::var(LAN_SEGMENTS_ENV_VAR).ok().as_deref())
    }

    /// The model's known protocol, else the common RGBIC one if the user
    /// listed this device in `lan_segments`
    fn local_segment_protocol_with(&self, requested: Option<&str>) -> Option<LocalSegmentProtocol> {
        self.resolve_quirk()
            .and_then(|q| q.local_segment_protocol)
            .or_else(|| {
                requested
                    .filter(|list| is_listed_device(list, &self.sku, &self.id))
                    .map(|_| LocalSegmentProtocol::RgbicPtReal)
            })
    }

    /// Segment commands for this device wait a moment for each other, so that
    /// several can share a request: those that go through Govee's cloud, and
    /// those for a lamp that reports its segments, whose report is compared
    /// with what was sent
    pub fn batches_segments(&self) -> bool {
        if self.supports_local_segments() {
            self.batched_lan_segments().is_some()
        } else {
            self.http_device_info.is_some()
        }
    }

    /// How to send a batch of segment commands over the LAN, for a lamp that
    /// reports its segments
    pub fn batched_lan_segments(&self) -> Option<(&LanDevice, SegmentRgbLayout)> {
        if !self.reports_segment_colors_as_state() {
            return None;
        }
        let layout = self.local_segment_protocol()?.segment_rgb_layout()?;
        Some((self.lan_device.as_ref()?, layout))
    }

    pub fn supports_local_segments(&self) -> bool {
        self.lan_device.is_some() && self.local_segment_protocol().is_some()
    }

    /// The segments to offer: what is reported, unless the user says otherwise
    pub fn supports_segmented_rgb(&self) -> Option<std::ops::Range<u32>> {
        let wanted = std::env::var(SEGMENT_COUNTS_ENV_VAR)
            .ok()
            .and_then(|list| self.segment_count_in(&list));
        // The user's count beats the model's known one, which beats Govee's
        with_segment_count(self.known_segments(), wanted)
    }

    /// What Govee reports, corrected for models where it is known to be wrong
    fn known_segments(&self) -> Option<std::ops::Range<u32>> {
        with_segment_count(self.reported_segments(), known_segment_count(&self.sku))
    }

    /// The count given for this device. An entry naming the device itself
    /// beats one naming its model.
    fn segment_count_in(&self, list: &str) -> Option<u32> {
        let mut for_model = None;
        for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let parsed = entry.rsplit_once('=').and_then(|(who, count)| {
                let count: u32 = count.trim().parse().ok()?;
                (count <= MAX_SEGMENT_COUNT).then_some((who.trim(), count))
            });
            let Some((who, count)) = parsed else {
                log::warn!(
                    "ignoring {entry:?} in {SEGMENT_COUNTS_ENV_VAR}: expected \
                     something like H612D=20, with at most {MAX_SEGMENT_COUNT}"
                );
                continue;
            };
            if who.eq_ignore_ascii_case(&self.sku) {
                for_model = Some(count);
            } else if self.is_named_in(who) {
                return Some(count);
            }
        }
        for_model
    }

    fn reported_segments(&self) -> Option<std::ops::Range<u32>> {
        // The permanent outdoor lights size their groups by installed length.
        // The account knows the real count; the Platform API range does not
        // (it reports 15 or 24 on a 90-light H706B that has 18 groups).
        // Only the account's count wins here, and only when the strip is
        // controlled over LAN: the Platform API cannot address more groups
        // than its own range. Without an account count the normal order
        // below applies, and `segment_counts` can correct any strip.
        if self.lan_device.is_some()
            && self.local_segment_protocol() == Some(LocalSegmentProtocol::GroupMaskPtReal)
        {
            if let Some(count) = self
                .undoc_device_info
                .as_ref()
                .and_then(|info| info.entry.device_ext.device_settings.segment_count)
                .filter(|&count| count > 0 && count <= crate::ble::GROUP_MASK_MAX_GROUPS)
            {
                return Some(0..count);
            }
        }

        if let Some(range) = self
            .http_device_info
            .as_ref()
            .and_then(|info| info.supports_segmented_rgb())
        {
            return Some(range);
        }

        if self.lan_device.is_some() {
            if let Some(quirk) = self.resolve_quirk() {
                if quirk.local_segment_protocol.is_some() {
                    if let Some(count) = quirk.default_segment_count {
                        return Some(0..count);
                    }
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod test {
    #[test]
    fn radar_config_refresh_due_after_a_minute() {
        let mut device = super::Device::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");
        assert!(device.radar_config_refresh_due());
        device.hardware_settings.radar_config_read_at =
            Some(super::Utc::now() - chrono::Duration::seconds(50));
        assert!(!device.radar_config_refresh_due());
        device.hardware_settings.radar_config_read_at =
            Some(super::Utc::now() - chrono::Duration::seconds(70));
        assert!(device.radar_config_refresh_due());
    }

    #[test]
    fn scene_poll_due_after_a_minute_and_only_for_an_h6602() {
        let mut device = super::Device::new("H6602", "AA:BB:CC:DD:EE:FF:11:22");
        assert!(device.scene_poll_due());
        device.set_last_scene_poll();
        assert!(!device.scene_poll_due());
        device.last_scene_poll = Some(super::Utc::now() - chrono::Duration::seconds(70));
        assert!(device.scene_poll_due());

        let other = super::Device::new("H6046", "AA:BB:CC:DD:EE:FF:11:22");
        assert!(!other.scene_poll_due());
    }

    fn power_state(value: u32) -> HttpDeviceState {
        serde_json::from_value(serde_json::json!({
            "sku": "H605C",
            "device": "AA:BB:CC:DD:EE:FF:42:2A",
            "capabilities": [
                {"type": "devices.capabilities.online", "instance": "online", "state": {"value": true}},
                {"type": "devices.capabilities.on_off", "instance": "powerSwitch", "state": {"value": value}}
            ]
        }))
        .unwrap()
    }

    /// A main/halo command updates the cached state at once, so a status
    /// packet that arrives before the `aa 30` report does not flip the
    /// switch back in Home Assistant.
    /// fleshinachair/govee2mqtt-revived#70: the older colours were shown again
    /// until the lamp's own report came
    #[test]
    fn a_segment_set_through_the_cloud_is_remembered_for_an_h6079_only() {
        let color = |r, g, b| SegmentColor {
            brightness: 100,
            r,
            g,
            b,
        };
        let mut device = Device::new("H6079", "AA:BB:CC:DD:EE:FF:60:79");
        device.set_segment_colors(&NotifySegmentColors {
            page: 1,
            segments: [color(0, 255, 0); 4],
        });
        device.assume_sent_segments_rgb(&[0, 2], (0, 0, 0));
        assert_eq!(device.segment_color(0), Some(color(0, 0, 0)));
        assert_eq!(device.segment_color(1), Some(color(0, 255, 0)));
        assert_eq!(device.segment_color(2), Some(color(0, 0, 0)));
        device.assume_sent_segments_brightness(&[1], 40);
        assert_eq!(
            device.segment_color(1),
            Some(SegmentColor {
                brightness: 40,
                r: 0,
                g: 255,
                b: 0
            })
        );

        let mut other = Device::new("H6199", "AA:BB:CC:DD:EE:FF:61:99");
        other.assume_sent_segments_rgb(&[0], (1, 2, 3));
        assert_eq!(other.segment_color(0), None);
    }

    /// fleshinachair/govee2mqtt-revived#70
    #[test]
    fn a_segment_of_an_h6079_is_switched_off_with_black_and_on_with_white() {
        let page = |colors: [(u8, u8, u8); 4]| NotifySegmentColors {
            page: 1,
            segments: colors.map(|(r, g, b)| SegmentColor {
                brightness: 100,
                r,
                g,
                b,
            }),
        };
        let lamp = |on| LanDeviceStatus {
            on,
            brightness: 100,
            color: DeviceColor::default(),
            color_temperature_kelvin: 0,
            mode: None,
        };
        let green = (0, 255, 0);
        let mut device = Device::new("H6079", "AA:BB:CC:DD:EE:FF:60:79");
        device.set_segment_colors(&page([(0, 0, 0), green, green, green]));

        // Off is black, but only while the lamp is on
        assert_eq!(device.segment_color_to_send(1, false, None), None);
        device.set_iot_device_status(lamp(true));
        assert_eq!(
            device.segment_color_to_send(1, false, None),
            Some((0, 0, 0))
        );

        // On brings a black segment back as white, and leaves one that has a
        // colour, or a colour that was asked for, alone
        assert_eq!(
            device.segment_color_to_send(0, true, None),
            Some((255, 255, 255))
        );
        assert_eq!(device.segment_color_to_send(1, true, None), None);
        assert_eq!(
            device.segment_color_to_send(0, true, Some((255, 0, 0))),
            Some((255, 0, 0))
        );
        // A segment not reported yet is left alone
        assert_eq!(device.segment_color_to_send(9, true, None), None);

        // Another model is not touched: off does nothing, as before
        let mut other = Device::new("H6199", "AA:BB:CC:DD:EE:FF:61:99");
        other.set_iot_device_status(lamp(true));
        assert_eq!(other.segment_color_to_send(1, false, None), None);
        assert_eq!(other.segment_color_to_send(1, true, None), None);
        assert_eq!(
            other.segment_color_to_send(1, true, Some((1, 2, 3))),
            Some((1, 2, 3))
        );
    }

    /// fleshinachair/govee2mqtt-revived#70: with only the base on, the segments
    /// of the pillar are dark
    #[test]
    fn a_segment_of_an_h6079_is_dark_while_its_part_of_the_lamp_is_off() {
        let lamp = |on| LanDeviceStatus {
            on,
            brightness: 100,
            color: DeviceColor::default(),
            color_temperature_kelvin: 0,
            mode: None,
        };
        let pillar = Some(SegmentWake::Part("pillarLightToggle"));
        let base = Some(SegmentWake::Part("baseLightToggle"));
        let mut device = Device::new("H6079", "AA:BB:CC:DD:EE:FF:60:79");

        // Nothing is known yet
        assert_eq!(device.segment_wake(0), None);

        device.set_iot_device_status(lamp(false));
        for segment in [0, 8, 9, 13] {
            assert_eq!(device.segment_wake(segment), Some(SegmentWake::Lamp));
        }

        device.set_iot_device_status(lamp(true));
        for (lights, segment, expected) in [
            ((true, true), 0, None),
            ((true, true), 13, None),
            ((true, false), 0, pillar),
            ((true, false), 8, pillar),
            ((true, false), 9, None),
            ((false, true), 8, None),
            ((false, true), 9, base),
            ((false, true), 13, base),
            // Left over from when the lamp was off
            ((false, false), 0, None),
            ((false, false), 13, None),
        ] {
            let (base, pillar) = lights;
            device.set_floor_lamp_lights(NotifyFloorLampLights { base, pillar });
            assert_eq!(
                device.segment_wake(segment),
                expected,
                "{lights:?} {segment}"
            );
        }

        // Off is not sent to a segment that is dark already
        device.set_floor_lamp_lights(NotifyFloorLampLights {
            base: true,
            pillar: false,
        });
        assert_eq!(device.segment_color_to_send(0, false, None), None);
        assert_eq!(
            device.segment_color_to_send(9, false, None),
            Some((0, 0, 0))
        );

        // Another model has no such parts
        let mut other = Device::new("H6199", "AA:BB:CC:DD:EE:FF:61:99");
        other.set_iot_device_status(lamp(false));
        assert_eq!(other.segment_wake(0), None);
    }

    /// fleshinachair/govee2mqtt-revived#69
    #[test]
    fn only_an_h7145_is_asked_for_its_tank() {
        let mut device = Device::new("H7145", "AA:BB:CC:DD:EE:FF:71:45");
        assert!(device.tank_water_poll_due());
        device.set_last_tank_water_poll();
        assert!(!device.tank_water_poll_due());
        device.last_tank_water_poll = Some(Utc::now() - chrono::Duration::seconds(61));
        assert!(device.tank_water_poll_due());

        let humidifier = Device::new("H7160", "AA:BB:CC:DD:EE:FF:71:60");
        assert!(!humidifier.tank_water_poll_due());
    }

    /// fleshinachair/govee2mqtt-revived#65
    #[test]
    fn a_floor_lamp_toggle_amends_the_reported_state() {
        let mut device = Device::new("H6079", "AA:BB:CC:DD:EE:FF:60:79");

        // Nothing reported yet: the other light is unknown, so stay unknown
        device.set_floor_lamp_toggle("baseLightToggle", false);
        assert_eq!(device.floor_lamp_lights, None);

        device.set_floor_lamp_lights(NotifyFloorLampLights {
            base: true,
            pillar: true,
        });
        device.set_floor_lamp_toggle("pillarLightToggle", false);
        assert_eq!(
            device.floor_lamp_lights,
            Some(NotifyFloorLampLights {
                base: true,
                pillar: false
            })
        );
        device.set_floor_lamp_toggle("baseLightToggle", false);
        device.set_floor_lamp_toggle("mainLightToggle", true);
        assert_eq!(
            device.floor_lamp_lights,
            Some(NotifyFloorLampLights {
                base: false,
                pillar: false
            })
        );
    }

    #[test]
    fn element_toggle_amends_the_reported_state() {
        let mut device = Device::new("H1270", "AA:BB:CC:DD:EE:FF:12:70");

        // Nothing reported yet: the other element is unknown, so stay unknown
        device.set_element_toggle(0, false);
        assert_eq!(device.element_state, None);

        device.set_element_state(NotifyElementState {
            main: true,
            background: true,
        });
        device.set_element_toggle(0, false);
        assert_eq!(
            device.element_state,
            Some(NotifyElementState {
                main: false,
                background: true
            })
        );
        device.set_element_toggle(1, false);
        assert_eq!(
            device.element_state,
            Some(NotifyElementState {
                main: false,
                background: false
            })
        );
    }

    /// fleshinachair/govee2mqtt-revived#73: this one reports 100 at 100%
    #[test]
    fn an_h6054_that_reports_a_percentage_is_left_alone() {
        let mut lamp = Device::new("H6054", "AA:BB:CC:DD:EE:FF:60:54");
        for percent in [100, 75, 50, 30, 20, 1, 0] {
            lamp.note_reported_brightness(percent, BrightnessSource::Platform);
            assert_eq!(
                u32::from(lamp.reported_brightness_percent(percent, BrightnessSource::Platform)),
                percent
            );
            assert_eq!(
                u32::from(lamp.iot_brightness_to_send(percent as u8)),
                percent
            );
        }
        assert!(lamp.prefers_platform_brightness());
    }

    /// lasswellt/govee-homeassistant, issue 307: this one reports 254 at 100%
    #[test]
    fn an_h6054_that_has_reported_over_100_is_converted() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:55";
        let mut lamp = Device::new("H6054", ID);
        lamp.note_reported_brightness(254, BrightnessSource::Platform);
        for (reported, percent) in [(254, 100), (136, 50), (89, 30), (20, 1), (0, 0)] {
            lamp.note_reported_brightness(reported, BrightnessSource::Platform);
            assert_eq!(
                lamp.reported_brightness_percent(reported, BrightnessSource::Platform),
                percent
            );
        }
        for percent in 0..=100 {
            let sent = lamp.iot_brightness_to_send(percent);
            assert_eq!(
                lamp.reported_brightness_percent(sent.into(), BrightnessSource::Platform),
                percent
            );
        }
        assert_eq!(lamp.iot_brightness_to_send(255), 254);
        assert!(lamp.prefers_platform_brightness());

        // It is still known after a restart, when it first reports 30%
        let mut lamp = Device::new("H6054", ID);
        lamp.note_reported_brightness(89, BrightnessSource::Platform);
        assert_eq!(
            lamp.reported_brightness_percent(89, BrightnessSource::Platform),
            30
        );
    }

    /// Whichever way a switch is reported, a late report does not turn it back
    #[test]
    fn a_late_report_does_not_turn_an_extra_switch_back() {
        let platform = |on: u32| -> HttpDeviceState {
            serde_json::from_value(serde_json::json!({
                "sku": "H7111",
                "device": "AA:BB:CC:DD:EE:FF:71:11",
                "capabilities": [{
                    "type": "devices.capabilities.toggle",
                    "instance": "oscillationToggle",
                    "state": {"value": on}
                }]
            }))
            .unwrap()
        };
        let mut fan = Device::new("H7111", "AA:BB:CC:DD:EE:FF:71:11");
        fan.set_http_device_state(platform(0));
        assert_eq!(fan.requested_toggle("oscillationToggle"), None);
        fan.note_toggle_request("oscillationToggle", true);
        fan.set_http_device_state(platform(0));
        assert_eq!(fan.requested_toggle("oscillationToggle"), Some(true));
        assert!(fan.has_unsettled_toggle(), "so it is polled again");
        fan.set_http_device_state(platform(1));
        assert_eq!(fan.requested_toggle("oscillationToggle"), None);
        assert!(!fan.has_unsettled_toggle());

        // A command for one light of a lamp, and its report from before that
        let mut lamp = Device::new("H1270", "AA:BB:CC:DD:EE:FF:12:71");
        let both_off = NotifyElementState::default();
        lamp.set_element_state(both_off);
        lamp.set_element_toggle(1, true);
        lamp.set_element_state(both_off);
        assert_eq!(lamp.requested_toggle("backgroundLightToggle"), Some(true));
        assert_eq!(lamp.requested_toggle("mainLightToggle"), None);
        lamp.set_element_state(NotifyElementState {
            main: false,
            background: true,
        });
        assert_eq!(lamp.requested_toggle("backgroundLightToggle"), None);
    }

    #[test]
    fn a_tower_fan_shows_its_own_oscillation_report_before_the_late_one() {
        let report = |on, arc| NotifyOscillation { on, arc };
        let arc = [0x03, 0x32, 0x03, 0xe8];
        let mut fan = Device::new("H7107", "AA:BB:CC:DD:EE:FF:71:07");
        assert_eq!((fan.oscillation(), fan.oscillation_arc()), (None, None));

        fan.set_oscillation(report(true, arc));
        assert_eq!(fan.oscillation(), Some(true));
        assert_eq!(fan.oscillation_arc(), Some(arc));
        // A report without an arc does not lose the one it had
        fan.set_oscillation(report(false, [0; 4]));
        assert_eq!(fan.oscillation(), Some(false));
        assert_eq!(fan.oscillation_arc(), Some(arc));

        // Govee's cloud lags behind by some seconds, but knows better than a
        // report from long ago
        let now = Instant::now();
        fan.note_platform_oscillation(true, now);
        assert_eq!(fan.oscillation(), Some(false));
        fan.note_platform_oscillation(true, now + Duration::from_secs(60));
        assert_eq!(fan.oscillation(), Some(true));

        // A command counts until the fan confirms it
        fan.note_toggle_request(OSCILLATION_INSTANCE, false);
        fan.set_oscillation(report(true, arc));
        assert_eq!(fan.requested_toggle(OSCILLATION_INSTANCE), Some(false));
        fan.set_oscillation(report(false, arc));
        assert_eq!(fan.requested_toggle(OSCILLATION_INSTANCE), None);
    }

    /// fleshinachair/govee2mqtt-revived#79, with the reporter's readings
    #[test]
    fn h6117_brightness_is_converted_once_it_has_reported_over_100() {
        let state = |value: u32| -> HttpDeviceState {
            serde_json::from_value(serde_json::json!({
                "sku": "H6117",
                "device": "AA:BB:CC:DD:EE:FF:61:17",
                "capabilities": [{
                    "type": "devices.capabilities.range",
                    "instance": "brightness",
                    "state": {"value": value}
                }]
            }))
            .unwrap()
        };
        let mut strip = Device::new("H6117", "AA:BB:CC:DD:EE:FF:61:17");
        let mut shown = |value| {
            strip.set_http_device_state(state(value));
            strip.compute_http_device_state().unwrap().brightness
        };
        assert_eq!(shown(179), 70);
        assert_eq!(shown(40), 15);
        assert_eq!(shown(254), 100);
        assert_eq!(shown(6), 1);
        assert_eq!(shown(0), 0);
        assert!(strip.prefers_platform_brightness());

        // Another one, which reports a percentage, goes on as before
        let mut strip = Device::new("H6117", "AA:BB:CC:DD:EE:FF:61:18");
        strip.set_http_device_state(state(40));
        assert_eq!(strip.compute_http_device_state().unwrap().brightness, 40);
        assert_eq!(strip.iot_brightness_to_send(40), 40);
        assert!(!strip.prefers_platform_brightness());
    }

    #[test]
    fn other_models_take_and_report_a_percentage() {
        let mut lamp = Device::new("H6072", "AA:BB:CC:DD:EE:FF:60:72");
        lamp.note_reported_brightness(101, BrightnessSource::Platform);
        for percent in [0, 1, 50, 100] {
            assert_eq!(
                lamp.reported_brightness_percent(percent.into(), BrightnessSource::Platform),
                percent
            );
            assert_eq!(lamp.iot_brightness_to_send(percent), percent);
        }
        assert!(!lamp.prefers_platform_brightness());
    }

    /// The value of a pending command stands in for a late report, and must
    /// not pass for one
    #[test]
    fn a_pending_command_does_not_count_as_followed() {
        let power = |on: u32| -> HttpDeviceState {
            serde_json::from_value(serde_json::json!({
                "sku": "H6117",
                "device": "AA:BB:CC:DD:EE:FF:61:21",
                "capabilities": [{
                    "type": "devices.capabilities.on_off",
                    "instance": "powerSwitch",
                    "state": {"value": on}
                }]
            }))
            .unwrap()
        };
        let mut light = Device::new("H6117", "AA:BB:CC:DD:EE:FF:61:21");
        light.set_http_device_state(power(0));
        light.note_command(Route::Platform, Setting::Power(true));
        light.apply_platform_control("powerSwitch", serde_json::json!(1));

        light.set_http_device_state(power(0));
        assert!(light.compute_http_device_state().unwrap().on);
        assert!(light.command_checks.tallies().is_empty());

        light.set_http_device_state(power(1));
        let tally = light.command_checks.tallies()["power_platform"];
        assert_eq!((tally.followed, tally.not_followed), (1, 0));
    }

    #[test]
    fn a_light_that_misses_three_commands_in_a_row_is_polled_like_one_without_iot() {
        let mut light = Device::new("H6072", "AA:BB:CC:DD:EE:FF:60:76");
        light.account_commands = AccountCommands::new(true);
        light.set_http_device_info(
            serde_json::from_value(serde_json::json!({
                "sku": "H6072",
                "device": "AA:BB:CC:DD:EE:FF:60:76",
                "type": "devices.types.light",
                "capabilities": []
            }))
            .unwrap(),
        );
        let long_ago = Instant::now()
            .checked_sub(std::time::Duration::from_secs(30))
            .expect("this machine has been up for longer");
        for miss in 1..=3 {
            assert!(!light.uses_api_key_for_now(), "miss {miss}");
            assert!(light.pollable_via_iot());
            light
                .command_checks
                .sent(Route::Iot, Setting::Power(false), long_ago);
            light.check_commands(Some(true), None);
        }
        assert!(light.uses_api_key_for_now());
        assert!(!light.pollable_via_iot());
        assert!(light.needs_platform_poll());
        // What only the account can do still goes through it
        assert!(light.iot_api_supported());
    }

    /// Any other light may turn out like those too, for one source or both
    #[test]
    fn an_unlisted_light_is_converted_once_its_brightness_cannot_be_a_percentage() {
        use BrightnessSource::{Iot, Platform};
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:73";
        let mut lamp = Device::new("H6072", ID);
        let mut shown = |reported, source| {
            lamp.note_reported_brightness(reported, source);
            lamp.reported_brightness_percent(reported, source)
        };
        // Until then it is taken as it is, and never shown as more than 100
        assert_eq!(shown(40, Platform), 40);
        assert_eq!(shown(104, Platform), 100);
        assert_eq!(shown(100, Platform), 100);

        assert_eq!(shown(179, Platform), 71);
        assert_eq!(shown(40, Platform), 16);
        assert_eq!(shown(254, Platform), 100);
        assert_eq!(shown(255, Platform), 100);
        assert_eq!(shown(1, Platform), 1);
        assert_eq!(shown(0, Platform), 0);

        // It may still report a percentage over AWS IoT
        assert_eq!(shown(100, Iot), 100);
        assert_eq!(shown(40, Iot), 40);

        // Commands go out as they always did
        assert_eq!(lamp.iot_brightness_to_send(40), 40);
        assert!(!lamp.prefers_platform_brightness());

        // It is still known after a restart
        let mut lamp = Device::new("H6072", ID);
        lamp.note_reported_brightness(40, Platform);
        assert_eq!(lamp.reported_brightness_percent(40, Platform), 16);
        lamp.note_reported_brightness(40, Iot);
        assert_eq!(lamp.reported_brightness_percent(40, Iot), 40);
    }

    /// wez/govee2mqtt#756, with the reporter's readings
    #[test]
    fn h6104_brightness_reads_back_as_the_percentage_sent() {
        let reported = |sku: &str, value: u32| {
            let state: HttpDeviceState = serde_json::from_value(serde_json::json!({
                "sku": sku,
                "device": "AA:BB:CC:DD:EE:FF:61:04",
                "capabilities": [{
                    "type": "devices.capabilities.range",
                    "instance": "brightness",
                    "state": {"value": value}
                }]
            }))
            .unwrap();
            let mut device = Device::new(sku, "AA:BB:CC:DD:EE:FF:61:04");
            device.set_http_device_state(state);
            device.compute_http_device_state().unwrap().brightness
        };

        for (value, percent) in [
            (0, 0),
            (20, 1),
            (89, 30),
            (113, 40),
            (136, 50),
            (184, 70),
            (254, 100),
            // Outside what was seen: held to the ends
            (5, 1),
            (255, 100),
        ] {
            assert_eq!(reported("H6104", value), percent, "{value}");
        }

        // Other models are passed through as before
        assert_eq!(reported("H605C", 89), 89);
    }

    /// wez/govee2mqtt#695
    #[test]
    fn platform_control_shows_at_once_and_survives_a_stale_poll() {
        let mut device = Device::new("H605C", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_http_device_state(power_state(0));
        assert!(!device.compute_http_device_state().unwrap().on);

        assert!(device.apply_platform_control("powerSwitch", serde_json::json!(1)));
        assert!(device.compute_http_device_state().unwrap().on);
        assert!(device.has_pending_platform_control());

        // A poll that still reports the old value does not undo the command
        device.set_http_device_state(power_state(0));
        assert!(device.compute_http_device_state().unwrap().on);
        assert!(device.has_pending_platform_control());

        // A poll that agrees clears the pending command
        device.set_http_device_state(power_state(1));
        assert!(!device.has_pending_platform_control());
        device.set_http_device_state(power_state(0));
        assert!(!device.compute_http_device_state().unwrap().on);
    }

    #[test]
    fn platform_control_without_cached_state_is_ignored() {
        let mut device = Device::new("H605C", "AA:BB:CC:DD:EE:FF:42:2A");
        assert!(!device.apply_platform_control("powerSwitch", serde_json::json!(1)));
        assert!(!device.has_pending_platform_control());
    }

    /// wez/govee2mqtt#672
    #[test]
    fn sensor_poll_interval_is_bounded() {
        let seconds = |setting| sensor_poll_interval(setting).num_seconds();
        assert_eq!(seconds(None), 900);
        assert_eq!(seconds(Some("")), 900);
        assert_eq!(seconds(Some("often")), 900);
        assert_eq!(seconds(Some("120")), 120);
        assert_eq!(seconds(Some(" 300 ")), 300);
        assert_eq!(seconds(Some("5")), 60);
        assert_eq!(seconds(Some("-1")), 60);
        assert_eq!(seconds(Some("86400")), 900);
    }

    /// wez/govee2mqtt#545, #567, #710 and #728
    #[test]
    fn segment_counts_can_be_given_by_model_or_device() {
        let device = Device::new("H612D", "AA:BB:CC:DD:EE:FF:11:22");
        let count = |list| device.segment_count_in(list);

        assert_eq!(count("H612D=20"), Some(20));
        assert_eq!(count(" h612d = 20 "), Some(20));
        assert_eq!(count("H7094=4, H612D=20"), Some(20));
        assert_eq!(count("AABBCCDDEEFF1122=7"), Some(7));
        // The device itself beats its model, in either order
        assert_eq!(count("H612D=20,AA:BB:CC:DD:EE:FF:11:22=7"), Some(7));
        assert_eq!(count("AA:BB:CC:DD:EE:FF:11:22=7,H612D=20"), Some(7));
        assert_eq!(count("H612D=0"), Some(0));

        assert_eq!(count(""), None);
        assert_eq!(count("H7094=4"), None);
        assert_eq!(count("H612D"), None);
        assert_eq!(count("H612D=many"), None);
        assert_eq!(count("H612D=-1"), None);
        assert_eq!(count("H612D=100000"), None);
        // One bad entry does not lose the others
        assert_eq!(count("H612D=many,H612D=20"), Some(20));
    }

    #[test]
    fn a_segment_count_only_changes_how_many_there_are() {
        assert_eq!(with_segment_count(Some(0..10), None), Some(0..10));
        assert_eq!(with_segment_count(Some(0..10), Some(20)), Some(0..20));
        assert_eq!(with_segment_count(Some(0..15), Some(4)), Some(0..4));
        assert_eq!(with_segment_count(Some(1..16), Some(4)), Some(1..5));
        assert_eq!(with_segment_count(Some(0..10), Some(0)), None);
        assert_eq!(with_segment_count(None, Some(20)), None);
    }

    /// wez/govee2mqtt#333, #436 and #721
    #[test]
    fn devices_to_ignore_can_be_given_by_id_model_or_name() {
        let group = Device::new("SameModeGroup", "14092648");
        let name = group.name();
        assert!(group.is_named_in("14092648"));
        assert!(group.is_named_in("samemodegroup"));
        assert!(group.is_named_in(&format!("H6159, {}", name.to_uppercase())));
        assert!(!group.is_named_in(""));
        assert!(!group.is_named_in(" , "));
        assert!(!group.is_named_in("H6159,14092649"));
    }

    /// Groups report no status, so the web page says so instead of waiting
    #[test]
    fn only_the_groups_made_in_the_app_are_groups() {
        assert!(Device::new("GeneralGroup", "11263859").is_group());
        assert!(Device::new("SameModeGroup", "14092648").is_group());
        assert!(!Device::new("H6006", "AA:BB:CC:DD:EE:FF:11:22").is_group());
    }

    /// Govee reports no status for a group, so the last command stands in for
    /// one. Without it, a toggle offered "on" for ever.
    #[test]
    fn a_group_is_taken_to_be_as_last_asked() {
        let mut group = Device::new("GeneralGroup", "11263859");
        assert!(group.device_state().is_none());

        assert!(group.assume_group_power(true));
        let state = group.device_state().expect("assumed state");
        assert!(state.on);
        assert_eq!(state.light_on, Some(true));
        assert_eq!(state.source, "ASSUMED");

        assert!(group.assume_group_power(false));
        let state = group.device_state().expect("assumed state");
        assert!(!state.on);
        assert_eq!(state.light_on, Some(false));
    }

    #[test]
    fn a_group_keeps_what_it_was_asked_to_show() {
        let mut group = Device::new("GeneralGroup", "11263859");
        group.assume_group_light(GroupLight::Kelvin(3000));
        group.assume_group_light(GroupLight::Brightness(40));
        assert!(group.device_state().is_none(), "no power asked for yet");

        group.assume_group_power(true);
        let state = group.device_state().expect("assumed state");
        assert_eq!((state.kelvin, state.brightness), (3000, 40));

        let red = DeviceColor { r: 255, g: 0, b: 0 };
        group.assume_group_light(GroupLight::Colour(red));
        let state = group.device_state().expect("assumed state");
        assert_eq!((state.color, state.kelvin), (red, 0));
    }

    #[test]
    fn a_device_that_reports_its_state_is_never_assumed() {
        let mut light = Device::new("H6006", "AA:BB:CC:DD:EE:FF:11:22");
        assert!(!light.assume_group_power(true));
        assert!(light.device_state().is_none());
    }

    #[test]
    fn devices_can_be_listed_by_model_or_id() {
        let listed = |list| is_listed_device(list, "H6159", "AA:BB:CC:DD:EE:FF:11:22");
        assert!(listed("H6159"));
        assert!(listed("h6003, h6159"));
        assert!(listed("AA:BB:CC:DD:EE:FF:11:22"));
        assert!(listed("aabbccddeeff1122"));
        assert!(!listed(""));
        assert!(!listed(",,"));
        assert!(!listed("H615"));
        assert!(!listed("H6003"));
        assert!(!listed("AA:BB"));
    }

    use crate::ble::{NotifyKettleBaseStatus, NotifyKettleHeatingState, NotifyKettleKeepWarm};

    #[test]
    fn kettle_keep_warm_remaining() {
        let mut device = Device::new("H7170", "AA:BB");
        let state = |state| NotifyKettleHeatingState { state };
        let countdown = |remaining_minutes| NotifyKettleKeepWarm {
            enabled: 1,
            total_minutes: 120,
            remaining_minutes,
        };

        assert_eq!(device.kettle_keep_warm_remaining(), None);
        device.set_kettle_heating_state(state(1));
        device.set_kettle_keep_warm(countdown(120));
        assert_eq!(device.kettle_keep_warm_remaining(), None);
        device.set_kettle_heating_state(state(2));
        device.set_kettle_keep_warm(countdown(97));
        assert_eq!(device.kettle_keep_warm_remaining(), Some(97));
        device.set_kettle_heating_state(state(0));
        assert_eq!(device.kettle_keep_warm_remaining(), None);
    }

    #[test]
    fn kettle_placed_on_base() {
        let mut device = Device::new("H7170", "AA:BB");
        let status = |status| NotifyKettleBaseStatus { status };

        // First report on the base: we did not see it being put down
        device.set_kettle_base_status(status(0));
        assert!(device.kettle_placed_on_base.is_none());

        // Lifted, then put back
        device.set_kettle_base_status(status(2));
        assert!(device.kettle_placed_on_base.is_none());
        device.set_kettle_base_status(status(0));
        let placed = device.kettle_placed_on_base.expect("placed");

        // Repeated on-base and out-of-water reports keep the time
        device.set_kettle_base_status(status(0));
        device.set_kettle_base_status(status(1));
        assert_eq!(device.kettle_placed_on_base, Some(placed));
    }

    use super::*;

    /// A state reply of the Platform API with these values
    fn platform_reply(values: &[(&str, serde_json::Value)]) -> HttpDeviceState {
        let capabilities: Vec<_> = values
            .iter()
            .map(|(instance, value)| {
                serde_json::json!({
                    "type": "devices.capabilities.range",
                    "instance": instance,
                    "state": {"value": value},
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "sku": "H6000", "device": "AA:BB:CC:DD:EE:FF:00:14", "capabilities": capabilities,
        }))
        .unwrap()
    }

    #[test]
    fn a_reply_that_leaves_out_the_power_does_not_turn_a_light_off() {
        let mut light = Device::new("H6000", "AA:BB:CC:DD:EE:FF:00:14");
        light.set_http_device_state(platform_reply(&[
            ("online", true.into()),
            ("powerSwitch", 1.into()),
            ("brightness", 40.into()),
        ]));
        light.set_active_scene(Some("Aurora"));

        // What it does mention is taken over
        light.set_http_device_state(platform_reply(&[
            ("online", true.into()),
            ("brightness", 70.into()),
            ("gradientToggle", 1.into()),
        ]));
        let state = light.device_state().unwrap();
        assert!(state.on && state.on_known);
        assert_eq!(state.brightness, 70);
        assert_eq!(state.scene.as_deref(), Some("Aurora"));
        assert!(light
            .get_state_capability_by_instance("gradientToggle")
            .is_some());

        // A light that was switched off since is not switched on by it
        light.set_iot_device_status(LanDeviceStatus::default());
        light.set_http_device_state(platform_reply(&[("brightness", 70.into())]));
        assert!(!light.device_state().unwrap().on);

        // The next complete reply counts in full again
        light.set_http_device_state(platform_reply(&[("powerSwitch", 1.into())]));
        assert!(light.device_state().unwrap().on);
        assert!(light
            .get_state_capability_by_instance("gradientToggle")
            .is_none());
    }

    /// These were shown as off before, which automations may rely on
    #[test]
    fn an_offline_light_and_one_without_a_known_power_are_still_shown_as_off() {
        let mut light = Device::new("H6000", "AA:BB:CC:DD:EE:FF:00:14");
        light.set_http_device_state(platform_reply(&[("brightness", 40.into())]));
        light.set_http_device_state(platform_reply(&[("brightness", 70.into())]));
        let state = light.device_state().unwrap();
        assert!(!state.on && !state.on_known);
        assert_eq!(state.brightness, 70);

        light.set_http_device_state(platform_reply(&[("powerSwitch", 1.into())]));
        assert!(light.device_state().unwrap().on);
        light.set_http_device_state(platform_reply(&[("online", false.into())]));
        assert!(!light.device_state().unwrap().on);
    }

    #[test]
    fn a_late_platform_api_answer_is_not_a_change_by_something_else() {
        let reply = |on: u8| platform_reply(&[("online", true.into()), ("powerSwitch", on.into())]);
        let switched_off = |light: &Device| light.outside_changes.counts().switched_off;

        let mut light = Device::new("H6000", "AA:BB:CC:DD:EE:FF:00:15");
        light.set_http_device_state(reply(1));
        light.set_http_device_state(platform_reply(&[
            ("online", false.into()),
            ("powerSwitch", 0.into()),
        ]));
        assert_eq!(switched_off(&light), 0, "it lost its connection");
        light.set_http_device_state(reply(1));
        light.set_http_device_state(reply(0));
        assert_eq!(switched_off(&light), 1);

        // One that reports by itself, over the LAN or the Govee account
        let mut light = Device::new("H6000", "AA:BB:CC:DD:EE:FF:00:16");
        light.set_iot_device_status(status_with_mode(None));
        light.set_http_device_state(reply(0));
        assert_eq!(switched_off(&light), 0);

        // Only a light: others have buttons and timers of their own
        let mut humidifier = Device::new("H7160", "AA:BB:CC:DD:EE:FF:00:17");
        humidifier.set_http_device_state(reply(1));
        humidifier.set_http_device_state(reply(0));
        assert_eq!(switched_off(&humidifier), 0);
    }

    /// A light that is off, on which the bridge has just started a scene
    fn light_with_new_scene() -> Device {
        let mut light = Device::new("H6000", "AA:BB:CC:DD:EE:FF:00:14");
        light.set_http_device_state(platform_reply(&[("powerSwitch", 0.into())]));
        light.set_active_scene(Some("Aurora"));
        light
    }

    fn shown(light: &Device) -> (bool, Option<String>) {
        let state = light.device_state().unwrap();
        (state.on, state.scene)
    }

    /// fleshinachair/govee2mqtt-revived#85
    #[test]
    fn a_late_off_does_not_end_a_scene_that_has_just_been_started() {
        let off = || platform_reply(&[("online", true.into()), ("powerSwitch", 0.into())]);
        let playing = (true, Some("Aurora".to_string()));

        let mut light = light_with_new_scene();
        light.set_http_device_state(off());
        assert_eq!(shown(&light), playing);
        assert!(light.awaits_scene_power());
        // A reply that leaves out the power settles nothing
        light.set_http_device_state(platform_reply(&[("brightness", 40.into())]));
        assert_eq!(shown(&light), playing);
        assert!(light.awaits_scene_power());
        light.set_http_device_state(platform_reply(&[("powerSwitch", 1.into())]));
        assert_eq!(shown(&light), playing);
        assert!(!light.awaits_scene_power());

        // One that goes on being reported as off is off
        light.set_http_device_state(off());
        light.scene_started =
            Instant::now().checked_sub(Duration::from_secs(PENDING_CONTROL_WINDOW_SECS as u64));
        assert!(light.scene_started.is_some(), "the clock is too young");
        light.set_http_device_state(off());
        assert_eq!(shown(&light), (false, None));
        assert!(!light.awaits_scene_power());
    }

    #[test]
    fn a_scene_ends_when_the_light_is_switched_off_right_after_it() {
        let off = || platform_reply(&[("powerSwitch", 0.into())]);

        // By the bridge
        for route in [Route::Lan, Route::Iot, Route::Platform] {
            let mut light = light_with_new_scene();
            light.note_command(route, Setting::Power(false));
            light.set_http_device_state(off());
            assert_eq!(shown(&light), (false, None), "{route:?}");
            assert!(!light.awaits_scene_power());
        }

        // By someone else, as the light itself reports
        let mut light = light_with_new_scene();
        light.set_iot_device_status(LanDeviceStatus::default());
        light.set_http_device_state(off());
        assert_eq!(shown(&light), (false, None));

        // A colour ends the scene, and an "off" after it is not held back
        let mut light = light_with_new_scene();
        light.set_active_scene(None);
        light.set_http_device_state(off());
        assert_eq!(shown(&light), (false, None));

        // Nor is that of a light that lost its power
        let mut light = light_with_new_scene();
        light.set_http_device_state(platform_reply(&[
            ("online", false.into()),
            ("powerSwitch", 0.into()),
        ]));
        assert_eq!(shown(&light), (false, None));
    }

    #[test]
    fn a_ceiling_fan_is_asked_for_its_report_until_it_has_sent_one() {
        let mut device = Device::new("H1310", "AA:BB:CC:DD:EE:FF:00:12");
        assert!(device.ceiling_fan_poll_due());
        device.set_last_ceiling_fan_poll();
        assert!(!device.ceiling_fan_poll_due());
        assert!(!Device::new("H6072", "AA:BB").ceiling_fan_poll_due());
    }

    #[test]
    fn a_ceiling_fan_toggle_is_assumed_until_the_next_report() {
        let mut device = Device::new("H1310", "AA:BB:CC:DD:EE:FF:00:12");
        device.set_fan_state(NotifyFanState::default());
        device.set_element_state(Default::default());

        device.assume_ceiling_fan_toggle("fanToggle", true);
        device.assume_ceiling_fan_toggle("backgroundLightToggle", true);
        assert!(device.fan_state.unwrap().on);
        assert!(device.element_state.unwrap().background);
        assert!(!device.element_state.unwrap().main);
    }

    #[test]
    fn a_late_report_does_not_undo_a_fan_speed() {
        let report = |speed| NotifyFanState {
            on: true,
            speed,
            reverse: false,
        };
        let mut device = Device::new("H1310", "AA:BB:CC:DD:EE:FF:00:12");
        device.set_fan_state(report(3));

        device.note_fan_speed_request(1);
        device.set_fan_state(report(3));
        assert_eq!(device.fan_speed(), Some(1));

        // Once confirmed, the remote control shows at once
        device.set_fan_state(report(1));
        device.set_fan_state(report(5));
        assert_eq!(device.fan_speed(), Some(5));
    }

    #[test]
    fn a_purifier_keeps_its_chosen_speed_while_in_another_mode() {
        let mut device = Device::new("H7129", "AA:BB:CC:DD:EE:FF:00:13");
        device.set_purifier_work_mode(1, 2);
        device.set_purifier_work_mode(0, 5);
        device.set_purifier_work_mode(1, 4);
        assert_eq!(device.humidifier_work_mode, Some(5));
        assert_eq!(device.humidifier_param_by_mode.get(&1), Some(&2));
    }

    #[test]
    fn a_silent_purifier_is_read_from_the_platform_api() {
        let mut device = Device::new("H7129", "AA:BB:CC:DD:EE:FF:00:13");
        assert_eq!(device.iot_work_mode(), None);

        device.set_purifier_work_mode(0, 5);
        device.last_http_device_state_update = Some(Utc::now());
        assert_eq!(device.iot_work_mode(), Some(5));

        let earlier = Utc::now() - chrono::Duration::minutes(11);
        device.purifier_work_mode_updated = Some(earlier);
        assert_eq!(device.iot_work_mode(), None);

        // Nothing newer to go by
        device.last_http_device_state_update = Some(earlier - chrono::Duration::minutes(1));
        assert_eq!(device.iot_work_mode(), Some(5));

        // Other models are not affected
        let mut humidifier = Device::new("H7160", "AA:BB:CC:DD:EE:FF:71:60");
        humidifier.set_humidifier_work_mode_and_param(3, 40);
        humidifier.last_http_device_state_update = Some(Utc::now());
        assert_eq!(humidifier.iot_work_mode(), Some(3));
    }

    #[test]
    fn h1310_offers_the_color_temperature_range_govee_lists() {
        let mut device = Device::new("H1310", "AA:BB:CC:DD:EE:FF:00:12");
        device.http_device_info = Some(
            crate::platform_api::from_json(include_str!(
                "../../test-data/h1310_platform_metadata.json"
            ))
            .unwrap(),
        );
        assert_eq!(device.get_color_temperature_range(), Some((2700, 6500)));
    }

    #[test]
    fn segment_colours_are_kept_per_position() {
        use crate::ble::{NotifySegmentColors, SegmentColor};
        let c = |brightness, r, g, b| SegmentColor {
            brightness,
            r,
            g,
            b,
        };
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        assert!(device.supports_zone_lights());
        assert!(!Device::new("H6061", "AA:BB:CC:DD:EE:FF:42:2B").supports_zone_lights());
        assert_eq!(device.segment_color(0), None);

        device.set_segment_colors(&NotifySegmentColors {
            page: 5,
            segments: [c(40, 1, 2, 3), c(0, 0, 0, 0), c(0, 0, 0, 0), c(0, 0, 0, 0)],
        });
        assert_eq!(device.segment_color(16), Some(c(40, 1, 2, 3)));
        assert_eq!(
            device.segment_color(17),
            None,
            "page 5 has one real position"
        );
        assert_eq!(device.segment_color(4_000_000_000), None);

        device.assume_segment_rgb(8..16, 9, 8, 7);
        assert_eq!(device.segment_color(8), Some(c(100, 9, 8, 7)));
        device.assume_segment_brightness(8..16, 30);
        assert_eq!(device.segment_color(15), Some(c(30, 9, 8, 7)));
        device.assume_segment_brightness(0..8, 55);
        assert_eq!(device.segment_color(0), Some(c(55, 255, 255, 255)));
        // A range that runs past the end changes what exists and nothing else
        device.assume_segment_brightness(15..40, 70);
        assert_eq!(device.segment_color(16), Some(c(70, 1, 2, 3)));

        assert_eq!(device.zone_kelvin("desk"), None);
        device.set_zone_kelvin("desk", 2700);
        assert_eq!(device.zone_kelvin("desk"), Some(2700));
        assert_eq!(device.zone_kelvin("wall"), None);
        device.set_zone_kelvin("desk", 4000);
        assert_eq!(device.zone_kelvin("desk"), Some(4000));
    }

    #[test]
    fn energy_counter_resets() {
        let start = Utc::now();
        let minute = chrono::Duration::minutes(1);

        // Midnight, captured from the dehumidifier: uptime keeps running
        let mut counter = EnergyCounterState::new(start, 58518, 86284, 29790);
        counter.update(start + minute, 1, 5, 29850);
        assert_eq!(counter.last_reset, start + minute);

        // Midnight on a day with less than 1Wh used, while the outlet was on
        let mut counter = EnergyCounterState::new(start, 8, 86000, 29790);
        counter.update(start + minute, 0, 5, 29850);
        assert_eq!(counter.last_reset, start + minute);

        // Midnight passed while the plug was offline for 8 hours
        let later = start + chrono::Duration::hours(8);
        let mut counter = EnergyCounterState::new(start, 58518, 86284, 29790);
        counter.update(later, 3120, 26000, 56800);
        assert_eq!(counter.last_reset, later);

        // Reboot, captured from the dehumidifier: the counter drops along
        // with the uptime, and isn't tracked until the saved copy is restored
        let mut counter = EnergyCounterState::new(start, 38910, 54568, 52410);
        counter.update(start + minute, 5, 26, 20);
        counter.update(start + minute, 5, 27, 20);
        assert_eq!(counter.reboot_seen, Some(start + minute));
        assert_eq!(counter.energy_deciwatt_hours, 38910);
        counter.update(start + minute * 2, 38920, 54652, 40);
        assert_eq!(counter.last_reset, start);
        assert_eq!(counter.reboot_seen, None);
        assert_eq!(counter.energy_deciwatt_hours, 38920);

        // Reboot with a small saved copy: a heater that ran for 4 minutes.
        // The restore shows in on-time growing faster than the clock
        let mut counter = EnergyCounterState::new(start, 1000, 240, 5000);
        counter.update(start + minute, 2, 20, 20);
        assert!(counter.reboot_seen.is_some());
        counter.update(start + minute * 2, 1000, 240, 76);
        assert_eq!(counter.reboot_seen, None);
        assert_eq!(counter.last_reset, start);
        assert_eq!(counter.energy_deciwatt_hours, 1000);

        // Two readings a minute apart that reach us at the same time, eg.
        // after a reconnect, don't look like a restore
        let mut counter = EnergyCounterState::new(start, 38910, 54568, 52410);
        counter.update(start + minute, 5, 26, 20);
        counter.update(start + minute * 2, 9, 82, 76);
        counter.update(start + minute * 2, 14, 142, 132);
        assert!(counter.reboot_seen.is_some());

        // Powered off over the reset time: no restore comes, so the reboot
        // becomes the reset once we've waited for it long enough
        let mut counter = EnergyCounterState::new(start, 58518, 86284, 29790);
        let boot = start + minute * 20;
        counter.update(boot, 3, 20, 20);
        counter.update(boot + minute * 5, 30, 320, 300);
        assert_eq!(counter.last_reset, start);
        assert_eq!(counter.energy_deciwatt_hours, 58518);
        counter.update(boot + minute * 11, 70, 680, 640);
        assert_eq!(counter.last_reset, boot);
        assert_eq!(counter.reboot_seen, None);
        assert_eq!(counter.energy_deciwatt_hours, 70);

        // Rebooted during a 3 hour gap, and has been up for longer than it
        // was before by now; the restored copy was 0.84kWh behind
        let later = start + chrono::Duration::hours(3);
        let mut counter = EnergyCounterState::new(start, 71964, 78032, 5000);
        counter.update(later, 63553, 69631, 6800);
        assert_eq!(counter.last_reset, start);
        assert_eq!(counter.reboot_seen, None);

        // Tiny dips, captured from the freezer
        let mut counter = EnergyCounterState::new(start, 5055, 695, 1000);
        counter.update(start + minute, 5054, 656, 1056);
        assert_eq!(counter.last_reset, start);

        // Switching the outlet off and on doesn't change the counters
        let mut counter = EnergyCounterState::new(start, 5055, 695, 1000);
        counter.update(start + minute, 5055, 695, 1056);
        assert_eq!(counter.last_reset, start);
    }

    #[test]
    fn energy_counter_reboot_detection() {
        let start = Utc::now();
        let counter = EnergyCounterState::new(start, 0, 0, 29790);
        // Uptime grows by about 56 seconds per minute
        assert!(!counter.rebooted(start + chrono::Duration::minutes(1), 29846));
        assert!(!counter.rebooted(start + chrono::Duration::days(1), 29790 + 81216));
        assert!(counter.rebooted(start + chrono::Duration::minutes(2), 20));
        assert!(counter.rebooted(start + chrono::Duration::hours(3), 6800));
    }

    #[test]
    fn energy_counter_restore() {
        let start = Utc::now();
        let saved = EnergyCounterState::new(start, 38910, 54568, 52410);

        let mut device = Device::new("H5086", "AA:BB:CC:DD:EE:FF:42:2A");
        device.restore_energy_counter(saved.clone());
        assert_eq!(device.energy_counter, Some(saved.clone()));

        // Our own retained message comes back while we're running
        let current = EnergyCounterState::new(start + chrono::Duration::hours(1), 1, 5, 60);
        device.energy_counter.replace(current.clone());
        device.restore_energy_counter(saved);
        assert_eq!(device.energy_counter, Some(current));
    }

    #[test]
    fn energy_monitoring_expiry() {
        let mut device = Device::new("H5086", "AA:BB:CC:DD:EE:FF:42:2A");
        assert!(!device.expire_energy_monitoring());

        device.set_energy_monitoring(NotifyEnergyMonitoring::default());
        assert!(!device.expire_energy_monitoring());
        assert!(device.energy_monitoring.is_some());

        device.energy_monitoring = Some((
            Utc::now() - ENERGY_MONITORING_POLL_INTERVAL * 6,
            NotifyEnergyMonitoring::default(),
        ));
        assert!(device.expire_energy_monitoring());
        assert!(device.energy_monitoring.is_none());
        // Only reported once
        assert!(!device.expire_energy_monitoring());
    }

    #[test]
    fn name_compute() {
        let device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        assert_eq!(device.name(), "H6000_422A");

        let device = Device::new("H6127", "cef142b0b354995f");
        assert_eq!(device.name(), "H6127_995F");

        let device = Device::new("H6127", "ce");
        assert_eq!(device.name(), "H6127_CE");
    }

    #[test]
    fn a_pending_restore_ends_with_any_scene_change_and_with_age() {
        let fresh = Duration::from_secs(2);
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_pending_scene_restore("Aurora", 1);
        assert_eq!(device.pending_scene_restore(fresh), Some("Aurora"));
        assert_eq!(
            device.pending_scene_restore(Duration::ZERO),
            None,
            "too old to chain from"
        );
        assert_eq!(
            device.take_pending_scene_restore().as_deref(),
            Some("Aurora"),
            "age does not matter here"
        );
        assert_eq!(device.take_pending_scene_restore(), None);

        device.set_pending_scene_restore("Aurora", 1);
        device.set_active_scene(None);
        assert_eq!(device.pending_scene_restore(fresh), None);
        device.set_pending_scene_restore("Aurora", 1);
        device.set_active_scene(Some("Sunset"));
        assert_eq!(device.take_pending_scene_restore(), None);
    }

    #[test]
    fn a_pending_restore_keeps_the_scene_name_shown() {
        use crate::hass_mqtt::zone_light::ZONE_SCENE_RESTORE_DELAY;
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_lan_device_status(LanDeviceStatus {
            on: true,
            brightness: 50,
            color: DeviceColor::default(),
            color_temperature_kelvin: 0,
            mode: None,
        });
        assert_eq!(device.device_state().unwrap().scene, None);

        device.set_pending_scene_restore("Aurora", 1);
        assert_eq!(
            device.device_state().unwrap().scene.as_deref(),
            Some("Aurora")
        );
        assert_eq!(device.shown_scene_name(), Some("Aurora"));
        assert_eq!(device.active_scene_name(), None, "logic sees the truth");

        // Old enough that the restore must have been given up
        device.pending_scene_restore = Some((
            "Aurora".to_string(),
            Instant::now() - 4 * ZONE_SCENE_RESTORE_DELAY,
            1,
        ));
        assert_eq!(device.device_state().unwrap().scene, None);

        device.set_pending_scene_restore("Aurora", 1);
        device.take_pending_scene_restore();
        assert_eq!(device.device_state().unwrap().scene, None);
    }

    #[test]
    fn effect_speed_belongs_to_the_effect_playing() {
        let mut device = Device::new("H6062", "AA:BB:CC:DD:EE:FF:11:22");
        device.set_effects_with_speed(["Aurora".to_string()].into_iter().collect());
        assert_eq!(device.effect_speed(), None, "nothing playing");

        device.set_active_scene(Some("Sunset"));
        assert_eq!(device.effect_speed(), None, "no speed on this effect");

        device.set_active_scene(Some("Aurora"));
        assert_eq!(device.effect_speed(), Some(50), "as Govee made it");
        device.set_effect_speed(80);
        assert_eq!(device.effect_speed(), Some(80));

        // Selecting an effect sends it as Govee made it
        device.set_active_scene(Some("Aurora"));
        assert_eq!(device.effect_speed(), Some(50));
    }

    #[test]
    fn active_scene_round_trips() {
        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        assert_eq!(device.active_scene_name(), None);
        device.set_active_scene(Some("Aurora"));
        assert_eq!(device.active_scene_name(), Some("Aurora"));
        device.set_active_scene(None);
        assert_eq!(device.active_scene_name(), None);
    }

    /// Regression guard for the self-clear-on-animation bug: a status poll reporting a
    /// different color (every animated Govee scene does this) must NOT make the bridge
    /// forget a scene it set itself. Clearing only happens on explicit command paths.
    #[test]
    fn status_poll_does_not_clear_active_scene() {
        let animated_frame = LanDeviceStatus {
            on: true,
            brightness: 100,
            color: DeviceColor { r: 1, g: 2, b: 3 },
            color_temperature_kelvin: 0,
            mode: None,
        };

        // LAN poll
        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_active_scene(Some("Aurora"));
        device.set_lan_device_status(animated_frame.clone());
        assert_eq!(device.active_scene_name(), Some("Aurora"));

        // IoT poll (primary path for animated-scene devices)
        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_active_scene(Some("Aurora"));
        device.set_iot_device_status(animated_frame);
        assert_eq!(device.active_scene_name(), Some("Aurora"));
    }

    #[test]
    fn a_light_switched_back_on_shows_the_scene_it_was_playing() {
        let status = |on| LanDeviceStatus {
            on,
            ..LanDeviceStatus::default()
        };
        let mut light = Device::new("H7076", "AA:BB:CC:DD:EE:FF:42:2A");
        light.set_lan_device_status(status(true));
        light.set_active_scene(Some("Aurora"));
        light.set_lan_device_status(status(false));
        assert_eq!(light.active_scene_name(), None);
        // A late report from before or after the command changes nothing
        light.set_lan_device_status(status(true));
        light.set_lan_device_status(status(false));
        light.set_lan_device_status(status(false));
        assert_eq!(light.active_scene_name(), None);
        light.set_lan_device_status(status(true));
        assert_eq!(light.active_scene_name(), Some("Aurora"));

        // A colour set while it is off ends the scene for good
        light.set_lan_device_status(status(false));
        light.set_active_scene(None);
        light.set_lan_device_status(status(true));
        assert_eq!(light.active_scene_name(), None);
    }

    #[test]
    fn a_light_that_reports_its_mode_outranks_the_scene_it_was_playing() {
        let status = |on| LanDeviceStatus {
            on,
            ..LanDeviceStatus::default()
        };
        let mut light = light_with_scene_codes();
        light.set_reported_light_mode(LightModeReport::Scene(33305));
        light.set_lan_device_status(status(false));
        light.set_lan_device_status(status(true));
        assert_eq!(light.active_scene_name(), Some("Neon City"));
        light.set_reported_light_mode(LightModeReport::Other(0x15));
        assert_eq!(light.active_scene_name(), None);

        // Also when it reports before it is known to be on
        light.set_reported_light_mode(LightModeReport::Scene(33305));
        light.set_lan_device_status(status(false));
        light.set_reported_light_mode(LightModeReport::Other(0x15));
        light.set_lan_device_status(status(true));
        assert_eq!(light.active_scene_name(), None);
    }

    #[test]
    fn a_scene_code_with_no_name_does_not_end_the_scene_a_light_was_playing() {
        let status = |on| LanDeviceStatus {
            on,
            ..LanDeviceStatus::default()
        };
        // What a light reports for any scene set through the Platform API
        const UNNAMED_SCENE: LightModeReport = LightModeReport::Scene(100);
        let mut light = light_with_scene_codes();
        light.set_iot_device_status(status(true));
        light.set_active_scene(Some("Neon City"));
        light.scene_commanded = None;
        light.set_reported_light_mode(UNNAMED_SCENE);
        light.set_iot_device_status(status(false));
        assert_eq!(light.active_scene_name(), None);
        light.set_reported_light_mode(UNNAMED_SCENE);
        light.set_iot_device_status(status(true));
        assert_eq!(light.active_scene_name(), Some("Neon City"));

        // A plain colour does end it
        light.set_iot_device_status(status(false));
        light.set_reported_light_mode(LightModeReport::Other(SOLID_COLOUR_MODE));
        light.set_iot_device_status(status(true));
        assert_eq!(light.active_scene_name(), None);
    }

    fn light_with_scene_codes() -> Device {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_scene_names_by_code(HashMap::from([
            (33305, "Neon City".to_string()),
            (33309, "Leisure".to_string()),
        ]));
        device
    }

    /// Makes the bridge's last scene command old enough for a status report
    /// to be believed.
    fn let_scene_command_settle(device: &mut Device) {
        device.scene_commanded = Instant::now().checked_sub(SCENE_COMMAND_SETTLE);
        assert!(
            device.scene_commanded.is_some(),
            "the clock is too young to subtract from"
        );
    }

    #[test]
    fn reported_scene_becomes_the_active_scene() {
        let mut device = light_with_scene_codes();
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        assert_eq!(device.active_scene_name(), Some("Neon City"));

        // The Govee app moves on to another scene, then to a solid colour
        device.set_reported_light_mode(LightModeReport::Scene(33309));
        assert_eq!(device.active_scene_name(), Some("Leisure"));
        device.set_reported_light_mode(LightModeReport::Other(0x15));
        assert_eq!(device.active_scene_name(), None);
    }

    #[test]
    fn unknown_scene_code_changes_nothing() {
        let mut device = light_with_scene_codes();
        device.set_active_scene(Some("Leisure"));
        let_scene_command_settle(&mut device);
        device.set_reported_light_mode(LightModeReport::Scene(4242));
        assert_eq!(device.active_scene_name(), Some("Leisure"));

        // A model with no catalog at all
        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_active_scene(Some("Aurora"));
        let_scene_command_settle(&mut device);
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_reported_light_mode(LightModeReport::Other(0x15));
        assert_eq!(device.active_scene_name(), Some("Aurora"));
    }

    /// What a model reports while it plays a scene the bridge set is only
    /// known for the H2800, so nothing but a solid colour ends such a scene.
    #[test]
    fn scene_set_by_the_bridge_survives_reports_that_are_not_understood() {
        let mut device = light_with_scene_codes();
        device.set_active_scene(Some("Leisure"));
        let_scene_command_settle(&mut device);

        // The code an H2800 reports for any scene set through the Platform API
        device.set_reported_light_mode(LightModeReport::Scene(100));
        assert_eq!(device.active_scene_name(), Some("Leisure"));
        device.set_reported_light_mode(LightModeReport::Other(0x0a));
        assert_eq!(device.active_scene_name(), Some("Leisure"));

        device.set_reported_light_mode(LightModeReport::Other(0x15));
        assert_eq!(device.active_scene_name(), None);
    }

    /// A scene named from a report is known to be over once the light
    /// reports anything else, whether or not that can be named.
    #[test]
    fn scene_named_by_the_light_ends_with_the_next_different_report() {
        let mut device = light_with_scene_codes();
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_reported_light_mode(LightModeReport::Scene(100));
        assert_eq!(device.active_scene_name(), None);

        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_reported_light_mode(LightModeReport::Other(0x13));
        assert_eq!(device.active_scene_name(), None);

        // Once the bridge sets a scene, it is the bridge's again
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_active_scene(Some("Leisure"));
        let_scene_command_settle(&mut device);
        device.set_reported_light_mode(LightModeReport::Scene(100));
        assert_eq!(device.active_scene_name(), Some("Leisure"));
    }

    /// Music modes, DIY scenes and snapshots are not catalog scenes, and the
    /// mode a light reports for them must not make the bridge forget them.
    #[test]
    fn other_mode_keeps_an_effect_that_has_no_code() {
        let mut device = light_with_scene_codes();
        device.set_active_scene(Some("Music: Energic"));
        let_scene_command_settle(&mut device);
        device.set_reported_light_mode(LightModeReport::Other(0x13));
        assert_eq!(device.active_scene_name(), Some("Music: Energic"));
    }

    /// A status report sent before the bridge's own command arrives after
    /// it; it must not bring the old scene back or drop the new one.
    #[test]
    fn report_right_after_a_scene_command_is_skipped() {
        let mut device = light_with_scene_codes();
        device.set_active_scene(Some("Leisure"));
        device.set_reported_light_mode(LightModeReport::Other(0x15));
        assert_eq!(device.active_scene_name(), Some("Leisure"));

        device.set_active_scene(None);
        device.set_reported_light_mode(LightModeReport::Scene(33309));
        assert_eq!(device.active_scene_name(), None);

        let_scene_command_settle(&mut device);
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        assert_eq!(device.active_scene_name(), Some("Neon City"));
    }

    #[test]
    fn report_is_named_once_the_catalog_loads() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        assert_eq!(device.active_scene_name(), None);
        device.set_scene_names_by_code(HashMap::from([(33305, "Neon City".to_string())]));
        assert_eq!(device.active_scene_name(), Some("Neon City"));

        // A scene the bridge set in between is newer than that report
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_active_scene(Some("Leisure"));
        device.set_scene_names_by_code(HashMap::from([(33305, "Neon City".to_string())]));
        assert_eq!(device.active_scene_name(), Some("Leisure"));
    }

    /// The scene reported before the light went off must not come back when
    /// the catalog is fetched again, as it is after a cache purge.
    #[test]
    fn refreshed_catalog_does_not_bring_back_an_old_report() {
        let off = LanDeviceStatus {
            on: false,
            brightness: 0,
            color: DeviceColor { r: 0, g: 0, b: 0 },
            color_temperature_kelvin: 0,
            mode: None,
        };
        let names = || HashMap::from([(33305, "Neon City".to_string())]);

        let mut device = light_with_scene_codes();
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_iot_device_status(off.clone());
        assert_eq!(device.active_scene_name(), None);
        device.set_scene_names_by_code(names());
        assert_eq!(device.active_scene_name(), None);

        // Off before the first catalog arrives
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.set_iot_device_status(off);
        device.set_scene_names_by_code(names());
        assert_eq!(device.active_scene_name(), None);

        // Still on, with a scene the bridge cleared through a path that the
        // report predates: a refresh leaves that alone too
        let mut device = light_with_scene_codes();
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        device.active_scene = None;
        device.set_scene_names_by_code(names());
        assert_eq!(device.active_scene_name(), None);
    }

    /// A poll reporting the light OFF unambiguously means no scene is playing, so it
    /// must clear the remembered scene (recovers "turned off in the Govee app").
    #[test]
    fn powered_off_poll_clears_active_scene() {
        let off_frame = LanDeviceStatus {
            on: false,
            brightness: 0,
            color: DeviceColor { r: 0, g: 0, b: 0 },
            color_temperature_kelvin: 0,
            mode: None,
        };

        // LAN poll
        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_active_scene(Some("Aurora"));
        device.set_lan_device_status(off_frame.clone());
        assert_eq!(device.active_scene_name(), None);

        // IoT poll
        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_active_scene(Some("Aurora"));
        device.set_iot_device_status(off_frame);
        assert_eq!(device.active_scene_name(), None);
    }

    #[test]
    fn powered_off_poll_clears_active_scene_even_with_newer_cached_source() {
        let on_frame = LanDeviceStatus {
            on: true,
            brightness: 100,
            color: DeviceColor { r: 1, g: 2, b: 3 },
            color_temperature_kelvin: 0,
            mode: None,
        };
        let off_frame = LanDeviceStatus {
            on: false,
            brightness: 0,
            color: DeviceColor { r: 0, g: 0, b: 0 },
            color_temperature_kelvin: 0,
            mode: None,
        };

        let mut device = Device::new("H6000", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_lan_device_status(on_frame);
        device.last_lan_device_status_update = Some(Utc::now() + chrono::Duration::seconds(5));
        device.set_active_scene(Some("Aurora"));

        device.set_iot_device_status(off_frame);

        assert_eq!(device.active_scene_name(), None);
    }

    fn status_with_mode(mode: Option<i64>) -> LanDeviceStatus {
        LanDeviceStatus {
            on: true,
            brightness: 100,
            color: DeviceColor { r: 255, g: 0, b: 0 },
            color_temperature_kelvin: 0,
            mode,
        }
    }

    /// The lamp echoes a zone command over IoT before it reports its status.
    /// The subscriber merge re-stamps the cached IoT status for that echo,
    /// so the cache must not still say "off" after a command woke the lamp.
    #[test]
    fn an_iot_echo_after_a_wake_does_not_bring_back_off() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        let mut off = status_with_mode(Some(4));
        off.on = false;
        device.set_iot_device_status(off);

        device.assume_lamp_on();
        assert!(device.device_state().expect("assumed state").on);

        // Mirror the merge for a packet with no onOff: the cache, re-stamped
        let cached = device.iot_device_status.clone().expect("cached status");
        device.set_iot_device_status(cached);
        device.last_iot_device_status_update = Some(Utc::now() + chrono::Duration::seconds(5));

        let state = device.device_state().expect("iot state");
        assert_eq!(state.source, "AWS IoT API");
        assert!(state.on);
    }

    /// Regression guard for the mode field itself: a `mode` learned from an
    /// AWS IoT status must survive into the synthesized `DeviceState`,
    /// stamped with the IoT observation time.
    #[test]
    fn iot_status_mode_reaches_device_state() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        // Mirror the subscriber merge: the status cache and the mode
        // observation are stamped together when the packet carries a mode.
        device.set_iot_device_status(status_with_mode(Some(5)));
        device.last_iot_mode_update = device.last_iot_device_status_update;

        let state = device.device_state().expect("iot state");
        assert_eq!(state.mode, Some(5));
        assert!(state.mode_updated.is_some());
        assert_eq!(state.mode_updated, device.last_iot_mode_update);
    }

    /// The LAN devStatus response has no mode field; the projection carries
    /// the last IoT-learned mode forward even when the LAN state is newer
    /// and wins the source race.
    #[test]
    fn iot_mode_carries_over_into_newer_lan_projection() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_iot_device_status(status_with_mode(Some(4)));
        device.set_lan_device_status(status_with_mode(None));
        device.last_lan_device_status_update = Some(Utc::now() + chrono::Duration::seconds(5));

        let state = device.device_state().expect("lan state");
        assert_eq!(state.source, "LAN API");
        assert_eq!(state.mode, Some(4));
    }

    /// The carry-over must not launder the mode's age. Observed live
    /// (2026-08-13, H607C): a LAN projection re-stamped a 10-hour-old IoT
    /// mode with a seconds-old `updated`. `mode_updated` has to keep the
    /// original IoT observation time so consumers can judge staleness.
    #[test]
    fn lan_carry_over_preserves_iot_mode_observation_time() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_iot_device_status(status_with_mode(Some(4)));
        let aged = Utc::now() - chrono::Duration::hours(10);
        device.last_iot_mode_update = Some(aged);

        device.set_lan_device_status(status_with_mode(None));

        let state = device.device_state().expect("lan state");
        assert_eq!(state.source, "LAN API");
        assert_eq!(state.mode, Some(4));
        assert_eq!(state.mode_updated, Some(aged));
        assert!(state.updated > aged + chrono::Duration::hours(9));
    }

    /// Same guarantee for the Platform API projection, which reports no work
    /// mode for lights either.
    #[test]
    fn platform_projection_preserves_iot_mode_observation_time() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_iot_device_status(status_with_mode(Some(4)));
        let aged = Utc::now() - chrono::Duration::hours(10);
        device.last_iot_mode_update = Some(aged);

        device.set_http_device_state(HttpDeviceState {
            sku: "H607C".to_string(),
            device: "AA:BB:CC:DD:EE:FF:42:2A".to_string(),
            capabilities: vec![],
        });

        let state = device.compute_http_device_state().expect("http state");
        assert_eq!(state.mode, Some(4));
        assert_eq!(state.mode_updated, Some(aged));
    }

    /// Without any IoT report the projections must not invent a mode or an
    /// observation time.
    #[test]
    fn no_iot_report_means_no_mode_and_no_timestamp() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        device.set_lan_device_status(status_with_mode(None));

        let state = device.device_state().expect("lan state");
        assert_eq!(state.mode, None);
        assert_eq!(state.mode_updated, None);
    }

    #[test]
    fn music_sensitivity_defaults_without_asserting_device_state() {
        let device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:11:22");

        // Unset reads as the historical constant, so an untouched install
        // sends exactly what it sent before the preference existed.
        assert_eq!(device.music_sensitivity(), 100);
        assert_eq!(
            device.music_sensitivity(),
            crate::platform_api::DEFAULT_MUSIC_SENSITIVITY,
            "the fallback must stay tied to the Platform API default"
        );

        // ...but we must not claim to have observed it. The entity keys its
        // "report nothing yet" branch on this.
        assert_eq!(device.music_sensitivity_value(), None);
    }

    #[test]
    fn music_sensitivity_round_trips_and_clamps() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:11:22");

        device.set_music_sensitivity(55);
        assert_eq!(device.music_sensitivity(), 55);
        assert_eq!(device.music_sensitivity_value(), Some(55));

        // Govee's range is 0-100; HA number boxes accept anything the user
        // types, so out-of-range input is clamped rather than rejected.
        device.set_music_sensitivity(255);
        assert_eq!(device.music_sensitivity(), 100);

        device.set_music_sensitivity(0);
        assert_eq!(device.music_sensitivity(), 0);
        assert_eq!(
            device.music_sensitivity_value(),
            Some(0),
            "zero is a real user choice, not an absent one"
        );
    }

    fn http_info_with_color_temp(sku: &str, min: u32, max: u32) -> HttpDeviceInfo {
        serde_json::from_value(serde_json::json!({
            "sku": sku,
            "device": "AA:BB:CC:DD:EE:FF:42:2A",
            "type": "devices.types.light",
            "capabilities": [{
                "type": "devices.capabilities.color_setting",
                "instance": "colorTemperatureK",
                "parameters": {
                    "dataType": "INTEGER",
                    "range": {"min": min, "max": max, "precision": 1}
                }
            }]
        }))
        .unwrap()
    }

    #[test]
    fn scenes_go_over_lan_first_only_where_flagged() {
        let mut h2800 = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        assert!(!h2800.scene_goes_over_lan_first("Neon City"));
        h2800.set_lan_device(lan_device("H2800"));
        assert!(h2800.scene_goes_over_lan_first("Neon City"));
        assert!(!h2800.scene_goes_over_lan_first("Music: Energic"));

        // revived#91: its scenes did nothing through the cloud
        let mut h6076 = Device::new("H6076", "AA:BB:CC:DD:EE:FF:52:1D");
        assert!(!h6076.scene_goes_over_lan_first("Fire"));
        h6076.set_lan_device(lan_device("H6076"));
        assert!(h6076.scene_goes_over_lan_first("Fire"));
        assert!(!h6076.scene_goes_over_lan_first("Music: Bounce"));

        let mut other = Device::new("H6061", "AA:BB:CC:DD:EE:FF:42:2A");
        other.set_lan_device(lan_device("H6061"));
        assert!(!other.scene_goes_over_lan_first("Neon City"));
    }

    /// revived#54: wez/govee2mqtt#754
    #[test]
    fn the_prefer_lan_scenes_setting_sends_every_lan_light_scene_over_lan_first() {
        let mut other = Device::new("H6056", "AA:BB:CC:DD:EE:FF:42:2A");
        // Not on the LAN: nothing to send over
        assert!(!other.scene_goes_over_lan_first_with("Neon City", true));
        other.set_lan_device(lan_device("H6056"));
        assert!(!other.scene_goes_over_lan_first_with("Neon City", false));
        assert!(other.scene_goes_over_lan_first_with("Neon City", true));
        // Music styles carry settings that only the Platform API sends
        assert!(!other.scene_goes_over_lan_first_with("Music: Energic", true));

        // A model that is flagged stays flagged with the setting off
        let mut h2800 = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        h2800.set_lan_device(lan_device("H2800"));
        assert!(h2800.scene_goes_over_lan_first_with("Neon City", false));
    }

    /// revived#60: a scene may be kept off the cloud for a light on the LAN
    #[test]
    fn the_lan_scenes_only_setting_applies_to_a_light_on_the_lan_and_not_to_music() {
        let mut other = Device::new("H6871", "AA:BB:CC:DD:EE:FF:42:2A");
        // Not on the LAN: the cloud is the only way
        assert!(!other.scene_is_lan_only_with("Sunrise", true));
        other.set_lan_device(lan_device("H6871"));
        assert!(other.scene_is_lan_only_with("Sunrise", true));
        // Off, nothing changes
        assert!(!other.scene_is_lan_only_with("Sunrise", false));
        // Music styles carry settings that only the Platform API sends
        assert!(!other.scene_is_lan_only_with("Music: Energic", true));
    }

    #[test]
    fn only_a_yes_turns_prefer_lan_scenes_on() {
        for yes in ["true", "TRUE", "yes", "on", "1", " true "] {
            assert!(prefer_lan_scenes_setting(Some(yes)), "{yes:?}");
        }
        for no in ["", "false", "no", "off", "0", "sometimes", "tru"] {
            assert!(!prefer_lan_scenes_setting(Some(no)), "{no:?}");
        }
        assert!(!prefer_lan_scenes_setting(None));
    }

    /// revived#55: a failed poll is not asked again at the next pass
    #[test]
    fn a_failed_poll_is_retried_after_the_wait_not_at_once() {
        let mut device = Device::new("H805A", "AA:BB:CC:DD:EE:FF:42:2A");
        let now = Utc::now();
        let retry = chrono::Duration::minutes(5);
        device.note_failed_poll_at(now, retry);

        // The poll loop asks again when more than the poll interval has gone
        // since `last_polled`
        let interval = device.preferred_poll_interval();
        let due_at = |last: Option<DateTime<Utc>>, later: chrono::Duration| {
            now + later - last.expect("recorded") > interval
        };
        let last = device.last_polled;
        assert!(!due_at(last, chrono::Duration::seconds(30)));
        assert!(!due_at(last, chrono::Duration::minutes(4)));
        assert!(due_at(
            last,
            chrono::Duration::minutes(5) + chrono::Duration::seconds(1)
        ));

        // A retry wait longer than the interval is the interval
        device.note_failed_poll_at(now, chrono::Duration::days(2));
        let last = device.last_polled;
        assert!(!due_at(last, chrono::Duration::minutes(14)));
        assert!(due_at(
            last,
            chrono::Duration::minutes(15) + chrono::Duration::seconds(1)
        ));
    }

    /// The H2800's `musicMode` capability, as its Platform API declares it
    fn h2800_music_info() -> HttpDeviceInfo {
        let options: Vec<_> = [
            ("Rhythm", 0),
            ("Energic", 1),
            ("Gradient Movement", 2),
            ("MusicSurround", 5),
        ]
        .iter()
        .map(|(name, value)| serde_json::json!({"name": name, "value": value}))
        .collect();
        serde_json::from_value(serde_json::json!({
            "sku": "H2800",
            "device": "AA:BB:CC:DD:EE:FF:42:2A",
            "type": "devices.types.light",
            "capabilities": [{
                "type": "devices.capabilities.music_setting",
                "instance": "musicMode",
                "parameters": {
                    "dataType": "STRUCT",
                    "fields": [{
                        "fieldName": "musicMode",
                        "dataType": "ENUM",
                        "options": options,
                        "required": true
                    }]
                }
            }]
        }))
        .unwrap()
    }

    /// A style picked in the Govee app is named from the lamp's report, in
    /// the spelling the Platform API offers
    #[test]
    fn reported_music_style_becomes_the_active_effect() {
        let mut device = light_with_scene_codes();
        device.set_http_device_info(h2800_music_info());

        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x53,
            sensitivity: 100,
        });
        assert_eq!(device.active_scene_name(), Some("Music: Energic"));
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x42,
            sensitivity: 100,
        });
        assert_eq!(device.active_scene_name(), Some("Music: MusicSurround"));

        // A style with no known id ends an effect named from a report
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x77,
            sensitivity: 100,
        });
        assert_eq!(device.active_scene_name(), None);

        // Back to a scene
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x31,
            sensitivity: 100,
        });
        assert_eq!(device.active_scene_name(), Some("Music: Rhythm"));
        device.set_reported_light_mode(LightModeReport::Scene(33305));
        assert_eq!(device.active_scene_name(), Some("Neon City"));
    }

    #[test]
    fn music_style_without_a_name_keeps_an_effect_the_bridge_set() {
        let mut device = light_with_scene_codes();
        device.set_http_device_info(h2800_music_info());
        device.set_active_scene(Some("Music: Energic"));
        let_scene_command_settle(&mut device);
        // Cover is in the table, but this device does not offer it
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0xa4,
            sensitivity: 100,
        });
        assert_eq!(device.active_scene_name(), Some("Music: Energic"));
    }

    #[test]
    fn music_effects_go_directly_only_where_the_table_allows() {
        let mut h2800 = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        assert!(h2800.direct_music_style("Music: Sway").is_none());
        h2800.set_lan_device(lan_device("H2800"));
        assert_eq!(
            h2800
                .direct_music_style("Music: Sway")
                .map(|found| found.style.profile),
            Some(0xa5)
        );
        assert!(h2800.direct_music_style("Neon City").is_none());
        assert!(h2800.direct_music_style("Music: Nope").is_none());

        let mut other = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        other.set_lan_device(lan_device("H607C"));
        assert!(other.direct_music_style("Music: Rhythm").is_none());
    }

    /// The H2800 reports the sensitivity the bridge writes over LAN; a model
    /// whose report holds another slot than the Platform API's keeps the
    /// stored value
    #[test]
    fn reported_music_sensitivity_fills_the_entity_where_it_is_the_written_one() {
        let mut device = light_with_scene_codes();
        assert_eq!(device.music_sensitivity_value(), None);
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x53,
            sensitivity: 40,
        });
        assert_eq!(device.music_sensitivity_value(), Some(40));

        let mut other = Device::new("H607C", "AA:BB:CC:DD:EE:FF:42:2A");
        other.set_reported_light_mode(LightModeReport::Music {
            style: 0x72,
            sensitivity: 40,
        });
        assert_eq!(other.music_sensitivity_value(), None);
    }

    /// The desk's colour temperature follows the colour the lamp reports for it
    #[test]
    fn desk_kelvin_is_read_from_the_reported_colour() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:42:2A");
        // Page 5 holds positions 16 to 19; the desk is position 16
        let page = |r, g, b| NotifySegmentColors {
            page: 5,
            segments: [
                SegmentColor {
                    brightness: 50,
                    r,
                    g,
                    b,
                },
                SegmentColor::default(),
                SegmentColor::default(),
                SegmentColor::default(),
            ],
        };
        device.set_segment_colors(&page(0xff, 0xc9, 0x87));
        assert_eq!(device.zone_kelvin("desk"), Some(3500));

        // A value the bridge set between two steps stays
        device.set_zone_kelvin("desk", 3456);
        device.set_segment_colors(&page(0xff, 0xc9, 0x87));
        assert_eq!(device.zone_kelvin("desk"), Some(3456));

        // A colour that is no desk white changes nothing
        device.set_segment_colors(&page(0xff, 0x00, 0x00));
        assert_eq!(device.zone_kelvin("desk"), Some(3456));

        // A change made in the Govee app
        device.set_segment_colors(&page(0xff, 0xd5, 0xa1));
        assert_eq!(device.zone_kelvin("desk"), Some(4000));

        // The bridge sets 5000 K; a page without the desk leaves it alone,
        // though the desk's stored colour still reads as 4000 K
        device.set_zone_kelvin("desk", 5000);
        device.set_segment_colors(&NotifySegmentColors {
            page: 1,
            segments: [SegmentColor::default(); 4],
        });
        assert_eq!(device.zone_kelvin("desk"), Some(5000));
    }

    /// The device list is fetched again every few minutes. That must not bring
    /// back what an old report said
    #[test]
    fn a_new_device_list_does_not_apply_an_old_report_again() {
        let mut device = light_with_scene_codes();
        device.set_http_device_info(h2800_music_info());
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x53,
            sensitivity: 40,
        });
        device.set_music_sensitivity(70);
        // The light is switched off, which ends the effect
        device.active_scene = None;

        device.set_http_device_info(h2800_music_info());
        assert_eq!(device.music_sensitivity_value(), Some(70));
        assert_eq!(device.active_scene_name(), None);
    }

    /// Naming a report that came early keeps a sensitivity set since
    #[test]
    fn naming_an_early_report_keeps_a_newer_sensitivity() {
        let mut device = light_with_scene_codes();
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x53,
            sensitivity: 40,
        });
        device.set_music_sensitivity(70);

        device.set_http_device_info(h2800_music_info());
        assert_eq!(device.active_scene_name(), Some("Music: Energic"));
        assert_eq!(device.music_sensitivity_value(), Some(70));
    }

    /// The first status report can come before the Platform API's device list
    #[test]
    fn music_style_reported_early_is_named_once_the_styles_are_known() {
        let mut device = light_with_scene_codes();
        device.set_reported_light_mode(LightModeReport::Music {
            style: 0x53,
            sensitivity: 100,
        });
        assert_eq!(device.active_scene_name(), None);
        device.set_http_device_info(h2800_music_info());
        assert_eq!(device.active_scene_name(), Some("Music: Energic"));

        // A solid colour from the Govee app ends it
        device.set_reported_light_mode(LightModeReport::Other(0x15));
        assert_eq!(device.active_scene_name(), None);
    }

    fn lan_device(sku: &str) -> LanDevice {
        serde_json::from_value(serde_json::json!({
            "ip": "127.0.0.1",
            "device": "AA:BB:CC:DD:EE:FF:42:2A",
            "sku": sku,
            "bleVersionHard": "",
            "bleVersionSoft": "",
            "wifiVersionHard": "",
            "wifiVersionSoft": "",
        }))
        .unwrap()
    }

    #[test]
    fn color_temp_unknown_lan_sku_prefers_platform_range() {
        // An SKU with no quirk entry, discovered via LAN, that the
        // Platform API says supports 2700-6500K (H9999 stands in)
        let mut device = Device::new("H9999", "AA:BB:CC:DD:EE:FF:42:2A");
        device.lan_device = Some(lan_device("H9999"));
        assert_eq!(
            device.get_color_temperature_range(),
            Some(DEFAULT_COLOR_TEMP_RANGE)
        );

        device.http_device_info = Some(http_info_with_color_temp("H9999", 2700, 6500));
        assert_eq!(device.get_color_temperature_range(), Some((2700, 6500)));
    }

    #[test]
    fn color_temp_explicit_quirk_range_wins() {
        // H6022 has an explicit quirk range; it must not be overridden
        let mut device = Device::new("H6022", "AA:BB:CC:DD:EE:FF:42:2A");
        device.http_device_info = Some(http_info_with_color_temp("H6022", 2000, 9000));
        assert_eq!(device.get_color_temperature_range(), Some((2700, 6500)));
    }

    #[test]
    fn color_temp_unusable_platform_range_is_ignored() {
        let mut device = Device::new("H9999", "AA:BB:CC:DD:EE:FF:42:2A");
        device.lan_device = Some(lan_device("H9999"));
        for (min, max) in [(0, 0), (0, 6500), (6500, 2700), (4000, 4000)] {
            device.http_device_info = Some(http_info_with_color_temp("H9999", min, max));
            assert_eq!(
                device.get_color_temperature_range(),
                Some(DEFAULT_COLOR_TEMP_RANGE),
                "{min}-{max}"
            );
        }
    }

    #[test]
    fn color_temp_broken_platform_is_ignored() {
        // H6141 has bogus platform metadata, so stick with the quirk default
        let mut device = Device::new("H6141", "AA:BB:CC:DD:EE:FF:42:2A");
        device.http_device_info = Some(http_info_with_color_temp("H6141", 2700, 6500));
        assert_eq!(
            device.get_color_temperature_range(),
            Some(DEFAULT_COLOR_TEMP_RANGE)
        );
    }

    /// wez/govee2mqtt#473
    #[test]
    fn a_light_with_more_than_16_segments_needs_the_wide_mask() {
        let first_wide = |sku: &str, count: u32, last: u32| {
            let mut device = Device::new(sku, "AA:BB:CC:DD:EE:FF:42:2A");
            device.http_device_info = Some(
                serde_json::from_value(serde_json::json!({
                    "sku": sku,
                    "device": "AA:BB:CC:DD:EE:FF:42:2A",
                    "deviceName": "String",
                    "type": "devices.types.light",
                    "capabilities": [{
                        "type": "devices.capabilities.segment_color_setting",
                        "instance": "segmentedColorRgb",
                        "parameters": {
                            "dataType": "STRUCT",
                            "fields": [{
                                "fieldName": "segment",
                                "dataType": "Array",
                                "elementType": "INTEGER",
                                "size": {"min": 1, "max": count},
                                "elementRange": {"min": 0, "max": last},
                                "required": true
                            }]
                        }
                    }],
                }))
                .unwrap(),
            );
            (0..64).find(|segment| device.needs_wide_mask(*segment))
        };
        assert_eq!(first_wide("H702B", 30, 29), Some(16));
        assert_eq!(first_wide("H705D", 27, 26), Some(16));
        // Known from its owner, whatever Govee says
        assert_eq!(first_wide("H7038", 30, 29), Some(15));
        assert_eq!(first_wide("H7026", 30, 14), Some(16));

        // Few enough, more than the frame can name, and two numbers that disagree
        assert_eq!(first_wide("H6199", 16, 15), None);
        assert_eq!(first_wide("H7039", 45, 44), None);
        assert_eq!(first_wide("H61A0", 18, 14), None);
        // Has its own way over the LAN
        assert_eq!(first_wide("H706B", 24, 23), None);
    }

    /// wez/govee2mqtt#567
    #[test]
    fn known_segment_count_replaces_the_reported_one() {
        let info = |sku: &str| -> HttpDeviceInfo {
            serde_json::from_value(serde_json::json!({
                "sku": sku,
                "device": "AA:BB:CC:DD:EE:FF:42:2A",
                "deviceName": "Strip",
                "type": "devices.types.light",
                "capabilities": [{
                    "type": "devices.capabilities.segment_color_setting",
                    "instance": "segmentedColorRgb",
                    "parameters": {
                        "dataType": "STRUCT",
                        "fields": [{
                            "fieldName": "segment",
                            "dataType": "Array",
                            "elementType": "INTEGER",
                            "size": {"min": 1, "max": 15},
                            "elementRange": {"min": 0, "max": 14},
                            "required": true
                        }]
                    }
                }]
            }))
            .unwrap()
        };

        let mut strip = Device::new("H61E5", "AA:BB:CC:DD:EE:FF:42:2A");
        strip.http_device_info = Some(info("H61E5"));
        assert_eq!(strip.known_segments(), Some(0..12));

        // Other models keep Govee's count
        let mut other = Device::new("H9999", "AA:BB:CC:DD:EE:FF:42:2A");
        other.http_device_info = Some(info("H9999"));
        assert_eq!(other.known_segments(), Some(0..15));

        // lasswellt/govee-homeassistant#160: only four of the 15 do something
        let mut wall_light = Device::new("H7076", "AA:BB:CC:DD:EE:FF:42:2A");
        wall_light.http_device_info = Some(info("H7076"));
        assert_eq!(wall_light.known_segments(), Some(0..4));

        // A strip with no segment support gains none
        let bare = Device::new("H61E5", "AA:BB:CC:DD:EE:FF:42:2A");
        assert_eq!(bare.known_segments(), None);
    }

    #[test]
    fn a_lan_device_is_gone_only_after_it_stops_answering() {
        let mut device = Device::new("H607C", "AA:BB:CC:DD:EE:FF:00:02");
        let now = Utc::now();
        let much_later = now + chrono::Duration::hours(1);

        // Never found, or found but never answering: unknown, not gone
        assert!(!device.lan_stopped_answering(much_later));
        device.set_lan_device(lan_device("H607C"));
        assert!(!device.lan_stopped_answering(much_later));

        device.last_lan_device_status_update = Some(now);
        assert!(!device.lan_stopped_answering(now + chrono::Duration::seconds(90)));
        assert!(device.lan_stopped_answering(now + chrono::Duration::seconds(121)));

        // A new reply brings it back
        device.last_lan_device_status_update = Some(much_later);
        assert!(!device.lan_stopped_answering(much_later));
    }

    #[test]
    fn permanent_lights_take_the_account_group_count_only_over_lan() {
        let platform = || -> HttpDeviceInfo {
            serde_json::from_value(serde_json::json!({
                "sku": "H706B",
                "device": "AA:BB:CC:DD:EE:FF:70:6B",
                "deviceName": "Strip",
                "type": "devices.types.light",
                "capabilities": [{
                    "type": "devices.capabilities.segment_color_setting",
                    "instance": "segmentedColorRgb",
                    "parameters": {
                        "dataType": "STRUCT",
                        "fields": [{
                            "fieldName": "segment",
                            "dataType": "Array",
                            "elementType": "INTEGER",
                            "size": {"min": 1, "max": 15},
                            "elementRange": {"min": 0, "max": 14},
                            "required": true
                        }]
                    }
                }]
            }))
            .unwrap()
        };
        let account = |settings: &str| -> crate::undoc_api::DeviceEntry {
            serde_json::from_value(serde_json::json!({
                "attributesId": 0,
                "device": "AA:BB:CC:DD:EE:FF:70:6B",
                "deviceExt": {
                    "deviceSettings": settings,
                    "extResources": "{}",
                    "lastDeviceData": "{}"
                },
                "deviceName": "Strip",
                "goodsType": 0,
                "groupId": 0,
                "sku": "H706B",
                "spec": "",
                "supportScene": 0,
                "versionHard": "",
                "versionSoft": ""
            }))
            .unwrap()
        };
        let lan = || LanDevice {
            ip: "192.0.2.10".parse().unwrap(),
            device: "AA:BB:CC:DD:EE:FF:70:6B".to_string(),
            sku: "H706B".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        };

        // Cloud only: the Platform API range, even when the account knows more
        let mut cloud = Device::new("H706B", "AA:BB:CC:DD:EE:FF:70:6B");
        cloud.http_device_info = Some(platform());
        cloud.set_undoc_device_info(account(r#"{"segmentCount": 20}"#), None);
        assert_eq!(cloud.reported_segments(), Some(0..15));

        // LAN with the account count: the account wins
        let mut local = Device::new("H706B", "AA:BB:CC:DD:EE:FF:70:6B");
        local.http_device_info = Some(platform());
        local.set_undoc_device_info(account(r#"{"segmentCount": 20}"#), None);
        local.set_lan_device(lan());
        assert_eq!(local.reported_segments(), Some(0..20));

        // LAN with no account count: no fixed count, the Platform API range stays
        let mut no_count = Device::new("H706B", "AA:BB:CC:DD:EE:FF:70:6B");
        no_count.http_device_info = Some(platform());
        no_count.set_undoc_device_info(account("{}"), None);
        no_count.set_lan_device(lan());
        assert_eq!(no_count.reported_segments(), Some(0..15));

        // An odd account value is ignored, not fatal
        let mut odd = Device::new("H706B", "AA:BB:CC:DD:EE:FF:70:6B");
        odd.http_device_info = Some(platform());
        odd.set_undoc_device_info(account(r#"{"segmentCount": -1}"#), None);
        odd.set_lan_device(lan());
        assert_eq!(odd.reported_segments(), Some(0..15));
    }

    #[test]
    fn lan_only_hexa_segment_discovery() {
        let mut device = Device::new("H6061", "5B:83:D3:21:C5:C6:32:46");
        // Without LAN device or HTTP device info, no local segments active yet
        assert!(!device.supports_local_segments());
        assert_eq!(device.supports_segmented_rgb(), None);

        // Attach a LAN device (pure LAN-only mode, no GOVEE_API_KEY / http_device_info)
        device.set_lan_device(LanDevice {
            ip: "192.168.1.105".parse().unwrap(),
            device: "5B:83:D3:21:C5:C6:32:46".to_string(),
            sku: "H6061".to_string(),
            ble_version_hard: "3.01.01".to_string(),
            ble_version_soft: "1.03.08".to_string(),
            wifi_version_hard: "1.00.10".to_string(),
            wifi_version_soft: "1.02.11".to_string(),
        });
        assert!(device.supports_local_segments());
        assert_eq!(
            device.local_segment_protocol(),
            Some(LocalSegmentProtocol::HexaPtReal)
        );
        assert_eq!(device.supports_segmented_rgb(), Some(0..10));

        // Non-Hexa LAN device should NOT claim local segment support
        let mut other = Device::new("H6072", "AA:BB:CC:DD:EE:FF:00:01");
        other.set_lan_device(LanDevice {
            ip: "192.168.1.106".parse().unwrap(),
            device: "AA:BB:CC:DD:EE:FF:00:01".to_string(),
            sku: "H6072".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });
        assert!(!other.supports_local_segments());
        assert_eq!(other.supports_segmented_rgb(), None);
    }

    #[test]
    fn a_silent_device_is_reported_missing_once_per_silence() {
        let now = Utc::now();
        let stale = now - *crate::commands::serve::POLL_INTERVAL - chrono::Duration::minutes(5);

        // Still fresh: nothing to tell Home Assistant
        assert_eq!(missing_report_due(now, None, now), None);
        // Gone silent, and not yet reported
        assert_eq!(missing_report_due(stale, None, now), Some(stale));
        // Reported already for this very state: once is enough
        assert_eq!(missing_report_due(stale, Some(stale), now), None);
        // It answered since, so the earlier report is for an older state,
        // and its next silence is reported
        let earlier = stale - chrono::Duration::hours(1);
        assert_eq!(missing_report_due(stale, Some(earlier), now), Some(stale));
    }

    #[test]
    fn a_device_with_no_state_is_not_reported_missing() {
        let device = Device::new("H705C", "AA:BB:CC:DD:EE:FF:70:5C");
        assert_eq!(device.missing_report_due(Utc::now()), None);
    }

    #[test]
    fn lan_segments_is_off_unless_the_device_is_listed() {
        let ceiling = Device::new("H60A1", "18:D2:5C:E7:53:B1:14:EE");
        let rgbic = Some(LocalSegmentProtocol::RgbicPtReal);

        // Nothing listed, as for everyone who has not asked for it
        assert_eq!(ceiling.local_segment_protocol_with(None), None);
        assert_eq!(ceiling.local_segment_protocol_with(Some("")), None);
        assert_eq!(ceiling.local_segment_protocol_with(Some("H6072")), None);

        // By model, in any case and with spaces, or by device ID
        assert_eq!(ceiling.local_segment_protocol_with(Some("H60A1")), rgbic);
        assert_eq!(
            ceiling.local_segment_protocol_with(Some("h6072, h60a1")),
            rgbic
        );
        assert_eq!(
            ceiling.local_segment_protocol_with(Some("18:D2:5C:E7:53:B1:14:EE")),
            rgbic
        );

        // A model with a known protocol keeps it
        let hexa = Device::new("H6061", "5B:83:D3:21:C5:C6:32:46");
        assert_eq!(
            hexa.local_segment_protocol_with(Some("H6061")),
            Some(LocalSegmentProtocol::HexaPtReal)
        );
    }
}
