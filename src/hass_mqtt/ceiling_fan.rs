//! Home Assistant `fan` entity for Govee ceiling fans (H1310, H1370).
//!
//! Govee lists them as lights: the main power switches the light, and the fan
//! has capabilities of its own. So nothing of [`crate::hass_mqtt::fan`], which
//! is built on the main power and `workMode`, applies.
//!
//! What it shows is what the fan reports over AWS IoT, or what it was last told
//! until it does. The entity is additive: the switches and the Fan Speed select
//! remain.
//!
//! <https://www.home-assistant.io/integrations/fan.mqtt/>

use crate::hass_mqtt::base::{Device, EntityConfig, Origin};
use crate::hass_mqtt::command_routes::{
    instantiate_route, CommandTopic, FAN_SET_PERCENTAGE_ROUTE, SWITCH_COMMAND_ROUTE,
};
use crate::hass_mqtt::instance::{publish_entity_config, EntityInstance};
use crate::platform_api::{
    DeviceParameters, HttpDeviceInfo, FAN_SPEED_INSTANCE, FAN_TOGGLE_INSTANCE,
    REVERSE_AIRFLOW_INSTANCE,
};
use crate::service::device::Device as ServiceDevice;
use crate::service::hass::{availability_topic, set_platform_toggle, topic_safe_id, HassClient};
use crate::service::state::StateHandle;
use anyhow::Context;
use async_trait::async_trait;
use serde::Serialize;

const FORWARD: &str = "forward";
const REVERSE: &str = "reverse";

/// The switch route takes `ON` and `OFF`, Home Assistant sends a direction
const DIRECTION_COMMAND_TEMPLATE: &str = "{{ 'ON' if value == 'reverse' else 'OFF' }}";

/// Tells Home Assistant that there is no speed, as while the fan is off
const RESET_PAYLOAD: &str = "None";

#[derive(Serialize, Clone, Debug)]
pub struct CeilingFanConfig {
    #[serde(flatten)]
    pub base: EntityConfig,

    pub command_topic: CommandTopic,
    pub state_topic: String,

    #[serde(skip_serializing_if = "Option::is_none", flatten)]
    pub speed: Option<SpeedConfig>,
    #[serde(skip_serializing_if = "Option::is_none", flatten)]
    pub direction: Option<DirectionConfig>,
}

#[derive(Serialize, Clone, Debug)]
pub struct SpeedConfig {
    pub percentage_command_topic: CommandTopic,
    pub percentage_state_topic: String,
    pub speed_range_min: u8,
    pub speed_range_max: u8,
    pub payload_reset_percentage: &'static str,
}

#[derive(Serialize, Clone, Debug)]
pub struct DirectionConfig {
    pub direction_command_topic: CommandTopic,
    pub direction_command_template: &'static str,
    pub direction_state_topic: String,
}

pub struct CeilingFan {
    fan: CeilingFanConfig,
    state: StateHandle,
    device_id: String,
}

impl CeilingFan {
    /// `None` for anything but a ceiling fan whose fan can be switched
    pub fn new(device: &ServiceDevice, state: &StateHandle) -> anyhow::Result<Option<Self>> {
        if !device.is_ceiling_fan() {
            return Ok(None);
        }
        let Some(info) = &device.http_device_info else {
            return Ok(None);
        };
        if info.capability_by_instance(FAN_TOGGLE_INSTANCE).is_none() {
            return Ok(None);
        }

        let id = topic_safe_id(device);
        let toggle_topic = |instance: &str| {
            instantiate_route(SWITCH_COMMAND_ROUTE, &[("id", &id), ("instance", instance)])
        };

        let speed = match speed_range(info) {
            Some((min, max)) => Some(SpeedConfig {
                percentage_command_topic: instantiate_route(
                    FAN_SET_PERCENTAGE_ROUTE,
                    &[("id", &id)],
                )?,
                percentage_state_topic: format!("gv2mqtt/fan/{id}/notify-percentage"),
                speed_range_min: min,
                speed_range_max: max,
                payload_reset_percentage: RESET_PAYLOAD,
            }),
            None => None,
        };

        let direction = if info
            .capability_by_instance(REVERSE_AIRFLOW_INSTANCE)
            .is_some()
        {
            Some(DirectionConfig {
                direction_command_topic: toggle_topic(REVERSE_AIRFLOW_INSTANCE)?,
                direction_command_template: DIRECTION_COMMAND_TEMPLATE,
                direction_state_topic: format!("gv2mqtt/fan/{id}/notify-direction"),
            })
        } else {
            None
        };

        Ok(Some(Self {
            fan: CeilingFanConfig {
                base: EntityConfig {
                    availability_topic: availability_topic(),
                    // Not the bare device name, which the light has: Home
                    // Assistant's voice control refuses a name that two
                    // entities share, so it would no longer switch the light.
                    name: Some("Fan".to_string()),
                    device_class: None,
                    origin: Origin::default(),
                    device: Device::for_device(device),
                    unique_id: format!("gv2mqtt-{id}-fan"),
                    entity_category: None,
                    icon: None,
                },
                command_topic: toggle_topic(FAN_TOGGLE_INSTANCE)?,
                state_topic: format!("gv2mqtt/fan/{id}/state"),
                speed,
                direction,
            },
            state: state.clone(),
            device_id: device.id.to_string(),
        }))
    }

    /// The topics and payloads that describe `device`, leaving out whatever is
    /// not known
    fn state_publishes(&self, device: &ServiceDevice) -> Vec<(&str, String)> {
        let mut publishes = vec![];

        let on = is_on(device);
        if let Some(on) = on {
            let payload = if on { "ON" } else { "OFF" };
            publishes.push((self.fan.state_topic.as_str(), payload.to_string()));
        }

        if let Some(config) = &self.fan.speed {
            let topic = config.percentage_state_topic.as_str();
            let range = config.speed_range_min..=config.speed_range_max;
            if on == Some(false) {
                publishes.push((topic, RESET_PAYLOAD.to_string()));
            } else if let Some(speed) = device.fan_speed().filter(|speed| range.contains(speed)) {
                publishes.push((topic, speed.to_string()));
            }
        }

        if let Some(config) = &self.fan.direction {
            if let Some(reverse) = is_reversed(device) {
                let payload = if reverse { REVERSE } else { FORWARD };
                publishes.push((config.direction_state_topic.as_str(), payload.to_string()));
            }
        }

        publishes
    }
}

/// Whether the fan runs, by its last command or report. `None`: not known.
pub fn is_on(device: &ServiceDevice) -> Option<bool> {
    device
        .requested_toggle(FAN_TOGGLE_INSTANCE)
        .or_else(|| device.fan_state.map(|fan| fan.on))
}

fn is_reversed(device: &ServiceDevice) -> Option<bool> {
    device
        .requested_toggle(REVERSE_AIRFLOW_INSTANCE)
        .or_else(|| device.fan_state.map(|fan| fan.reverse))
}

/// The lowest and highest speed that Govee lists. `None` when there is nothing
/// to choose from. Zero is left out: Home Assistant sends it for off.
fn speed_range(info: &HttpDeviceInfo) -> Option<(u8, u8)> {
    let cap = info.capability_by_instance(FAN_SPEED_INSTANCE)?;
    let DeviceParameters::Enum { options } = cap.parameters.as_ref()? else {
        return None;
    };
    let speeds = || {
        options
            .iter()
            .filter_map(|option| u8::try_from(option.value.as_i64()?).ok())
            .filter(|&speed| speed > 0)
    };
    let (min, max) = (speeds().min()?, speeds().max()?);
    (min < max).then_some((min, max))
}

#[async_trait]
impl EntityInstance for CeilingFan {
    async fn publish_config(&self, state: &StateHandle, client: &HassClient) -> anyhow::Result<()> {
        publish_entity_config("fan", state, client, &self.fan.base, &self.fan).await
    }

    #[cfg(test)]
    fn unique_id(&self) -> &str {
        &self.fan.base.unique_id
    }

    async fn notify_state(&self, client: &HassClient) -> anyhow::Result<()> {
        let Some(device) = self.state.device_by_id(&self.device_id).await else {
            log::warn!(
                "Device {} not found in state, skipping notify",
                self.device_id
            );
            return Ok(());
        };
        for (topic, payload) in self.state_publishes(&device) {
            client.publish(topic, payload).await?;
        }
        Ok(())
    }
}

/// Sets a speed by its number, where 0 is off. Any other starts a fan that
/// stands still, as Home Assistant expects.
pub async fn set_speed(
    state: &StateHandle,
    device: &ServiceDevice,
    speed: i64,
) -> anyhow::Result<()> {
    if speed == 0 {
        return set_platform_toggle(state, device, FAN_TOGGLE_INSTANCE, false).await;
    }

    let name = device
        .http_device_info
        .as_ref()
        .zip(u8::try_from(speed).ok())
        .and_then(|(info, speed)| info.fan_speed_name(speed))
        .with_context(|| format!("{device} has no fan speed {speed}"))?;
    state.device_set_fan_speed(device, &name).await
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::ble::NotifyFanState;
    use crate::hass_mqtt::fan::mqtt_fan_set_percentage;
    use crate::hass_mqtt::select::mqtt_set_fan_speed;
    use crate::platform_api::from_json;
    use crate::service::hass::{apply_light_command, apply_switch_command, IdParameter};
    use crate::service::state::State as ServiceState;
    use mosquitto_rs::router::{Params, Payload, State};
    use serde_json::{json, Value as JsonValue};
    use std::sync::Arc;

    const DEVICE_ID: &str = "AA:BB:CC:DD:EE:FF:00:12";

    fn h1310() -> ServiceDevice {
        let mut info: HttpDeviceInfo =
            from_json(include_str!("../../test-data/h1310_platform_metadata.json")).unwrap();
        info.sku = "H1310".to_string();
        info.device = DEVICE_ID.to_string();
        let mut device = ServiceDevice::new("H1310", DEVICE_ID);
        device.http_device_info = Some(info);
        device
    }

    fn report(on: bool, speed: u8, reverse: bool) -> NotifyFanState {
        NotifyFanState { on, speed, reverse }
    }

    fn fan_for(device: &ServiceDevice) -> Option<CeilingFan> {
        CeilingFan::new(device, &Arc::new(ServiceState::new())).unwrap()
    }

    /// Payloads by the last part of their topic
    fn published(device: &ServiceDevice) -> Vec<(String, String)> {
        fan_for(device)
            .unwrap()
            .state_publishes(device)
            .into_iter()
            .map(|(topic, payload)| (topic.rsplit('/').next().unwrap().to_string(), payload))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(topic, payload)| (topic.to_string(), payload.to_string()))
            .collect()
    }

    #[test]
    fn an_h1310_gets_a_fan_with_speeds_and_a_direction() {
        let fan = fan_for(&h1310()).unwrap();
        let json = serde_json::to_value(&fan.fan).unwrap();

        // Not `powerSwitch`, which is the light
        let command_topic = json["command_topic"].as_str().unwrap();
        assert!(command_topic.ends_with("/command/fanToggle"), "{json}");
        assert_eq!(json["speed_range_min"], 1);
        assert_eq!(json["speed_range_max"], 6);
        let direction = json["direction_command_topic"].as_str().unwrap();
        assert!(
            direction.ends_with("/command/reverseAirflowToggle"),
            "{json}"
        );
        // Automations depend on it
        assert_eq!(json["unique_id"], "gv2mqtt-AABBCCDDEEFF0012-fan");
        // The light has the bare device name
        assert_eq!(json["name"], "Fan");
        assert!(json.get("optimistic").is_none());
    }

    #[test]
    fn only_a_ceiling_fan_that_lists_a_fan_gets_one() {
        let mut other = h1310();
        other.sku = "H6072".to_string();
        assert!(fan_for(&other).is_none());

        let mut no_metadata = h1310();
        no_metadata.http_device_info = None;
        assert!(fan_for(&no_metadata).is_none());

        let mut no_toggle = h1310();
        no_toggle
            .http_device_info
            .as_mut()
            .unwrap()
            .capabilities
            .retain(|cap| cap.instance != FAN_TOGGLE_INSTANCE);
        assert!(fan_for(&no_toggle).is_none());
    }

    #[test]
    fn it_follows_the_reports_of_the_fan() {
        let mut device = h1310();
        assert_eq!(published(&device), vec![], "nothing is known yet");

        device.set_fan_state(report(true, 4, true));
        assert_eq!(
            published(&device),
            pairs(&[
                ("state", "ON"),
                ("notify-percentage", "4"),
                ("notify-direction", "reverse")
            ])
        );

        device.set_fan_state(report(false, 4, false));
        assert_eq!(
            published(&device),
            pairs(&[
                ("state", "OFF"),
                ("notify-percentage", "None"),
                ("notify-direction", "forward")
            ])
        );
    }

    #[test]
    fn a_late_report_does_not_undo_a_command() {
        let mut device = h1310();
        device.set_fan_state(report(false, 2, false));
        device.assume_ceiling_fan_toggle(FAN_TOGGLE_INSTANCE, true);
        device.set_fan_state(report(false, 2, false));
        assert_eq!(
            published(&device)[..2],
            pairs(&[("state", "ON"), ("notify-percentage", "2")])
        );
    }

    type Requests = Arc<tokio::sync::Mutex<Vec<(String, JsonValue)>>>;

    /// What Govee is sent while `act` runs
    async fn requests_while(
        device: ServiceDevice,
        act: impl AsyncFnOnce(StateHandle),
    ) -> Vec<(String, JsonValue)> {
        use axum::{extract::State as AxumState, routing::post, Json, Router};

        async fn control(
            AxumState(requests): AxumState<Requests>,
            Json(body): Json<JsonValue>,
        ) -> Json<JsonValue> {
            let cap = &body["payload"]["capability"];
            let instance = cap["instance"].as_str().unwrap().to_string();
            requests
                .lock()
                .await
                .push((instance.clone(), cap["value"].clone()));
            Json(
                json!({"requestId": "test", "code": 200, "msg": "success", "capability":
                {"type": cap["type"], "instance": instance, "value": cap["value"], "state": {}}}),
            )
        }

        let requests = Requests::default();
        let app = Router::new()
            .route("/router/api/v1/device/control", post(control))
            .with_state(requests.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let state: StateHandle = Arc::new(ServiceState::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key",
                format!("http://{addr}"),
            ))
            .await;
        *state.device_mut(&device.sku, &device.id).await = device.clone();

        act(state).await;
        server.abort();
        let sent = requests.lock().await.clone();
        sent
    }

    /// Has Home Assistant ask for `speed`, and returns what Govee was sent
    async fn requests_for_speed(device: ServiceDevice, speed: i64) -> Vec<(String, JsonValue)> {
        requests_while(device, async |state| {
            let id = DEVICE_ID.to_string();
            mqtt_fan_set_percentage(Payload(speed), Params(IdParameter { id }), State(state))
                .await
                .ok();
        })
        .await
    }

    /// The fan entity and the switches share these commands. Each goes out
    /// once, and shows at once.
    #[tokio::test]
    async fn the_fan_and_its_direction_are_switched_once_each() {
        for (instance, command, value) in [
            (FAN_TOGGLE_INSTANCE, "ON", 1),
            (FAN_TOGGLE_INSTANCE, "OFF", 0),
            (REVERSE_AIRFLOW_INSTANCE, "ON", 1),
            (REVERSE_AIRFLOW_INSTANCE, "OFF", 0),
        ] {
            let mut device = h1310();
            device.set_fan_state(report(value == 0, 2, value == 0));
            let sent = requests_while(device, async |state| {
                apply_switch_command(command, DEVICE_ID, instance, &state)
                    .await
                    .unwrap();
                let device = state.device_by_id(DEVICE_ID).await.unwrap();
                assert_eq!(device.requested_toggle(instance), Some(value == 1));
            })
            .await;
            assert_eq!(sent, [(instance.to_string(), json!(value))]);
        }
    }

    /// The light does not list the speeds as effects, but automations may still
    /// set them that way. That is no effect for the light to show.
    #[tokio::test]
    async fn a_speed_set_as_an_effect_of_the_light_reaches_the_fan_once() {
        let mut device = h1310();
        device.set_fan_state(report(true, 1, false));
        let sent = requests_while(device, async |state| {
            let payload = r#"{"state": "ON", "effect": "Speed 3"}"#;
            apply_light_command(payload, DEVICE_ID, &state)
                .await
                .unwrap();
            let device = state.device_by_id(DEVICE_ID).await.unwrap();
            assert_eq!(device.fan_speed(), Some(3));
            assert_eq!(device.active_scene_name(), None);
        })
        .await;
        assert_eq!(sent, [(FAN_SPEED_INSTANCE.to_string(), json!(3))]);
    }

    #[tokio::test]
    async fn a_speed_starts_a_fan_that_is_not_running() {
        let mut device = h1310();
        let speed_then_on = vec![
            (FAN_SPEED_INSTANCE.to_string(), json!(3)),
            (FAN_TOGGLE_INSTANCE.to_string(), json!(1)),
        ];
        assert_eq!(requests_for_speed(device.clone(), 3).await, speed_then_on);

        device.set_fan_state(report(false, 1, false));
        assert_eq!(requests_for_speed(device.clone(), 3).await, speed_then_on);

        device.set_fan_state(report(true, 1, false));
        assert_eq!(requests_for_speed(device, 3).await, speed_then_on[..1]);
    }

    /// Without a Govee account nothing else would tell that the fan runs
    #[tokio::test]
    async fn the_select_and_an_effect_start_the_fan_as_well() {
        let speed_then_on = [
            (FAN_SPEED_INSTANCE.to_string(), json!(3)),
            (FAN_TOGGLE_INSTANCE.to_string(), json!(1)),
        ];
        let mut stopped = h1310();
        stopped.assume_ceiling_fan_toggle(FAN_TOGGLE_INSTANCE, false);

        let sent = requests_while(stopped.clone(), async |state| {
            let id = DEVICE_ID.to_string();
            let speed = "Speed 3".to_string();
            mqtt_set_fan_speed(
                Payload(speed),
                Params(IdParameter { id }),
                State(state.clone()),
            )
            .await
            .unwrap();
            let device = state.device_by_id(DEVICE_ID).await.unwrap();
            assert_eq!(is_on(&device), Some(true));
        })
        .await;
        assert_eq!(sent, speed_then_on);

        let sent = requests_while(stopped, async |state| {
            let payload = r#"{"state": "ON", "effect": "Speed 3"}"#;
            apply_light_command(payload, DEVICE_ID, &state)
                .await
                .unwrap();
            let device = state.device_by_id(DEVICE_ID).await.unwrap();
            assert_eq!(is_on(&device), Some(true));
        })
        .await;
        assert_eq!(sent, speed_then_on);
    }

    #[tokio::test]
    async fn speed_zero_stops_the_fan_and_leaves_the_light_alone() {
        let off = vec![(FAN_TOGGLE_INSTANCE.to_string(), json!(0))];
        assert_eq!(requests_for_speed(h1310(), 0).await, off);
    }

    #[tokio::test]
    async fn a_speed_that_govee_does_not_list_is_not_sent() {
        for speed in [-1, 7, 256] {
            assert_eq!(requests_for_speed(h1310(), speed).await, vec![]);
        }
    }
}
