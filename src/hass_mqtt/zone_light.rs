//! The zone lights of a device, as its quirk table lists them (the H2800's
//! Ambient, Wall and Desk): planning and state (pure logic), then the Home
//! Assistant entity and its command handler.

use crate::ble::{
    encode_group_brightness, encode_group_rgb, encode_group_white, Base64HexBytes,
    SetElementToggle, ZoneToggle,
};
use crate::hass_mqtt::base::{Device, EntityConfig, Origin};
use crate::hass_mqtt::command_routes::{instantiate_route, LIGHT_ZONE_COMMAND_ROUTE};
use crate::hass_mqtt::instance::EntityInstance;
use crate::hass_mqtt::light::LightConfig;
use crate::lan_api::DeviceColor;
use crate::service::device::Device as ServiceDevice;
use crate::service::hass::{availability_topic, light_zone_state_topic, topic_safe_id, HassClient};
use crate::service::quirks::{ZoneLightKind, ZoneLightSpec};
use crate::service::state::StateHandle;
use anyhow::{bail, Context};
use async_trait::async_trait;
use mosquitto_rs::router::{Params, Payload, State};
use serde_json::{json, Value};
use std::time::Duration;

/// How long after a white zone change a scene that it ended is started
/// again. The lamp needs a moment to settle after the change.
pub const ZONE_SCENE_RESTORE_DELAY: Duration = Duration::from_secs(1);

/// The scene to start again after this command, if any. Only a change to a
/// white zone qualifies: a scene does not animate it, so the change is not
/// meant to replace the scene, but the lamp ends the scene all the same. A
/// colour zone change is the user replacing the scene. `pending` is a restore
/// already waiting, from an earlier command inside the delay, when the scene
/// is already cleared.
pub fn scene_to_restore(
    zone: &ZoneLightSpec,
    plan: &ZoneLightPlan,
    active: Option<&str>,
    pending: Option<&str>,
) -> Option<String> {
    if !matches!(zone.kind, ZoneLightKind::White { .. }) {
        return None;
    }
    let scene = if plan.ends_scene() {
        active.or(pending)
    } else {
        // Switching the white zone on or off leaves a running scene alone, and
        // must not give up a restart that is already waiting either
        match active {
            Some(_) => None,
            None => pending,
        }
    };
    // A music style is restarted too, where it goes over LAN (the caller
    // checks the device)
    scene.map(str::to_string)
}

/// The JSON payload Home Assistant sends to a zone light.
#[derive(serde::Deserialize, Debug)]
pub struct ZoneLightCommand {
    pub state: String,
    pub brightness: Option<u8>,
    pub color: Option<DeviceColor>,
    pub color_temp: Option<u32>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ZoneLightPlan {
    /// The lamp is known to be off: the zone-on frame turns it on with only
    /// this zone lit, so the device's other zones are recorded as off afterwards
    pub wakes_lamp: bool,
    pub toggles: Vec<(ZoneToggle, bool)>,
    pub rgb: Option<(u8, u8, u8)>,
    pub kelvin: Option<u32>,
    pub brightness: Option<u8>,
}

impl ZoneLightPlan {
    /// Whether a colour, white or brightness frame is sent, which ends a scene
    pub fn ends_scene(&self) -> bool {
        self.rgb.is_some() || self.kelvin.is_some() || self.brightness.is_some()
    }

    /// Base64 frames in sending order: toggles, colour or white, brightness
    pub fn frames(&self, sku: &str, zone: &ZoneLightSpec) -> anyhow::Result<Vec<String>> {
        let positions: Vec<u32> = zone.positions().collect();
        let mut frames = vec![];
        for (toggle_zone, on) in &self.toggles {
            let toggle = SetElementToggle {
                element: toggle_zone.element_index(),
                on: *on,
            };
            frames.extend(Base64HexBytes::encode_for_sku(sku, &toggle)?.base64());
        }
        if let Some((r, g, b)) = self.rgb {
            frames.extend(encode_group_rgb(&positions, r, g, b)?.base64());
        } else if let Some(kelvin) = self.kelvin {
            frames.extend(encode_group_white(&positions, kelvin)?.base64());
        }
        if let Some(percent) = self.brightness {
            frames.extend(encode_group_brightness(&positions, percent)?.base64());
        }
        Ok(frames)
    }
}

/// Turns a Home Assistant command into the frames to send. `lamp_on` is
/// `None` when it is not known, which is treated as on. `zone_on` decides
/// nothing: the zone-on frame is sent whatever the recorded state says.
pub fn plan_zone_light_command(
    zone: &ZoneLightSpec,
    command: &ZoneLightCommand,
    lamp_on: Option<bool>,
    _zone_on: Option<bool>,
) -> anyhow::Result<ZoneLightPlan> {
    let lamp_off = lamp_on == Some(false);
    match command.state.as_str() {
        "OFF" => {
            if lamp_off {
                // The frame could wake a lamp that is off
                return Ok(ZoneLightPlan::default());
            }
            Ok(ZoneLightPlan {
                toggles: vec![(zone.toggle, false)],
                ..Default::default()
            })
        }
        "ON" => {
            let mut plan = ZoneLightPlan {
                wakes_lamp: lamp_off,
                toggles: vec![(zone.toggle, true)],
                brightness: command.brightness.map(|b| b.clamp(1, 100)),
                ..Default::default()
            };
            match zone.kind {
                ZoneLightKind::White {
                    min_kelvin,
                    max_kelvin,
                    ..
                } => {
                    plan.kelvin = command.color_temp.map(|k| k.clamp(min_kelvin, max_kelvin));
                }
                ZoneLightKind::Rgb => {
                    plan.rgb = command.color.map(|c| (c.r, c.g, c.b));
                }
            }
            Ok(plan)
        }
        other => bail!("unsupported zone light state {other:?}"),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ZoneLightState {
    pub on: bool,
    pub brightness: Option<u8>,
    pub rgb: Option<(u8, u8, u8)>,
    pub kelvin: Option<u32>,
}

/// `None` when the zone's on/off state or the lamp's power state is unknown
pub fn zone_light_state(
    device: &ServiceDevice,
    zone: &ZoneLightSpec,
    lamp_on: Option<bool>,
) -> Option<ZoneLightState> {
    let zone_on = device.zone_state.get(zone.toggle)?;
    let lamp_on = lamp_on?;
    let colors: Vec<_> = zone
        .positions()
        .filter_map(|position| device.segment_color(position))
        .collect();
    let (rgb, kelvin) = match zone.kind {
        ZoneLightKind::White { .. } => (None, device.zone_kelvin(zone.slug)),
        ZoneLightKind::Rgb => (colors.first().map(|c| (c.r, c.g, c.b)), None),
    };
    Some(ZoneLightState {
        on: zone_on && lamp_on,
        brightness: colors.iter().map(|c| c.brightness).max(),
        rgb,
        kelvin,
    })
}

pub fn zone_light_state_json(state: &ZoneLightState) -> Value {
    if !state.on {
        return json!({"state": "OFF"});
    }
    let mut value = json!({"state": "ON"});
    if let Some(brightness) = state.brightness {
        value["brightness"] = json!(brightness);
    }
    if let Some((r, g, b)) = state.rgb {
        value["color_mode"] = json!("rgb");
        value["color"] = json!({"r": r, "g": g, "b": b});
    } else if let Some(kelvin) = state.kelvin {
        value["color_mode"] = json!("color_temp");
        value["color_temp"] = json!(kelvin);
    }
    value
}

#[derive(Clone)]
pub struct ZoneLight {
    light: LightConfig,
    device_id: String,
    zone: &'static ZoneLightSpec,
    state: StateHandle,
}

impl ZoneLight {
    pub fn for_device(
        device: &ServiceDevice,
        state: &StateHandle,
        zone: &'static ZoneLightSpec,
    ) -> anyhow::Result<Self> {
        let id = topic_safe_id(device);
        let slug = zone.slug;
        let (color_mode, min_kelvin, max_kelvin) = match zone.kind {
            ZoneLightKind::Rgb => ("rgb", None, None),
            ZoneLightKind::White {
                min_kelvin,
                max_kelvin,
                ..
            } => ("color_temp", Some(min_kelvin), Some(max_kelvin)),
        };
        Ok(Self {
            light: LightConfig {
                base: EntityConfig {
                    availability_topic: availability_topic(),
                    name: Some(zone.name.to_string()),
                    device_class: None,
                    origin: Origin::default(),
                    device: Device::for_device(device),
                    unique_id: format!("gv2mqtt-{id}-zone-{slug}"),
                    entity_category: None,
                    icon: None,
                },
                schema: "json".to_string(),
                command_topic: instantiate_route(
                    LIGHT_ZONE_COMMAND_ROUTE,
                    &[("id", &id), ("zone", slug)],
                )?,
                state_topic: light_zone_state_topic(device, slug),
                optimistic: false,
                supported_color_modes: vec![color_mode.to_string()],
                brightness: true,
                brightness_scale: 100,
                icon: None,
                effect: false,
                effect_list: vec![],
                color_temp_kelvin: true,
                min_kelvin,
                max_kelvin,
                payload_available: "online".to_string(),
                enabled_by_default: None,
            },
            device_id: device.id.to_string(),
            zone,
            state: state.clone(),
        })
    }
}

#[async_trait]
impl EntityInstance for ZoneLight {
    async fn publish_config(&self, state: &StateHandle, client: &HassClient) -> anyhow::Result<()> {
        self.light.publish(state, client).await
    }

    #[cfg(test)]
    fn unique_id(&self) -> &str {
        &self.light.base.unique_id
    }

    async fn notify_state(&self, client: &HassClient) -> anyhow::Result<()> {
        let Some(device) = self.state.device_by_id(&self.device_id).await else {
            return Ok(());
        };
        let lamp_on = device.device_state().map(|s| s.on);
        // Nothing is published while the state is unknown
        let Some(zone_state) = zone_light_state(&device, self.zone, lamp_on) else {
            return Ok(());
        };
        client
            .publish_obj(&self.light.state_topic, &zone_light_state_json(&zone_state))
            .await
    }
}

#[derive(serde::Deserialize)]
pub struct IdAndZone {
    id: String,
    zone: String,
}

/// Home Assistant is sending a command to one zone light
pub async fn mqtt_zone_light_command(
    Payload(payload): Payload<String>,
    Params(IdAndZone { id, zone }): Params<IdAndZone>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    // Holds the device permit until this function returns
    let coordinator = state.resolve_device_for_control_without_poll(&id).await?;
    // The coordinator's copy was taken before the permit was granted, and a
    // command ahead of this one may have changed the device since. Plan from
    // a fresh read.
    let device = state
        .device_by_id(&coordinator.id)
        .await
        .ok_or_else(|| anyhow::anyhow!("device '{id}' not found"))?;
    if !device.supports_zone_lights() {
        bail!("{device} has no zone lights");
    }
    let Some(zone_spec) = device.zone_light(&zone) else {
        bail!("unknown zone '{zone}' for {id}");
    };

    let command: ZoneLightCommand = crate::platform_api::from_json(&payload)
        .with_context(|| format!("zone light command for {device}"))?;
    log::info!("Command for {device} zone {zone}: {payload}");
    let plan = plan_zone_light_command(
        zone_spec,
        &command,
        device.device_state().map(|s| s.on),
        device.zone_state.get(zone_spec.toggle),
    )?;
    let restore = scene_to_restore(
        zone_spec,
        &plan,
        device.active_scene_name(),
        device.pending_scene_restore(ZONE_SCENE_RESTORE_DELAY),
    )
    // Only a music style this device switches to over LAN can be restarted
    .filter(|name| !name.starts_with("Music: ") || device.direct_music_style(name).is_some());
    state
        .device_send_zone_light(&device, zone_spec, &plan)
        .await?;

    // The lamp does not say what it now shows, so ask it, after the last of
    // a burst of changes
    let count = {
        let mut canonical = state.device_mut(&device.sku, &device.id).await;
        if let Some(scene) = &restore {
            canonical.set_pending_scene_restore(scene, coordinator.generation());
        }
        canonical.note_mode_change()
    };
    if restore.is_some() {
        state.restore_scene_after_zone_change(&device.id, coordinator.generation());
    }
    if let Err(err) = state.notify_of_state_change(&device.id).await {
        log::warn!("Publishing the state of {device} after a zone light command: {err:#}");
    }
    state.request_status_after_mode_change(&device.id, count);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quirks::resolve_quirk;

    fn cmd(json: &str) -> ZoneLightCommand {
        serde_json::from_str(json).unwrap()
    }

    /// One of the H2800's zones, as the quirk table has it
    fn zone(slug: &str) -> &'static ZoneLightSpec {
        resolve_quirk("H2800")
            .unwrap()
            .zone_lights
            .iter()
            .find(|zone| zone.slug == slug)
            .unwrap()
    }

    const OTHER: &[ZoneLightSpec] = &[
        ZoneLightSpec {
            slug: "top",
            name: "Top Light",
            first: 0,
            end: 4,
            kind: ZoneLightKind::White {
                min_kelvin: 3000,
                max_kelvin: 5000,
                reported_colours: &[],
            },
            toggle: ZoneToggle::Ambient,
        },
        ZoneLightSpec {
            slug: "base",
            name: "Base Light",
            first: 4,
            end: 6,
            kind: ZoneLightKind::Rgb,
            toggle: ZoneToggle::Desk,
        },
    ];

    #[test]
    fn a_zone_follows_its_own_table_entry() {
        let (top, base) = (&OTHER[0], &OTHER[1]);
        let plan =
            |zone, json| plan_zone_light_command(zone, &cmd(json), Some(true), Some(true)).unwrap();
        // A white zone clamps to its own range and ignores a colour
        assert_eq!(
            plan(top, r#"{"state":"ON","color_temp":1000}"#).kelvin,
            Some(3000)
        );
        assert_eq!(
            plan(top, r#"{"state":"ON","color_temp":9000}"#).kelvin,
            Some(5000)
        );
        assert_eq!(
            plan(top, r#"{"state":"ON","color":{"r":1,"g":2,"b":3}}"#).rgb,
            None
        );
        // A colour zone ignores a colour temperature, wherever it sits
        assert_eq!(
            plan(base, r#"{"state":"ON","color_temp":4000}"#).kelvin,
            None
        );
        assert_eq!(
            plan(base, r#"{"state":"ON","color":{"r":1,"g":2,"b":3}}"#).rgb,
            Some((1, 2, 3))
        );
        assert_eq!(
            plan(base, r#"{"state":"ON"}"#).toggles,
            [(ZoneToggle::Desk, true)]
        );
        // The frames address the zone's own positions
        let frames = ZoneLightPlan {
            brightness: Some(40),
            ..Default::default()
        }
        .frames("H2800", base)
        .unwrap();
        assert_eq!(
            frames,
            [encode_group_brightness(&[4, 5], 40).unwrap().base64()].concat()
        );
    }

    #[test]
    fn zones_map_to_positions_and_slugs() {
        assert_eq!(zone("ambient").positions(), 0..8);
        assert_eq!(zone("wall").positions(), 8..16);
        assert_eq!(zone("desk").positions(), 16..17);
        let device = ServiceDevice::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");
        for spec in device.zone_lights() {
            assert_eq!(device.zone_light(spec.slug), Some(spec));
        }
        let toggles: Vec<_> = device.zone_lights().iter().map(|z| z.toggle).collect();
        assert_eq!(toggles, ZoneToggle::ALL);
        assert_eq!(device.zone_light("kitchen"), None);
        assert_eq!(device.zone_light("3"), None);
    }

    #[test]
    fn only_a_white_zone_change_that_ends_a_known_scene_restores_it() {
        let change = ZoneLightPlan {
            brightness: Some(20),
            ..Default::default()
        };
        let switch = ZoneLightPlan {
            toggles: vec![(ZoneToggle::Desk, false)],
            ..Default::default()
        };
        let desk = zone("desk");
        let restore = |zone, plan: &ZoneLightPlan, active, pending| {
            scene_to_restore(zone, plan, active, pending)
        };
        assert_eq!(
            restore(desk, &change, Some("Aurora"), None).as_deref(),
            Some("Aurora")
        );
        // A second change inside the delay: the scene is already cleared
        assert_eq!(
            restore(desk, &change, None, Some("Aurora")).as_deref(),
            Some("Aurora")
        );
        assert_eq!(
            restore(desk, &change, Some("Sunset"), Some("Aurora")).as_deref(),
            Some("Sunset")
        );
        assert_eq!(restore(desk, &switch, Some("Aurora"), None), None);
        // The desk switched inside the delay keeps the waiting restart
        assert_eq!(
            restore(desk, &switch, None, Some("Aurora")).as_deref(),
            Some("Aurora")
        );
        assert_eq!(restore(desk, &switch, None, None), None);
        assert_eq!(restore(zone("wall"), &switch, None, Some("Aurora")), None);
        // A colour zone: the user is replacing the scene
        assert_eq!(restore(zone("wall"), &change, Some("Aurora"), None), None);
        assert_eq!(restore(desk, &change, None, None), None);
        // A music style is restarted like a scene
        assert_eq!(
            restore(desk, &change, Some("Music: Energic"), None).as_deref(),
            Some("Music: Energic")
        );
    }

    #[test]
    fn off_only_switches_the_zone_off() {
        let off = cmd(r#"{"state":"OFF","brightness":40}"#);
        for lamp_on in [Some(true), None] {
            let plan = plan_zone_light_command(zone("desk"), &off, lamp_on, Some(true)).unwrap();
            assert_eq!(
                plan,
                ZoneLightPlan {
                    toggles: vec![(ZoneToggle::Desk, false)],
                    ..Default::default()
                }
            );
            assert!(!plan.ends_scene());
        }
        // A lamp that is off is left alone: the frame could wake it
        assert_eq!(
            plan_zone_light_command(zone("desk"), &off, Some(false), Some(true)).unwrap(),
            ZoneLightPlan::default()
        );
    }

    #[test]
    fn on_always_sends_the_zone_on_frame() {
        // Also when the zone is believed to be on: that belief can be stale, and
        // the frame is harmless when the zone is lit
        let on = cmd(r#"{"state":"ON"}"#);
        for lamp_on in [Some(true), None] {
            for zone_on in [Some(true), Some(false), None] {
                let plan = plan_zone_light_command(zone("wall"), &on, lamp_on, zone_on).unwrap();
                assert_eq!(
                    plan,
                    ZoneLightPlan {
                        toggles: vec![(ZoneToggle::WallWash, true)],
                        ..Default::default()
                    }
                );
                assert!(!plan.ends_scene());
            }
        }
    }

    #[test]
    fn on_while_the_lamp_is_off_sends_the_zone_frame_that_wakes_it() {
        let on = cmd(r#"{"state":"ON","brightness":40}"#);
        // Also when the zone is recorded as on: the frame is what turns the lamp on
        for zone_on in [Some(true), Some(false), None] {
            let plan = plan_zone_light_command(zone("desk"), &on, Some(false), zone_on).unwrap();
            assert!(plan.wakes_lamp);
            assert_eq!(plan.toggles, [(ZoneToggle::Desk, true)]);
            assert_eq!(plan.brightness, Some(40));
        }
        // Not known to be off: nothing is assumed about the other zones
        let unknown = plan_zone_light_command(zone("desk"), &on, None, Some(false)).unwrap();
        assert!(!unknown.wakes_lamp);
        assert_eq!(unknown.toggles, [(ZoneToggle::Desk, true)]);
    }

    #[test]
    fn values_are_clamped_and_foreign_attributes_ignored() {
        let wall = |json| {
            plan_zone_light_command(zone("wall"), &cmd(json), Some(true), Some(true)).unwrap()
        };
        let desk = |json| {
            plan_zone_light_command(zone("desk"), &cmd(json), Some(true), Some(true)).unwrap()
        };
        assert_eq!(wall(r#"{"state":"ON","brightness":0}"#).brightness, Some(1));
        assert_eq!(
            wall(r#"{"state":"ON","brightness":255}"#).brightness,
            Some(100)
        );
        assert_eq!(
            desk(r#"{"state":"ON","color_temp":1000}"#).kelvin,
            Some(2700)
        );
        assert_eq!(
            desk(r#"{"state":"ON","color_temp":9000}"#).kelvin,
            Some(6500)
        );
        let only_on = |zone| ZoneLightPlan {
            toggles: vec![(zone, true)],
            ..Default::default()
        };
        assert_eq!(
            desk(r#"{"state":"ON","color":{"r":1,"g":2,"b":3}}"#),
            only_on(ZoneToggle::Desk)
        );
        assert_eq!(
            wall(r#"{"state":"ON","color_temp":3000}"#),
            only_on(ZoneToggle::WallWash)
        );
        assert!(wall(r#"{"state":"ON","color":{"r":1,"g":2,"b":3}}"#).ends_scene());
        assert!(plan_zone_light_command(
            zone("desk"),
            &cmd(r#"{"state":"toggle"}"#),
            Some(true),
            None
        )
        .is_err());
    }

    #[test]
    fn frames_go_out_in_order() {
        let plan = ZoneLightPlan {
            wakes_lamp: false,
            toggles: vec![(ZoneToggle::WallWash, true)],
            rgb: Some((1, 2, 3)),
            kelvin: None,
            brightness: Some(40),
        };
        let wall: Vec<u32> = (8..16).collect();
        assert_eq!(
            plan.frames("H2800", zone("wall")).unwrap(),
            [
                Base64HexBytes::encode_for_sku(
                    "H2800",
                    &SetElementToggle {
                        element: 1,
                        on: true
                    }
                )
                .unwrap()
                .base64(),
                encode_group_rgb(&wall, 1, 2, 3).unwrap().base64(),
                encode_group_brightness(&wall, 40).unwrap().base64(),
            ]
            .concat()
        );
        let desk = ZoneLightPlan {
            kelvin: Some(2700),
            ..Default::default()
        };
        assert_eq!(
            desk.frames("H2800", zone("desk")).unwrap(),
            encode_group_white(&[16], 2700).unwrap().base64()
        );
        assert!(ZoneLightPlan::default()
            .frames("H2800", zone("desk"))
            .unwrap()
            .is_empty());
        // No zone codec for this model
        let toggle = ZoneLightPlan {
            toggles: vec![(ZoneToggle::Desk, true)],
            ..Default::default()
        };
        assert!(toggle.frames("H6061", zone("desk")).is_err());
    }

    #[test]
    fn state_comes_from_the_zone_switch_and_the_segment_cache() {
        use crate::ble::{NotifySegmentColors, SegmentColor};
        let c = |brightness, r, g, b| SegmentColor {
            brightness,
            r,
            g,
            b,
        };
        let mut device = ServiceDevice::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");
        assert_eq!(
            zone_light_state(&device, zone("wall"), Some(true)),
            None,
            "zone state unknown"
        );

        device.set_zone_toggle(ZoneToggle::WallWash, true);
        device.set_zone_toggle(ZoneToggle::Desk, true);
        assert_eq!(
            zone_light_state(&device, zone("wall"), None),
            None,
            "lamp state unknown"
        );
        assert_eq!(
            zone_light_state(&device, zone("wall"), Some(false)).map(|s| s.on),
            Some(false),
            "the lamp is off"
        );
        assert_eq!(
            zone_light_state(&device, zone("wall"), Some(true)),
            Some(ZoneLightState {
                on: true,
                brightness: None,
                rgb: None,
                kelvin: None
            })
        );

        // Positions 8..12 differ from 12..16: first colour, highest brightness
        device.set_segment_colors(&NotifySegmentColors {
            page: 3,
            segments: [c(20, 1, 2, 3); 4],
        });
        device.set_segment_colors(&NotifySegmentColors {
            page: 4,
            segments: [c(90, 7, 8, 9); 4],
        });
        assert_eq!(
            zone_light_state(&device, zone("wall"), Some(true)),
            Some(ZoneLightState {
                on: true,
                brightness: Some(90),
                rgb: Some((1, 2, 3)),
                kelvin: None
            })
        );

        // The desk: brightness from position 16, kelvin only once it was sent
        device.set_segment_colors(&NotifySegmentColors {
            page: 5,
            segments: [
                c(35, 255, 0, 0),
                c(0, 0, 0, 0),
                c(0, 0, 0, 0),
                c(0, 0, 0, 0),
            ],
        });
        assert_eq!(
            zone_light_state(&device, zone("desk"), Some(true)),
            Some(ZoneLightState {
                on: true,
                brightness: Some(35),
                rgb: None,
                kelvin: None
            })
        );
        device.set_zone_kelvin("desk", 4000);
        assert_eq!(
            zone_light_state(&device, zone("desk"), Some(true)).and_then(|s| s.kelvin),
            Some(4000)
        );
    }

    #[test]
    fn state_json_leaves_out_what_is_unknown() {
        use serde_json::json;
        let state = |on, brightness, rgb, kelvin| ZoneLightState {
            on,
            brightness,
            rgb,
            kelvin,
        };
        assert_eq!(
            zone_light_state_json(&state(false, Some(50), Some((1, 2, 3)), None)),
            json!({"state":"OFF"})
        );
        assert_eq!(
            zone_light_state_json(&state(true, None, None, None)),
            json!({"state":"ON"})
        );
        assert_eq!(
            zone_light_state_json(&state(true, Some(90), Some((1, 2, 3)), None)),
            json!({"state":"ON","brightness":90,"color_mode":"rgb","color":{"r":1,"g":2,"b":3}})
        );
        assert_eq!(
            zone_light_state_json(&state(true, Some(35), None, Some(4000))),
            json!({"state":"ON","brightness":35,"color_mode":"color_temp","color_temp":4000})
        );
    }

    #[tokio::test]
    async fn discovery_describes_three_lights() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:11:22";
        let device = ServiceDevice::new("H2800", ID);
        let state: StateHandle = std::sync::Arc::new(crate::service::state::State::new());
        let id = crate::service::hass::topic_safe_id(&device);
        let config = |slug| {
            serde_json::to_value(
                &ZoneLight::for_device(&device, &state, zone(slug))
                    .unwrap()
                    .light,
            )
            .unwrap()
        };

        let wall = config("wall");
        assert_eq!(wall["name"], "Wall Light");
        assert_eq!(wall["unique_id"], format!("gv2mqtt-{id}-zone-wall"));
        assert_eq!(
            wall["command_topic"],
            format!("gv2mqtt/light/{id}/zone/wall/command")
        );
        assert_eq!(
            wall["state_topic"],
            format!("gv2mqtt/light/{id}/zone/wall/state")
        );
        assert_eq!(wall["supported_color_modes"], serde_json::json!(["rgb"]));
        assert_eq!(wall["brightness"], true);
        assert_eq!(wall["brightness_scale"], 100);
        assert_eq!(wall["optimistic"], false);
        assert!(wall.get("min_kelvin").is_none());
        assert!(wall.get("effect_list").is_none());

        let ambient = config("ambient");
        assert_eq!(ambient["name"], "Ambient Light");
        assert_eq!(ambient["unique_id"], format!("gv2mqtt-{id}-zone-ambient"));

        let desk = config("desk");
        assert_eq!(desk["name"], "Desk Light");
        assert_eq!(desk["unique_id"], format!("gv2mqtt-{id}-zone-desk"));
        assert_eq!(
            desk["supported_color_modes"],
            serde_json::json!(["color_temp"])
        );
        assert_eq!(desk["min_kelvin"], 2700);
        assert_eq!(desk["max_kelvin"], 6500);
    }

    /// An H2800 whose LAN packets go to the returned loopback socket
    async fn h2800_on_loopback(id: &str) -> (StateHandle, tokio::net::UdpSocket) {
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(id, sock.local_addr().unwrap().port());
        let state: StateHandle = std::sync::Arc::new(crate::service::state::State::new());
        state
            .device_mut("H2800", id)
            .await
            .set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: id.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
        (state, sock)
    }

    async fn no_datagram_within_50ms(sock: &tokio::net::UdpSocket) -> bool {
        let mut buf = [0u8; 2048];
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            sock.recv_from(&mut buf),
        )
        .await
        .is_err()
    }

    #[tokio::test]
    async fn bad_zone_light_commands_send_nothing() {
        const H2800_ID: &str = "H2:80:00:ZO:NE:00:00:11";
        const H6061_ID: &str = "H6:06:10:ZO:NE:00:00:12";
        let (state, sock) = h2800_on_loopback(H2800_ID).await;
        drop(state.device_mut("H6061", H6061_ID).await);
        let call = |id: &str, zone: &str, payload: &str| {
            mqtt_zone_light_command(
                Payload(payload.to_string()),
                Params(IdAndZone {
                    id: id.to_string(),
                    zone: zone.to_string(),
                }),
                State(state.clone()),
            )
        };

        let err = call(H2800_ID, "kitchen", r#"{"state":"ON"}"#)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unknown zone"), "{err:#}");
        assert!(call(H2800_ID, "wall", "{not json").await.is_err());
        assert!(call(H2800_ID, "wall", r#"{"state":"toggle"}"#)
            .await
            .is_err());
        assert!(call(H6061_ID, "wall", r#"{"state":"ON"}"#).await.is_err());
        assert!(call("no-such-device", "wall", r#"{"state":"ON"}"#)
            .await
            .is_err());
        assert!(no_datagram_within_50ms(&sock).await);
    }

    #[tokio::test]
    async fn a_zone_light_command_sends_one_packet_and_notes_the_mode_change() {
        const ID: &str = "H2:80:00:ZO:NE:00:00:13";
        let (state, sock) = h2800_on_loopback(ID).await;
        let device = state.device_by_id(ID).await.unwrap();
        let before = device.mode_change_count();

        // The topic form of the id, as Home Assistant sends it
        mqtt_zone_light_command(
            Payload(r#"{"state":"ON","brightness":50}"#.to_string()),
            Params(IdAndZone {
                id: crate::service::hass::topic_safe_id(&device),
                zone: "wall".to_string(),
            }),
            State(state.clone()),
        )
        .await
        .unwrap();

        assert_eq!(
            recv_pt_real_frames(&sock).await,
            ZoneLightPlan {
                toggles: vec![(ZoneToggle::WallWash, true)],
                brightness: Some(50),
                ..Default::default()
            }
            .frames("H2800", zone("wall"))
            .unwrap()
        );
        assert!(no_datagram_within_50ms(&sock).await);
        let after = state.device_by_id(ID).await.unwrap();
        assert_eq!(after.mode_change_count(), before + 1);
        assert_eq!(after.zone_state.wall_wash, Some(true));
    }

    /// The base64 frames of the next `ptReal` datagram
    async fn recv_pt_real_frames(sock: &tokio::net::UdpSocket) -> Vec<String> {
        let mut buf = [0u8; 2048];
        let (len, _) =
            tokio::time::timeout(std::time::Duration::from_secs(2), sock.recv_from(&mut buf))
                .await
                .expect("a datagram")
                .unwrap();
        let json: Value = serde_json::from_slice(&buf[..len]).unwrap();
        assert_eq!(json["msg"]["cmd"], "ptReal");
        serde_json::from_value(json["msg"]["data"]["command"].clone()).unwrap()
    }

    /// A lamp recorded as off, whose zone switches are known
    async fn off_h2800_on_loopback(id: &str) -> (StateHandle, tokio::net::UdpSocket) {
        let (state, sock) = h2800_on_loopback(id).await;
        {
            let mut device = state.device_mut("H2800", id).await;
            device.set_lan_device_status(crate::lan_api::DeviceStatus {
                on: false,
                brightness: 0,
                color: DeviceColor { r: 0, g: 0, b: 0 },
                color_temperature_kelvin: 0,
                mode: None,
            });
            for zone in ZoneToggle::ALL {
                device.set_zone_toggle(zone, false);
            }
        }
        (state, sock)
    }

    fn zone_command(
        state: &StateHandle,
        id: &str,
        zone: &str,
        payload: &str,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> {
        mqtt_zone_light_command(
            Payload(payload.to_string()),
            Params(IdAndZone {
                id: id.to_string(),
                zone: zone.to_string(),
            }),
            State(state.clone()),
        )
    }

    #[tokio::test]
    async fn a_zone_that_woke_the_lamp_reads_as_on_and_can_be_switched_off() {
        const ID: &str = "H2:80:00:ZO:NE:00:00:14";
        let (state, sock) = off_h2800_on_loopback(ID).await;

        zone_command(&state, ID, "desk", r#"{"state":"ON"}"#)
            .await
            .unwrap();
        recv_pt_real_frames(&sock).await;

        let device = state.device_by_id(ID).await.unwrap();
        let lamp_on = device.device_state().map(|s| s.on);
        assert_eq!(lamp_on, Some(true));
        assert_eq!(
            zone_light_state(&device, zone("desk"), lamp_on).map(|s| s.on),
            Some(true)
        );
        let off = plan_zone_light_command(
            zone("desk"),
            &cmd(r#"{"state":"OFF"}"#),
            lamp_on,
            device.zone_state.get(zone("desk").toggle),
        )
        .unwrap();
        assert_eq!(off.toggles, [(ZoneToggle::Desk, false)]);

        zone_command(&state, ID, "desk", r#"{"state":"OFF"}"#)
            .await
            .unwrap();
        assert_eq!(
            recv_pt_real_frames(&sock).await,
            off.frames("H2800", zone("desk")).unwrap()
        );
    }

    /// The second command was queued behind the first, which woke the lamp.
    /// It must plan from the lamp as the first left it.
    #[tokio::test]
    async fn a_queued_zone_command_plans_from_the_state_the_one_ahead_left() {
        const ID: &str = "H2:80:00:ZO:NE:00:00:15";
        let (state, sock) = off_h2800_on_loopback(ID).await;

        // Holds the device permit, so both commands read the device, then wait
        let held = state
            .resolve_device_for_control_without_poll(ID)
            .await
            .unwrap();
        let desk = tokio::spawn(zone_command(&state, ID, "desk", r#"{"state":"ON"}"#));
        tokio::task::yield_now().await;
        let wall = tokio::spawn(zone_command(&state, ID, "wall", r#"{"state":"ON"}"#));
        tokio::task::yield_now().await;
        drop(held);
        desk.await.unwrap().unwrap();
        wall.await.unwrap().unwrap();

        recv_pt_real_frames(&sock).await;
        recv_pt_real_frames(&sock).await;
        let after = state.device_by_id(ID).await.unwrap();
        assert_eq!(after.zone_state.desk, Some(true));
        assert_eq!(after.zone_state.wall_wash, Some(true));
    }
}
