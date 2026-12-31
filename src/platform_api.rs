use crate::cache::{cache_get, CacheComputeResult, CacheGetOptions};
use crate::hass_mqtt::climate::{parse_temperature_constraints, target_temperature_value};
use crate::opt_env_var;
use crate::sensitive::{
    describe_json_error_with_policy, describe_request_url, describe_sensitive_body_with_policy,
    should_log_sensitive_data,
};
use crate::service::state::sort_and_dedup_scenes;
use crate::temperature::{TemperatureUnits, TemperatureValue};
use crate::undoc_api::GoveeUndocumentedApi;
use anyhow::Context;
use reqwest::Method;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value as JsonValue};
use std::collections::HashMap;
use std::time::Duration;
use thiserror::Error;

mod scene_by_id;

// This file implements the Govee Platform API V1 as described at:
// <https://developer.govee.com/reference/get-you-devices>
//
// It is NOT the same thing as the older, but confusingly versioned
// with a higher number, Govee HTTP API v2 that is described at
// <https://govee.readme.io/reference/getlightdeviceinfo>

const SERVER: &str = "https://openapi.api.govee.com";
pub const ONE_WEEK: Duration = Duration::from_secs(86400 * 7);
pub const FIVE_MINUTES: Duration = Duration::from_secs(5 * 60);

fn request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(clap::Parser, Debug)]
pub struct GoveeApiArguments {
    /// The Govee API Key. If not passed here, it will be read from
    /// the GOVEE_API_KEY environment variable.
    #[arg(long, global = true)]
    pub api_key: Option<String>,

    /// Disable subscribing to Govee's cloud MQTT broker that delivers
    /// device events such as ice-maker-full, water-empty and presence
    /// detection. You may also set GOVEE_DISABLE_PLATFORM_MQTT=true via
    /// the environment.
    #[arg(long, global = true)]
    pub disable_platform_mqtt: bool,

    /// Path to a CA certificate file, or a directory of CA certificates,
    /// used to validate the TLS connection to Govee's cloud MQTT broker.
    /// Defaults to autodetecting the system CA bundle. You may also set
    /// GOVEE_MQTT_PLATFORM_CA via the environment.
    #[arg(long, global = true)]
    pub platform_mqtt_ca: Option<std::path::PathBuf>,
}

impl GoveeApiArguments {
    pub fn opt_api_key(&self) -> anyhow::Result<Option<String>> {
        match &self.api_key {
            Some(key) => Ok(Some(key.to_string())),
            None => opt_env_var("GOVEE_API_KEY"),
        }
    }

    pub fn api_key(&self) -> anyhow::Result<String> {
        self.opt_api_key()?.ok_or_else(|| {
            anyhow::anyhow!(
                "Please specify the api key either via the \
                --api-key parameter or by setting $GOVEE_API_KEY"
            )
        })
    }

    pub fn api_client(&self) -> anyhow::Result<GoveeApiClient> {
        let key = self.api_key()?;
        Ok(GoveeApiClient::new(key))
    }

    /// Whether the Govee cloud MQTT event subscription should be enabled.
    /// Enabled by default; can be turned off via the --disable-platform-mqtt
    /// flag or the GOVEE_DISABLE_PLATFORM_MQTT environment variable.
    /// A misconfigured toggle should not take down the service, so any error
    /// reading the environment variable is logged and treated as enabled.
    pub fn platform_mqtt_enabled(&self) -> bool {
        if self.disable_platform_mqtt {
            return false;
        }
        match opt_env_var::<String>("GOVEE_DISABLE_PLATFORM_MQTT") {
            Ok(Some(v)) => !crate::lan_api::truthy(&v).unwrap_or(false),
            Ok(None) => true,
            Err(err) => {
                log::warn!("ignoring invalid GOVEE_DISABLE_PLATFORM_MQTT: {err:#}");
                true
            }
        }
    }
}

#[derive(Clone)]
pub struct GoveeApiClient {
    key: String,
    /// Per-client and test-only so an in-process capture server cannot redirect
    /// unrelated Platform API clients running in parallel.
    #[cfg(test)]
    api_base: Option<String>,
}

/// Build the `music_setting` payload for a named style.
///
/// Returns `None` when the capability does not offer that style, which is the
/// signal to fall through to the ordinary scene lookup. Split out from
/// `set_scene_by_name_with_music_settings` so the wire shape is testable against
/// the recorded device fixtures without an HTTP mock.
fn build_music_mode_payload(
    cap: &DeviceCapability,
    music_mode: &str,
    settings: MusicModeSettings,
) -> Option<JsonValue> {
    let value = cap.music_mode_parameter_by_name(music_mode)?;
    let mut payload = serde_json::json!({
        "musicMode": value,
        // Govee's range is a percentage; clamp rather than trust the caller.
        "sensitivity": settings.sensitivity.min(100),
        // Supplying one RGB colour is the Platform API's signal to stop
        // choosing colours automatically. It is not a multi-colour palette.
        "autoColor": if settings.rgb.is_some() { 0 } else { 1 },
    });
    if let Some(rgb) = settings.rgb {
        payload["rgb"] = json!(rgb.min(0x00ff_ffff));
    } else if cap
        .struct_field_by_name("rgb")
        .is_some_and(|field| field.required)
    {
        // Some devices (the H2800, for one) declare `rgb` required and answer
        // "Missing parameter" without it, even with `autoColor` on. With
        // `autoColor: 1` the value is not used: the device keeps choosing
        // its own colours.
        payload["rgb"] = json!(0);
    }
    Some(payload)
}

/// A snapshot is a saved state of the device, and can have the same name as a
/// scene. `snapshots` says which of the two kinds to look in.
fn scene_value_from_capabilities<'a>(
    capabilities: &'a [DeviceCapability],
    scene: &str,
    snapshots: bool,
) -> Option<(&'a DeviceCapability, JsonValue)> {
    capabilities.iter().find_map(|capability| {
        if !matches!(
            capability.kind,
            DeviceCapabilityKind::DynamicScene
                | DeviceCapabilityKind::DynamicSetting
                | DeviceCapabilityKind::Mode
        ) {
            return None;
        }
        if (capability.instance == "snapshot") != snapshots {
            return None;
        }

        let Some(DeviceParameters::Enum { options }) = &capability.parameters else {
            return None;
        };
        options
            .iter()
            .find(|option| scene.eq_ignore_ascii_case(&option.name))
            .map(|option| (capability, option.value.clone()))
    })
}

/// Sensitivity this bridge sent unconditionally before the preference
/// existed. Kept as the fallback so untouched installs are unchanged.
pub const DEFAULT_MUSIC_SENSITIVITY: u8 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MusicModeSettings {
    pub sensitivity: u8,
    /// One packed `0xRRGGBB` colour. `None` leaves automatic colours enabled.
    pub rgb: Option<u32>,
}

impl Default for MusicModeSettings {
    fn default() -> Self {
        Self {
            sensitivity: DEFAULT_MUSIC_SENSITIVITY,
            rgb: None,
        }
    }
}

impl GoveeApiClient {
    pub fn new<K: Into<String>>(key: K) -> Self {
        Self {
            key: key.into(),
            #[cfg(test)]
            api_base: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test<K: Into<String>, B: Into<String>>(key: K, api_base: B) -> Self {
        Self {
            key: key.into(),
            api_base: Some(api_base.into()),
        }
    }

    fn endpoint(&self, url: &str) -> String {
        #[cfg(test)]
        if let Some(base) = &self.api_base {
            return format!("{base}{url}");
        }
        format!("{SERVER}{url}")
    }

    pub async fn get_devices(&self) -> anyhow::Result<Vec<HttpDeviceInfo>> {
        cache_get(
            CacheGetOptions {
                topic: "http-api",
                key: "device-list",
                soft_ttl: Duration::from_secs(900),
                hard_ttl: ONE_WEEK,
                negative_ttl: Duration::from_secs(60),
                allow_stale: true,
            },
            async {
                let url = self.endpoint("/router/api/v1/user/devices");
                let resp: GetDevicesResponse = self.get_request_with_json_response(url).await?;
                Ok(CacheComputeResult::Value(resp.data))
            },
        )
        .await
    }

    pub async fn get_device_by_id<I: AsRef<str>>(&self, id: I) -> anyhow::Result<HttpDeviceInfo> {
        let id = id.as_ref();
        let devices = self.get_devices().await?;
        for d in devices {
            if d.device == id {
                return Ok(d);
            }
        }
        anyhow::bail!("device {id} not found");
    }

    pub async fn control_device<V: Into<JsonValue>>(
        &self,
        device: &HttpDeviceInfo,
        capability: &DeviceCapability,
        value: V,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let url = self.endpoint(CONTROL_PATH);
        let request = ControlDeviceRequest {
            request_id: request_id(),
            payload: ControlDevicePayload {
                sku: device.sku.to_string(),
                device: device.device.to_string(),
                capability: ControlDeviceCapability {
                    kind: capability.kind.clone(),
                    instance: capability.instance.to_string(),
                    value: value.into(),
                },
            },
        };

        let mut result: anyhow::Result<ControlDeviceResponse> = self
            .request_with_json_response(Method::POST, url.clone(), &request)
            .await;

        // A refused command was not carried out, so it is safe to send again
        if let Some(delay) = result
            .as_ref()
            .err()
            .and_then(rate_limit_of)
            .and_then(command_retry_delay)
        {
            log::warn!("Govee says there were too many requests; retrying in {delay:?}");
            tokio::time::sleep(delay).await;
            result = self
                .request_with_json_response(Method::POST, url, &request)
                .await;
        }

        let resp = result?;

        log::info!("control_device result: {resp:?}");

        Ok(resp.capability)
    }

    pub async fn get_device_state(
        &self,
        device: &HttpDeviceInfo,
    ) -> anyhow::Result<HttpDeviceState> {
        let url = self.endpoint("/router/api/v1/device/state");
        let request = GetDeviceStateRequest {
            request_id: request_id(),
            payload: GetDeviceStateRequestPayload {
                sku: device.sku.to_string(),
                device: device.device.to_string(),
            },
        };

        let resp: GetDeviceStateResponse = self
            .request_with_json_response(Method::POST, url, &request)
            .await?;

        Ok(resp.payload)
    }

    pub async fn get_device_diy_scenes(
        &self,
        device: &HttpDeviceInfo,
    ) -> anyhow::Result<Vec<DeviceCapability>> {
        if !device.supports_dynamic_scenes() {
            return Ok(vec![]);
        }

        let key = format!("scene-list-diy-{}-{}", device.sku, device.device);
        cache_get(
            CacheGetOptions {
                topic: "http-api",
                key: &key,
                soft_ttl: Duration::from_secs(300),
                hard_ttl: ONE_WEEK,
                negative_ttl: FIVE_MINUTES,
                allow_stale: true,
            },
            async {
                let caps = self
                    .request_scene_list("/router/api/v1/device/diy-scenes", device)
                    .await?;
                Ok(CacheComputeResult::Value(caps))
            },
        )
        .await
    }

    pub async fn get_device_scenes(
        &self,
        device: &HttpDeviceInfo,
    ) -> anyhow::Result<Vec<DeviceCapability>> {
        if !device.supports_dynamic_scenes() {
            return Ok(vec![]);
        }
        self.fetch_device_scenes(device).await
    }

    /// get_device_scenes without the dynamic_scene capability gate.
    /// DreamView (feast) GeneralGroup devices may not advertise that
    /// capability but still list their Effects via /device/scenes.
    pub async fn fetch_device_scenes(
        &self,
        device: &HttpDeviceInfo,
    ) -> anyhow::Result<Vec<DeviceCapability>> {
        let key = format!("scene-list-{}-{}", device.sku, device.device);
        cache_get(
            CacheGetOptions {
                topic: "http-api",
                key: &key,
                soft_ttl: Duration::from_secs(300),
                hard_ttl: ONE_WEEK,
                negative_ttl: FIVE_MINUTES,
                allow_stale: true,
            },
            async {
                let caps = self
                    .request_scene_list("/router/api/v1/device/scenes", device)
                    .await?;
                Ok(CacheComputeResult::Value(caps))
            },
        )
        .await
    }

    /// Fetch one of the scene lists. Govee answers 400 ("devices not support
    /// this instance") for models without it, which means "no scenes from this
    /// source", not a failure: the other sources must still be listed. Other
    /// errors are returned so that they are retried.
    async fn request_scene_list(
        &self,
        path: &str,
        device: &HttpDeviceInfo,
    ) -> anyhow::Result<Vec<DeviceCapability>> {
        let request = GetDeviceScenesRequest {
            request_id: request_id(),
            payload: GetDeviceScenesPayload {
                sku: device.sku.to_string(),
                device: device.device.to_string(),
            },
        };

        let resp: anyhow::Result<GetDeviceScenesResponse> = self
            .request_with_json_response(Method::POST, self.endpoint(path), &request)
            .await;

        match resp {
            Ok(resp) => Ok(resp.payload.capabilities),
            Err(err)
                if HttpRequestFailed::from_err(&err)
                    .is_some_and(|e| e.status == reqwest::StatusCode::BAD_REQUEST) =>
            {
                log::debug!(
                    "{} {}: no scenes from {path}: {err:#}",
                    device.sku,
                    device.device
                );
                Ok(vec![])
            }
            Err(err) => Err(err),
        }
    }

    /// The scenes of a device from all sources. Govee has two lists for a
    /// device. When one cannot be had, the scenes of the other still count.
    pub async fn get_scene_caps(&self, device: &HttpDeviceInfo) -> anyhow::Result<SceneCaps> {
        let mut result = vec![];

        let scenes = self.get_device_scenes(device).await;
        let diy_scenes = self.get_device_diy_scenes(device).await;
        let (scene_caps, diy_caps, missing) = match (scenes, diy_scenes) {
            (Ok(scenes), Ok(diy)) => (scenes, diy, None),
            (Ok(scenes), Err(err)) => (scenes, vec![], Some(err.context("list of DIY scenes"))),
            (Err(err), Ok(diy)) => (vec![], diy, Some(err.context("list of scenes"))),
            (Err(err), Err(_)) => return Err(err),
        };
        if let Some(err) = &missing {
            log::warn!(
                "Some scenes of {name} ({sku} {id}) are missing for now: {err:#}",
                name = device.device_name,
                sku = device.sku,
                id = device.device
            );
        }
        let undoc_caps =
            match GoveeUndocumentedApi::synthesize_platform_api_scene_list(&device.sku).await {
                Ok(caps) => caps,
                Err(err) => {
                    log::warn!("synthesize_platform_api_scene_list: {err:#}");
                    vec![]
                }
            };

        for (origin, caps) in [
            ("device.capabilities", &device.capabilities),
            ("scene_caps", &scene_caps),
            ("diy_caps", &diy_caps),
            ("undoc_caps", &undoc_caps),
        ] {
            for cap in caps {
                let is_scene = matches!(
                    cap.kind,
                    DeviceCapabilityKind::DynamicScene
                        | DeviceCapabilityKind::DynamicSetting
                        | DeviceCapabilityKind::Mode
                );
                if !is_scene {
                    continue;
                }

                match &cap.parameters {
                    Some(DeviceParameters::Enum { .. }) => {
                        result.push(cap.clone());
                    }
                    None => {
                        // This device has no scenes, skip it.
                    }
                    _ => {
                        log::warn!(
                            "get_scene_caps(sku={sku} device={id}): \
                            Unexpected cap.parameters in {origin}: {cap:#?}. \
                            Ignoring this entry.",
                            sku = device.sku,
                            id = device.device
                        );
                    }
                }
            }
        }

        Ok(SceneCaps {
            caps: result,
            missing,
        })
    }

    pub async fn list_scene_names(&self, device: &HttpDeviceInfo) -> anyhow::Result<Vec<String>> {
        Ok(self.scene_names(device).await?.0)
    }

    /// The names of the scenes, and whether that is all of them: `false` while
    /// one of Govee's lists cannot be had
    pub async fn scene_names(
        &self,
        device: &HttpDeviceInfo,
    ) -> anyhow::Result<(Vec<String>, bool)> {
        let mut result = vec![];

        let SceneCaps { caps, missing } = self
            .get_scene_caps(device)
            .await
            .context("scene_names: get_scene_caps")?;
        result.extend(offered_scene_names(&caps)?);

        // Add in music modes
        if let Some(cap) = device.capability_by_instance("musicMode") {
            if let Some(DeviceParameters::Struct { fields }) = &cap.parameters {
                for f in fields {
                    if f.field_name == "musicMode" {
                        if let DeviceParameters::Enum { options } = &f.field_type {
                            for opt in options {
                                result.push(format!("Music: {}", opt.name));
                            }
                        }
                    }
                }
            }
        }

        // Empty is a no-scene state, not an executable scene name.
        result.retain(|name| !name.is_empty());

        Ok((sort_and_dedup_scenes(result), missing.is_none()))
    }

    pub async fn set_scene_by_name(
        &self,
        device: &HttpDeviceInfo,
        scene: &str,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        self.set_scene_by_name_with_music_settings(device, scene, MusicModeSettings::default())
            .await
    }

    /// As [`Self::set_scene_by_name`], but carries the stored sensitivity and
    /// optional single RGB colour exposed by the Platform API. A colour
    /// disables `autoColor`; omitting it preserves the historical automatic
    /// behaviour. Sensitivity cannot be sent on its own, so it rides the style
    /// change that reaches the device.
    pub async fn set_scene_by_name_with_music_settings(
        &self,
        device: &HttpDeviceInfo,
        scene: &str,
        settings: MusicModeSettings,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        if scene.is_empty() {
            // Can't set no scene
            anyhow::bail!("Cannot set scene to no-scene");
        }

        if let Some(music_mode) = scene.strip_prefix("Music: ") {
            if let Some(cap) = device.capability_by_instance("musicMode") {
                if let Some(value) = build_music_mode_payload(cap, music_mode, settings) {
                    return self.control_device(device, cap, value).await;
                }
            }
        }

        // Device metadata is already one of `get_scene_caps`' sources and is
        // authoritative enough to control directly. Resolve it first so a
        // normal effect command does not need supplemental scene-catalog I/O.
        if let Some((capability, value)) =
            scene_value_from_capabilities(&device.capabilities, scene, false)
        {
            return self.control_device(device, capability, value).await;
        }

        // A scene wins over a snapshot of the same name, so the scene catalog
        // is searched before settling for a snapshot
        let snapshot = scene_value_from_capabilities(&device.capabilities, scene, true);
        let SceneCaps { caps, missing } = match self.get_scene_caps(device).await {
            Ok(scenes) => scenes,
            Err(err) => match snapshot {
                Some((capability, value)) => {
                    return self.control_device(device, capability, value).await;
                }
                None => return Err(err),
            },
        };
        if let Some((capability, value)) = scene_value_from_capabilities(&caps, scene, false)
            .or(snapshot)
            .or_else(|| scene_value_from_capabilities(&caps, scene, true))
        {
            return self.control_device(device, capability, value).await;
        }
        if let Some(err) = missing {
            return Err(err.context(format!("Scene '{scene}' may be on a list that is missing")));
        }
        anyhow::bail!("Scene '{scene}' is not available for this device");
    }

    pub async fn set_target_temperature(
        &self,
        device: &HttpDeviceInfo,
        instance_name: &str,
        target: TemperatureValue,
        auto_stop: bool,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance(instance_name)
            .ok_or_else(|| anyhow::anyhow!("device has no {instance_name}"))?;

        let constraints = parse_temperature_constraints(cap)?.as_unit(TemperatureUnits::Celsius);

        let min = constraints.min.as_celsius();
        let max = constraints.max.as_celsius();
        let celsius = target.as_celsius().max(min).min(max);
        let clamped = celsius.max(min).min(max);
        if clamped != celsius {
            log::info!(
                "set_target_temperature: constraining requested {celsius} to \
                       {clamped} because min={min} and max={max}"
            );
        }

        let value = target_temperature_value(cap, celsius, auto_stop);

        self.control_device(device, cap, value).await
    }

    pub async fn set_work_mode(
        &self,
        device: &HttpDeviceInfo,
        work_mode: i64,
        value: i64,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance("workMode")
            .ok_or_else(|| anyhow::anyhow!("device has no workMode"))?;

        let value = json!({
            "workMode": work_mode,
            "modeValue": value
        });

        self.control_device(device, cap, value).await
    }

    pub async fn set_toggle_state(
        &self,
        device: &HttpDeviceInfo,
        instance: &str,
        on: bool,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance(instance)
            .ok_or_else(|| anyhow::anyhow!("device has no {instance}"))?;

        let value = cap
            .enum_parameter_by_name(if on { "on" } else { "off" })
            .ok_or_else(|| anyhow::anyhow!("{instance} has no on/off!?"))?;

        self.control_device(device, cap, value).await
    }

    pub async fn set_power_state(
        &self,
        device: &HttpDeviceInfo,
        on: bool,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        self.set_toggle_state(device, "powerSwitch", on).await
    }

    pub async fn set_brightness(
        &self,
        device: &HttpDeviceInfo,
        percent: u8,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance("brightness")
            .ok_or_else(|| anyhow::anyhow!("device has no brightness"))?;
        let value = match &cap.parameters {
            Some(DeviceParameters::Integer {
                range: IntegerRange { min, max, .. },
                ..
            }) => (percent as u32).max(*min).min(*max),
            _ => anyhow::bail!("unexpected parameter type for brightness"),
        };
        self.control_device(device, cap, value).await
    }

    pub async fn set_color_temperature(
        &self,
        device: &HttpDeviceInfo,
        kelvin: u32,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .color_temperature_capability()
            .ok_or_else(|| anyhow::anyhow!("device has no colorTemperatureK"))?;
        let value = match &cap.parameters {
            Some(DeviceParameters::Integer {
                range: IntegerRange { min, max, .. },
                ..
            }) => (kelvin).max(*min).min(*max),
            _ => anyhow::bail!("unexpected parameter type for colorTemperatureK"),
        };
        self.control_device(device, cap, value).await
    }

    pub async fn set_color_rgb(
        &self,
        device: &HttpDeviceInfo,
        r: u8,
        g: u8,
        b: u8,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance("colorRgb")
            .ok_or_else(|| anyhow::anyhow!("device has no colorRgb"))?;
        let value = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        self.control_device(device, cap, value).await
    }

    pub async fn set_segment_rgb(
        &self,
        device: &HttpDeviceInfo,
        segment: u32,
        r: u8,
        g: u8,
        b: u8,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        self.set_segments_rgb(device, &[segment], r, g, b).await
    }

    /// One request for several segments, which all get the same colour
    pub async fn set_segments_rgb(
        &self,
        device: &HttpDeviceInfo,
        segments: &[u32],
        r: u8,
        g: u8,
        b: u8,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance("segmentedColorRgb")
            .ok_or_else(|| anyhow::anyhow!("device has no segmentedColorRgb"))?;
        let value = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        self.control_device(
            device,
            cap,
            json!({
                "segment": segments,
                "rgb": value,
            }),
        )
        .await
    }

    pub async fn set_segment_brightness(
        &self,
        device: &HttpDeviceInfo,
        segment: u32,
        percent: u8,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        self.set_segments_brightness(device, &[segment], percent)
            .await
    }

    /// One request for several segments, which all get the same brightness
    pub async fn set_segments_brightness(
        &self,
        device: &HttpDeviceInfo,
        segments: &[u32],
        percent: u8,
    ) -> anyhow::Result<ControlDeviceResponseCapability> {
        let cap = device
            .capability_by_instance("segmentedBrightness")
            .ok_or_else(|| anyhow::anyhow!("device has no segmentedBrightness"))?;

        let (min, max) = device
            .supports_segmented_brightness()
            .ok_or_else(|| anyhow::anyhow!("device doesnt support segmented brightness"))?;

        let value = (percent as u32).max(min).min(max);

        self.control_device(
            device,
            cap,
            json!({
                "segment": segments,
                "brightness": value,
            }),
        )
        .await
    }
}

/// See [`GoveeApiClient::get_scene_caps`]
#[derive(Debug, Default)]
pub struct SceneCaps {
    pub caps: Vec<DeviceCapability>,
    /// Why one of Govee's lists is missing, if one is
    pub missing: Option<anyhow::Error>,
}

#[derive(Deserialize, Serialize, Debug)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
struct GetDeviceScenesResponse {
    #[serde(rename = "requestId")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient_code")]
    pub code: u32,
    #[serde(rename = "msg", default, deserialize_with = "lenient_message")]
    pub message: String,
    pub payload: GetDeviceScenesResponsePayload,
}

#[derive(Deserialize, Serialize, Debug)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
struct GetDeviceScenesResponsePayload {
    pub sku: String,
    pub device: String,
    pub capabilities: Vec<DeviceCapability>,
}

#[derive(Serialize, Debug)]
struct GetDeviceScenesRequest {
    #[serde(rename = "requestId")]
    pub request_id: String,
    pub payload: GetDeviceScenesPayload,
}

#[derive(Serialize, Debug)]
struct GetDeviceScenesPayload {
    pub sku: String,
    pub device: String,
}

#[derive(Serialize, Debug)]
struct ControlDeviceRequest {
    #[serde(rename = "requestId")]
    pub request_id: String,
    pub payload: ControlDevicePayload,
}

#[derive(Serialize, Debug)]
struct ControlDevicePayload {
    pub sku: String,
    pub device: String,
    pub capability: ControlDeviceCapability,
}

#[derive(Serialize, Debug)]
struct ControlDeviceCapability {
    #[serde(rename = "type")]
    pub kind: DeviceCapabilityKind,
    pub instance: String,
    pub value: JsonValue,
}

#[derive(Deserialize, Debug)]
#[allow(dead_code)]
struct ControlDeviceResponse {
    #[serde(rename = "requestId")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient_code")]
    pub code: u32,
    #[serde(rename = "msg", default, deserialize_with = "lenient_message")]
    pub message: String,

    pub capability: ControlDeviceResponseCapability,
}

#[derive(Deserialize, Debug)]
#[allow(unused)]
pub struct ControlDeviceResponseCapability {
    #[serde(rename = "type")]
    pub kind: DeviceCapabilityKind,
    pub instance: String,
    pub value: JsonValue,
    pub state: JsonValue,
}

#[derive(Serialize, Debug)]
struct GetDeviceStateRequest {
    #[serde(rename = "requestId")]
    pub request_id: String,
    pub payload: GetDeviceStateRequestPayload,
}

#[derive(Serialize, Debug)]
struct GetDeviceStateRequestPayload {
    pub sku: String,
    pub device: String,
}

#[derive(Deserialize, Serialize, Debug)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
struct GetDeviceStateResponse {
    #[serde(rename = "requestId")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient_code")]
    pub code: u32,
    #[serde(rename = "msg", default, deserialize_with = "lenient_message")]
    pub message: String,
    pub payload: HttpDeviceState,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct HttpDeviceState {
    pub sku: String,
    pub device: String,
    pub capabilities: Vec<DeviceCapabilityState>,
}

impl HttpDeviceState {
    pub fn capability_by_instance(&self, instance: &str) -> Option<&DeviceCapabilityState> {
        self.capabilities
            .iter()
            .find(|c| c.instance.eq_ignore_ascii_case(instance))
    }
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(tag = "type")]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct DeviceCapabilityState {
    #[serde(rename = "type")]
    pub kind: DeviceCapabilityKind,
    pub instance: String,
    pub state: JsonValue,
}

#[derive(Deserialize, Serialize, Debug)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
struct GetDevicesResponse {
    pub code: u32,
    pub message: String,
    #[serde(deserialize_with = "deserialize_devices")]
    pub data: Vec<HttpDeviceInfo>,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct HttpDeviceInfo {
    pub sku: String,
    pub device: String,
    #[serde(default, rename = "deviceName")]
    pub device_name: String,
    #[serde(default, rename = "type")]
    pub device_type: DeviceType,
    #[serde(deserialize_with = "deserialize_capabilities")]
    pub capabilities: Vec<DeviceCapability>,
}

/// Parse each item of a list on its own, so that one malformed item from Govee
/// cannot take down all the others. Returns the items and how many were skipped.
pub(crate) fn parse_each<'de, D, T>(
    deserializer: D,
    what: &str,
) -> Result<(Vec<T>, usize), D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let items = Vec::<JsonValue>::deserialize(deserializer)?;
    let mut parsed = vec![];
    let mut skipped = 0;
    for item in items {
        let name = ["instance", "sku"]
            .iter()
            .find_map(|key| item.get(key)?.as_str())
            .unwrap_or("<unnamed>")
            .to_string();
        match serde_json::from_value(item) {
            Ok(value) => parsed.push(value),
            Err(err) => {
                log::warn!("Ignoring {what} {name} that cannot be parsed: {err}");
                skipped += 1;
            }
        }
    }
    Ok((parsed, skipped))
}

fn deserialize_capabilities<'de, D>(deserializer: D) -> Result<Vec<DeviceCapability>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(parse_each(deserializer, "capability")?.0)
}

fn deserialize_devices<'de, D>(deserializer: D) -> Result<Vec<HttpDeviceInfo>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let (devices, skipped) = parse_each(deserializer, "device")?;
    // An empty list would be cached as the truth. Failing keeps the prior one.
    if devices.is_empty() && skipped > 0 {
        return Err(serde::de::Error::custom(format!(
            "none of the {skipped} devices could be parsed"
        )));
    }
    Ok(devices)
}

/// The instance with which a sync box (the H6604) chooses its HDMI input
pub const HDMI_SOURCE_INSTANCE: &str = "hdmiSource";
/// The `Mode` capability that sets the speed of a ceiling fan
pub const FAN_SPEED_INSTANCE: &str = "fanSpeedMode";
/// Switches the fan of a ceiling fan, whose `powerSwitch` is its light
pub const FAN_TOGGLE_INSTANCE: &str = "fanToggle";
/// Reverses the blades of a ceiling fan
pub const REVERSE_AIRFLOW_INSTANCE: &str = "reverseAirflowToggle";

impl HttpDeviceInfo {
    /// The names Govee gives the speeds of a ceiling fan
    pub fn fan_speed_names(&self) -> Vec<String> {
        match self
            .capability_by_instance(FAN_SPEED_INSTANCE)
            .and_then(|cap| cap.parameters.as_ref())
        {
            Some(DeviceParameters::Enum { options }) => {
                options.iter().map(|o| o.name.clone()).collect()
            }
            _ => vec![],
        }
    }

    pub fn fan_speed_name(&self, speed: u8) -> Option<String> {
        let cap = self.capability_by_instance(FAN_SPEED_INSTANCE)?;
        self.fan_speed_names()
            .into_iter()
            .find(|name| cap.enum_parameter_by_name(name) == Some(speed.into()))
    }

    pub fn capability_by_instance(&self, instance: &str) -> Option<&DeviceCapability> {
        self.capabilities
            .iter()
            .find(|c| c.instance.eq_ignore_ascii_case(instance))
    }

    /// The HDMI inputs of a sync box: the capability that chooses between them,
    /// and each input's name with the value Govee takes for it. `None` for a
    /// device that has none, or whose list is empty.
    pub fn hdmi_source_inputs(&self) -> Option<(&DeviceCapability, Vec<(String, JsonValue)>)> {
        let capability = self.capabilities.iter().find(|c| {
            matches!(c.kind, DeviceCapabilityKind::Mode)
                && c.instance.eq_ignore_ascii_case(HDMI_SOURCE_INSTANCE)
        })?;
        let Some(DeviceParameters::Enum { options }) = &capability.parameters else {
            return None;
        };
        let inputs: Vec<(String, JsonValue)> = options
            .iter()
            .filter(|option| !option.name.is_empty())
            .map(|option| (option.name.clone(), option.value.clone()))
            .collect();
        (!inputs.is_empty()).then_some((capability, inputs))
    }

    pub fn supports_rgb(&self) -> bool {
        self.capability_by_instance("colorRgb").is_some()
    }

    pub fn supports_brightness(&self) -> bool {
        self.capability_by_instance("brightness").is_some()
    }

    pub fn supports_dynamic_scenes(&self) -> bool {
        self.capabilities
            .iter()
            .any(|cap| cap.kind == DeviceCapabilityKind::DynamicScene)
    }

    /// If supported, returns the number of segments
    pub fn supports_segmented_rgb(&self) -> Option<std::ops::Range<u32>> {
        let cap = self.capability_by_instance("segmentedColorRgb")?;
        let field = cap.struct_field_by_name("segment")?;
        match field.field_type {
            DeviceParameters::Array {
                size:
                    Some(ArraySize {
                        // These are the display indices. eg: 1-based
                        min: label_min,
                        max: label_max,
                    }),
                element_range:
                    Some(ElementRange {
                        // These are the actual indices. eg: 0-based
                        min: range_min,
                        // We ignore the max here, because the data
                        // reported by Govee can be bogus:
                        // <https://developer.govee.com/discuss/6599afb91cb48d002dbed2b8>
                        max: _,
                    }),
                ..
            } => {
                // This range is an inclusive range, so add 1
                let num_segments = (1 + label_max).saturating_sub(label_min);
                // Return our exclusive range
                Some(range_min..range_min + num_segments)
            }
            _ => None,
        }
    }

    /// The highest segment index that Govee lists. For many models it says 14
    /// here and gives another number of segments.
    pub fn last_listed_segment(&self) -> Option<u32> {
        let cap = self.capability_by_instance("segmentedColorRgb")?;
        match cap.struct_field_by_name("segment")?.field_type {
            DeviceParameters::Array {
                element_range: Some(ElementRange { max, .. }),
                ..
            } => Some(max),
            _ => None,
        }
    }

    /// How many segments one request may name for the capability `instance`
    /// (`segmentedColorRgb` or `segmentedBrightness`), as Govee lists it. One
    /// when Govee does not say, which is what a request names without batching.
    pub fn segments_per_request(&self, instance: &str) -> usize {
        let Some(field) = self
            .capability_by_instance(instance)
            .and_then(|cap| cap.struct_field_by_name("segment"))
        else {
            return 1;
        };
        match &field.field_type {
            DeviceParameters::Array {
                size: Some(ArraySize { max, .. }),
                ..
            } => usize::try_from(*max).unwrap_or(1).max(1),
            _ => 1,
        }
    }

    pub fn supports_segmented_brightness(&self) -> Option<(u32, u32)> {
        let cap = self.capability_by_instance("segmentedBrightness")?;
        let field = cap.struct_field_by_name("brightness")?;
        match &field.field_type {
            DeviceParameters::Integer {
                range: IntegerRange { min, max, .. },
                ..
            } => Some((*min, *max)),
            _ => None,
        }
    }

    /// The white temperature capability. A group lists it without the "K"
    /// that a single light has.
    pub fn color_temperature_capability(&self) -> Option<&DeviceCapability> {
        self.capability_by_instance("colorTemperatureK")
            .or_else(|| self.capability_by_instance("colorTemperature"))
    }

    pub fn get_color_temperature_range(&self) -> Option<(u32, u32)> {
        let cap = self.color_temperature_capability()?;

        match cap.parameters {
            Some(DeviceParameters::Integer {
                range: IntegerRange { min, max, .. },
                ..
            }) => Some((min, max)),
            _ => None,
        }
    }
}

/// Helper to generate boilerplate around govee enum string types
macro_rules! enum_string {
    {pub enum $name:ident {
     $($var:ident = $label:literal),* $(,)?
     }
    } => {

#[derive(Debug, Clone, PartialEq, Eq, strum_macros::Display, strum_macros::EnumString)]
pub enum $name {
    $(
        #[strum(serialize = $label)]
        $var,
    )*
        Other(String),
}

impl Default for $name {
    fn default() -> Self {
        Self::Other("NONE".to_string())
    }
}

impl<'de> Deserialize<'de> for $name {
    fn deserialize<D>(d: D) -> Result<Self, <D as Deserializer<'de>>::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(d)?;

        if let Ok(t) = s.parse::<Self>() {
            Ok(t)
        } else {
            Ok(Self::Other(s))
        }
    }
}

impl Serialize for $name {
    fn serialize<S>(&self, serializer: S) -> Result<<S as Serializer>::Ok, <S as Serializer>::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Other(s) => s.serialize(serializer),
            _ => self.to_string().serialize(serializer),
        }
    }
}

    }
}

enum_string! {
pub enum DeviceType {
    Light = "devices.types.light",
    AirPurifier = "devices.types.air_purifier",
    Thermometer = "devices.types.thermometer",
    Socket = "devices.types.socket",
    Sensor = "devices.types.sensor",
    Heater = "devices.types.heater",
    Humidifier = "devices.types.humidifier",
    Dehumidifier = "devices.types.dehumidifier",
    IceMaker = "devices.types.ice_maker",
    AromaDiffuser = "devices.types.aroma_diffuser",
    Fan = "devices.types.fan",
    Kettle = "devices.types.kettle",
    AirQualityMonitor = "devices.types.air_quality_monitor",
}
}

enum_string! {
pub enum DeviceCapabilityKind {
    OnOff = "devices.capabilities.on_off",
    Toggle = "devices.capabilities.toggle",
    Range = "devices.capabilities.range",
    Mode = "devices.capabilities.mode",
    ColorSetting = "devices.capabilities.color_setting",
    SegmentColorSetting = "devices.capabilities.segment_color_setting",
    MusicSetting = "devices.capabilities.music_setting",
    DynamicScene = "devices.capabilities.dynamic_scene",
    WorkMode = "devices.capabilities.work_mode",
    DynamicSetting = "devices.capabilities.dynamic_setting",
    TemperatureSetting = "devices.capabilities.temperature_setting",
    Online = "devices.capabilities.online",
    Property = "devices.capabilities.property",
    Event = "devices.capabilities.event",
}
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct DeviceCapability {
    #[serde(rename = "type")]
    pub kind: DeviceCapabilityKind,
    pub instance: String,
    pub parameters: Option<DeviceParameters>,
    #[serde(rename = "alarmType")]
    pub alarm_type: Option<u32>,
    #[serde(rename = "eventState")]
    pub event_state: Option<JsonValue>,
}

impl DeviceCapability {
    /// Build an in-memory toggle capability that does not come from Govee's
    /// Platform API. Used for controls the API never advertises (e.g. the
    /// H6098 camera "video mode"), so the existing switch machinery can render
    /// a switch for them. Never deserialized from or serialized back to Govee.
    pub fn synthetic_toggle(instance: &str) -> Self {
        Self {
            kind: DeviceCapabilityKind::Toggle,
            instance: instance.to_string(),
            parameters: None,
            alarm_type: None,
            event_state: None,
        }
    }

    pub fn enum_parameter_by_name(&self, name: &str) -> Option<u32> {
        self.parameters
            .as_ref()
            .and_then(|p| p.enum_parameter_by_name(name))
    }

    pub fn struct_field_by_name(&self, name: &str) -> Option<&StructField> {
        match &self.parameters {
            Some(DeviceParameters::Struct { fields }) => {
                fields.iter().find(|f| f.field_name == name)
            }
            _ => None,
        }
    }

    pub fn music_mode_options(&self) -> Option<&[EnumOption]> {
        if self.kind != DeviceCapabilityKind::MusicSetting
            || !self.instance.eq_ignore_ascii_case("musicMode")
        {
            return None;
        }

        match &self.struct_field_by_name("musicMode")?.field_type {
            DeviceParameters::Enum { options } => Some(options),
            _ => None,
        }
    }

    /// Whether this capability can produce at least one valid Platform music
    /// payload. Entity discovery and payload construction share this predicate
    /// so incomplete metadata cannot publish a slider that controls nothing.
    pub fn has_music_mode_options(&self) -> bool {
        self.music_mode_options()
            .map(|options| {
                options
                    .iter()
                    .any(|option| enum_option_u32(&option.value).is_some())
            })
            .unwrap_or(false)
    }

    pub fn music_mode_parameter_by_name(&self, name: &str) -> Option<u32> {
        self.music_mode_options()?
            .iter()
            .find(|option| option.name == name)
            .and_then(|option| enum_option_u32(&option.value))
    }
}

/// A Govee enum option's `value` as a `u32`, or `None` when it is absent,
/// non-integral, or outside the range the wire format can carry.
///
/// The unchecked `as u32` this replaces wrapped silently: a `-1` in malformed
/// capability metadata became 4294967295, and 4294967296 became 0. Discovery
/// then published a control that looked actionable and sent a value Govee
/// rejects. `as_u64` rejects negatives before the width check does the rest.
fn enum_option_u32(value: &JsonValue) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(tag = "dataType")]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub enum DeviceParameters {
    #[serde(rename = "ENUM")]
    Enum { options: Vec<EnumOption> },
    #[serde(rename = "INTEGER")]
    Integer {
        unit: Option<String>,
        range: IntegerRange,
    },
    #[serde(rename = "STRUCT")]
    Struct { fields: Vec<StructField> },
    #[serde(rename = "Array")]
    Array {
        size: Option<ArraySize>,
        #[serde(rename = "elementRange")]
        element_range: Option<ElementRange>,
        #[serde(rename = "elementType")]
        element_type: Option<String>,
        #[serde(default)]
        options: Vec<ArrayOption>,
    },
}

impl DeviceParameters {
    pub fn enum_parameter_by_name(&self, name: &str) -> Option<u32> {
        match self {
            DeviceParameters::Enum { options } => options
                .iter()
                .find(|e| e.name == name)
                .and_then(|e| enum_option_u32(&e.value)),
            _ => None,
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone)]
// No deny_unknown_fields here, because we embed via flatten
pub struct StructField {
    #[serde(rename = "fieldName")]
    pub field_name: String,

    #[serde(flatten)]
    pub field_type: DeviceParameters,

    #[serde(rename = "defaultValue")]
    pub default_value: Option<JsonValue>,

    #[serde(default)]
    pub required: bool,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct ElementRange {
    pub min: u32,
    pub max: u32,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct ArraySize {
    pub min: u32,
    pub max: u32,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct IntegerRange {
    pub min: u32,
    pub max: u32,
    pub precision: u32,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct EnumOption {
    #[serde(deserialize_with = "deserialize_name_field")]
    pub name: String,
    #[serde(default)]
    pub value: JsonValue,
    #[serde(flatten)]
    pub extras: HashMap<String, JsonValue>,
}

/// Some devices send an option name as a map of translations instead of a
/// string. Prefer Govee's own `key`, then English: names are looked up by exact
/// text (such as `on` and `off`), and a translation can differ from the plain
/// name even in capitals. Never fail the device list over a label.
fn deserialize_name_field<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde_json::Value;

    let v = Value::deserialize(deserializer)?;

    match v {
        Value::String(s) => Ok(s),
        Value::Object(map) => {
            if let Some(Value::String(key)) = map.get("key") {
                Ok(key.clone())
            } else if let Some(Value::String(en)) = map.get("en") {
                Ok(en.clone())
            } else {
                Ok(serde_json::Value::Object(map).to_string())
            }
        }
        _ => Ok(v.to_string()),
    }
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[cfg_attr(debug_assertions, serde(deny_unknown_fields))]
pub struct ArrayOption {
    pub value: u32,
}

pub fn from_json<T: serde::de::DeserializeOwned, S: AsRef<[u8]>>(text: S) -> anyhow::Result<T> {
    from_json_with_policy(text, should_log_sensitive_data())
}

pub(crate) fn from_json_with_policy<T: serde::de::DeserializeOwned, S: AsRef<[u8]>>(
    text: S,
    allow_sensitive: bool,
) -> anyhow::Result<T> {
    let text = text.as_ref();
    serde_json_path_to_error::from_slice(text).map_err(|error| {
        anyhow::anyhow!(
            "{}",
            describe_json_error_with_policy::<T>(&error, text, allow_sensitive)
        )
    })
}

/// The text of a reply's `msg`. Since 2026-12-08 Govee sends `"msg": null`
/// with a good scene list for a group (wez/govee2mqtt#760), and the text is
/// only ever used in logs, so null or absent reads as empty.
fn lenient_message<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// As [`lenient_message`], for a `code` that is null or absent. Nothing reads
/// it from a reply that reached the parser, because an embedded status other
/// than 200 is turned into an error before then.
fn lenient_code<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<u32>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct EmbeddedRequestStatus {
    #[serde(
        rename = "message",
        alias = "msg",
        default,
        deserialize_with = "lenient_message"
    )]
    message: String,
    #[serde(alias = "code")]
    status: u16,
}

/// The request that tells a device to do something
const CONTROL_PATH: &str = "/router/api/v1/device/control";

/// Govee's reason for refusing a command, such as "Parameter value out of
/// range", when it is safe to log although the reply itself is withheld: only
/// for a command, and only plain words. An API key, a device ID, an address or
/// a token has a digit or a character that is not allowed here.
fn loggable_refusal<'a>(url: &reqwest::Url, message: &'a str) -> Option<&'a str> {
    let message = message.trim();
    let plain = |c: char| c.is_ascii_alphabetic() || matches!(c, ' ' | ',' | '.' | '\'');
    let safe = url.path() == CONTROL_PATH
        && !message.is_empty()
        && message.len() <= 100
        && message.chars().all(plain)
        && message.split(' ').all(|word| word.len() <= 20);
    safe.then_some(message)
}

fn embedded_http_failure_message_with_policy(
    url: &reqwest::Url,
    status: u16,
    body: &[u8],
    allow_sensitive: bool,
) -> String {
    let url = describe_request_url(url);
    let status = reqwest::StatusCode::from_u16(status)
        .map(|code| format!("code {code}"))
        .unwrap_or_else(|_| format!("status={status}"));
    format!(
        "Request to {url} failed with {status}. {}",
        describe_sensitive_body_with_policy(body, allow_sensitive)
    )
}

fn http_status_failure_message_with_policy(
    url: &reqwest::Url,
    status: reqwest::StatusCode,
    body: &[u8],
    allow_sensitive: bool,
) -> String {
    let url = describe_request_url(url);
    format!(
        "request {url} status {}: {}. {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or(""),
        describe_sensitive_body_with_policy(body, allow_sensitive)
    )
}

fn http_status_failure_with_policy(
    url: &reqwest::Url,
    status: reqwest::StatusCode,
    body: &[u8],
    allow_sensitive: bool,
) -> anyhow::Error {
    let message = http_status_failure_message_with_policy(url, status, body, allow_sensitive);
    if status.is_server_error() {
        GoveeServerError(message).into()
    } else {
        anyhow::anyhow!(message)
    }
}

/// Govee refused a request with status 429 because too many were made.
#[derive(Error, Debug)]
#[error("{message}")]
pub struct GoveeRateLimited {
    message: String,
    /// How long Govee asked us to wait, if it said
    pub retry_after: Option<Duration>,
}

/// If `err` says that too many requests were made, returns how long Govee
/// asked us to wait, which it may not have said.
pub fn rate_limit_of(err: &anyhow::Error) -> Option<Option<Duration>> {
    if let Some(limited) = err.downcast_ref::<GoveeRateLimited>() {
        return Some(limited.retry_after);
    }
    // The same status can arrive inside the body of a successful response
    HttpRequestFailed::from_err(err)
        .filter(|failed| failed.status == reqwest::StatusCode::TOO_MANY_REQUESTS)
        .map(|_| None)
}

/// The longest that a user's command is held back to be sent again
const LONGEST_COMMAND_RETRY: Duration = Duration::from_secs(5);

/// How long to wait before sending a refused command again, or `None` if the
/// wait that Govee asks for is too long to be useful.
fn command_retry_delay(retry_after: Option<Duration>) -> Option<Duration> {
    let delay = retry_after
        .unwrap_or(Duration::from_secs(1))
        .max(Duration::from_secs(1));
    (delay <= LONGEST_COMMAND_RETRY).then_some(delay)
}

fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse().ok().map(Duration::from_secs)
}

/// Govee answered with a 5xx status: the service is down, not the request
/// wrong. See [`crate::undoc_api::is_govee_unreachable`].
#[derive(Error, Debug)]
#[error("{0}")]
pub struct GoveeServerError(pub String);

#[derive(Error, Debug)]
#[error("Failed with status {status} {}: {content}", .status.canonical_reason().unwrap_or(""))]
pub struct HttpRequestFailed {
    status: reqwest::StatusCode,
    content: String,
}

impl HttpRequestFailed {
    #[allow(unused)]
    pub fn from_err(err: &anyhow::Error) -> Option<&Self> {
        err.root_cause().downcast_ref::<Self>()
    }
}

fn parse_json_body_with_policy<T: serde::de::DeserializeOwned>(
    url: &reqwest::Url,
    data: &[u8],
    allow_sensitive: bool,
) -> anyhow::Result<T> {
    let diagnostic_url = describe_request_url(url);

    if let Ok(status) = from_json_with_policy::<EmbeddedRequestStatus, _>(data, allow_sensitive) {
        if status.status != reqwest::StatusCode::OK.as_u16() {
            let mut content = embedded_http_failure_message_with_policy(
                url,
                status.status,
                data,
                allow_sensitive,
            );
            if let Some(reason) = loggable_refusal(url, &status.message) {
                content.push_str(&format!(". Govee's reason: {reason}"));
            }
            if let Ok(code) = reqwest::StatusCode::from_u16(status.status) {
                return Err(HttpRequestFailed {
                    status: code,
                    content,
                })
                .with_context(|| format!("parsing {diagnostic_url} response"));
            }

            anyhow::bail!(content);
        }
    }

    from_json_with_policy(data, allow_sensitive)
        .with_context(|| format!("parsing {diagnostic_url} response"))
}

pub async fn json_body<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> anyhow::Result<T> {
    let url = response.url().clone();
    let diagnostic_url = describe_request_url(&url);
    let data = response
        .bytes()
        .await
        .with_context(|| format!("read {diagnostic_url} response body"))?;

    parse_json_body_with_policy(&url, &data, should_log_sensitive_data())
}

pub async fn http_response_body<R: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> anyhow::Result<R> {
    let url = response.url().clone();
    let diagnostic_url = describe_request_url(&url);

    let status = response.status();
    if !status.is_success() {
        let retry_after = retry_after_header(response.headers());
        let body_bytes = response.bytes().await.with_context(|| {
            format!(
                "request {diagnostic_url} status {}: {}, and failed to read response body",
                status.as_u16(),
                status.canonical_reason().unwrap_or("")
            )
        })?;

        let err =
            http_status_failure_with_policy(&url, status, &body_bytes, should_log_sensitive_data());
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(GoveeRateLimited {
                message: format!("{err:#}"),
                retry_after,
            }
            .into());
        }
        return Err(err);
    }
    json_body(response).await.with_context(|| {
        format!(
            "request {diagnostic_url} status {}: {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        )
    })
}

impl GoveeApiClient {
    async fn get_request_with_json_response<T: reqwest::IntoUrl, R: serde::de::DeserializeOwned>(
        &self,
        url: T,
    ) -> anyhow::Result<R> {
        let response = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()?
            .request(Method::GET, url)
            .header("Govee-API-Key", &self.key)
            .send()
            .await?;

        http_response_body(response).await
    }

    async fn request_with_json_response<
        T: reqwest::IntoUrl,
        B: serde::Serialize,
        R: serde::de::DeserializeOwned,
    >(
        &self,
        method: Method,
        url: T,
        body: &B,
    ) -> anyhow::Result<R> {
        let response = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()?
            .request(method, url)
            .header("Govee-API-Key", &self.key)
            .json(body)
            .send()
            .await?;

        http_response_body(response).await
    }
}

/// The scene names to offer, in the order of `caps`. The scene library names a
/// scene with variants ("Aurora") by its first variant, which the Platform API
/// offers under its own name ("Aurora-A"): such a name is left out. The
/// capabilities keep it, so a command that uses it still works.
///
/// A shared `paramId` alone does not make two names the same scene: every
/// Effect of a DreamView group has `paramId` 0.
fn offered_scene_names(caps: &[DeviceCapability]) -> anyhow::Result<Vec<String>> {
    let mut names: Vec<String> = vec![];
    let mut variants: HashMap<u64, Vec<String>> = HashMap::new();
    for cap in caps {
        let Some(DeviceParameters::Enum { options }) = &cap.parameters else {
            anyhow::bail!("list_scene_names: unexpected type {cap:#?}");
        };
        for opt in options {
            // Empty is a no-scene state, not a scene: it stands for nothing
            if opt.name.is_empty() {
                continue;
            }
            if let Some(param_id) = opt.value.get("paramId").and_then(JsonValue::as_u64) {
                let earlier = variants.entry(param_id).or_default();
                let is_variant = |known: &String| {
                    known
                        .strip_prefix(opt.name.as_str())
                        .is_some_and(|suffix| suffix.starts_with('-'))
                };
                if earlier.iter().any(is_variant) {
                    continue;
                }
                earlier.push(opt.name.to_string());
            }
            names.push(opt.name.to_string());
        }
    }
    Ok(names)
}

#[cfg(test)]
pub(crate) mod test {
    use super::*;

    /// The scene library's "Aurora" is the Platform API's "Aurora-A": only
    /// the Platform API's name is offered. Options without a paramId (DIY
    /// scenes) are all kept.
    #[test]
    fn a_library_name_for_a_variant_already_offered_is_left_out() {
        let cap = |instance: &str, options: serde_json::Value| -> DeviceCapability {
            serde_json::from_value(serde_json::json!({
                "type": "devices.capabilities.dynamic_scene",
                "instance": instance,
                "parameters": {"dataType": "ENUM", "options": options},
            }))
            .unwrap()
        };
        let caps = [
            cap(
                "lightScene",
                serde_json::json!([
                    {"name": "Aurora-A", "value": {"id": 1, "paramId": 44199}},
                    {"name": "Aurora-B", "value": {"id": 1, "paramId": 44257}},
                ]),
            ),
            cap(
                "diyScene",
                serde_json::json!([{"name": "Mine", "value": 7}]),
            ),
            cap(
                "lightScene",
                serde_json::json!([
                    {"name": "Aurora", "value": {"id": 9, "paramId": 44199}},
                    {"name": "Neon City", "value": {"id": 3, "paramId": 44189}},
                ]),
            ),
        ];
        assert_eq!(
            offered_scene_names(&caps).unwrap(),
            ["Aurora-A", "Aurora-B", "Mine", "Neon City"]
        );
    }

    /// Every Effect of a DreamView group has `paramId` 0, and all are offered
    #[test]
    fn effects_that_share_a_param_id_are_all_offered() {
        let caps: [DeviceCapability; 1] = [serde_json::from_value(serde_json::json!({
            "type": "devices.capabilities.dynamic_scene",
            "instance": "lightScene",
            "parameters": {"dataType": "ENUM", "options": [
                {"name": "Bonfire", "value": {"id": 5, "paramId": 0}},
                {"name": "Sunset", "value": {"id": 6, "paramId": 0}},
                {"name": "Sea-Wave", "value": {"id": 7, "paramId": 0}},
            ]},
        }))
        .unwrap()];
        assert_eq!(
            offered_scene_names(&caps).unwrap(),
            ["Bonfire", "Sunset", "Sea-Wave"]
        );
    }

    #[test]
    fn a_snapshot_does_not_stand_in_for_a_scene_of_the_same_name() {
        let capability = |instance: &str, value: u64| -> DeviceCapability {
            serde_json::from_value(serde_json::json!({
                "type": "devices.capabilities.dynamic_scene",
                "instance": instance,
                "parameters": {
                    "dataType": "ENUM",
                    "options": [{"name": "Every day", "value": value}],
                },
            }))
            .unwrap()
        };
        let capabilities = [capability("snapshot", 1), capability("diyScene", 2)];

        let found = |snapshots| {
            scene_value_from_capabilities(&capabilities, "every day", snapshots)
                .map(|(capability, value)| (capability.instance.clone(), value))
        };
        assert_eq!(found(false), Some(("diyScene".to_string(), 2.into())));
        assert_eq!(found(true), Some(("snapshot".to_string(), 1.into())));
    }
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct NumericResponse {
        value: u64,
    }

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct NestedNumericResponse {
        data: NumericResponse,
    }

    const SCENE_LIST: &str = include_str!("../test-data/scenes.json");

    #[test]
    fn get_device_scenes() {
        let resp: GetDeviceScenesResponse = from_json(&SCENE_LIST).unwrap();
        k9::assert_matches_snapshot!(format!("{resp:#?}"));
    }

    /// Since 2026-12-08 Govee answers the scene list of a group (`GeneralGroup`,
    /// the DreamView groups) with `"msg": null` and no `code`, next to a good
    /// list. wez/govee2mqtt#760
    #[test]
    fn a_scene_list_with_null_msg_and_no_code_is_read() {
        let body = r#"{"requestId":"uuid","msg":null,"payload":{"sku":"GeneralGroup",
            "device":"11263859","capabilities":[{"type":"devices.capabilities.dynamic_scene",
            "instance":"lightScene","parameters":{"dataType":"ENUM","options":[
            {"name":"Bonfire","value":{"id":5,"paramId":0}}]}}]}}"#;
        let resp: GetDeviceScenesResponse = from_json(body).unwrap();
        assert_eq!(resp.payload.sku, "GeneralGroup");
        assert_eq!(resp.payload.capabilities.len(), 1);

        // The same with the fields present but null, and with msg missing
        for envelope in [
            r#""code":null,"msg":null"#,
            r#""code":200"#,
            r#""msg":"success","code":200"#,
        ] {
            let body = format!(
                r#"{{"requestId":"uuid",{envelope},"payload":{{"sku":"GeneralGroup","device":"1","capabilities":[]}}}}"#
            );
            let parsed: anyhow::Result<GetDeviceScenesResponse> = from_json(&body);
            parsed.unwrap_or_else(|err| panic!("{envelope}: {err:#}"));
        }
    }

    /// The control and state replies share the envelope, and a command that
    /// worked must not be reported as failed over the text of its reply.
    #[test]
    fn control_and_state_replies_with_null_msg_are_read() {
        let control = r#"{"requestId":"uuid","msg":null,"capability":{
            "type":"devices.capabilities.on_off","instance":"powerSwitch","value":1,
            "state":{"status":"success"}}}"#;
        let parsed: ControlDeviceResponse = from_json(control).unwrap();
        assert!(parsed.message.is_empty());

        let state = r#"{"requestId":"uuid","msg":null,"code":null,"payload":{
            "sku":"H6000","device":"1","capabilities":[]}}"#;
        let parsed: GetDeviceStateResponse = from_json(state).unwrap();
        assert_eq!(parsed.code, 0);
    }

    /// A refusal still has to read as a refusal when its `msg` is null, so that
    /// a 400 means "no scenes from here" and not a failure to read the reply.
    #[test]
    fn a_refusal_with_null_msg_keeps_its_status() {
        let url =
            reqwest::Url::parse("https://example.invalid/router/api/v1/device/scenes").unwrap();
        let body = br#"{"requestId":"uuid","msg":null,"code":400,
            "payload":{"sku":"GeneralGroup","device":"1"}}"#;
        let err = parse_json_body_with_policy::<GetDeviceScenesResponse>(&url, body, false)
            .expect_err("a 400 is not a scene list");
        assert_eq!(
            HttpRequestFailed::from_err(&err).map(|e| e.status),
            Some(reqwest::StatusCode::BAD_REQUEST),
            "{err:#}"
        );
    }

    const GET_DEVICE_STATE_EXAMPLE: &str = include_str!("../test-data/get_device_state.json");

    #[test]
    fn get_device_state() {
        let resp: GetDeviceStateResponse = from_json(&GET_DEVICE_STATE_EXAMPLE).unwrap();
        k9::assert_matches_snapshot!(format!("{resp:#?}"));
    }

    const LIST_DEVICES_EXAMPLE: &str = include_str!("../test-data/list_devices.json");
    const LIST_DEVICES_EXAMPLE2: &str = include_str!("../test-data/list_devices_2.json");

    #[test]
    fn list_devices_issue4() {
        let resp: GetDevicesResponse =
            from_json(&include_str!("../test-data/list_devices_issue4.json")).unwrap();
        k9::assert_matches_snapshot!(format!("{resp:#?}"));
    }

    #[test]
    fn list_devices_2() {
        let resp: GetDevicesResponse = from_json(&LIST_DEVICES_EXAMPLE2).unwrap();
        k9::assert_matches_snapshot!(format!("{resp:#?}"));
    }

    #[test]
    fn list_devices() {
        let resp: GetDevicesResponse = from_json(&LIST_DEVICES_EXAMPLE).unwrap();
        k9::assert_matches_snapshot!(format!("{resp:#?}"));
    }

    #[test]
    fn too_many_requests_is_recognized() {
        let limited: anyhow::Error = GoveeRateLimited {
            message: "request status 429".to_string(),
            retry_after: Some(Duration::from_secs(30)),
        }
        .into();
        assert_eq!(
            rate_limit_of(&limited.context("get_device_state")),
            Some(Some(Duration::from_secs(30)))
        );

        let url = reqwest::Url::parse("https://example.invalid/state").unwrap();
        let embedded = parse_json_body_with_policy::<NumericResponse>(
            &url,
            br#"{"status":429,"message":"slow down"}"#,
            false,
        )
        .expect_err("a 429 in the body is a failure");
        assert_eq!(rate_limit_of(&embedded), Some(None));

        assert_eq!(rate_limit_of(&anyhow::anyhow!("something else")), None);
    }

    #[test]
    fn a_command_is_only_resent_after_a_short_wait() {
        assert_eq!(command_retry_delay(None), Some(Duration::from_secs(1)));
        assert_eq!(
            command_retry_delay(Some(Duration::ZERO)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            command_retry_delay(Some(Duration::from_secs(5))),
            Some(Duration::from_secs(5))
        );
        assert_eq!(command_retry_delay(Some(Duration::from_secs(60))), None);
    }

    #[test]
    fn enum_repr() {
        k9::assert_equal!(
            serde_json::to_string(&DeviceType::Light).unwrap(),
            "\"devices.types.light\""
        );
        k9::assert_equal!(
            serde_json::to_string(&DeviceType::Other("something".to_string())).unwrap(),
            "\"something\""
        );
    }

    #[test]
    fn request_ids_are_unique_uuids() {
        let first = request_id();
        let second = request_id();

        assert_ne!(first, "uuid");
        assert_ne!(first, second);
        uuid::Uuid::parse_str(&first).unwrap();
        uuid::Uuid::parse_str(&second).unwrap();
    }

    #[test]
    fn test_api_base_is_scoped_to_one_client() {
        let ordinary = GoveeApiClient::new("test-key");
        let redirected = GoveeApiClient::new_for_test("test-key", "http://127.0.0.1:12345");

        assert_eq!(
            ordinary.endpoint("/probe"),
            "https://openapi.api.govee.com/probe"
        );
        assert_eq!(
            redirected.endpoint("/probe"),
            "http://127.0.0.1:12345/probe"
        );
    }

    #[test]
    fn from_json_error_withholds_top_level_rejected_value() {
        let body = br#"{"value":"PASSWORD_SENTINEL"}"#;
        let error = from_json_with_policy::<NumericResponse, _>(body, false)
            .expect_err("string must not deserialize as u64");
        let rendered = format!("{error:#}");

        assert!(!rendered.contains("PASSWORD_SENTINEL"), "{rendered}");
        assert!(
            rendered.contains("NumericResponse JSON Data error"),
            "{rendered}"
        );
        assert!(rendered.contains("line 1"), "{rendered}");
        assert!(
            rendered.contains(&format!("Response body withheld ({} bytes)", body.len())),
            "{rendered}"
        );
    }

    #[test]
    fn from_json_error_withholds_nested_rejected_value() {
        let body = br#"{"data":{"value":"TOKEN_SENTINEL"}}"#;
        let error = from_json_with_policy::<NestedNumericResponse, _>(body, false)
            .expect_err("nested string must not deserialize as u64");
        let rendered = format!("{error:#}");

        assert!(!rendered.contains("TOKEN_SENTINEL"), "{rendered}");
        assert!(
            rendered.contains("NestedNumericResponse JSON Data error"),
            "{rendered}"
        );
        assert!(rendered.contains("column "), "{rendered}");
    }

    #[test]
    fn authenticated_http_failure_chains_withhold_body_and_url_secrets() {
        let url = reqwest::Url::parse("https://example.com/path?token=QUERY_SENTINEL")
            .expect("test URL must parse");
        let body = br#"{"message":"BODY_SENTINEL","status":401,"token":"TOKEN_SENTINEL"}"#;

        let embedded = parse_json_body_with_policy::<NumericResponse>(&url, body, false)
            .expect_err("embedded status 401 must fail");
        let status =
            http_status_failure_with_policy(&url, reqwest::StatusCode::UNAUTHORIZED, body, false);

        for error in [&embedded, &status] {
            let rendered = format!("{error:#}");
            for secret in ["QUERY_SENTINEL", "BODY_SENTINEL", "TOKEN_SENTINEL"] {
                assert!(!rendered.contains(secret), "leaked {secret}: {rendered}");
            }
            assert!(rendered.contains("https://example.com/path"), "{rendered}");
            assert!(
                rendered.contains(&format!("Response body withheld ({} bytes)", body.len())),
                "{rendered}"
            );
        }
        let embedded = format!("{embedded:#}");
        let status = format!("{status:#}");
        assert!(
            embedded.contains("parsing https://example.com/path response"),
            "{embedded}"
        );
        assert!(embedded.contains("code 401 Unauthorized"), "{embedded}");
        assert!(status.contains("status 401: Unauthorized"), "{status}");
    }

    #[test]
    fn a_refused_command_says_why_unless_that_may_hold_a_secret() {
        let refused = |path: &str, message: &str| {
            let url = reqwest::Url::parse(&format!("https://example.com{path}")).unwrap();
            let body = json!({"requestId": "ID", "msg": message, "code": 400}).to_string();
            let error =
                parse_json_body_with_policy::<NumericResponse>(&url, body.as_bytes(), false)
                    .expect_err("embedded status 400 must fail");
            format!("{error:#}")
        };

        let reason = "Parameter value out of range";
        let rendered = refused(CONTROL_PATH, reason);
        assert!(rendered.contains("code 400 Bad Request"), "{rendered}");
        assert!(
            rendered.ends_with(&format!("Govee's reason: {reason}")),
            "{rendered}"
        );

        for secret in [
            "bad key 0f1e2d3c-aaaa-bbbb-cccc-000000000000",
            "device AA:BB:CC:DD:EE:FF:00:11 is offline",
            "no account someone@example.com",
            "token abcdefghijklmnopqrstuvwxyz",
        ] {
            let rendered = refused(CONTROL_PATH, secret);
            assert!(!rendered.contains("Govee's reason"), "{rendered}");
            assert!(!rendered.contains(secret), "{rendered}");
        }
        assert!(!refused("/account/login", reason).contains(reason));
        assert!(!refused(CONTROL_PATH, "").contains("Govee's reason"));
    }

    #[test]
    fn embedded_http_failure_retains_unknown_numeric_status() {
        let url = reqwest::Url::parse("https://example.com/path").expect("test URL must parse");
        let rendered = embedded_http_failure_message_with_policy(
            &url,
            99,
            br#"{"token":"TOKEN_SENTINEL"}"#,
            false,
        );

        assert!(rendered.contains("status=99"), "{rendered}");
        assert!(!rendered.contains("TOKEN_SENTINEL"), "{rendered}");
    }

    /// The recorded H6072 fixture carries a real `musicMode` capability, so
    /// these assert the wire shape against Govee's own schema rather than a
    /// hand-written stub.
    fn music_capability() -> DeviceCapability {
        music_device()
            .capability_by_instance("musicMode")
            .cloned()
            .expect("fixture has a musicMode capability")
    }

    #[test]
    fn music_payload_carries_the_requested_sensitivity() {
        let cap = music_capability();
        let payload = build_music_mode_payload(
            &cap,
            "Rhythm",
            MusicModeSettings {
                sensitivity: 55,
                rgb: None,
            },
        )
        .expect("Rhythm is a style in the fixture");

        assert_eq!(payload["sensitivity"], 55);
        assert_eq!(payload["autoColor"], 1);
        assert!(
            !payload["musicMode"].is_null(),
            "the style must resolve to its enum value: {payload}"
        );
    }

    /// The wire format carries `musicMode` as a u32. The unchecked cast this
    /// replaces turned -1 into 4294967295 and 4294967296 into 0, so malformed
    /// metadata could publish an actionable control that sends a value Govee
    /// rejects. Boundaries are asserted on both sides of the u32 range.
    #[test]
    fn enum_option_values_outside_u32_are_rejected_not_wrapped() {
        use serde_json::json;

        assert_eq!(enum_option_u32(&json!(0)), Some(0));
        assert_eq!(enum_option_u32(&json!(1)), Some(1));
        assert_eq!(enum_option_u32(&json!(4294967295u64)), Some(u32::MAX));

        // -1 wrapped to u32::MAX under `as u32`; 4294967296 wrapped to 0.
        assert_eq!(enum_option_u32(&json!(-1)), None);
        assert_eq!(enum_option_u32(&json!(4294967296u64)), None);

        // Non-integral values were already excluded and must stay excluded.
        assert_eq!(enum_option_u32(&json!("4")), None);
        assert_eq!(enum_option_u32(&json!(1.5)), None);
        assert_eq!(enum_option_u32(&json!(null)), None);
    }

    /// The discovery predicate and the lookup must agree. If `has_music_mode_options`
    /// accepted a value the lookup then rejects, discovery publishes a slider whose
    /// every write fails.
    #[test]
    fn music_mode_predicate_and_lookup_agree_on_out_of_range_values() {
        use serde_json::json;

        let mut cap = test::music_device()
            .capability_by_instance("musicMode")
            .cloned()
            .expect("fixture has a musicMode capability");

        if let Some(DeviceParameters::Struct { fields }) = &mut cap.parameters {
            for field in fields.iter_mut() {
                if field.field_name == "musicMode" {
                    if let DeviceParameters::Enum { options } = &mut field.field_type {
                        for option in options.iter_mut() {
                            option.value = json!(-1);
                        }
                    }
                }
            }
        }

        assert!(
            !cap.has_music_mode_options(),
            "a capability whose only values are out of range offers nothing to select"
        );
    }

    #[test]
    fn music_payload_defaults_match_the_previous_hardcode() {
        let cap = music_capability();
        let payload = build_music_mode_payload(&cap, "Rhythm", MusicModeSettings::default())
            .expect("Rhythm is a style in the fixture");

        // Before the preference existed this call always sent 100/1. An
        // install that never touches the slider must be byte-identical.
        assert_eq!(payload["sensitivity"], 100);
        assert_eq!(payload["autoColor"], 1);
    }

    #[test]
    fn music_payload_clamps_out_of_range_sensitivity() {
        let cap = music_capability();
        let payload = build_music_mode_payload(
            &cap,
            "Rhythm",
            MusicModeSettings {
                sensitivity: 255,
                rgb: None,
            },
        )
        .unwrap();
        assert_eq!(payload["sensitivity"], 100);
    }

    #[test]
    fn music_payload_uses_a_single_rgb_and_disables_auto_color() {
        let cap = music_capability();
        let payload = build_music_mode_payload(
            &cap,
            "Rhythm",
            MusicModeSettings {
                sensitivity: 55,
                rgb: Some(0x123456),
            },
        )
        .expect("Rhythm is a style in the fixture");

        assert_eq!(payload["autoColor"], 0);
        assert_eq!(payload["rgb"], 0x123456);
    }

    #[test]
    fn music_payload_clamps_rgb_to_the_platform_range() {
        let cap = music_capability();
        let payload = build_music_mode_payload(
            &cap,
            "Rhythm",
            MusicModeSettings {
                sensitivity: 55,
                rgb: Some(u32::MAX),
            },
        )
        .expect("Rhythm is a style in the fixture");

        assert_eq!(payload["rgb"], 0x00ff_ffff);
    }

    /// The H6601 declares `rgb` required, like the H2800, whose Platform API
    /// answers "Missing parameter" without it
    #[test]
    fn music_payload_sends_a_required_rgb_with_auto_color() {
        let resp: GetDevicesResponse = from_json(LIST_DEVICES_EXAMPLE).unwrap();
        let device = resp
            .data
            .iter()
            .find(|d| d.sku == "H6601")
            .expect("fixture has an H6601");
        let cap = device
            .capability_by_instance("musicMode")
            .expect("H6601 has musicMode");
        let style = cap
            .music_mode_options()
            .and_then(|options| options.first())
            .map(|option| option.name.clone())
            .expect("H6601 has a music style");

        let payload = build_music_mode_payload(cap, &style, MusicModeSettings::default())
            .expect("a style of the device");
        assert_eq!(payload["autoColor"], 1);
        assert_eq!(payload["rgb"], 0);

        // A colour that is given still wins
        let payload = build_music_mode_payload(
            cap,
            &style,
            MusicModeSettings {
                sensitivity: 100,
                rgb: Some(0x123456),
            },
        )
        .expect("a style of the device");
        assert_eq!(payload["autoColor"], 0);
        assert_eq!(payload["rgb"], 0x123456);
    }

    #[test]
    fn music_payload_omits_rgb_and_keeps_auto_color_by_default() {
        let cap = music_capability();
        let payload = build_music_mode_payload(&cap, "Rhythm", MusicModeSettings::default())
            .expect("Rhythm is a style in the fixture");

        assert_eq!(payload["autoColor"], 1);
        assert!(payload.get("rgb").is_none(), "{payload}");
    }

    #[test]
    fn music_payload_is_none_for_an_unknown_style() {
        let cap = music_capability();
        assert!(
            build_music_mode_payload(
                &cap,
                "NotAStyle",
                MusicModeSettings {
                    sensitivity: 50,
                    rgb: None,
                }
            )
            .is_none(),
            "an unmapped style must fall through to the scene lookup, not \
             send a malformed music_setting call"
        );
    }

    /// A `musicMode` capability whose parameters are absent (or not a struct)
    /// must yield no payload at all. Sending `music_setting` without the
    /// required `musicMode` field is the 400 `Missing parameter` case; falling
    /// through to the ordinary scene lookup is the correct recovery.
    #[test]
    fn music_payload_is_none_when_the_capability_has_no_music_mode_field() {
        let cap = DeviceCapability {
            kind: DeviceCapabilityKind::MusicSetting,
            instance: "musicMode".to_string(),
            parameters: None,
            alarm_type: None,
            event_state: None,
        };

        assert!(
            build_music_mode_payload(
                &cap,
                "Rhythm",
                MusicModeSettings {
                    sensitivity: 50,
                    rgb: None,
                }
            )
            .is_none(),
            "a capability with no musicMode struct field cannot produce a \
             well-formed music_setting call"
        );
    }

    // ---- Live Platform API path, exercised against a real in-process server ----
    //
    // The music payload tests above prove the JSON we *build*. These prove the
    // JSON that actually leaves the process: `set_scene_by_name_with_music_settings`
    // through `control_device`, `request_with_json_response`, reqwest, and back.
    // No new dependency: axum and tokio are already in the tree, and the base URL
    // override is `#[cfg(test)]` so production cannot reach it.

    use std::sync::{Arc, Mutex};

    /// Requests the bridge sent, captured in order.
    pub(crate) type Captured = Arc<Mutex<Vec<JsonValue>>>;

    /// Live-path tests share one capture server, so they assert on request
    /// *position*. Hold this for the duration of each one: without it, a
    /// concurrent test's request lands in between and the count is wrong.
    static LIVE_PATH: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Take the serialization lock, ignoring poisoning. A panic in one live test
    /// should surface as that test's own failure, not as a `PoisonError`
    /// cascade that hides it in every sibling.
    pub(crate) fn live_path_guard() -> std::sync::MutexGuard<'static, ()> {
        LIVE_PATH.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The capture server runs on its own thread with its own runtime and
    /// returns its base URL alongside the request sink.
    ///
    /// Spawning it inside a `#[tokio::test]` looks fine and passes in isolation,
    /// but that runtime is torn down when the test returns, killing the server
    /// for every test that runs after it. A dedicated thread outlives the whole
    /// test binary.
    pub(crate) fn capture_server() -> (String, Captured) {
        use axum::{extract::State as AxumState, routing::post, Json, Router};

        static SERVER: std::sync::OnceLock<(String, Captured)> = std::sync::OnceLock::new();

        SERVER
            .get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel();

                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .expect("capture-server runtime");

                    rt.block_on(async move {
                        async fn control(
                            AxumState(captured): AxumState<Captured>,
                            Json(body): Json<JsonValue>,
                        ) -> Json<JsonValue> {
                            let instance = body["payload"]["capability"]["instance"]
                                .as_str()
                                .unwrap_or("unknown")
                                .to_string();
                            let value = body["payload"]["capability"]["value"].clone();
                            captured
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(body);
                            Json(serde_json::json!({
                                "requestId": "test",
                                "code": 200,
                                "msg": "success",
                                "capability": {
                                    "type": "devices.capabilities.music_setting",
                                    "instance": instance,
                                    "value": value,
                                    "state": {},
                                },
                            }))
                        }

                        let captured: Captured = Arc::new(Mutex::new(vec![]));
                        let app = Router::new()
                            .route("/router/api/v1/device/control", post(control))
                            .with_state(captured.clone());

                        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                            .await
                            .expect("bind capture server");
                        let addr = listener.local_addr().expect("local addr");
                        tx.send((addr, captured)).expect("hand back the address");

                        axum::serve(listener, app).await.expect("serve");
                    });
                });

                let (addr, captured) = rx.recv().expect("capture server started");
                (format!("http://{addr}"), captured)
            })
            .clone()
    }

    #[tokio::test]
    async fn a_group_takes_white_temperature_by_its_own_name() {
        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let group: HttpDeviceInfo = from_json(
            r#"{"sku":"GeneralGroup","device":"8418332","deviceName":"group",
                "capabilities":[{"type":"devices.capabilities.color_setting",
                "instance":"colorTemperature","parameters":{"dataType":"INTEGER",
                "range":{"min":2700,"max":6500,"precision":1}}}]}"#,
        )
        .unwrap();

        let mut device = crate::service::device::Device::new("GeneralGroup", "8418332");
        device.set_http_device_info(group.clone());
        assert_eq!(device.get_color_temperature_range(), Some((2700, 6500)));

        GoveeApiClient::new_for_test("test-key", base_url)
            .set_color_temperature(&group, 9000)
            .await
            .unwrap();

        let sent = captured.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            sent["payload"]["capability"]["instance"],
            "colorTemperature"
        );
        assert_eq!(sent["payload"]["capability"]["value"], 6500);
    }

    pub(crate) fn music_device() -> HttpDeviceInfo {
        let resp: GetDevicesResponse = from_json(&LIST_DEVICES_EXAMPLE2).unwrap();
        resp.data
            .iter()
            .find(|d| d.capability_by_instance("musicMode").is_some())
            .expect("fixture has a device with musicMode")
            .clone()
    }

    /// Seed the real upstream-cache readers under unique synthetic device keys.
    /// No process-global cache swap or environment override is needed. Platform
    /// cache misses can only reach the local capture server; undoc data is seeded
    /// before any catalog call. Drop removes only this fixture's keys.
    pub(crate) struct SceneCatalogFixture {
        pub info: HttpDeviceInfo,
        pub client: GoveeApiClient,
        keys: Vec<(&'static str, String)>,
    }

    impl SceneCatalogFixture {
        pub(crate) async fn new(
            names: &[&str],
            undoc: Vec<crate::undoc_api::LightEffectCategory>,
        ) -> Self {
            let (base_url, _) = capture_server();
            let mut fixture = Self {
                info: HttpDeviceInfo {
                    sku: format!("TEST-SCENE-{}", request_id()),
                    device: "scene-catalog-fixture".to_string(),
                    device_name: "Scene catalog fixture".to_string(),
                    device_type: DeviceType::Light,
                    capabilities: vec![Self::scenes(names)],
                },
                client: GoveeApiClient::new_for_test("test-key", base_url),
                keys: vec![],
            };
            for prefix in ["scene-list", "scene-list-diy"] {
                let key = format!("{prefix}-{}-{}", fixture.info.sku, fixture.info.device);
                fixture
                    .seed("http-api", key, Vec::<DeviceCapability>::new())
                    .await;
            }
            let key = format!("scenes-{}", fixture.info.sku);
            fixture.seed("undoc-api", key, undoc).await;
            fixture
        }

        fn options<'a>(topic: &'a str, key: &'a str) -> CacheGetOptions<'a> {
            CacheGetOptions {
                topic,
                key,
                soft_ttl: ONE_WEEK,
                hard_ttl: ONE_WEEK,
                negative_ttl: ONE_WEEK,
                allow_stale: false,
            }
        }

        async fn seed<T>(&mut self, topic: &'static str, key: String, value: T)
        where
            T: Serialize + serde::de::DeserializeOwned + std::fmt::Debug + Clone,
        {
            self.keys.push((topic, key.clone()));
            cache_get(Self::options(topic, &key), async {
                Ok(CacheComputeResult::Value(value))
            })
            .await
            .expect("seed catalog fixture cache");
        }

        pub(crate) async fn fail_platform_refresh(&self) {
            self.answer("scene-list", None).await;
        }

        /// What Govee's list of scenes (`scene-list`) or of DIY scenes
        /// (`scene-list-diy`) says from now on. `None` is a request that fails.
        pub(crate) async fn answer(&self, list: &str, names: Option<&[&str]>) {
            let key = format!("{list}-{}-{}", self.info.sku, self.info.device);
            crate::cache::invalidate_key("http-api", &key).expect("replace fixture key");
            let result =
                cache_get::<Vec<DeviceCapability>, _>(Self::options("http-api", &key), async {
                    let names = names.context("scene catalog fixture refresh failure")?;
                    Ok(CacheComputeResult::Value(vec![Self::scenes(names)]))
                })
                .await;
            assert_eq!(result.is_ok(), names.is_some(), "seed the answer");
        }

        fn scenes(names: &[&str]) -> DeviceCapability {
            DeviceCapability {
                kind: DeviceCapabilityKind::DynamicScene,
                instance: "lightScene".to_string(),
                parameters: Some(DeviceParameters::Enum {
                    options: names
                        .iter()
                        .enumerate()
                        .map(|(index, name)| EnumOption {
                            name: (*name).to_string(),
                            value: json!(index + 1),
                            extras: HashMap::new(),
                        })
                        .collect(),
                }),
                alarm_type: None,
                event_state: None,
            }
        }

        /// Puts another scene library in the response cache for this model
        pub(crate) async fn replace_library(
            &mut self,
            undoc: Vec<crate::undoc_api::LightEffectCategory>,
        ) {
            let key = format!("scenes-{}", self.info.sku);
            crate::cache::invalidate_key("undoc-api", &key).expect("replace fixture key");
            self.seed("undoc-api", key, undoc).await;
        }

        /// Makes reading the scene library of this model fail
        pub(crate) async fn fail_library(&self) {
            let key = format!("scenes-{}", self.info.sku);
            crate::cache::invalidate_key("undoc-api", &key).expect("replace fixture key");
            let result = cache_get::<Vec<crate::undoc_api::LightEffectCategory>, _>(
                Self::options("undoc-api", &key),
                async { anyhow::bail!("scene library fixture failure") },
            )
            .await;
            assert!(result.is_err(), "seed a cached library failure");
        }
    }

    impl Drop for SceneCatalogFixture {
        fn drop(&mut self) {
            for (topic, key) in &self.keys {
                let _ = crate::cache::invalidate_key(topic, key);
            }
        }
    }

    #[tokio::test]
    async fn regression_scene_catalog_platform_names_exclude_empty_preserve_exact_names() {
        let fixture = SceneCatalogFixture::new(&["", "None", " AURORA ", "None"], vec![]).await;

        assert_eq!(
            fixture
                .client
                .list_scene_names(&fixture.info)
                .await
                .unwrap(),
            vec![" AURORA ", "None"],
            "only the empty name is non-executable; real None and spacing must survive"
        );
    }

    #[tokio::test]
    async fn regression_scene_catalog_platform_empty_only_has_no_executable_names() {
        for names in [vec![""], vec![]] {
            let fixture = SceneCatalogFixture::new(&names, vec![]).await;
            assert!(fixture
                .client
                .list_scene_names(&fixture.info)
                .await
                .unwrap()
                .is_empty());
        }
    }

    /// Govee has refused the DIY scenes of a group whose other scenes it lists
    #[tokio::test]
    async fn a_scene_list_that_fails_does_not_cost_a_device_its_other_scenes() {
        let fixture = SceneCatalogFixture::new(&["Snapshot"], vec![]).await;
        let names = || fixture.client.scene_names(&fixture.info);

        fixture.answer("scene-list", Some(&["Bonfire"])).await;
        fixture.answer("scene-list-diy", None).await;
        let (listed, all) = names().await.unwrap();
        assert_eq!(
            (listed, all),
            (vec!["Bonfire".into(), "Snapshot".into()], false)
        );

        // A scene that is on neither list may be on the one that is missing
        let err = fixture
            .client
            .set_scene_by_name(&fixture.info, "Mine")
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("list of DIY scenes"), "{err:#}");

        fixture.answer("scene-list", None).await;
        fixture.answer("scene-list-diy", Some(&["Mine"])).await;
        let (listed, all) = names().await.unwrap();
        assert_eq!(
            (listed, all),
            (vec!["Mine".into(), "Snapshot".into()], false)
        );

        fixture.answer("scene-list", Some(&["Bonfire"])).await;
        let (listed, all) = names().await.unwrap();
        assert_eq!(listed, ["Bonfire", "Mine", "Snapshot"]);
        assert!(all);

        fixture.answer("scene-list", None).await;
        fixture.answer("scene-list-diy", None).await;
        assert!(names().await.is_err());
    }

    #[tokio::test]
    async fn regression_scene_catalog_real_none_still_reaches_the_wire() {
        let _serialized = live_path_guard();
        let fixture = SceneCatalogFixture::new(&["None"], vec![]).await;
        let (_, captured) = capture_server();
        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();

        fixture
            .client
            .set_scene_by_name(&fixture.info, "None")
            .await
            .expect("a real scene called None remains executable");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before + 1);
        assert_eq!(
            sent[before]["payload"]["capability"]["instance"],
            "lightScene"
        );
        assert_eq!(sent[before]["payload"]["capability"]["value"], 1);
    }

    fn live_music_path() -> (
        std::sync::MutexGuard<'static, ()>,
        Captured,
        GoveeApiClient,
        HttpDeviceInfo,
        usize,
    ) {
        let serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let client = GoveeApiClient::new_for_test("test-key", base_url);
        let device = music_device();
        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        (serialized, captured, client, device, before)
    }

    #[tokio::test]
    async fn music_effect_sends_the_stored_sensitivity_over_the_wire() {
        let (_serialized, captured, client, device, before) = live_music_path();
        client
            .set_scene_by_name_with_music_settings(
                &device,
                "Music: Rhythm",
                MusicModeSettings {
                    sensitivity: 42,
                    rgb: None,
                },
            )
            .await
            .expect("control_device succeeds against the capture server");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before + 1, "exactly one request should be sent");
        let cap = &sent[before]["payload"]["capability"];
        assert_eq!(cap["instance"], "musicMode");
        assert_eq!(cap["type"], "devices.capabilities.music_setting");
        assert_eq!(
            cap["value"]["sensitivity"], 42,
            "the stored preference must reach the wire, not the old hardcoded 100"
        );
        assert_eq!(cap["value"]["autoColor"], 1);
        assert!(!cap["value"]["musicMode"].is_null());
    }

    #[tokio::test]
    async fn music_effect_clamps_over_range_sensitivity_on_the_wire() {
        let (_serialized, captured, client, device, before) = live_music_path();
        client
            .set_scene_by_name_with_music_settings(
                &device,
                "Music: Rhythm",
                MusicModeSettings {
                    sensitivity: 250,
                    rgb: None,
                },
            )
            .await
            .expect("control_device succeeds");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            sent[before]["payload"]["capability"]["value"]["sensitivity"], 100,
            "out-of-range input must be clamped before it leaves the process"
        );
    }

    #[tokio::test]
    async fn plain_set_scene_by_name_still_sends_the_historical_default() {
        let (_serialized, captured, client, device, before) = live_music_path();
        client
            .set_scene_by_name(&device, "Music: Rhythm")
            .await
            .expect("control_device succeeds");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            sent[before]["payload"]["capability"]["value"]["sensitivity"], 100,
            "the CLI path must be byte-identical to the pre-preference behaviour"
        );
    }

    #[tokio::test]
    async fn empty_scene_never_reaches_the_wire() {
        let (_serialized, captured, client, device, before) = live_music_path();
        let err = client
            .set_scene_by_name_with_music_settings(
                &device,
                "",
                MusicModeSettings {
                    sensitivity: 50,
                    rgb: None,
                },
            )
            .await
            .expect_err("an empty scene must be refused");
        assert!(format!("{err:#}").contains("no-scene"));
        assert_eq!(
            captured.lock().unwrap_or_else(|e| e.into_inner()).len(),
            before,
            "a refused scene must send nothing"
        );
    }

    /// wez/govee2mqtt#549: translated option names used to fail the whole
    /// device list.
    #[test]
    fn localized_option_names_issue_549() {
        let cap: DeviceCapability = from_json(include_str!(
            "../test-data/capability-localized-names-issue-549.json"
        ))
        .unwrap();
        let Some(DeviceParameters::Struct { fields }) = &cap.parameters else {
            panic!("expected STRUCT parameters, got {:?}", cap.parameters);
        };
        let DeviceParameters::Enum { options } = &fields[0].field_type else {
            panic!("expected ENUM field, got {:?}", fields[0].field_type);
        };
        assert_eq!(options[0].name, "Game");
    }

    /// wez/govee2mqtt#645: a translated `on` or `off` must still be found.
    #[test]
    fn a_translated_option_is_found_by_its_key() {
        let parameters: DeviceParameters = from_json(
            r#"{"dataType":"ENUM","options":[
                {"name":{"en":"On","key":"on"},"value":1},
                {"name":{"en":"Off","key":"off"},"value":0}]}"#,
        )
        .unwrap();
        assert_eq!(parameters.enum_parameter_by_name("on"), Some(1));
        assert_eq!(parameters.enum_parameter_by_name("off"), Some(0));
    }

    #[test]
    fn option_name_fallbacks_never_fail() {
        for (name, expected) in [
            (r#""Plain""#, "Plain"),
            (r#"{"en":"English","key":"Key"}"#, "Key"),
            (r#"{"de":"Spiel","en":"English"}"#, "English"),
            (r#"{"de":"Spiel","key":"Key"}"#, "Key"),
            (r#"{"de":"Spiel"}"#, r#"{"de":"Spiel"}"#),
            ("7", "7"),
        ] {
            let option: EnumOption = from_json(format!(r#"{{"name":{name},"value":1}}"#)).unwrap();
            assert_eq!(option.name, expected);
        }
    }

    /// wez/govee2mqtt#722: a model without one scene list must not lose the
    /// others, while real failures must still be reported.
    #[tokio::test]
    async fn unsupported_scene_list_is_empty_not_an_error_issue_722() {
        use axum::{routing::post, Json, Router};

        async fn reply(Json(body): Json<JsonValue>) -> Json<JsonValue> {
            let code = if body["payload"]["sku"] == "H6038" {
                400
            } else {
                500
            };
            Json(serde_json::json!({
                "requestId": "test",
                "msg": "devices not support this instance",
                "code": code,
            }))
        }

        let app = Router::new()
            .route("/router/api/v1/device/scenes", post(reply))
            .route("/router/api/v1/device/diy-scenes", post(reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = GoveeApiClient::new_for_test("test-key", base);

        // A unique id keeps the on-disk cache out of the picture
        let device = |sku: &str| -> HttpDeviceInfo {
            serde_json::from_value(serde_json::json!({
                "sku": sku,
                "device": uuid::Uuid::new_v4().to_string(),
                "deviceName": "test",
                "type": "devices.types.light",
                "capabilities": [{
                    "type": "devices.capabilities.dynamic_scene",
                    "instance": "lightScene",
                    "parameters": {"dataType": "ENUM", "options": []},
                }],
            }))
            .unwrap()
        };

        let unsupported = device("H6038");
        assert!(client
            .get_device_scenes(&unsupported)
            .await
            .unwrap()
            .is_empty());
        assert!(client
            .get_device_diy_scenes(&unsupported)
            .await
            .unwrap()
            .is_empty());

        let broken = device("H0000");
        assert!(client.get_device_scenes(&broken).await.is_err());
        assert!(client.get_device_diy_scenes(&broken).await.is_err());
    }
}

#[cfg(test)]
mod tolerant_parsing_test {
    use super::*;
    use serde_json::json;

    fn response(data: JsonValue) -> anyhow::Result<GetDevicesResponse> {
        let body = json!({"code": 200, "message": "success", "data": data});
        from_json(body.to_string())
    }

    /// wez/govee2mqtt#538
    #[test]
    fn a_malformed_capability_or_device_is_skipped() {
        let power = json!({
            "type": "devices.capabilities.on_off",
            "instance": "powerSwitch",
            "parameters": {"dataType": "ENUM", "options": [{"name": "on", "value": 1}]}
        });
        let broken = json!({
            "type": "devices.capabilities.segment_color_setting",
            "instance": "segmentedColorRgb",
            "parameters": {"dataType": "STRUCT", "fields": [{"fieldName": "rgb"}]}
        });

        let resp = response(json!([
            {"sku": "H60B2", "device": "AA:BB", "capabilities": [power, broken]},
            {"device": "no sku here", "capabilities": []},
        ]))
        .unwrap();

        assert_eq!(resp.data.len(), 1);
        let instances: Vec<&str> = resp.data[0]
            .capabilities
            .iter()
            .map(|c| c.instance.as_str())
            .collect();
        assert_eq!(instances, ["powerSwitch"]);
    }

    #[test]
    fn an_account_with_no_devices_is_fine_but_total_failure_is_not() {
        assert!(response(json!([])).unwrap().data.is_empty());
        assert!(response(json!([{"nonsense": true}])).is_err());
    }

    /// The segment capabilities of an H60A1, as its owner's report lists them
    /// (fleshinachair/govee2mqtt-revived#51): 13 segments in a request
    fn h60a1() -> HttpDeviceInfo {
        let segments = |instance: &str, value: JsonValue, value_name: &str| {
            json!({
                "type": "devices.capabilities.segment_color_setting",
                "instance": instance,
                "parameters": {
                    "dataType": "STRUCT",
                    "fields": [
                        {
                            "dataType": "Array",
                            "elementRange": {"min": 0, "max": 12},
                            "elementType": "INTEGER",
                            "fieldName": "segment",
                            "options": [],
                            "required": true,
                            "size": {"min": 1, "max": 13}
                        },
                        {
                            "dataType": "INTEGER",
                            "fieldName": value_name,
                            "range": value,
                            "required": true
                        }
                    ]
                }
            })
        };
        let resp = response(json!([{
            "sku": "H60A1",
            "device": "AA:BB:CC:DD:EE:FF:60:A1",
            "capabilities": [
                segments(
                    "segmentedColorRgb",
                    json!({"min": 0, "max": 16777215, "precision": 1}),
                    "rgb"
                ),
                segments(
                    "segmentedBrightness",
                    json!({"min": 0, "max": 100, "precision": 1}),
                    "brightness"
                ),
            ]
        }]))
        .unwrap();
        resp.data.into_iter().next().unwrap()
    }

    #[test]
    fn a_request_names_as_many_segments_as_govee_lists() {
        let device = h60a1();
        assert_eq!(device.segments_per_request("segmentedColorRgb"), 13);
        assert_eq!(device.segments_per_request("segmentedBrightness"), 13);
        // Not a capability of this light: one at a time, as before
        assert_eq!(device.segments_per_request("colorRgb"), 1);
    }

    /// An H7075 wall light lists 3 segments, and an index range of 15 that it
    /// does not have
    #[test]
    fn the_size_counts_the_segments_and_not_the_index_range() {
        let resp = response(json!([{
            "sku": "H7075",
            "device": "AA:BB:CC:DD:EE:FF:70:75",
            "capabilities": [{
                "type": "devices.capabilities.segment_color_setting",
                "instance": "segmentedColorRgb",
                "parameters": {
                    "dataType": "STRUCT",
                    "fields": [{
                        "dataType": "Array",
                        "elementRange": {"min": 0, "max": 14},
                        "elementType": "INTEGER",
                        "fieldName": "segment",
                        "required": true,
                        "size": {"min": 1, "max": 3}
                    }]
                }
            }]
        }]))
        .unwrap();
        assert_eq!(resp.data[0].supports_segmented_rgb(), Some(0..3));
    }

    #[test]
    fn a_light_that_lists_no_size_gets_one_segment_per_request() {
        let resp = response(json!([{
            "sku": "H6000",
            "device": "AA:BB",
            "capabilities": [{
                "type": "devices.capabilities.segment_color_setting",
                "instance": "segmentedColorRgb",
                "parameters": {"dataType": "STRUCT", "fields": [{
                    "dataType": "Array",
                    "elementRange": {"min": 0, "max": 7},
                    "elementType": "INTEGER",
                    "fieldName": "segment",
                    "required": true
                }]}
            }]
        }]))
        .unwrap();
        assert_eq!(resp.data[0].segments_per_request("segmentedColorRgb"), 1);
    }
}
