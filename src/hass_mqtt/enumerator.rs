use crate::frame_switches::frame_switches;
use crate::hass_mqtt::base::{Device, EntityConfig, Origin};
use crate::hass_mqtt::binary_sensor::{KettleOnBase, KettleOutOfWater, LeakSensor, TankEmpty};
use crate::hass_mqtt::button::ButtonConfig;
use crate::hass_mqtt::ceiling_fan::CeilingFan;
use crate::hass_mqtt::climate::{TargetTemperatureEntity, AUTO_STOP_FIELD};
use crate::hass_mqtt::event::{reads_probes, EventConfig};
use crate::hass_mqtt::fan::Fan;
use crate::hass_mqtt::humidifier::Humidifier;
use crate::hass_mqtt::instance::EntityList;
use crate::hass_mqtt::lamp_part::LampPartLight;
use crate::hass_mqtt::light::DeviceLight;
use crate::hass_mqtt::number::{
    has_adjustable_range, BrightnessPrefNumber, EffectSpeedNumber, MotionTimeoutNumber,
    MusicSensitivityNumber, RippleFlowRateNumber, WorkModeNumber,
};
use crate::hass_mqtt::scene::SceneConfig;
use crate::hass_mqtt::select::{
    FanSpeedSelect, HdmiSourceSelect, MotionDistanceSelect, PowerMemorySelect, SceneModeSelect,
    ScreenSyncSelect, WorkModeSelect,
};
use crate::hass_mqtt::sensor::{
    BatterySensor, CapabilitySensor, DeviceStatusDiagnostic, EnergyMonitoringSensor,
    GlobalFixedDiagnostic, KettleHeatingState, KettleKeepWarmRemaining, KettlePlacedOnBase,
    Pm25Sensor, RiceCookerProgramSensor, RiceCookerSetTemperatureSensor, SceneInfoSensor,
    ENERGY_MONITORING_READINGS,
};
use crate::hass_mqtt::switch::{AutoStopSwitch, CapabilitySwitch};
use crate::hass_mqtt::vibrant::VibrantColorLight;
use crate::hass_mqtt::work_mode::ParsedWorkMode;
use crate::hass_mqtt::zone_light::ZoneLight;
use crate::light_bars::{has_light_bars, LightBar};
use crate::platform_api::{
    DeviceCapability, DeviceCapabilityKind, DeviceType, FAN_SPEED_INSTANCE, HDMI_SOURCE_INSTANCE,
};
use crate::service::device::Device as ServiceDevice;
use crate::service::hass::{availability_topic, oneclick_topic, purge_cache_topic};
use crate::service::quirks::{sku_has_screen_sync_modes, sku_supports_video_mode};
use crate::service::state::StateHandle;
use crate::version_info::govee_version;
use anyhow::Context;

use uuid::Uuid;

pub async fn enumerate_all_entites(state: &StateHandle) -> anyhow::Result<EntityList> {
    let mut entities = EntityList::new();

    enumerate_global_entities(state, &mut entities).await?;
    enumerate_scenes(state, &mut entities).await?;

    enumerate_entities_for_devices(&state.devices().await, state, &mut entities).await;

    Ok(entities)
}

/// Adds the entities of each device that can be enumerated
pub async fn enumerate_entities_for_devices(
    devices: &[ServiceDevice],
    state: &StateHandle,
    entities: &mut EntityList,
) {
    for d in devices {
        // Isolate one device's enumeration failure from the rest: a single
        // malformed capability (for example an empty `instance` name from
        // the Platform API, rejected by `instantiate_route`) must not take
        // every other device's entities down with it. Build into a scratch
        // list and merge only on success, so a failure partway through a
        // device's entities doesn't leave a partial set behind for it.
        let mut device_entities = EntityList::new();
        match enumerate_entities_for_device(d, state, &mut device_entities)
            .await
            .with_context(|| format!("Config::for_device({d})"))
        {
            Ok(()) => entities.extend(device_entities),
            Err(err) => log::error!("Skipping entities for device {d}: {err:#}"),
        }
    }
}

async fn enumerate_global_entities(
    _state: &StateHandle,
    entities: &mut EntityList,
) -> anyhow::Result<()> {
    entities.add(GlobalFixedDiagnostic::new("Version", govee_version()));
    entities.add(ButtonConfig::new("Purge Caches", purge_cache_topic()?));
    Ok(())
}

async fn enumerate_scenes(state: &StateHandle, entities: &mut EntityList) -> anyhow::Result<()> {
    if let Some(undoc) = state.get_undoc_client().await {
        match undoc.parse_one_clicks().await {
            Ok(items) => {
                for oc in items {
                    let unique_id = format!(
                        "gv2mqtt-one-click-{}",
                        Uuid::new_v5(&Uuid::NAMESPACE_DNS, oc.name.as_bytes()).simple()
                    );
                    entities.add(SceneConfig {
                        base: EntityConfig {
                            availability_topic: availability_topic(),
                            name: Some(oc.name.to_string()),
                            entity_category: None,
                            origin: Origin::default(),
                            device: Device::this_service(),
                            unique_id: unique_id.clone(),
                            device_class: None,
                            icon: None,
                        },
                        command_topic: oneclick_topic()?,
                        payload_on: oc.name,
                    });
                }
            }
            Err(err) => {
                log::warn!("Failed to parse one-clicks: {err:#}");
            }
        }
    }

    Ok(())
}

async fn entities_for_work_mode(
    d: &ServiceDevice,
    state: &StateHandle,
    cap: &DeviceCapability,
    entities: &mut EntityList,
) -> anyhow::Result<()> {
    let mut work_modes = ParsedWorkMode::with_capability(cap)?;
    work_modes.adjust_for_device(&d.sku);

    let quirk = d.resolve_quirk();

    for work_mode in work_modes.modes.values() {
        let Some(mode_num) = work_mode.value.as_i64() else {
            continue;
        };

        let range = work_mode.contiguous_value_range();

        let show_as_preset = work_mode.should_show_as_preset()
            || quirk
                .as_ref()
                .map(|q| q.should_show_mode_as_preset(&work_mode.name))
                .unwrap_or(false);

        if show_as_preset {
            if work_mode.values.is_empty() {
                entities.add(ButtonConfig::activate_work_mode_preset(
                    d,
                    &format!("Activate Mode: {}", work_mode.label()),
                    &work_mode.name,
                    mode_num,
                    work_mode.default_value(),
                )?);
            } else {
                for value in &work_mode.values {
                    if let Some(mode_value) = value.value.as_i64() {
                        entities.add(ButtonConfig::activate_work_mode_preset(
                            d,
                            &value.computed_label,
                            &work_mode.name,
                            mode_num,
                            mode_value,
                        )?);
                    }
                }
            }
        } else if has_adjustable_range(range.as_ref()) {
            let label = work_mode.label().to_string();

            entities.add(WorkModeNumber::new(
                d,
                state,
                label,
                &work_mode.name,
                work_mode.value.clone(),
                range,
            )?);
        }
    }

    entities.add(WorkModeSelect::new(d, &work_modes, state)?);

    Ok(())
}

pub async fn enumerate_entities_for_device(
    d: &ServiceDevice,
    state: &StateHandle,
    entities: &mut EntityList,
) -> anyhow::Result<()> {
    if !d.is_announceable() {
        return Ok(());
    }

    entities.add(DeviceStatusDiagnostic::new(d, state));
    if d.battery_percent().is_some() {
        entities.add(BatterySensor::new(d, state));
    }
    entities.add(ButtonConfig::request_platform_data_for_device(d)?);

    // Add scene cycling buttons for devices that support scenes
    if d.supports_rgb() || d.get_color_temperature_range().is_some() {
        entities.add(ButtonConfig::scene_next_for_device(d)?);
        entities.add(ButtonConfig::scene_prev_for_device(d)?);
        entities.add(SceneInfoSensor::new(d, state));
    }

    // The readings only arrive via IoT
    let iot_reachable = d.has_iot_topic();
    if d.supports_energy_monitoring() && iot_reachable {
        for reading in &ENERGY_MONITORING_READINGS {
            entities.add(EnergyMonitoringSensor::new(d, state, reading));
        }
    }

    if d.supports_rgb() || d.get_color_temperature_range().is_some() || d.supports_brightness() {
        entities.add(DeviceLight::for_device(d, state, None).await?);
    }

    // A fan or purifier gets a native `fan.*` entity. Additive: the switch,
    // work-mode buttons and select all still appear, because users automate
    // against them today (upstream wez/govee2mqtt#283).
    // Govee lists a ceiling fan as a light, so its type says nothing.
    if let Some(fan) = CeilingFan::new(d, state)? {
        entities.add(fan);
    } else if matches!(d.device_type(), DeviceType::Fan | DeviceType::AirPurifier) {
        if let Some(fan) = Fan::new(d, state).await? {
            entities.add(fan);
        }
    }

    if matches!(
        d.device_type(),
        DeviceType::Humidifier | DeviceType::Dehumidifier
    ) {
        entities.add(Humidifier::new(d, state).await?);
    }

    // The report comes over the account's cloud connection, so it needs the sign-in
    if d.reports_tank_water() && d.undoc_device_info.is_some() {
        entities.add(TankEmpty::new(d, state));
    }

    if matches!(d.sku.as_str(), "H7170" | "H7171" | "H7173") && d.undoc_device_info.is_some() {
        entities.add(KettleOutOfWater::new(d, state));
        entities.add(KettleOnBase::new(d, state));
        entities.add(KettlePlacedOnBase::new(d, state));
        entities.add(KettleHeatingState::new(d, state));
        entities.add(KettleKeepWarmRemaining::new(d, state));
    }

    if d.is_h7129() {
        entities.add(Pm25Sensor::new(d, state));
    }

    // Rice cookers (H7180) never appear in the Platform API, so their
    // read-only state sensors are declared from the quirk identity
    // rather than from capability metadata. The values come from the
    // device's account-topic reports; see the rice cooker codecs in
    // ble.rs. No write controls: the command direction has never been
    // captured.
    if matches!(d.device_type(), DeviceType::Other(ref t) if t == "devices.types.rice_cooker") {
        entities.add(RiceCookerProgramSensor::new(d, state));
        entities.add(RiceCookerSetTemperatureSensor::new(d, state).await);
    }

    if d.device_type() != DeviceType::Light {
        // A scene list that cannot be had is no reason to drop the rest of the
        // device: the lights above do the same (wez/govee2mqtt#760)
        match SceneModeSelect::new(d, state).await {
            Ok(Some(scenes)) => entities.add(scenes),
            Ok(None) => {}
            Err(err) => log::warn!("No scene list for {d}, so no Mode/Scene select: {err:#}"),
        }
    }

    // Envisual/DreamView TV backlights (e.g. H6098) expose camera "video mode"
    // via a raw frame that Govee's Platform API never advertises as a
    // capability, so it is added explicitly here rather than via the loop below.
    if sku_supports_video_mode(&d.sku) {
        entities.add(CapabilitySwitch::video_mode(d, state).await?);
    }

    // How an H6099 follows the screen is sent as raw frames too, and listed
    // nowhere by Govee's Platform API
    if sku_has_screen_sync_modes(&d.sku) {
        entities.add(ScreenSyncSelect::new(d)?);
    }

    // Fixtures with LAN/IoT zone and gradient toggles expose synthetic
    // switches when LAN or IoT control is enabled (omitting any already
    // advertised by the Platform API).
    let iot_control_available = iot_reachable && d.iot_api_supported();

    // An effect's speed is set by sending the effect again, which takes the
    // LAN API or AWS IoT. Which effects have one was learnt as the light above
    // read its effect list, so ask the current device, not the one passed in.
    if d.device_type() == DeviceType::Light
        && (d.lan_device.is_some() || iot_control_available)
        && state
            .device_by_id(&d.id)
            .await
            .is_some_and(|current| current.has_effect_speed())
    {
        entities.add(EffectSpeedNumber::new(d, state)?);
    }
    if d.supports_zone_toggles() && (d.lan_device.is_some() || iot_control_available) {
        for switch in CapabilitySwitch::unadvertised_zone_and_gradient_toggles(d, state).await? {
            entities.add(switch);
        }
    }

    // Switches that only a frame sent through the Govee account reaches
    if iot_reachable && d.iot_control_allowed() {
        for frame_switch in frame_switches(&d.sku) {
            if let Some(switch) =
                CapabilitySwitch::unadvertised_frame_switch(d, state, frame_switch).await?
            {
                entities.add(switch);
            }
        }
    }

    // Only the status report that comes through the Govee account says which
    // bars are lit
    if has_light_bars(&d.sku) && iot_reachable && d.pt_real_writable() {
        for bar in LightBar::ALL {
            entities.add(CapabilitySwitch::light_bar(d, state, bar).await?);
        }
    }

    // Hardware settings need a write path: LAN, or AWS IoT unless the device
    // is listed in `GOVEE_NO_IOT_CONTROL` (Platform-only mode cannot write
    // `ptReal` registers). The motion settings rewrite the whole `aa 47 01`
    // frame, which holds the schedule saved by the Govee app, and the Button
    // Indicator rewrites the indicator schedule after its on/off byte, so
    // those also need an AWS IoT readback path. Reads stay allowed for
    // listed devices.
    if d.supports_hardware_settings() && d.pt_real_writable() {
        entities.add(PowerMemorySelect::new(d, state)?);
        entities.add(BrightnessPrefNumber::new(d, state)?);
        entities.add(ButtonConfig::onetap_adjust_for_device(d)?);
        if d.pt_real_readable() {
            entities.add(CapabilitySwitch::button_indicator(d, state).await?);
            entities.add(CapabilitySwitch::motion_mode(d, state).await?);
            entities.add(MotionDistanceSelect::new(d, state)?);
            entities.add(MotionTimeoutNumber::new(d, state)?);
        }
    }

    // Experimental: the separate lights of some lamps, added disabled
    if d.lan_device.is_some() {
        for part in crate::lamp_parts::parts(&d.sku) {
            entities.add(LampPartLight::for_device(d, state, part)?);
        }
        if crate::lamp_parts::ripple_flow_rate_packet(&d.sku, 0).is_some() {
            entities.add(RippleFlowRateNumber::new(d)?);
        }
        if crate::lamp_painting::can_paint(&d.sku) {
            for slot in 0..crate::lamp_painting::VIBRANT_SLOTS {
                entities.add(VibrantColorLight::for_device(d, state, slot)?);
            }
        }
        // The gradient setting changes what the parts cover. Lamps with zone
        // switches already got theirs above.
        if crate::lamp_parts::has_gradient_switch(&d.sku) && !d.supports_zone_toggles() {
            if let Some(switch) = CapabilitySwitch::unadvertised_gradient_toggle(d, state).await? {
                entities.add(switch);
            }
        }
    }

    // Lights for the zones themselves. Their frames only go out over LAN.
    // (`has_zone_light_entities` also decides which segment lights start disabled.)
    if d.has_zone_light_entities() {
        for zone in d.zone_lights() {
            entities.add(ZoneLight::for_device(d, state, zone)?);
        }
    }

    if let Some(info) = &d.http_device_info {
        for cap in &info.capabilities {
            match &cap.kind {
                DeviceCapabilityKind::Toggle | DeviceCapabilityKind::OnOff => {
                    entities.add(CapabilitySwitch::new(d, state, cap).await?);
                }
                DeviceCapabilityKind::MusicSetting
                    if cap.has_music_mode_options() && !d.avoid_platform_api() =>
                {
                    // Styles already ship as `Music: <name>` light effects; the
                    // only thing HA cannot reach is the sensitivity parameter.
                    //
                    // Gated on the same condition `device_set_scene` uses to
                    // pick the Platform branch. Devices we deliberately keep off
                    // the Platform API (the `with_broken_platform` quirks) take
                    // the LAN path, which cannot carry sensitivity — publishing
                    // the entity there would echo a value that never applies.
                    entities.add(MusicSensitivityNumber::new(d, state)?);
                    // Paired with the slider, under the same guard: HA cannot
                    // return a number to "unknown" on its own, so the button is
                    // the only way back to the Platform API default.
                    entities.add(ButtonConfig::clear_music_sensitivity_for_device(d)?);
                }

                // The HDMI input of a sync box. Its inputs also reach the light's
                // effect list, which says nothing about which one is chosen.
                DeviceCapabilityKind::Mode
                    if cap.instance.eq_ignore_ascii_case(HDMI_SOURCE_INSTANCE) =>
                {
                    if let Some(select) = HdmiSourceSelect::new(d, info, state) {
                        entities.add(select);
                    }
                }

                // The speed of a ceiling fan, which its fan entity sets as well. It
                // stays among the light's effects too, where automations may
                // already use it.
                DeviceCapabilityKind::Mode
                    if d.is_ceiling_fan() && cap.instance == FAN_SPEED_INSTANCE =>
                {
                    if let Some(select) = FanSpeedSelect::new(d, info, state) {
                        entities.add(select);
                    }
                }

                DeviceCapabilityKind::ColorSetting
                | DeviceCapabilityKind::SegmentColorSetting
                | DeviceCapabilityKind::MusicSetting
                | DeviceCapabilityKind::Mode
                | DeviceCapabilityKind::DynamicScene => {}

                DeviceCapabilityKind::Event => {
                    // Devices that publish events (eg: ice-maker-full,
                    // water-empty, presence) expose them via Govee's cloud
                    // MQTT broker; see service::platform_mqtt.
                    if let Some(event) = EventConfig::new(d, cap) {
                        entities.add(event);
                    }
                    if reads_probes(cap) {
                        entities.add(LeakSensor::new(d, state));
                    }
                }

                DeviceCapabilityKind::Range if cap.instance == "brightness" => {}
                DeviceCapabilityKind::Range if cap.instance == "humidity" => {}
                DeviceCapabilityKind::WorkMode => {
                    // Isolated, not propagated. `Fan::new` promises a device
                    // with unparseable work-mode metadata still gets its power
                    // switch, sensors and an on/off-only fan -- but that
                    // promise was hollow while this `?` aborted the whole
                    // device's enumeration two arms later, discarding the
                    // scratch list `enumerate_all_entites` had built.
                    //
                    // Same isolation the per-device loop already applies, one
                    // level down: one malformed capability costs its own
                    // entities, not the device's.
                    if let Err(err) = entities_for_work_mode(d, state, cap, entities).await {
                        log::error!(
                            "Skipping work-mode entities for {d}: {err:#}. The \
                             device keeps its other entities."
                        );
                    }
                }

                DeviceCapabilityKind::Property => {
                    entities.add(CapabilitySensor::new(d, state, cap).await?);
                }

                DeviceCapabilityKind::TemperatureSetting => {
                    entities.add(TargetTemperatureEntity::new(d, state, cap).await?);
                    if cap.struct_field_by_name(AUTO_STOP_FIELD).is_some() {
                        entities.add(AutoStopSwitch::new(d, state)?);
                    }
                }

                // movieMode is not supported yet; don't warn about it
                DeviceCapabilityKind::Other(ref s) if s == "devices.capabilities.movie_setting" => {
                }

                kind => {
                    log::warn!(
                        "Do something about {kind:?} {} for {d} {cap:?}",
                        cap.instance
                    );
                }
            }
        }
    }

    if let Some(segments) = d.supports_segmented_rgb() {
        for n in segments {
            entities.add(DeviceLight::for_device(d, state, Some(n)).await?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::platform_api::{DeviceParameters, HttpDeviceInfo};
    use crate::service::state::{SceneCatalogCache, State};
    use std::sync::Arc;

    const DEVICE_ID: &str = "AA:BB:CC:DD:EE:FF:11:22";

    fn music_mode_capability(instance: &str) -> DeviceCapability {
        let info = crate::platform_api::test::music_device();
        let mut capability = info
            .capability_by_instance("musicMode")
            .cloned()
            .expect("fixture has a usable musicMode capability");
        capability.instance = instance.to_string();
        capability
    }

    fn device_with_capabilities(sku: &str, capabilities: Vec<DeviceCapability>) -> ServiceDevice {
        let mut device = ServiceDevice::new(sku, DEVICE_ID);
        device.http_device_info = Some(HttpDeviceInfo {
            sku: sku.to_string(),
            device: DEVICE_ID.to_string(),
            device_name: "Test Light".to_string(),
            device_type: DeviceType::Light,
            capabilities,
        });
        device
    }

    /// Enumerates against a state that already holds an (empty) scene catalog
    /// for the device, so the light entity's effect list is served from cache
    /// and no test ever reaches out to the Govee API.
    async fn enumerate_for_device(device: &ServiceDevice) -> EntityList {
        let state: StateHandle = Arc::new(State::new());
        {
            let mut canonical = state.device_mut(&device.sku, &device.id).await;
            canonical.set_scene_catalog(SceneCatalogCache {
                platform_signature: None,
                categories: vec![],
            });
        }

        let mut entities = EntityList::new();
        enumerate_entities_for_device(device, &state, &mut entities)
            .await
            .expect("enumeration must not fail");
        entities
    }

    async fn entity_count(device: &ServiceDevice) -> usize {
        enumerate_for_device(device).await.len()
    }

    /// The H7124 purifier this feature was built for, with its `device_type`
    /// swapped so the same capability list can be enumerated as two different
    /// device kinds.
    fn h7124_as(device_type: DeviceType) -> ServiceDevice {
        #[derive(serde::Deserialize)]
        struct DeviceListFixture {
            data: Vec<HttpDeviceInfo>,
        }
        let resp: DeviceListFixture =
            crate::platform_api::from_json(include_str!("../../test-data/purifier-h7124.json"))
                .unwrap();
        let mut info = resp.data.into_iter().next().unwrap();
        info.device_type = device_type;
        info.device = DEVICE_ID.to_string();

        let mut device = ServiceDevice::new("H7124", DEVICE_ID);
        device.http_device_info = Some(info);
        device
    }

    /// Give the H7124 fixture a `workMode` capability that the parser rejects,
    /// while leaving every other capability identical for differential tests.
    fn h7124_with_malformed_work_mode(device_type: DeviceType) -> ServiceDevice {
        let mut device = h7124_as(device_type);
        let info = device
            .http_device_info
            .as_mut()
            .expect("H7124 fixture has Platform API metadata");
        let work_mode = info
            .capabilities
            .iter_mut()
            .find(|cap| cap.instance == "workMode")
            .expect("H7124 fixture has a workMode capability");
        *work_mode = DeviceCapability {
            kind: DeviceCapabilityKind::WorkMode,
            instance: "workMode".to_string(),
            parameters: Some(DeviceParameters::Struct { fields: vec![] }),
            alarm_type: None,
            event_state: None,
        };
        device
    }

    /// The capability a sync box (the H6604) lists for its HDMI inputs
    fn hdmi_source_capability() -> DeviceCapability {
        crate::platform_api::from_json(
            serde_json::json!({
                "type": "devices.capabilities.mode",
                "instance": "hdmiSource",
                "parameters": {
                    "dataType": "ENUM",
                    "options": [
                        {"name": "HDMI 1", "value": 1},
                        {"name": "HDMI 2", "value": 2},
                        {"name": "HDMI 3", "value": 3},
                        {"name": "HDMI 4", "value": 4}
                    ]
                }
            })
            .to_string(),
        )
        .unwrap()
    }

    /// A sync box gains exactly one entity for its HDMI inputs, and a device
    /// without them none
    #[tokio::test]
    async fn a_sync_box_gains_an_hdmi_input_select() {
        let without = entity_count(&device_with_capabilities("H9999", vec![])).await;
        let with = device_with_capabilities("H9999", vec![hdmi_source_capability()]);

        assert_eq!(entity_count(&with).await, without + 1);
        let entities = enumerate_for_device(&with).await;
        let id = crate::service::hass::topic_safe_id(&with);
        let wanted = format!("gv2mqtt-{id}-hdmiSource");
        assert!(
            entities.unique_ids().contains(&wanted.as_str()),
            "the select keeps one fixed unique id: {:?}",
            entities.unique_ids()
        );
    }

    /// A ceiling fan, which Govee lists as a light, gains a fan entity and
    /// keeps the switches and the select that automations may use
    #[tokio::test]
    async fn an_h1310_gains_a_fan_and_keeps_its_switches() {
        let info: HttpDeviceInfo = crate::platform_api::from_json(include_str!(
            "../../test-data/h1310_platform_metadata.json"
        ))
        .unwrap();
        let device = device_with_capabilities("H1310", info.capabilities);
        let entities = enumerate_for_device(&device).await;
        let id = crate::service::hass::topic_safe_id(&device);
        for name in ["fan", "fanToggle", "reverseAirflowToggle", "fanSpeedMode"] {
            let wanted = format!("gv2mqtt-{id}-{name}");
            let count = entities
                .unique_ids()
                .iter()
                .filter(|unique_id| **unique_id == wanted)
                .count();
            assert_eq!(count, 1, "{wanted} in {:?}", entities.unique_ids());
        }
    }

    /// Only the H6099 gains the screen sync select, with one fixed unique id
    #[tokio::test]
    async fn an_h6099_gains_a_screen_sync_select_and_other_models_none() {
        let other = device_with_capabilities("H9999", vec![]);
        let h6099 = device_with_capabilities("H6099", vec![]);

        assert_eq!(entity_count(&h6099).await, entity_count(&other).await + 1);
        let id = crate::service::hass::topic_safe_id(&h6099);
        let wanted = format!("gv2mqtt-{id}-screenSync");
        let entities = enumerate_for_device(&h6099).await;
        assert!(
            entities.unique_ids().contains(&wanted.as_str()),
            "the select keeps one fixed unique id: {:?}",
            entities.unique_ids()
        );
        let entities = enumerate_for_device(&other).await;
        assert!(
            !entities
                .unique_ids()
                .iter()
                .any(|unique_id| unique_id.ends_with("-screenSync")),
            "only the H6099 gets it"
        );
    }

    /// An `AirPurifier` gains exactly one entity over the same capabilities
    /// enumerated as a `Heater`: the fan.
    ///
    /// `Heater` is the comparison because it shares every other branch --
    /// both are non-`Light` (so both get a scene-mode select) and neither is a
    /// humidifier -- so the delta isolates the fan dispatch arm itself.
    ///
    /// This is the test that was missing: every other fan test calls
    /// `Fan::new` directly, so deleting the `DeviceType::Fan | AirPurifier`
    /// arm from `enumerate_entities_for_device` left the whole suite green
    /// while the feature was entirely unreachable in production.
    #[tokio::test]
    async fn an_air_purifier_gains_exactly_one_entity_the_fan() {
        let as_heater = entity_count(&h7124_as(DeviceType::Heater)).await;
        let as_purifier = entity_count(&h7124_as(DeviceType::AirPurifier)).await;

        assert_eq!(
            as_purifier,
            as_heater + 1,
            "an air purifier must gain the fan entity and nothing else \
             (heater: {as_heater}, purifier: {as_purifier})"
        );
    }

    /// Without the account nothing says which bars are lit
    #[tokio::test]
    async fn an_h6046_gains_two_bar_switches_with_the_account() {
        let mut lamp = ServiceDevice::new("H6046", DEVICE_ID);
        let id = crate::service::hass::topic_safe_id(&lamp);
        let switches = ["leftBar", "rightBar"].map(|bar| format!("gv2mqtt-{id}-{bar}"));
        let without = enumerate_for_device(&lamp).await;

        let entry: crate::undoc_api::DeviceEntry = crate::platform_api::from_json(
            r#"{
                "attributesId": 0,
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "deviceExt": {
                    "deviceSettings": "{\"topic\":\"GA/test-h6046\"}",
                    "extResources": "{}",
                    "lastDeviceData": "{}"
                },
                "deviceName": "Bars",
                "goodsType": 0,
                "groupId": 0,
                "sku": "H6046",
                "spec": "",
                "supportScene": 0,
                "versionHard": "1.0",
                "versionSoft": "1.0"
            }"#,
        )
        .unwrap();
        lamp.set_undoc_device_info(entry, None);
        let with = enumerate_for_device(&lamp).await;
        for switch in &switches {
            assert!(!without.unique_ids().contains(&switch.as_str()));
            assert!(with.unique_ids().contains(&switch.as_str()));
        }
    }

    /// The lights of its panel are switched through the Govee account alone
    #[tokio::test]
    async fn an_h7124_gains_a_display_switch_with_the_account() {
        let mut purifier = h7124_as(DeviceType::AirPurifier);
        let display = format!(
            "gv2mqtt-{}-displayToggle",
            crate::service::hass::topic_safe_id(&purifier)
        );
        let without = enumerate_for_device(&purifier).await;
        assert!(!without.unique_ids().contains(&display.as_str()));

        let entry: crate::undoc_api::DeviceEntry = crate::platform_api::from_json(
            r#"{
                "attributesId": 0,
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "deviceExt": {
                    "deviceSettings": "{\"topic\":\"GA/test-h7124\"}",
                    "extResources": "{}",
                    "lastDeviceData": "{}"
                },
                "deviceName": "Purifier",
                "goodsType": 0,
                "groupId": 0,
                "sku": "H7124",
                "spec": "",
                "supportScene": 0,
                "versionHard": "1.0",
                "versionSoft": "1.0"
            }"#,
        )
        .unwrap();
        purifier.set_undoc_device_info(entry, None);
        let with = enumerate_for_device(&purifier).await;
        assert!(with.unique_ids().contains(&display.as_str()));
        assert_eq!(with.len(), without.len() + 1);
    }

    /// `DeviceType::Fan` takes the same arm. Asserted separately because the
    /// match covers two variants and a typo could drop either one.
    #[tokio::test]
    async fn a_fan_device_type_also_gains_the_fan_entity() {
        let as_heater = entity_count(&h7124_as(DeviceType::Heater)).await;
        let as_fan = entity_count(&h7124_as(DeviceType::Fan)).await;

        assert_eq!(as_fan, as_heater + 1);
    }

    /// The fan is additive. A purifier keeps the power switch, work-mode
    /// entities and scene select it had before, so existing automations that
    /// reference them keep working (upstream wez/govee2mqtt#283).
    #[tokio::test]
    async fn the_fan_is_additive_and_removes_nothing() {
        // The sibling test already pins the purifier-vs-heater delta. Asserting
        // it again here would make this test a duplicate, and a duplicate of a
        // DIFFERENTIAL check cannot see a regression that removes an entity
        // from BOTH device types -- which nearly every enumeration branch is,
        // since most are device-type independent.
        //
        // So this one keeps an absolute count instead. It is brittle by
        // design: it must be updated deliberately when the H7124's entity set
        // legitimately changes, which is the point.
        let as_purifier = entity_count(&h7124_as(DeviceType::AirPurifier)).await;

        assert_eq!(
            as_purifier, 16,
            "the H7124 publishes a fixed set from powerSwitch, workMode, \
             nightlightToggle, brightness, colorRgb, nightlightScene, \
             filterLifeTime and airQuality, plus the fan. A change here means \
             an entity appeared or vanished -- confirm which before updating \
             this number.\n\
             \n\
             The same device on real hardware publishes 17: `entity_count` \
             seeds an EMPTY scene catalog, so `SceneModeSelect` returns None \
             here and `select.<device>_mode_scene` is the one entity a live \
             run has and this test does not. Verified against an H7124 via \
             scripts/live_mqtt.py."
        );
    }

    /// A work-mode capability that cannot be parsed costs its own entities and
    /// nothing else.
    ///
    /// `Fan::new` promises a device with unusable work-mode metadata still gets
    /// its power switch, sensors and an on/off-only fan. That promise was
    /// hollow: `entities_for_work_mode(..)?` two arms later aborted the whole
    /// device, and `enumerate_all_entites` discarded the scratch list. Found by
    /// Copilot on PR #56.
    #[tokio::test]
    async fn a_malformed_work_mode_does_not_cost_the_device_its_other_entities() {
        let as_heater = entity_count(&h7124_with_malformed_work_mode(DeviceType::Heater)).await;
        let as_purifier =
            entity_count(&h7124_with_malformed_work_mode(DeviceType::AirPurifier)).await;

        assert_eq!(
            as_purifier,
            as_heater + 1,
            "the malformed capability must cost only its own work-mode entities; \
             the purifier must retain the same non-fan baseline plus its \
             on/off-only fan (heater: {as_heater}, purifier: {as_purifier})"
        );
    }

    /// A Platform-API device that advertises `musicMode` gains exactly two
    /// extra entities: the sensitivity slider and the button that clears it.
    /// They ship together on purpose, because Home Assistant cannot return a
    /// number entity to "unknown" on its own. Measured as a delta against the
    /// same device without the capability, so unrelated entity additions to
    /// the enumerator do not make this test lie.
    #[tokio::test]
    async fn music_mode_capability_publishes_the_sensitivity_slider() {
        // H9999 is deliberately absent from the quirk table: no quirk means
        // no rgb/brightness inference, so only the capability list matters.
        let without = entity_count(&device_with_capabilities("H9999", vec![])).await;
        let with = entity_count(&device_with_capabilities(
            "H9999",
            // Platform responses are not guaranteed to preserve casing; the
            // production match is deliberately case-insensitive.
            vec![music_mode_capability("MusicMode")],
        ))
        .await;

        assert_eq!(
            with,
            without + 2,
            "musicMode must add the Music Sensitivity number and its clear button"
        );
    }

    /// The arm is guarded on the instance name, not just the capability kind.
    /// Other `MusicSetting` instances must keep falling through to the
    /// deliberate no-op arm rather than publishing a slider that maps to
    /// nothing (or hitting the `kind => warn` catch-all).
    #[tokio::test]
    async fn other_music_setting_instances_publish_nothing() {
        let without = entity_count(&device_with_capabilities("H9999", vec![])).await;
        let with = entity_count(&device_with_capabilities(
            "H9999",
            vec![music_mode_capability("musicScene")],
        ))
        .await;

        assert_eq!(with, without, "only the musicMode instance is actionable");
    }

    #[tokio::test]
    async fn unusable_music_mode_metadata_does_not_publish_the_slider() {
        let without = entity_count(&device_with_capabilities("H9999", vec![])).await;

        let mut missing_parameters = music_mode_capability("musicMode");
        missing_parameters.parameters = None;

        let mut empty_options = music_mode_capability("musicMode");
        let Some(DeviceParameters::Struct { fields }) = &mut empty_options.parameters else {
            panic!("fixture musicMode parameters must be a struct");
        };
        let field = fields
            .iter_mut()
            .find(|field| field.field_name == "musicMode")
            .expect("fixture has the musicMode field");
        let DeviceParameters::Enum { options } = &mut field.field_type else {
            panic!("fixture musicMode field must be an enum");
        };
        options.clear();

        let mut non_numeric_options = music_mode_capability("musicMode");
        let Some(DeviceParameters::Struct { fields }) = &mut non_numeric_options.parameters else {
            panic!("fixture musicMode parameters must be a struct");
        };
        let field = fields
            .iter_mut()
            .find(|field| field.field_name == "musicMode")
            .expect("fixture has the musicMode field");
        let DeviceParameters::Enum { options } = &mut field.field_type else {
            panic!("fixture musicMode field must be an enum");
        };
        for option in options {
            option.value = serde_json::json!("not-a-numeric-mode");
        }

        for capability in [missing_parameters, empty_options, non_numeric_options] {
            let with = entity_count(&device_with_capabilities("H9999", vec![capability])).await;
            assert_eq!(
                with, without,
                "a capability with no selectable styles must not add a dead slider"
            );
        }
    }

    /// Devices quirked off the Platform API take the LAN scene path, which
    /// cannot carry sensitivity. Publishing the slider there would echo a
    /// value that never reaches the device. H6141 is `with_broken_platform`.
    #[tokio::test]
    async fn broken_platform_quirks_do_not_publish_the_slider() {
        let quirked = device_with_capabilities("H6141", vec![music_mode_capability("musicMode")]);
        assert!(
            quirked.avoid_platform_api(),
            "H6141 must still be quirked off the Platform API, or this test \
             is guarding nothing"
        );

        let without = entity_count(&device_with_capabilities("H6141", vec![])).await;
        let with = entity_count(&quirked).await;

        assert_eq!(
            with, without,
            "a LAN-only device must not get a sensitivity slider"
        );
    }

    /// A malformed Platform API response (empty capability instance name)
    /// must fail enumeration loud through the real call graph -- not just
    /// `command_routes`'s own synthetic unit tests -- rather than let
    /// `instantiate_route` build a truncated command topic (`.../command/`)
    /// that no registered route pattern, and therefore no `hass.rs`
    /// subscription, would ever match.
    #[tokio::test]
    async fn a_capability_with_an_empty_instance_name_fails_enumeration() {
        let device = device_with_capabilities(
            "H9999",
            vec![DeviceCapability {
                kind: DeviceCapabilityKind::Toggle,
                instance: String::new(),
                parameters: None,
                alarm_type: None,
                event_state: None,
            }],
        );
        let state: StateHandle = Arc::new(State::new());
        {
            let mut canonical = state.device_mut(&device.sku, &device.id).await;
            canonical.set_scene_catalog(SceneCatalogCache {
                platform_signature: None,
                categories: vec![],
            });
        }

        let mut entities = EntityList::new();
        let error = enumerate_entities_for_device(&device, &state, &mut entities)
            .await
            .expect_err(
                "an empty capability instance must not silently advertise a malformed topic",
            );
        assert!(
            error.to_string().contains("empty parameter 'instance'"),
            "unexpected error: {error:#}"
        );
    }

    /// `enumerate_all_entites` must isolate one device's enumeration failure
    /// instead of propagating it with `?`: previously, the malformed device
    /// below would abort the whole batch and `enumerate_all_entites` would
    /// return `Err`, taking every other device's entities down with it (and,
    /// through `run_mqtt_loop`, the whole bridge process).
    #[tokio::test]
    async fn one_devices_malformed_capability_does_not_abort_the_rest() {
        let state: StateHandle = Arc::new(State::new());

        const GOOD_ID: &str = "AA:BB:CC:DD:EE:01";
        const BAD_ID: &str = "AA:BB:CC:DD:EE:02";

        {
            let mut good = state.device_mut("H9999", GOOD_ID).await;
            good.http_device_info = Some(HttpDeviceInfo {
                sku: "H9999".to_string(),
                device: GOOD_ID.to_string(),
                device_name: "Good Light".to_string(),
                device_type: DeviceType::Light,
                capabilities: vec![],
            });
            good.set_scene_catalog(SceneCatalogCache {
                platform_signature: None,
                categories: vec![],
            });
        }
        {
            let mut bad = state.device_mut("H9999", BAD_ID).await;
            bad.http_device_info = Some(HttpDeviceInfo {
                sku: "H9999".to_string(),
                device: BAD_ID.to_string(),
                device_name: "Bad Light".to_string(),
                device_type: DeviceType::Light,
                capabilities: vec![DeviceCapability {
                    kind: DeviceCapabilityKind::Toggle,
                    instance: String::new(),
                    parameters: None,
                    alarm_type: None,
                    event_state: None,
                }],
            });
            bad.set_scene_catalog(SceneCatalogCache {
                platform_signature: None,
                categories: vec![],
            });
        }

        let entities = enumerate_all_entites(&state)
            .await
            .expect("one device's malformed capability must not abort the whole batch");

        // Exact count, not just a lower bound: 2 unconditional global
        // entities (version diagnostic + purge-caches button) plus 2
        // unconditional per-device entities for the well-formed device
        // (status diagnostic + request-platform-data button). The malformed
        // device contributes exactly zero -- `enumerate_all_entites` merges
        // a device's entities in only after that device's enumeration fully
        // succeeds, so its partial progress (the two entities added before
        // its Toggle capability failed) is discarded, not published. This
        // holds regardless of `state.devices()` iteration order.
        assert_eq!(
            entities.len(),
            4,
            "the well-formed device's entities must register and the malformed \
             device must contribute none (no partial entity set): got {} entities",
            entities.len()
        );
    }

    /// The experimental part lights are added to the three tried models when
    /// they are on the LAN, and change nothing else
    #[tokio::test]
    async fn lamp_parts_only_add_to_the_tried_models() {
        let ids = |sku: &'static str, lan: bool| async move {
            let mut device = ServiceDevice::new(sku, DEVICE_ID);
            if lan {
                device.set_lan_device(crate::lan_api::LanDevice {
                    ip: "127.0.0.1".parse().unwrap(),
                    device: DEVICE_ID.to_string(),
                    sku: sku.to_string(),
                    ble_version_hard: String::new(),
                    ble_version_soft: String::new(),
                    wifi_version_hard: String::new(),
                    wifi_version_soft: String::new(),
                });
            }
            let entities = enumerate_for_device(&device).await;
            let ids = entities.unique_ids();
            ids.iter().filter(|id| id.contains("-part-")).count()
        };

        assert_eq!(ids("H60B0", true).await, 3);
        assert_eq!(ids("H16B0", true).await, 20);
        assert_eq!(ids("H7025", true).await, 15);
        assert_eq!(ids("H60B0", false).await, 0);
        assert_eq!(ids("H6062", true).await, 0);
        assert_eq!(ids("H2800", true).await, 0);
    }

    /// Only the H60B0 has a ripple flow rate, and only over LAN
    #[tokio::test]
    async fn ripple_flow_rate_for_the_h60b0() {
        let count = |sku: &'static str, lan: bool| async move {
            let mut device = ServiceDevice::new(sku, DEVICE_ID);
            if lan {
                device.set_lan_device(crate::lan_api::LanDevice {
                    ip: "127.0.0.1".parse().unwrap(),
                    device: DEVICE_ID.to_string(),
                    sku: sku.to_string(),
                    ble_version_hard: String::new(),
                    ble_version_soft: String::new(),
                    wifi_version_hard: String::new(),
                    wifi_version_soft: String::new(),
                });
            }
            let entities = enumerate_for_device(&device).await;
            let ids = entities.unique_ids();
            ids.iter()
                .filter(|id| id.ends_with("-ripple-flow-rate"))
                .count()
        };

        assert_eq!(count("H60B0", true).await, 1);
        assert_eq!(count("H60B0", false).await, 0);
        assert_eq!(count("H16B0", true).await, 0);
        assert_eq!(count("H7025", true).await, 0);
    }

    /// Only the H16B0 gets the colours of the Vibrant effect, over LAN
    #[tokio::test]
    async fn vibrant_colours_for_the_h16b0() {
        let count = |sku: &'static str, lan: bool| async move {
            let mut device = ServiceDevice::new(sku, DEVICE_ID);
            if lan {
                device.set_lan_device(crate::lan_api::LanDevice {
                    ip: "127.0.0.1".parse().unwrap(),
                    device: DEVICE_ID.to_string(),
                    sku: sku.to_string(),
                    ble_version_hard: String::new(),
                    ble_version_soft: String::new(),
                    wifi_version_hard: String::new(),
                    wifi_version_soft: String::new(),
                });
            }
            let entities = enumerate_for_device(&device).await;
            let ids = entities.unique_ids();
            ids.iter()
                .filter(|id| id.contains("-vibrant-color-"))
                .count()
        };

        assert_eq!(count("H16B0", true).await, 5);
        assert_eq!(count("H16B0", false).await, 0);
        assert_eq!(count("H60B0", true).await, 0);
        assert_eq!(count("H7025", true).await, 0);
    }

    /// The H16B0 gets the gradient switch alone, over LAN only; the H2800
    /// keeps the one that comes with its zone switches
    #[tokio::test]
    async fn gradient_switch_for_the_h16b0() {
        let count = |sku: &'static str, lan: bool| async move {
            let mut device = ServiceDevice::new(sku, DEVICE_ID);
            if lan {
                device.set_lan_device(crate::lan_api::LanDevice {
                    ip: "127.0.0.1".parse().unwrap(),
                    device: DEVICE_ID.to_string(),
                    sku: sku.to_string(),
                    ble_version_hard: String::new(),
                    ble_version_soft: String::new(),
                    wifi_version_hard: String::new(),
                    wifi_version_soft: String::new(),
                });
            }
            let entities = enumerate_for_device(&device).await;
            let ids = entities.unique_ids();
            ids.iter()
                .filter(|id| id.ends_with("-gradientToggle"))
                .count()
        };

        assert_eq!(count("H16B0", true).await, 1);
        assert_eq!(count("H16B0", false).await, 0);
        assert_eq!(count("H60B0", true).await, 0);
        assert_eq!(count("H7025", true).await, 0);
        assert_eq!(count("H2800", true).await, 1);
    }

    #[tokio::test]
    async fn h2800_enumerates_16_segments_and_toggles_without_duplicates() {
        let mut lan_only = ServiceDevice::new("H2800", DEVICE_ID);
        lan_only.set_lan_device(crate::lan_api::LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: DEVICE_ID.to_string(),
            sku: "H2800".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });

        assert_eq!(lan_only.supports_segmented_rgb(), Some(0..16));
        assert_eq!(lan_only.get_color_temperature_range(), Some((2700, 6500)));

        let id = crate::service::hass::topic_safe_id(&lan_only);
        let zone_and_gradient_ids: Vec<String> = crate::ble::ZoneToggle::ALL
            .iter()
            .map(|zone| zone.instance())
            .chain(std::iter::once(crate::ble::GRADIENT_TOGGLE_INSTANCE))
            .map(|suffix| format!("gv2mqtt-{id}-{suffix}"))
            .collect();
        let lan_safe_config_ids: Vec<String> = ["power-memory", "brightness-pref", "onetap-adjust"]
            .iter()
            .map(|suffix| format!("gv2mqtt-{id}-{suffix}"))
            .collect();
        let readback_config_ids: Vec<String> = [
            "buttonIndicator",
            "motionMode",
            "motion-distance",
            "motion-timeout",
        ]
        .iter()
        .map(|suffix| format!("gv2mqtt-{id}-{suffix}"))
        .collect();

        let lan_entities = enumerate_for_device(&lan_only).await;
        // 1 status + 1 request-platform-data + 3 scene (next/prev/info) + 1 main light
        // + 4 synthetic switches (ambient/wall_wash/desk/gradient)
        // + 3 LAN-safe config entities (power-memory, brightness-pref, onetap-adjust;
        //   button-indicator and the 3 radar entities require AWS IoT for readback)
        // + 16 segment lights
        // + 3 zone lights = 32
        assert_eq!(lan_entities.len(), 32);
        let lan_ids: std::collections::BTreeSet<&str> =
            lan_entities.unique_ids().into_iter().collect();
        assert_eq!(lan_ids.len(), lan_entities.len());
        assert!(lan_ids.contains(format!("gv2mqtt-{id}").as_str()));
        for seg in 0..16 {
            assert!(
                lan_ids.contains(format!("gv2mqtt-{id}-{seg}").as_str()),
                "missing segment {seg} unique_id"
            );
        }
        for uid in zone_and_gradient_ids
            .iter()
            .chain(lan_safe_config_ids.iter())
        {
            assert!(lan_ids.contains(uid.as_str()), "missing LAN entity {uid}");
        }
        for uid in &readback_config_ids {
            assert!(
                !lan_ids.contains(uid.as_str()),
                "LAN-only H2800 must not advertise {uid} without IoT readback"
            );
        }
        for slug in ["ambient", "wall", "desk"] {
            assert!(
                lan_ids.contains(format!("gv2mqtt-{id}-zone-{slug}").as_str()),
                "missing {slug} zone light"
            );
        }

        // When Platform API also advertises the same 4 toggles plus powerSwitch,
        // only powerSwitch is added — the 4 zone/gradient toggles must not be duplicated.
        let mut with_platform = device_with_capabilities(
            "H2800",
            vec![
                DeviceCapability::synthetic_toggle("powerSwitch"),
                DeviceCapability::synthetic_toggle("ambientLightToggle"),
                DeviceCapability::synthetic_toggle("wallWashingLightToggle"),
                DeviceCapability::synthetic_toggle("deskLightToggle"),
                DeviceCapability::synthetic_toggle("gradientToggle"),
            ],
        );
        with_platform.lan_device = lan_only.lan_device.clone();

        let with_platform_entities = enumerate_for_device(&with_platform).await;
        assert_eq!(with_platform_entities.len(), lan_entities.len() + 1);
        let with_platform_ids = with_platform_entities.unique_ids();
        let unique_count = with_platform_ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        assert_eq!(
            unique_count,
            with_platform_ids.len(),
            "combined LAN+Platform enumeration must not emit duplicate unique_ids"
        );
        assert!(with_platform_ids.contains(&format!("gv2mqtt-{id}-powerSwitch").as_str()));

        // Platform-only H2800 (no LAN device and no IoT topic) must NOT advertise
        // the 7 ptReal-only config entities (which would fail on every write).
        // Without LAN or a SegmentColorSetting capability:
        // 1 status + 1 request-platform-data + 3 scene + 1 main light + 5 toggles = 11.
        let platform_only = device_with_capabilities(
            "H2800",
            vec![
                DeviceCapability::synthetic_toggle("powerSwitch"),
                DeviceCapability::synthetic_toggle("ambientLightToggle"),
                DeviceCapability::synthetic_toggle("wallWashingLightToggle"),
                DeviceCapability::synthetic_toggle("deskLightToggle"),
                DeviceCapability::synthetic_toggle("gradientToggle"),
            ],
        );
        let platform_only_entities = enumerate_for_device(&platform_only).await;
        assert_eq!(
            platform_only_entities.len(),
            11,
            "Platform-only H2800 should omit the 7 ptReal-only hardware settings entities"
        );
        let platform_only_ids: std::collections::BTreeSet<&str> =
            platform_only_entities.unique_ids().into_iter().collect();
        for uid in lan_safe_config_ids.iter().chain(readback_config_ids.iter()) {
            assert!(
                !platform_only_ids.contains(uid.as_str()),
                "Platform-only H2800 must not advertise {uid}"
            );
        }

        // IoT-only H2800 (no LAN device, but valid undoc IoT topic) DOES expose
        // the 4 synthetic toggles and 7 hardware settings entities:
        // 1 status + 1 request-platform-data + 3 scene + 1 main light
        // + 4 synthetic switches + 7 H2800 config entities = 17.
        let mut iot_only = ServiceDevice::new("H2800", DEVICE_ID);
        let undoc_entry: crate::undoc_api::DeviceEntry = crate::platform_api::from_json(
            r#"{
                "attributesId": 0,
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "deviceExt": {
                    "deviceSettings": "{\"topic\":\"GA/test-h2800\"}",
                    "extResources": "{}",
                    "lastDeviceData": "{}"
                },
                "deviceName": "Monitor Light Bar",
                "goodsType": 0,
                "groupId": 0,
                "sku": "H2800",
                "spec": "",
                "supportScene": 0,
                "versionHard": "1.0",
                "versionSoft": "1.0"
            }"#,
        )
        .unwrap();
        iot_only.set_undoc_device_info(undoc_entry, None);
        let iot_only_entities = enumerate_for_device(&iot_only).await;
        assert_eq!(
            iot_only_entities.len(),
            17,
            "IoT-only H2800 should advertise the 4 synthetic toggles and 7 hardware settings entities"
        );
        let iot_only_ids: std::collections::BTreeSet<&str> =
            iot_only_entities.unique_ids().into_iter().collect();
        for uid in zone_and_gradient_ids
            .iter()
            .chain(lan_safe_config_ids.iter())
            .chain(readback_config_ids.iter())
        {
            assert!(
                iot_only_ids.contains(uid.as_str()),
                "IoT-only H2800 should advertise {uid}"
            );
        }
        assert!(
            iot_only_ids.iter().all(|uid| !uid.contains("-zone-")),
            "zone lights are LAN-only"
        );

        // An unrelated LAN light must not receive any zone/gradient entities.
        let other = device_with_capabilities("H9999", vec![]);
        assert_eq!(entity_count(&other).await, 2);
    }
}
