use crate::frame_switches::frame_switch;
use crate::hass_mqtt::climate::mqtt_set_temperature;
use crate::hass_mqtt::command_routes::{
    device_id_segment, is_segment_command, CommandTopic, AUTO_STOP_ROUTE,
    EFFECT_SPEED_COMMAND_ROUTE, ENERGY_COUNTER_ROUTE, FAN_COMMAND_ROUTE, FAN_SET_PERCENTAGE_ROUTE,
    HUMIDIFIER_SET_MODE_ROUTE, HUMIDIFIER_SET_TARGET_ROUTE, LAMP_PART_COMMAND_ROUTE,
    LIGHT_COMMAND_ROUTE, LIGHT_SEGMENT_COMMAND_ROUTE, LIGHT_ZONE_COMMAND_ROUTE,
    MUSIC_SENSITIVITY_CLEAR_ROUTE, MUSIC_SENSITIVITY_COMMAND_ROUTE, NUMBER_COMMAND_ROUTE,
    ONECLICK_ROUTE, ONETAP_ADJUST_ROUTE, PURGE_CACHES_ROUTE, REQUEST_PLATFORM_DATA_ROUTE,
    RIPPLE_FLOW_RATE_ROUTE, SCENE_NEXT_ROUTE, SCENE_PREV_ROUTE, SET_BRIGHTNESS_PREF_ROUTE,
    SET_FAN_SPEED_ROUTE, SET_GROUP_WHITE_ROUTE, SET_HDMI_SOURCE_ROUTE, SET_MODE_SCENE_ROUTE,
    SET_MOTION_DISTANCE_ROUTE, SET_MOTION_TIMEOUT_ROUTE, SET_MUSIC_PALETTE_ROUTE, SET_PIXELS_ROUTE,
    SET_POWER_MEMORY_ROUTE, SET_SCREEN_SYNC_ROUTE, SET_TEMPERATURE_ROUTE, SET_WORK_MODE_ROUTE,
    SWITCH_COMMAND_ROUTE, VIBRANT_COLOR_COMMAND_ROUTE,
};
use crate::hass_mqtt::enumerator::{
    enumerate_all_entites, enumerate_entities_for_device, enumerate_entities_for_devices,
};
use crate::hass_mqtt::humidifier::{mqtt_device_set_work_mode, mqtt_humidifier_set_target};
use crate::hass_mqtt::instance::EntityList;
use crate::hass_mqtt::light::{colour_without_effect, NO_EFFECT};
use crate::hass_mqtt::number::mqtt_number_command;
use crate::hass_mqtt::select::{mqtt_set_hdmi_source, mqtt_set_mode_scene};
use crate::lan_api::{DeviceColor, StatusTimeout};
use crate::light_bars::LightBar;
use crate::opt_env_var;
use crate::platform_api::{from_json, DeviceType};
use crate::service::coordinator::Coordinator;
use crate::service::device::{
    Device as ServiceDevice, DeviceState, EnergyCounterState, SegmentWake,
};
use crate::service::mqtt_connect::{connect_to_broker, BrokerConnect, ConnectTiming};
use crate::service::platform_mqtt::{classify_ca, system_ca_location, CaLocation};
use crate::service::quirks::Quirk;
use crate::service::segment_batch::SegmentWish;
use crate::service::state::StateHandle;
use crate::temperature::TemperatureScale;
use anyhow::Context;
use async_channel::Receiver;
use chrono::Utc;
use mosquitto_rs::router::{MakeDispatcher, MqttRouter, Params, Payload, State};
use mosquitto_rs::{Client, Event, QoS};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

const HASS_REGISTER_DELAY: tokio::time::Duration = tokio::time::Duration::from_secs(15);
const MUSIC_PALETTE_ENV_VAR: &str = "GOVEE_MUSIC_PALETTE";

/// Placeholder pattern for the Home Assistant birth/status topic.
/// Resolved at registration time with the configured discovery prefix.
const HASS_STATUS_ROUTE_PATTERN: &str = "{hass_disco_prefix}/status";

/// Some setups, often older ones, have hass announce itself here instead.
/// hass keeps that setting across upgrades, and if we don't hear it restart,
/// every entity stays `unavailable` until we are restarted too.
const HASS_ALT_STATUS_TOPIC: &str = "hass/status";

/// Whether `path`, resolved from `pattern`, is already covered by the status
/// route: with a discovery prefix of "hass" both are the same topic.
fn is_repeated_status_route(pattern: &str, disco_prefix: &str) -> bool {
    pattern == HASS_ALT_STATUS_TOPIC
        && resolve_mqtt_route_pattern(HASS_STATUS_ROUTE_PATTERN, disco_prefix) == pattern
}

/// Resolve a table pattern to the topic template passed to `MqttRouter::route`.
fn resolve_mqtt_route_pattern(pattern: &str, disco_prefix: &str) -> String {
    if pattern == HASS_STATUS_ROUTE_PATTERN {
        format!("{disco_prefix}/status")
    } else {
        pattern.to_string()
    }
}

/// Single source of truth for MQTT route -> handler bindings.
///
/// Every expansion receives the same route and handler tokens. This keeps the
/// live subscriptions and the test inventory tied together, so a swapped
/// handler or a route hidden behind a runtime condition cannot pass unnoticed.
macro_rules! mqtt_routes {
    ($m:ident) => {
        $m! {
            HASS_STATUS_ROUTE_PATTERN => mqtt_homeassitant_status,
            HASS_ALT_STATUS_TOPIC => mqtt_homeassitant_status,
            LIGHT_COMMAND_ROUTE => mqtt_light_command,
            LIGHT_SEGMENT_COMMAND_ROUTE => mqtt_light_segment_command,
            LIGHT_ZONE_COMMAND_ROUTE => crate::hass_mqtt::zone_light::mqtt_zone_light_command,
            LAMP_PART_COMMAND_ROUTE => crate::hass_mqtt::lamp_part::mqtt_lamp_part_command,
            VIBRANT_COLOR_COMMAND_ROUTE =>
                crate::hass_mqtt::vibrant::mqtt_vibrant_color_command,
            SWITCH_COMMAND_ROUTE => mqtt_switch_command,
            ONECLICK_ROUTE => mqtt_oneclick,
            PURGE_CACHES_ROUTE => mqtt_purge_caches,
            REQUEST_PLATFORM_DATA_ROUTE => mqtt_request_platform_data,
            SCENE_NEXT_ROUTE => mqtt_scene_next,
            SCENE_PREV_ROUTE => mqtt_scene_prev,
            NUMBER_COMMAND_ROUTE => mqtt_number_command,
            HUMIDIFIER_SET_MODE_ROUTE => mqtt_device_set_work_mode,
            SET_WORK_MODE_ROUTE => mqtt_device_set_work_mode,
            MUSIC_SENSITIVITY_COMMAND_ROUTE =>
                crate::hass_mqtt::number::mqtt_music_sensitivity_command,
            MUSIC_SENSITIVITY_CLEAR_ROUTE =>
                crate::hass_mqtt::number::mqtt_clear_music_sensitivity_command,
            EFFECT_SPEED_COMMAND_ROUTE =>
                crate::hass_mqtt::number::mqtt_effect_speed_command,
            RIPPLE_FLOW_RATE_ROUTE =>
                crate::hass_mqtt::number::mqtt_ripple_flow_rate_command,
            HUMIDIFIER_SET_TARGET_ROUTE => mqtt_humidifier_set_target,
            SET_TEMPERATURE_ROUTE => mqtt_set_temperature,
            SET_MODE_SCENE_ROUTE => mqtt_set_mode_scene,
            SET_HDMI_SOURCE_ROUTE => mqtt_set_hdmi_source,
            SET_FAN_SPEED_ROUTE => crate::hass_mqtt::select::mqtt_set_fan_speed,
            SET_SCREEN_SYNC_ROUTE => crate::hass_mqtt::select::mqtt_set_screen_sync,
            SET_MUSIC_PALETTE_ROUTE => mqtt_set_music_palette,
            FAN_SET_PERCENTAGE_ROUTE => crate::hass_mqtt::fan::mqtt_fan_set_percentage,
            FAN_COMMAND_ROUTE => crate::hass_mqtt::fan::mqtt_fan_command,
            ENERGY_COUNTER_ROUTE => mqtt_energy_counter,
            AUTO_STOP_ROUTE => crate::hass_mqtt::switch::mqtt_set_auto_stop,
            SET_PIXELS_ROUTE => mqtt_set_pixels,
            SET_GROUP_WHITE_ROUTE => mqtt_set_group_white,
            SET_POWER_MEMORY_ROUTE => crate::hass_mqtt::select::mqtt_set_power_memory,
            SET_BRIGHTNESS_PREF_ROUTE => crate::hass_mqtt::number::mqtt_set_brightness_pref,
            ONETAP_ADJUST_ROUTE => mqtt_onetap_adjust,
            SET_MOTION_DISTANCE_ROUTE => crate::hass_mqtt::select::mqtt_set_motion_distance,
            SET_MOTION_TIMEOUT_ROUTE => crate::hass_mqtt::number::mqtt_set_motion_timeout,
        }
    };
}

#[cfg(test)]
macro_rules! emit_mqtt_route_pairings {
    ($($pattern:expr => $handler:path),+ $(,)?) => {
        /// `(pattern, handler_label)` for every registered MQTT route.
        /// Generated from the same table as the live `.route()` calls.
        pub(crate) const MQTT_ROUTE_PAIRINGS: &[(&str, &str)] = &[
            $(($pattern, stringify!($handler)),)+
        ];
    };
}

#[cfg(test)]
mqtt_routes!(emit_mqtt_route_pairings);

/// Production registers on a live `MqttRouter`; tests record patterns without
/// a broker. Both go through `bind_mqtt_command_routes`, so each route is
/// always present in the effective registration path.
enum MqttRouteBind<'a> {
    Live(&'a mut MqttRouter<StateHandle>),
    #[cfg(test)]
    Record(&'a mut Vec<String>),
}

async fn bind_one_mqtt_route<T, F>(
    bind: &mut MqttRouteBind<'_>,
    path: String,
    handler: F,
) -> anyhow::Result<()>
where
    F: MakeDispatcher<T, StateHandle>,
{
    match bind {
        MqttRouteBind::Live(router) => {
            router.route(path, handler).await?;
            Ok(())
        }
        #[cfg(test)]
        MqttRouteBind::Record(patterns) => {
            let _ = handler;
            patterns.push(path);
            Ok(())
        }
    }
}

/// Register every command topic. Feature flags belong in handlers, not here.
async fn bind_mqtt_command_routes(
    bind: &mut MqttRouteBind<'_>,
    disco_prefix: &str,
) -> anyhow::Result<()> {
    macro_rules! register_mqtt_routes {
        ($($pattern:expr => $handler:path),+ $(,)?) => {
            $(
                if !is_repeated_status_route($pattern, disco_prefix) {
                    bind_one_mqtt_route(
                        bind,
                        resolve_mqtt_route_pattern($pattern, disco_prefix),
                        $handler,
                    )
                    .await?;
                }
            )+
        };
    }
    mqtt_routes!(register_mqtt_routes);
    Ok(())
}

type MqttDispatchTask = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Reserve MQTT command order before the command futures are spawned.
///
/// The device control semaphore prevents overlapping hardware requests, but tasks
/// spawned from consecutive broker messages can reach that semaphore out of order.
/// A small queue per normalized device id preserves broker arrival order without
/// making a slow device block commands for every other device.
#[derive(Default)]
struct MqttDispatchQueues {
    by_device: HashMap<String, tokio::sync::mpsc::UnboundedSender<MqttDispatchTask>>,
}

impl MqttDispatchQueues {
    async fn enqueue_boxed(&mut self, topic: &str, state: &StateHandle, task: MqttDispatchTask) {
        let Some(device_key) = mqtt_device_dispatch_key(state, topic).await else {
            tokio::spawn(task);
            return;
        };
        let task = after_earlier_segments(topic, state, task);

        let sender = self
            .by_device
            .entry(device_key.clone())
            .or_insert_with(|| start_mqtt_dispatch_queue(device_key.clone()))
            .clone();

        if let Err(error) = sender.send(task) {
            // The worker only exits when all senders are dropped, so this is a
            // shutdown/recovery path. Restart the lane rather than violating
            // device ordering with an independent fallback task.
            self.by_device.remove(&device_key);
            log::error!(
                "MQTT dispatch queue for device {device_key} closed unexpectedly; \
                 restarting it"
            );
            let replacement = start_mqtt_dispatch_queue(device_key.clone());
            match replacement.send(error.0) {
                Ok(()) => {
                    self.by_device.insert(device_key, replacement);
                }
                Err(_) => {
                    log::error!(
                        "Replacement MQTT dispatch queue for device {device_key} \
                         also closed; dropping the current message"
                    );
                }
            }
        }
    }
}

/// A command for a segment is done once it has joined a batch, before that is
/// sent (see `State::batch_segment`). Any other command for the device waits
/// for the batch, or switching a lamp off could be followed by a colour that
/// lights it up again.
fn after_earlier_segments(
    topic: &str,
    state: &StateHandle,
    task: MqttDispatchTask,
) -> MqttDispatchTask {
    let label = match mqtt_device_dispatch_label(topic) {
        Some(label) if !is_segment_command(topic) => label.to_string(),
        _ => return task,
    };
    let state = state.clone();
    Box::pin(async move {
        state.segments_sent(&label).await;
        task.await;
    })
}

struct MqttDispatchRequest {
    topic: String,
    task: MqttDispatchTask,
}

fn start_mqtt_dispatch_scheduler(
    state: StateHandle,
) -> tokio::sync::mpsc::UnboundedSender<MqttDispatchRequest> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(run_mqtt_dispatch_scheduler(state, receiver));
    sender
}

async fn run_mqtt_dispatch_scheduler(
    state: StateHandle,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<MqttDispatchRequest>,
) {
    let mut queues = MqttDispatchQueues::default();
    while let Some(request) = receiver.recv().await {
        queues
            .enqueue_boxed(&request.topic, &state, request.task)
            .await;
    }
}

fn start_mqtt_dispatch_queue(
    device_key: String,
) -> tokio::sync::mpsc::UnboundedSender<MqttDispatchTask> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(run_mqtt_dispatch_queue(device_key, receiver));
    sender
}

async fn run_mqtt_dispatch_queue(
    device_key: String,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<MqttDispatchTask>,
) {
    while let Some(task) = receiver.recv().await {
        // Isolate panics to the current command so one bad handler cannot drop
        // every later command already queued for this device.
        if let Err(error) = tokio::spawn(task).await {
            log::error!("MQTT dispatch task for device {device_key} panicked: {error}");
        }
    }
}

fn mqtt_device_dispatch_label(topic: &str) -> Option<&str> {
    device_id_segment(topic)
}

async fn mqtt_device_dispatch_key(state: &StateHandle, topic: &str) -> Option<String> {
    let label = mqtt_device_dispatch_label(topic)?;
    let device = state.resolve_device(label).await?;

    let normalized: String = device
        .id
        .chars()
        .filter(|character| *character != ':' && *character != ' ')
        .map(|character| character.to_ascii_lowercase())
        .collect();

    (!normalized.is_empty()).then_some(normalized)
}

/// How frequently we re-assert that we are online by publishing to the
/// availability topic.
///
/// We publish availability without the retain flag, which means that only
/// the clients that are subscribed to the availability topic *at the moment
/// we publish* will ever see it.
///
/// hass subscribes to our availability topic as a side effect of setting up
/// each entity from its discovery config, so immediately after we (re)publish
/// our discovery configs there is a window in which hass has not yet
/// subscribed. `register_with_hass` sleeps for `10ms * number_of_entities`
/// to try to stay ahead of that, but on a busy hass startup -- a host reboot,
/// or a core update, where hass is creating thousands of entities across all
/// of its integrations -- setting up our entities can take minutes rather
/// than milliseconds.
///
/// When that happens the single "online" message is delivered to nobody, and
/// because nothing ever publishes it again, every one of our entities stays
/// `unavailable` in hass until the user manually restarts us, even though we
/// are connected to the broker and happily polling Govee.
/// See <https://github.com/wez/govee2mqtt/issues/572>,
/// <https://github.com/wez/govee2mqtt/issues/227> and
/// <https://github.com/wez/govee2mqtt/issues/110>.
///
/// Re-asserting availability on an interval bounds that window to the
/// interval, without needing to make any assumptions about how long hass
/// takes to subscribe.
const HASS_AVAILABILITY_INTERVAL: tokio::time::Duration = tokio::time::Duration::from_secs(60);

/// How long to wait after an unexpected disconnect for libmosquitto to
/// reconnect. Its loop thread exits on errors it treats as fatal and then
/// sends no further event, so we return an error, which ends the process
/// and lets the supervisor restart us. A broker outage longer than this
/// restarts us too, so it is long enough to ride out a broker host reboot.
const MQTT_RECONNECT_GRACE: tokio::time::Duration = tokio::time::Duration::from_secs(300);

/// Monotonic counter used to debounce `mqtt_homeassitant_status`: each
/// "online" status bumps this, and a pending re-registration checks it
/// after its delay to see if a newer status message has superseded it.
static HASS_STATUS_GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(clap::Parser, Debug)]
pub struct HassArguments {
    /// The mqtt broker hostname or address.
    /// You may also set this via the GOVEE_MQTT_HOST environment variable.
    #[arg(long, global = true)]
    mqtt_host: Option<String>,

    /// The mqtt broker port
    /// You may also set this via the GOVEE_MQTT_PORT environment variable.
    /// If unspecified, uses 1883, or 8883 with TLS
    #[arg(long, global = true)]
    mqtt_port: Option<u16>,

    /// Connect to the mqtt broker with TLS, trusting the system's
    /// certificate authorities.
    /// You may also set GOVEE_MQTT_TLS=true via the environment.
    #[arg(long, global = true)]
    mqtt_tls: bool,

    /// Connect to the mqtt broker with TLS, trusting the certificate
    /// authority in this PEM file or directory.
    /// You may also set this via the GOVEE_MQTT_CA environment variable.
    #[arg(long, global = true)]
    mqtt_ca: Option<PathBuf>,

    /// The username to authenticate against the broker
    /// You may also set this via the GOVEE_MQTT_USER environment variable.
    #[arg(long, global = true)]
    mqtt_username: Option<String>,

    /// The password to authenticate against the broker
    /// You may also set this via the GOVEE_MQTT_PASSWORD environment variable.
    #[arg(long, global = true)]
    mqtt_password: Option<String>,

    #[arg(long, global = true)]
    mqtt_bind_address: Option<String>,

    /// The MQTT discovery prefix configured in Home Assistant.
    /// You may also set this via the GOVEE_HASS_DISCOVERY_PREFIX environment
    /// variable. If unspecified, uses "homeassistant".
    #[arg(long, global = true)]
    hass_discovery_prefix: Option<String>,

    /// The temperature scale to use when showing temperature values as
    /// entities in home assistant. Can be either "C" or "F" for Celsius
    /// or Fahrenheit respectively.
    /// You may also set this via the GOVEE_TEMPERATURE_SCALE environment
    /// variable.
    #[arg(long, global = true)]
    temperature_scale: Option<String>,
}

impl HassArguments {
    pub fn opt_mqtt_host(&self) -> anyhow::Result<Option<String>> {
        match &self.mqtt_host {
            Some(h) => Ok(Some(h.to_string())),
            None => opt_env_var("GOVEE_MQTT_HOST"),
        }
    }

    pub fn mqtt_host(&self) -> anyhow::Result<String> {
        self.opt_mqtt_host()?.ok_or_else(|| {
            anyhow::anyhow!(
                "Please specify the mqtt broker either via the \
                --mqtt-host parameter or by setting $GOVEE_MQTT_HOST"
            )
        })
    }

    pub fn mqtt_port(&self) -> anyhow::Result<u16> {
        let port = match self.mqtt_port {
            Some(p) => Some(p),
            None => opt_env_var("GOVEE_MQTT_PORT")?,
        };
        match port {
            Some(port) => Ok(port),
            None => Ok(if self.mqtt_tls_ca()?.is_some() {
                8883
            } else {
                1883
            }),
        }
    }

    /// Who to trust for a TLS connection to the broker,
    /// or `None` to connect without TLS
    fn mqtt_tls_ca(&self) -> anyhow::Result<Option<CaLocation>> {
        let ca = match &self.mqtt_ca {
            Some(path) => Some(path.clone()),
            None => opt_env_var::<PathBuf>("GOVEE_MQTT_CA")?,
        };
        if let Some(ca) = ca {
            return classify_ca(ca).map(Some).context("GOVEE_MQTT_CA");
        }

        let tls = self.mqtt_tls
            || match opt_env_var::<String>("GOVEE_MQTT_TLS")? {
                Some(value) => crate::lan_api::truthy(&value).context("GOVEE_MQTT_TLS")?,
                None => false,
            };
        if tls {
            return system_ca_location().map(Some).context("GOVEE_MQTT_TLS");
        }

        Ok(None)
    }

    pub fn mqtt_username(&self) -> anyhow::Result<Option<String>> {
        match self.mqtt_username.clone() {
            Some(u) => Ok(Some(u)),
            None => opt_env_var("GOVEE_MQTT_USER"),
        }
    }

    pub fn mqtt_password(&self) -> anyhow::Result<Option<String>> {
        match self.mqtt_password.clone() {
            Some(u) => Ok(Some(u)),
            None => opt_env_var("GOVEE_MQTT_PASSWORD"),
        }
    }

    pub fn hass_discovery_prefix(&self) -> anyhow::Result<String> {
        let prefix = match &self.hass_discovery_prefix {
            Some(p) => Some(p.to_string()),
            None => opt_env_var("GOVEE_HASS_DISCOVERY_PREFIX")?,
        };
        Ok(normalize_discovery_prefix(prefix.as_deref()))
    }

    pub fn temperature_scale(&self) -> anyhow::Result<TemperatureScale> {
        match &self.temperature_scale {
            Some(s) => Ok(s.parse()?),
            None => {
                Ok(opt_env_var("GOVEE_TEMPERATURE_SCALE")?.unwrap_or(TemperatureScale::Celsius))
            }
        }
    }
}

/// A blank value means the default, and stray slashes would produce topics
/// that Home Assistant does not watch.
fn normalize_discovery_prefix(prefix: Option<&str>) -> String {
    let prefix = prefix.unwrap_or_default().trim().trim_matches('/');
    if prefix.is_empty() {
        "homeassistant".to_string()
    } else {
        prefix.to_string()
    }
}

#[derive(Clone)]
pub struct HassClient {
    client: Client,
}

impl HassClient {
    async fn register_with_hass(&self, state: &StateHandle) -> anyhow::Result<()> {
        // Taken first: a device that appears while we work is picked up later
        let known: Vec<ServiceDevice> = state
            .devices()
            .await
            .into_iter()
            .filter(|d| d.is_announceable())
            .collect();
        let entities = enumerate_all_entites(state).await?;

        // Register the configs
        log::trace!("register_with_hass: register entities");
        entities.publish_config(state, self).await?;
        state.note_announced_devices(&known).await;

        self.finish_registration(state, &entities).await
    }

    /// Tells Home Assistant about devices that turned up after registration,
    /// such as a light that was slow to answer LAN discovery, or that the
    /// Platform API has only now described. Only their own configs are
    /// published, so that this doesn't bring back entities that were deleted
    /// for other devices.
    async fn register_late_devices(
        &self,
        state: &StateHandle,
        devices: &[ServiceDevice],
    ) -> anyhow::Result<()> {
        for device in devices {
            if state.was_announced(&device.id).await {
                log::info!("Govee now describes {device}; updating it in Home Assistant");
            } else {
                log::info!("Found {device} after startup; adding it to Home Assistant");
            }
        }
        let mut entities = EntityList::new();
        enumerate_entities_for_devices(devices, state, &mut entities).await;
        entities.publish_config(state, self).await?;
        state.note_announced_devices(devices).await;

        self.finish_registration(state, &entities).await
    }

    /// What follows the configs: availability, then the current state
    async fn finish_registration(
        &self,
        state: &StateHandle,
        entities: &EntityList,
    ) -> anyhow::Result<()> {
        // Allow hass extra time to register the entities before
        // we mark them as available
        let delay = tokio::time::Duration::from_millis((10 * entities.len()) as u64);
        log::info!(
            "Wait {delay:?} for hass to settle on {} entity configs",
            entities.len()
        );
        tokio::time::sleep(delay).await;

        // Mark as available
        log::trace!("register_with_hass: mark as online");
        self.publish(availability_topic(), "online")
            .await
            .context("online -> availability_topic")?;

        for device in state.devices().await {
            self.publish_device_availability(&device).await?;
        }

        // report initial state
        log::trace!("register_with_hass: reporting state");
        entities.notify_state(self).await.context("notify_state")?;

        log::trace!("register_with_hass: done");

        Ok(())
    }

    /// Retained, so that Home Assistant gets it whenever it subscribes. A
    /// stopped bridge is still covered by the bridge availability topic.
    async fn publish_device_availability(&self, device: &ServiceDevice) -> anyhow::Result<()> {
        if !device_availability_enabled() {
            return Ok(());
        }
        let topic = device_availability_topic_for_id(&topic_safe_id(device));
        // Each setting only brings in its own evidence
        let cloud_online = offline_unavailable_enabled()
            .then(|| device.device_state().and_then(|state| state.online))
            .flatten();
        let lan_silent =
            lan_offline_unavailable_enabled() && device.lan_stopped_answering(Utc::now());
        let payload = device_availability_payload(cloud_online, lan_silent);
        log::trace!("{topic} -> {payload}");
        self.client
            .publish(topic, payload, QoS::AtMostOnce, true)
            .await?;
        Ok(())
    }

    pub async fn publish<T: AsRef<str> + std::fmt::Display, P: AsRef<[u8]> + std::fmt::Display>(
        &self,
        topic: T,
        payload: P,
    ) -> anyhow::Result<()> {
        log::trace!("{topic} -> {payload}");
        self.client
            .publish(topic, payload, QoS::AtMostOnce, false)
            .await?;
        Ok(())
    }

    pub async fn publish_obj<T: AsRef<str> + std::fmt::Display, P: Serialize>(
        &self,
        topic: T,
        payload: P,
    ) -> anyhow::Result<()> {
        let payload = serde_json::to_string(&payload)?;
        log::trace!("{topic} -> {payload}");
        self.client
            .publish(topic, payload, QoS::AtMostOnce, false)
            .await?;
        Ok(())
    }

    pub async fn publish_obj_retained<T: AsRef<str> + std::fmt::Display, P: Serialize>(
        &self,
        topic: T,
        payload: P,
    ) -> anyhow::Result<()> {
        let payload = serde_json::to_string(&payload)?;
        log::trace!("{topic} -> {payload} (retained)");
        self.client
            .publish(topic, payload, QoS::AtMostOnce, true)
            .await?;
        Ok(())
    }

    /// Publishes at QoS 1, for messages the broker must not drop. With
    /// retain, it keeps them for when we subscribe again after a restart.
    pub async fn publish_reliably<
        T: AsRef<str> + std::fmt::Display,
        P: AsRef<[u8]> + std::fmt::Display,
    >(
        &self,
        topic: T,
        payload: P,
        retain: bool,
    ) -> anyhow::Result<()> {
        log::trace!("{topic} -> {payload}");
        self.client
            .publish(topic, payload, QoS::AtLeastOnce, retain)
            .await?;
        Ok(())
    }

    pub async fn advise_hass_of_light_state(
        &self,
        device: &ServiceDevice,
        state: &StateHandle,
    ) -> anyhow::Result<()> {
        self.publish_device_availability(device).await?;

        let mut entities = EntityList::new();
        enumerate_entities_for_device(device, state, &mut entities).await?;
        entities.notify_state(self).await?;

        Ok(())
    }
}

pub fn topic_safe_string(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        if c == ':' || c == ' ' || c == '\\' || c == '/' || c == '\'' || c == '"' {
            result.push('_');
        } else {
            result.push(c.to_ascii_lowercase());
        }
    }
    result
}

pub fn topic_safe_id(device: &ServiceDevice) -> String {
    let mut id = device.id.to_string();
    id.retain(|c| c != ':');
    id.retain(|c| c != ' ');
    id
}

pub fn switch_instance_state_topic(device: &ServiceDevice, instance: &str) -> String {
    format!(
        "gv2mqtt/switch/{id}/{instance}/state",
        id = topic_safe_id(device)
    )
}

/// Holds the retained EnergyCounterState of a plug. Home Assistant
/// doesn't subscribe to it, see mqtt_energy_counter
pub fn energy_counter_topic(device: &ServiceDevice) -> String {
    format!("gv2mqtt/energy/{id}/counter", id = topic_safe_id(device))
}

pub fn light_state_topic(device: &ServiceDevice) -> String {
    format!("gv2mqtt/light/{id}/state", id = topic_safe_id(device))
}

/// The topic on which we publish event states for a device's event
/// capability (eg: ice-maker-full, water-empty). The matching HASS event
/// entity subscribes to this topic.
pub fn event_state_topic(device: &ServiceDevice, instance: &str) -> String {
    format!(
        "gv2mqtt/event/{id}/{inst}/state",
        id = topic_safe_id(device),
        inst = topic_safe_string(instance)
    )
}

pub fn light_segment_state_topic(device: &ServiceDevice, segment: u32) -> String {
    format!(
        "gv2mqtt/light/{id}/state/{segment}",
        id = topic_safe_id(device)
    )
}

pub fn light_zone_state_topic(device: &ServiceDevice, slug: &str) -> String {
    format!(
        "gv2mqtt/light/{id}/zone/{slug}/state",
        id = topic_safe_id(device)
    )
}

/// All entities use the same topic so that we can mark unavailable
/// via last-will
pub fn availability_topic() -> String {
    "gv2mqtt/availability".to_string()
}

pub fn device_availability_topic_for_id(id: &str) -> String {
    format!("gv2mqtt/{id}/availability")
}

/// Whether devices that Govee reports as offline become unavailable in Home
/// Assistant. Off by default, because Govee's report is not always right.
pub fn offline_unavailable_enabled() -> bool {
    std::env::var("GOVEE_OFFLINE_UNAVAILABLE")
        .map(|v| v == "true")
        .unwrap_or(false)
}

/// Whether devices that stop answering LAN status requests become
/// unavailable. Off by default, because a busy network can drop replies.
pub fn lan_offline_unavailable_enabled() -> bool {
    std::env::var("GOVEE_LAN_OFFLINE_UNAVAILABLE")
        .map(|v| v == "true")
        .unwrap_or(false)
}

/// Whether device entities depend on a per-device availability topic
pub fn device_availability_enabled() -> bool {
    offline_unavailable_enabled() || lan_offline_unavailable_enabled()
}

/// From Govee only an explicit "offline" counts; LAN and IoT updates do not
/// say.
fn device_availability_payload(cloud_online: Option<bool>, lan_silent: bool) -> &'static str {
    if cloud_online == Some(false) || lan_silent {
        "offline"
    } else {
        "online"
    }
}

pub fn oneclick_topic() -> anyhow::Result<CommandTopic> {
    crate::hass_mqtt::command_routes::instantiate_route(ONECLICK_ROUTE, &[])
}

pub fn purge_cache_topic() -> anyhow::Result<CommandTopic> {
    crate::hass_mqtt::command_routes::instantiate_route(PURGE_CACHES_ROUTE, &[])
}

#[derive(Deserialize)]
pub struct IdParameter {
    pub id: String,
}

#[derive(Deserialize)]
struct MusicPaletteCommand {
    style: String,
    colors: Vec<String>,
    #[serde(default = "default_music_sensitivity")]
    sensitivity: u8,
    /// Background colour for the styles that take one (Hopping and Star on
    /// the fragmented dialect). Off when absent.
    #[serde(default)]
    background: Option<String>,
    /// The app's Soft switch for the styles whose colour is inline.
    #[serde(default)]
    calm: bool,
}

/// What the Govee app sends when no background colour is chosen: all
/// channels at 1, read as "off".
const BACKGROUND_OFF: [u8; 3] = [0x01, 0x01, 0x01];

/// Brightness for the `33 04` frame that opens a fragmented music write,
/// mirroring the app, which sends the current slider value. Falls back to
/// 100 when the bridge has no usable reading.
fn music_brightness(device: &ServiceDevice) -> u8 {
    device
        .device_state()
        .map(|state| state.brightness)
        .filter(|brightness| (1..=100).contains(brightness))
        .unwrap_or(100)
}

/// Build the frames for a style on a device from the parsed payload, in
/// whichever dialect the SKU speaks (`src/music.rs`).
fn music_palette_frames(
    device: &ServiceDevice,
    dialect: crate::music::MusicDialect,
    style: &crate::music::MusicStyle,
    command: &MusicPaletteCommand,
) -> anyhow::Result<Vec<String>> {
    use crate::music::{MusicDialect, StyleShape};

    let colors = command
        .colors
        .iter()
        .map(|color| crate::music::parse_hex_color(color))
        .collect::<anyhow::Result<Vec<_>>>()?;
    anyhow::ensure!(!colors.is_empty(), "colors must list at least one colour");

    let background = command
        .background
        .as_deref()
        .map(crate::music::parse_hex_color)
        .transpose()?;
    if background.is_some() && !matches!(style.shape, StyleShape::Background { .. }) {
        anyhow::bail!(
            "style {:?} takes no background colour on {}",
            style.name,
            device.sku
        );
    }

    // The parameter bytes that follow the colours. `None` is a style whose
    // colour travels in the activation frame instead.
    let tail = match style.shape {
        StyleShape::Palette(tail) => Some(tail.to_vec()),
        StyleShape::Background { brightness, suffix } => {
            let mut tail = background.unwrap_or(BACKGROUND_OFF).to_vec();
            tail.push(brightness);
            tail.extend_from_slice(suffix);
            Some(tail)
        }
        StyleShape::Inline => None,
    };

    let encoded = match (dialect, tail) {
        (MusicDialect::Classic, _) => crate::ble::Base64HexBytes::encode_for_sku(
            "Generic:Light",
            &crate::ble::SetMusicPalette {
                profile: style.profile,
                colors,
                sensitivity: command.sensitivity,
            },
        )?,
        (MusicDialect::Fragmented { .. }, None) => {
            if colors.len() > 1 {
                log::warn!(
                    "{} {} takes one colour; the light keeps the first and drops the rest",
                    device.sku,
                    style.name
                );
            }
            let color = *colors
                .first()
                .context("colors must list at least one colour")?;
            crate::ble::Base64HexBytes::encode_for_sku(
                "Generic:Light",
                &crate::ble::SetMusicInline {
                    profile: style.profile,
                    color,
                    calm: command.calm,
                    brightness: music_brightness(device),
                    sensitivity: command.sensitivity,
                },
            )?
        }
        (MusicDialect::Fragmented { tail_max }, Some(tail)) => {
            crate::ble::Base64HexBytes::encode_for_sku(
                "Generic:Light",
                &crate::ble::SetMusicPaletteFragmented {
                    profile: style.profile,
                    colors,
                    tail,
                    tail_max,
                    brightness: music_brightness(device),
                    sensitivity: command.sensitivity,
                },
            )?
        }
    };
    Ok(encoded.base64())
}

fn default_music_sensitivity() -> u8 {
    crate::platform_api::DEFAULT_MUSIC_SENSITIVITY
}

/// Parse `"1-3,7"` style 1-based ranges into 0-based indices below `limit`.
fn parse_one_based_ranges(spec: &str, limit: u32) -> anyhow::Result<Vec<u32>> {
    let mut out = vec![];
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let a: u32 = a
            .parse()
            .with_context(|| format!("bad number in {part:?}"))?;
        let b: u32 = b
            .parse()
            .with_context(|| format!("bad number in {part:?}"))?;
        anyhow::ensure!(
            a >= 1 && a <= b && b <= limit,
            "range {part:?} is outside 1..={limit}"
        );
        out.extend((a - 1)..b);
    }
    anyhow::ensure!(!out.is_empty(), "no positions given in {spec:?}");
    Ok(out)
}

#[derive(serde::Deserialize, Debug)]
struct SetPixelsCommand {
    /// `"1-3:ff0000,5:#00ff00"`: 1-based light numbers, like the Govee app
    leds: String,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    speed: Option<u8>,
    #[serde(default)]
    brightness: Option<u8>,
}

fn build_pixel_picture(
    command: &SetPixelsCommand,
    light_count: u16,
) -> anyhow::Result<crate::ble::PixelPicture> {
    let mut colors = vec![];
    for part in command
        .leds
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let (range, color) = part
            .rsplit_once(':')
            .with_context(|| format!("expected LIGHTS:RRGGBB, got {part:?}"))?;
        let lights = parse_one_based_ranges(range, light_count as u32)?
            .into_iter()
            .map(|i| i as u16)
            .collect();
        colors.push((crate::music::parse_hex_color(color.trim())?, lights));
    }
    Ok(crate::ble::PixelPicture {
        light_count,
        colors,
        background: match &command.background {
            Some(text) => crate::music::parse_hex_color(text.trim())?,
            None => [0, 0, 0],
        },
        speed: command.speed.unwrap_or(0),
        brightness: command.brightness.unwrap_or(100),
    })
}

/// `gv2mqtt/<id>/set-pixels` with a JSON payload like
/// `{"leds": "1-3:ff0000,5:00ff00", "background": "000000", "speed": 0}`.
///
/// Sends a per-light picture over LAN to the permanent outdoor lights
/// (H706A/B/C). Lights not listed show the background colour.
async fn mqtt_set_pixels(
    Payload(payload): Payload<String>,
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let command: SetPixelsCommand = serde_json::from_str(&payload)
        .with_context(|| format!("parsing set-pixels payload {payload:?}"))?;
    let device = state.resolve_device_for_control(&id).await?;
    let light_count = crate::service::state::State::light_count_for(&device)
        .with_context(|| format!("light count of {device} is unknown"))?;
    let picture = build_pixel_picture(&command, light_count)?;
    state.device_set_pixel_picture(&device, &picture).await
}

#[derive(serde::Deserialize, Debug)]
struct SetGroupWhiteCommand {
    /// `"5-8"`: 1-based group numbers
    groups: String,
    kelvin: u32,
}

/// `gv2mqtt/<id>/set-group-white` with a JSON payload like
/// `{"groups": "5-8", "kelvin": 2700}`.
///
/// Turns whole groups to real white (the white LEDs, 2000-9000 K) over LAN
/// on the permanent outdoor lights (H706A/B/C).
async fn mqtt_set_group_white(
    Payload(payload): Payload<String>,
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let command: SetGroupWhiteCommand = serde_json::from_str(&payload)
        .with_context(|| format!("parsing set-group-white payload {payload:?}"))?;
    let device = state.resolve_device_for_control(&id).await?;
    let group_count = device
        .supports_segmented_rgb()
        .map(|range| range.end)
        .unwrap_or(crate::ble::GROUP_MASK_MAX_GROUPS)
        .min(crate::ble::GROUP_MASK_MAX_GROUPS);
    let groups = parse_one_based_ranges(&command.groups, group_count)?;
    state
        .device_set_group_white(&device, &groups, command.kelvin)
        .await
}

fn music_palette_enabled(value: Option<&str>) -> bool {
    value == Some("true")
}

/// `gv2mqtt/<id>/set-music-palette` with a JSON payload like
/// `{"style": "Rhythm", "colors": ["#0000ff", "#ff0000"], "sensitivity": 99}`.
///
/// Programs music mode with a caller-chosen palette over LAN, for the SKUs
/// mapped in `src/music.rs`. Opt-in: the topic only acts when
/// `GOVEE_MUSIC_PALETTE=true` is set. Documented in docs/MUSIC_MODE.md.
async fn mqtt_set_music_palette(
    Payload(payload): Payload<String>,
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let configured = std::env::var(MUSIC_PALETTE_ENV_VAR).ok();
    let enabled = music_palette_enabled(configured.as_deref());
    anyhow::ensure!(
        enabled,
        "set-music-palette is opt-in: set GOVEE_MUSIC_PALETTE=true to enable it"
    );

    let command: MusicPaletteCommand = serde_json::from_str(&payload)
        .with_context(|| format!("parsing set-music-palette payload {payload:?}"))?;

    let device = state.resolve_device_for_control(&id).await?;

    let (dialect, style) =
        crate::music::music_style(&device.sku, &command.style).ok_or_else(|| {
            match crate::music::music_styles(&device.sku) {
                Some(styles) => anyhow::anyhow!(
                    "style {:?} is not mapped for {}; mapped styles: {}",
                    command.style,
                    device.sku,
                    styles.join(", ")
                ),
                None if crate::music::music_styles_read_back_only(&device.sku) => {
                    anyhow::anyhow!(
                        "the music styles of {} are known, but palette frames have \
                         not been tried on it yet",
                        device.sku
                    )
                }
                None => anyhow::anyhow!(
                    "{} has no music profile table entry yet; \
                 docs/MUSIC_MODE.md describes how to map a new SKU",
                    device.sku
                ),
            }
        })?;

    let frames = music_palette_frames(&device, dialect, style, &command)?;
    state.device_set_music_palette(&device, frames).await
}

/// Someone pressed the "Scene Next" button
async fn mqtt_scene_next(
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    scene_cycle(&state, &id, 1).await
}

/// Someone pressed the "Scene Previous" button
async fn mqtt_scene_prev(
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    scene_cycle(&state, &id, -1).await
}

async fn mqtt_onetap_adjust(
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let device = state.resolve_device_for_control(&id).await?;
    state.device_trigger_onetap_adjust(&device).await?;
    Ok(())
}

/// Computes the target scene index for cycling.
/// Returns the index into `scenes` to activate.
fn compute_scene_cycle_index(
    scenes: &[String],
    current_name: Option<&str>,
    direction: i32,
) -> usize {
    let total = scenes.len() as i32;
    match current_name.and_then(|name| scenes.iter().position(|n| n.eq_ignore_ascii_case(name))) {
        Some(idx) => ((idx as i32 + direction).rem_euclid(total)) as usize,
        None => {
            if direction > 0 {
                0
            } else {
                (total - 1) as usize
            }
        }
    }
}

/// Shared logic for scene next/prev cycling
async fn scene_cycle(state: &StateHandle, id: &str, direction: i32) -> anyhow::Result<()> {
    // Acquire Coordinator first to prevent races with concurrent scene changes
    let coord = state.resolve_device_for_control(id).await?;

    let catalog = state.device_list_scenes_categorized(&coord).await?;
    let flat: Vec<String> = catalog
        .into_iter()
        .flat_map(|cat| cat.scenes.into_iter().map(|s| s.name))
        .collect();

    if flat.is_empty() {
        anyhow::bail!("No scenes available for device {id}");
    }

    let current_name = coord.active_scene_name().map(|s| s.to_string());
    let new_idx = compute_scene_cycle_index(&flat, current_name.as_deref(), direction);

    let target_scene = &flat[new_idx];

    log::info!(
        "Scene cycle {}: {} -> {} (index {} of {})",
        if direction > 0 { "next" } else { "prev" },
        current_name.as_deref().unwrap_or("None"),
        target_scene,
        new_idx,
        flat.len()
    );

    state.device_set_scene(&coord, target_scene).await?;

    Ok(())
}

/// Someone clicked the "Request Platform API State" button
async fn mqtt_request_platform_data(
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let device = state.resolve_device_read_only(&id).await?;
    log::info!("Request Platform API State for {device}");
    if !state.poll_platform_api(&device).await? {
        log::warn!("Unable to poll platform API for {device}");
    }
    Ok(())
}

#[derive(Deserialize, Debug, Clone)]
struct HassLightCommand {
    state: String,
    /// Kelvin, because the light config sets `color_temp_kelvin`
    color_temp: Option<u32>,
    color: Option<DeviceColor>,
    effect: Option<String>,
    brightness: Option<u8>,
    /// Home Assistant's `transition` attribute: the fade duration in
    /// seconds. See `ramp_brightness` for how it is honored.
    transition: Option<f64>,
}

impl HassLightCommand {
    /// Whether this asks for more than being switched on or off
    fn has_attributes(&self) -> bool {
        self.brightness.is_some()
            || self.color.is_some()
            || self.color_temp.is_some()
            || self.effect.is_some()
    }
}

/// What to run for the effect "None": the same command without an effect and,
/// unless it names a colour itself, with one that ends the effect. That is the
/// colour temperature or colour the light last reported, or warm white where
/// it reports neither.
fn leaving_effect(
    command: &HassLightCommand,
    state: Option<&DeviceState>,
    kelvin_range: Option<(u32, u32)>,
    rgb: bool,
) -> HassLightCommand {
    let mut command = command.clone();
    command.effect = None;
    if command.color.is_some() || command.color_temp.is_some() {
        return command;
    }

    let (color, color_temp) = colour_without_effect(state, kelvin_range, rgb);
    command.color = color;
    command.color_temp = color_temp;
    command
}

/// Whether the brightness goes before the power-on, for a light that needs a
/// power-on of its own and would flash at its previous brightness: with a
/// scene, and for the models it is known to suit, whenever there is a
/// brightness
fn brightness_goes_first(
    quirk: Option<&Quirk>,
    has_lan: bool,
    known_on: Option<bool>,
    command: &HassLightCommand,
) -> bool {
    let Some(quirk) = quirk.filter(|quirk| quirk.explicit_power_on) else {
        return false;
    };
    has_lan
        && known_on == Some(false)
        && command.brightness.is_some()
        && (command.effect.is_some() || quirk.brightness_before_power_on)
}

/// How long to wait between the power-on and the colour frame, if at all:
/// only for a quirked lamp, over the LAN, believed to be off, and only when
/// the command carries a colour or colour temperature and no effect
/// (effects are left as they are; a lamp already on takes the colour at
/// once). See `Quirk::power_on_colour_settle` and revived#11.
fn power_on_colour_settle(
    quirk: Option<&Quirk>,
    has_lan: bool,
    known_on: Option<bool>,
    command: &HassLightCommand,
) -> Option<Duration> {
    let settle = quirk?.power_on_colour_settle?;
    let carries_colour = command.color.is_some() || command.color_temp.is_some();
    if has_lan && known_on == Some(false) && carries_colour && command.effect.is_none() {
        Some(settle)
    } else {
        None
    }
}

/// The maximum accepted transition duration, in seconds. HA itself allows
/// arbitrarily large values; we clamp so that a stray number cannot hold
/// the device coordinator open essentially forever.
const TRANSITION_MAX_SECONDS: f64 = 3600.0;
/// Govee's LAN API guidance says consecutive commands should be at least
/// a second apart; we never send ramp steps any faster than this.
const TRANSITION_MIN_INTERVAL: Duration = Duration::from_secs(1);
/// For transitions long enough to allow it, aim for this many steps...
const TRANSITION_TARGET_STEPS: usize = 10;
/// ...and never exceed this many, regardless of how long the transition is.
const TRANSITION_MAX_STEPS: usize = 20;

/// Clamp a caller supplied transition duration to a sane range.
pub fn clamp_transition_seconds(seconds: f64) -> f64 {
    if seconds.is_finite() {
        seconds.clamp(0.0, TRANSITION_MAX_SECONDS)
    } else {
        0.0
    }
}

/// Plan a stepped brightness ramp of the given `duration`.
///
/// Returns `(num_steps, interval_between_steps)`. Longer transitions get
/// `TRANSITION_TARGET_STEPS..=TRANSITION_MAX_STEPS` evenly spaced steps;
/// the interval never drops below `TRANSITION_MIN_INTERVAL`, so shorter
/// transitions get fewer steps, degrading to a single final set when the
/// duration can't fit even one step at that rate.
pub fn transition_plan(duration: Duration) -> (usize, Duration) {
    let secs = duration.as_secs_f64().max(0.0);
    if secs <= 0.0 {
        return (1, Duration::ZERO);
    }

    let desired = (secs.round() as usize).clamp(TRANSITION_TARGET_STEPS, TRANSITION_MAX_STEPS);
    let mut interval = duration / (desired as u32);
    if interval < TRANSITION_MIN_INTERVAL {
        interval = TRANSITION_MIN_INTERVAL;
    }

    let steps = ((secs / interval.as_secs_f64()).floor() as usize).max(1);
    (steps, interval)
}

/// Whether a transition is long enough to fade. A shorter one has room for a
/// single step, which would only delay the change. Home Assistant can send
/// fractions of a second with an ordinary turn-on.
fn is_fade(duration: Duration) -> bool {
    transition_plan(duration).0 > 1
}

/// Compute the brightness values to send for a ramp from `from` to `to`
/// in `steps` linearly spaced increments, each with the number of the step
/// at which it is due.
///
/// The result always ends exactly at `to`, never repeats a value (rounding
/// can collapse adjacent steps for short ranges, and the step numbers skip
/// those), and is monotonic in the direction of the ramp.
pub fn ramp_values(from: u8, to: u8, steps: usize) -> Vec<(u32, u8)> {
    let steps = steps.max(1);
    let mut values: Vec<(u32, u8)> = Vec::with_capacity(steps);

    for i in 1..=steps {
        let v = from as f64 + (to as f64 - from as f64) * (i as f64 / steps as f64);
        let v = v.round().clamp(0.0, 255.0) as u8;
        if values.last().map(|(_, last)| *last) != Some(v) {
            values.push((i as u32, v));
        }
    }
    values
}

/// When to send the step numbered `step` of a ramp that began at `started`.
/// Counting from the start keeps the time each command takes from adding up,
/// and a step that is late still waits out the LAN API's minimum interval.
fn ramp_step_due(
    started: tokio::time::Instant,
    interval: Duration,
    step: u32,
    last_sent: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    let due = started + interval * step;
    match last_sent {
        Some(sent) => due.max(sent + TRANSITION_MIN_INTERVAL),
        None => due,
    }
}

/// Honor HA's `transition` attribute with a series of brightness commands,
/// because the LAN protocol has no fade primitive. Colour and colour
/// temperature are applied at the start of the ramp.
///
/// Runs in its own task and takes the device permit only for each step, so a
/// long fade never delays other commands. Any later control request for the
/// device ends it, and so does switching the lamp off some other way: the next
/// step would switch it on again.
async fn ramp_brightness(
    state: StateHandle,
    device: ServiceDevice,
    generation: u64,
    from: u8,
    to: u8,
    duration: Duration,
) -> anyhow::Result<()> {
    let (steps, interval) = transition_plan(duration);
    let values = ramp_values(from, to, steps);
    log::info!(
        "Transitioning {device} brightness {from} -> {to} over {duration:?} in {steps} steps"
    );

    let started = tokio::time::Instant::now();
    let mut last_sent = None;
    // As read back after the command that started the fade. Not every lamp is
    // woken by a brightness, and one that stays off gets the steps regardless.
    let mut was_on = state
        .device_by_id(&device.id)
        .await
        .and_then(|device| device.device_state())
        .is_some_and(|shown| shown.on);
    let last_step = values.len().saturating_sub(1);
    for (index, (step, value)) in values.into_iter().enumerate() {
        if interval > Duration::ZERO {
            tokio::time::sleep_until(ramp_step_due(started, interval, step, last_sent)).await;
        }
        let _permit = state.acquire_device_update_permit(&device).await?;
        if state.control_generation(&device.id).await != generation {
            log::info!("Transition for {device} superseded by a newer command");
            return Ok(());
        }
        match state.is_lan_lamp_on(&device).await {
            Some(false) if was_on => {
                log::info!("{device} was switched off during its transition, which ends here");
                return Ok(());
            }
            is_on => was_on |= is_on == Some(true),
        }
        let current = state.device_by_id(&device.id).await;
        last_sent = Some(tokio::time::Instant::now());
        let device = current.as_ref().unwrap_or(&device);
        // Only where the fade ends has to arrive, even through the cloud
        let result = if index == last_step {
            state.device_set_brightness(device, value).await
        } else {
            state.device_set_fade_step(device, value).await
        };
        carry_on_if_unconfirmed(result, device, "a fade step")?;
    }
    Ok(())
}

/// A lamp on a slow Wi-Fi link can miss every status query that follows a
/// command, although it took the command. For a fade that is no reason to
/// stop: the next step does not depend on the reply. Any other failure, such
/// as a command that could not be sent, still ends it.
fn carry_on_if_unconfirmed(
    result: anyhow::Result<()>,
    device: &impl std::fmt::Display,
    what: &str,
) -> anyhow::Result<()> {
    match result {
        Err(err) if err.downcast_ref::<StatusTimeout>().is_some() => {
            log::warn!(
                "{device} did not confirm {what}; carrying on. If this repeats, \
                 raise lan_query_attempts"
            );
            Ok(())
        }
        other => other,
    }
}

/// HASS is sending a command to a light
async fn mqtt_light_command(
    Payload(payload): Payload<String>,
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let applied = apply_light_command(&payload, &id, &state).await?;

    // The H2800 does not say what its zone lights now show when the main
    // light changes them, so ask it for its status
    if let Some(device) = applied {
        if wants_zone_status_refresh(&device) {
            let count = state
                .device_mut(&device.sku, &device.id)
                .await
                .note_mode_change();
            state.request_status_after_mode_change(&device.id, count);
        }
    }
    Ok(())
}

/// Whether a main light command that went through leaves the status of the
/// lamp's zone lights unknown
fn wants_zone_status_refresh(device: &ServiceDevice) -> bool {
    device.has_zone_light_entities()
}

/// Applies the command. Returns the device when a command other than `OFF`
/// went through, which is the one whose result may need a status request.
pub(crate) async fn apply_light_command(
    payload: &str,
    id: &str,
    state: &StateHandle,
) -> anyhow::Result<Option<ServiceDevice>> {
    let device = state.resolve_device_for_control(id).await?;

    let command: HassLightCommand = serde_json::from_str(payload)?;
    log::info!("Command for {device}: {payload}");

    let followup = run_light_command(state, &device, &command).await?;

    // Govee reports no status for a group, so what was last asked for stands
    // in for it. Without that, the light would stay "off" in Home Assistant
    // and its toggle could only ever send "on".
    if device.is_group() {
        state
            .assume_group_power(&device, command.state != "OFF")
            .await;
    }
    Ok(followup)
}

async fn run_light_command(
    state: &StateHandle,
    device: &Coordinator,
    command: &HassLightCommand,
) -> anyhow::Result<Option<ServiceDevice>> {
    let without_effect;
    let command = if command.effect.as_deref() == Some(NO_EFFECT) {
        without_effect = leaving_effect(
            command,
            device.device_state().as_ref(),
            device.get_color_temperature_range(),
            device.supports_rgb(),
        );
        &without_effect
    } else {
        command
    };
    let followup =
        (command.state != "OFF" && device.has_zone_light_entities()).then(|| (**device).clone());
    // The H7129's nightlight has a power toggle of its own, so brightness
    // does not have to stand in for it
    let is_light = device.device_type() == DeviceType::Light || device.is_h7129();

    if command.state == "OFF" {
        // A group has a power switch of its own, and Govee takes no brightness
        // below 1 for it
        if device.is_group() {
            state
                .device_power_on(device, false)
                .await
                .context("mqtt_light_command: state.device_power_on")?;
        } else if is_light {
            state
                .device_light_power_on(device, false)
                .await
                .context("mqtt_light_command: state.device_power_on")?;
        } else {
            state
                .device_set_brightness(device, 0)
                .await
                .context("mqtt_light_command: state.device_set_brightness")?;
        }
    } else {
        let quirk = device.resolve_quirk();
        let explicit_power_on = is_light && quirk.as_ref().is_some_and(|q| q.explicit_power_on);
        let has_lan = device.lan_device.is_some();
        let known_on = device.device_state().map(|s| s.on);
        // Lamps that drop a colour arriving in the same burst as the LAN
        // power-on get switched on first and a moment to settle (revived#11)
        let settle = power_on_colour_settle(quirk.as_ref(), has_lan, known_on, command);
        let brightness_first =
            is_light && brightness_goes_first(quirk.as_ref(), has_lan, known_on, command);
        // Without attributes, the power-on below covers it
        if is_light
            && command.has_attributes()
            && (explicit_power_on || settle.is_some())
            && !brightness_first
        {
            state
                .device_light_power_on(device, true)
                .await
                .context("mqtt_light_command: state.device_power_on")?;
            if let Some(settle) = settle {
                log::info!(
                    "Letting {device} settle for {settle:?} after the power-on \
                     before sending its colour"
                );
                tokio::time::sleep(settle).await;
            }
        }

        let transition = command
            .transition
            .map(clamp_transition_seconds)
            .filter(|seconds| *seconds > 0.0)
            .map(Duration::from_secs_f64);

        // Stepped commands are only reasonable over the LAN; the cloud paths
        // are rate limited. A scene change opts out too.
        let ramp = match (transition, command.brightness, &command.effect) {
            (Some(duration), Some(target), None)
                if is_fade(duration) && device.lan_device.is_some() =>
            {
                Some((duration, target))
            }
            _ => None,
        };

        if let Some((duration, target)) = ramp {
            let from = device
                .device_state()
                .filter(|s| s.on)
                .map(|s| s.brightness)
                .unwrap_or(1);
            // Start dim, so that a colour change cannot flash a light that
            // was off at its previous brightness.
            let started = state.device_set_fade_step(device, from).await;
            carry_on_if_unconfirmed(started, device, "the start of a fade")
                .context("mqtt_light_command: state.device_set_brightness")?;
            if brightness_first {
                state
                    .device_light_power_on(device, true)
                    .await
                    .context("mqtt_light_command: state.device_power_on")?;
            }
            if let Some(color) = &command.color {
                state
                    .device_set_color_rgb(device, color.r, color.g, color.b)
                    .await
                    .context("mqtt_light_command: state.device_set_color_rgb")?;
            }
            if let Some(color_temp) = command.color_temp {
                state
                    .device_set_color_temperature(device, color_temp)
                    .await
                    .context("mqtt_light_command: state.device_set_color_temperature")?;
            }

            let ramp_device = (**device).clone();
            let generation = device.generation();
            let state = state.clone();
            tokio::spawn(async move {
                let result =
                    ramp_brightness(state, ramp_device, generation, from, target, duration).await;
                if let Err(err) = result {
                    log::error!("While transitioning brightness: {err:#}");
                }
            });
            return Ok(followup);
        }
        if transition.is_some() {
            log::debug!(
                "Ignoring transition for {device}: it needs LAN control, \
                 a brightness, no effect, and at least 2 seconds"
            );
        }

        let mut power_on = true;

        if let Some(brightness) = command.brightness {
            state
                .device_set_brightness(device, brightness)
                .await
                .context("mqtt_light_command: state.device_set_brightness")?;
            if brightness_first {
                state
                    .device_light_power_on(device, true)
                    .await
                    .context("mqtt_light_command: state.device_power_on")?;
            }
            power_on = false;
        }

        if let Some(effect) = &command.effect {
            state
                .device_set_scene_with_music_color(device, effect, command.color)
                .await
                .context("mqtt_light_command: state.device_set_scene")?;
            // A Music effect can carry one RGB colour in the same Platform API
            // struct; its presence disables autoColor. Ordinary scenes still
            // ignore colour and temperature, as before. Brightness is okay.
            return Ok(followup);
        }

        if let Some(color) = &command.color {
            state
                .device_set_color_rgb(device, color.r, color.g, color.b)
                .await
                .context("mqtt_light_command: state.device_set_color_rgb")?;
            power_on = false;
        }
        if let Some(color_temp) = command.color_temp {
            state
                .device_set_color_temperature(device, color_temp)
                .await
                .context("mqtt_light_command: state.device_set_color_temperature")?;
            power_on = false;
        }

        if power_on {
            if device.is_group() {
                state
                    .device_power_on(device, true)
                    .await
                    .context("mqtt_light_command: state.device_power_on")?;
            } else if is_light {
                state
                    .device_light_power_on(device, true)
                    .await
                    .context("mqtt_light_command: state.device_power_on")?;
            } else if command.brightness.is_none() {
                // The device is not primarily a light and we don't have
                // a guaranteed way to power it on without setting the
                // brightness to something, and we know we didn't set
                // the brightness just now, so let's turn it on 100%
                state
                    .device_set_brightness(device, 100)
                    .await
                    .context("mqtt_light_command: state.device_set_brightness")?;
            }
        }
    }

    Ok(followup)
}

#[derive(Deserialize)]
struct IdAndSeg {
    id: String,
    segment: String,
}

/// Switches on the lamp, or the part of it that the segment belongs to, if
/// that is what keeps the segment dark
async fn wake_segment(state: &StateHandle, id: &str, segment: u32) -> anyhow::Result<()> {
    let asleep = state
        .resolve_device(id)
        .await
        .is_some_and(|device| device.segment_wake(segment).is_some());
    if !asleep {
        return Ok(());
    }
    let permit = state.resolve_device_for_control(id).await?;
    // The command for another segment may have done it while this one waited
    let Some(device) = state.device_by_id(&permit.id).await else {
        return Ok(());
    };
    match device.segment_wake(segment) {
        Some(SegmentWake::Lamp) => state.device_light_power_on(&device, true).await,
        Some(SegmentWake::Part(instance)) => {
            state
                .device_set_element_toggle(&device, instance, true)
                .await
        }
        None => Ok(()),
    }
}

async fn mqtt_light_segment_command(
    Payload(payload): Payload<String>,
    Params(IdAndSeg { id, segment }): Params<IdAndSeg>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let segment: u32 = segment.parse()?;
    let command: HassLightCommand = from_json(&payload)?;

    // A colour or a brightness lights the lamp up by itself; a plain "on" is
    // not sent to the segment, so it would do nothing while the lamp is off
    if command.state != "OFF" && !command.has_attributes() {
        wake_segment(&state, &id, segment).await?;
    }

    // For most lights a colour or a brightness waits a moment for the other
    // segments of the light, so that they can share a request
    let mut named_color = command.color.as_ref().map(|c| (c.r, c.g, c.b));
    if let Some(device) = state.resolve_device(&id).await {
        // A lamp whose app switches a segment off with black is switched off,
        // and a black one on, the same way
        let wants_on = command.state != "OFF";
        if wants_on && named_color.is_none() && device.reports_segment_colors_as_state() {
            // An earlier command may be about to give the segment a colour, or
            // to make it black
            named_color = state
                .waiting_segment_rgb(&device.id, segment)
                .await
                .map(|rgb| {
                    if rgb == (0, 0, 0) {
                        (255, 255, 255)
                    } else {
                        rgb
                    }
                });
        }
        let rgb = device.segment_color_to_send(segment, wants_on, named_color);
        let sets_brightness = wants_on && command.brightness.is_some();
        let is_batched = device.batches_segments() || device.needs_wide_mask(segment);
        if (rgb.is_some() || sets_brightness) && is_batched {
            log::info!("Command for {device} segment {segment}: {payload}");
            let wish = SegmentWish {
                segment,
                rgb,
                brightness: command.brightness,
            };
            state.batch_segment(&device.id, wish).await;
            return Ok(());
        }
    }

    let device = state.resolve_device_for_control_without_poll(&id).await?;
    log::info!("Command for {device} segment {segment}: {payload}");

    if command.state == "OFF" && device.reports_segment_colors_as_state() {
        // Dark already, as the lamp or that part of it is off: see
        // `segment_color_to_send`
        return Ok(());
    }

    if command.state == "OFF" && device.supports_local_segments() {
        // Black turns one panel off without affecting the others. Not sent to a
        // light that is already off: the frame could wake it, for instance when
        // a whole area is switched off.
        if device.device_state().map(|s| s.on).unwrap_or(false) {
            state
                .device_set_segment_rgb(&device, segment, 0, 0, 0)
                .await?;
        }
        return Ok(());
    }

    if let Some(brightness) = command.brightness {
        state
            .device_set_segment_brightness(&device, segment, brightness)
            .await?;
    }
    // OFF does nothing for Platform API devices. We used to set brightness to
    // zero, but some devices don't have a 0, and setting it powers up the rest
    // of the device, so turning off a whole area would turn it back on.
    if let Some(color) = &command.color {
        state
            .device_set_segment_rgb(&device, segment, color.r, color.g, color.b)
            .await?;
        // A solid per-segment color ends any scene the bridge had applied.
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_active_scene(None);
    }

    Ok(())
}

async fn mqtt_purge_caches(State(state): State<StateHandle>) -> anyhow::Result<()> {
    log::info!("mqtt_purge_caches");
    // Keep the account sign-in: see `cache::purge_cache`.
    let login_keys = match state.get_undoc_client().await {
        Some(undoc) => undoc.login_cache_keys(),
        None => Vec::new(),
    };
    let keep: Vec<(&str, &str)> = login_keys
        .iter()
        .map(|(topic, key)| (*topic, key.as_str()))
        .collect();
    crate::cache::purge_cache(&keep)?;
    state.clear_scene_catalogs().await;
    state
        .get_hass_client()
        .await
        .context("mqtt client is not ready")?
        .register_with_hass(&state)
        .await
        .context("register_with_hass")
}

async fn mqtt_oneclick(
    Payload(name): Payload<String>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    log::info!("mqtt_oneclick: {name}");

    let undoc = state.get_undoc_client().await.ok_or_else(|| {
        anyhow::anyhow!("Govee cloud API unavailable: is your email/password configured?")
    })?;
    let items = undoc.parse_one_clicks().await?;
    let item = items
        .iter()
        .find(|item| item.name == name)
        .ok_or_else(|| anyhow::anyhow!("didn't find item {name}"))?;

    crate::service::one_click::run_one_click(&state, item).await
}

#[derive(Deserialize)]
struct IdAndInst {
    id: String,
    instance: String,
}

/// A device that did not follow may have said so already, and say nothing more
pub(crate) fn recheck_request_later(
    state: StateHandle,
    id: String,
    instance: String,
    is_overruled: impl Fn(&ServiceDevice) -> bool + Send + Sync + 'static,
) {
    tokio::spawn(async move {
        tokio::time::sleep(crate::service::toggle_requests::RECHECK_AFTER).await;
        let overruled = state
            .device_by_id(&id)
            .await
            .is_some_and(|device| is_overruled(&device));
        if overruled {
            log::info!("{instance} of {id} did not follow the last command");
            if let Err(err) = state.notify_of_state_change(&id).await {
                log::warn!("Failed to report {instance} of {id}: {err:#}");
            }
        }
    });
}

/// Shows what a switch was just told, until the device confirms it. Govee reports
/// no state for most of them. If the device keeps reporting something else, that
/// is shown in the end.
async fn publish_assumed_toggle_state(
    state: &StateHandle,
    device: &ServiceDevice,
    instance: &str,
    on: bool,
) -> anyhow::Result<()> {
    state
        .device_mut(&device.sku, &device.id)
        .await
        .note_toggle_request(instance, on);
    let toggle = instance.to_string();
    recheck_request_later(
        state.clone(),
        device.id.clone(),
        instance.to_string(),
        move |device| device.is_toggle_request_overruled(&toggle),
    );
    if let Some(hass) = state.get_hass_client().await {
        hass.publish(
            switch_instance_state_topic(device, instance),
            if on { "ON" } else { "OFF" },
        )
        .await?;
    }
    Ok(())
}

/// Switches something that only the Platform API can, and shows the result
pub(crate) async fn set_platform_toggle(
    state: &StateHandle,
    device: &ServiceDevice,
    instance: &str,
    on: bool,
) -> anyhow::Result<()> {
    let client = state.get_platform_client().await.with_context(|| {
        format!("Unable to set {instance} of {device} to {on} without a Govee API key")
    })?;
    let info = device.http_device_info.as_ref().with_context(|| {
        format!("No platform state available to set {device} {instance} to {on}")
    })?;

    client.set_toggle_state(info, instance, on).await?;
    state
        .device_mut(&device.sku, &device.id)
        .await
        .assume_ceiling_fan_toggle(instance, on);
    publish_assumed_toggle_state(state, device, instance, on).await?;
    if device.is_ceiling_fan() {
        // The switch and the fan entity show the same thing
        state.notify_of_state_change(&device.id).await?;
    }
    Ok(())
}

async fn mqtt_switch_command(
    Payload(command): Payload<String>,
    Params(IdAndInst { id, instance }): Params<IdAndInst>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    apply_switch_command(&command, &id, &instance, &state).await
}

pub(crate) async fn apply_switch_command(
    command: &str,
    id: &str,
    instance: &str,
    state: &StateHandle,
) -> anyhow::Result<()> {
    log::info!("{instance} for {id}: {command}");
    let device = state.resolve_device_for_control(id).await?;

    let on = match command {
        "ON" | "on" => true,
        "OFF" | "off" => false,
        _ => anyhow::bail!("invalid {command} for {id}"),
    };

    if instance == "powerSwitch" {
        state.device_power_on(&device, on).await?;
    } else if matches!(instance, "mainLightToggle" | "backgroundLightToggle")
        || crate::ble::ZoneToggle::from_instance(instance).is_some()
    {
        state
            .device_set_element_toggle(&device, instance, on)
            .await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else if instance == crate::ble::GRADIENT_TOGGLE_INSTANCE {
        state.device_set_gradient_toggle(&device, on).await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else if let Some(bar) = LightBar::of_switch(&device.sku, instance) {
        state.device_set_light_bar(&device, bar, on).await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else if let Some(switch) = frame_switch(&device.sku, instance) {
        state.device_set_frame_switch(&device, switch, on).await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else if instance == "buttonIndicator" {
        state.device_set_button_indicator(&device, on).await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else if instance == "motionMode" {
        state.device_set_motion_mode(&device, on).await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else if instance == "videoMode" {
        // Synthetic toggle (see CapabilitySwitch::video_mode); not a real
        // Platform-API capability, so it must not fall through to set_toggle_state.
        state.device_set_video_mode(&device, on).await?;
        publish_assumed_toggle_state(state, &device, instance, on).await?;
    } else {
        set_platform_toggle(state, &device, instance, on).await?;
    }

    Ok(())
}

/// HASS is advising us that its status has changed
///
/// HA's birth/will topic (`<discovery_prefix>/status`) carries both the
/// "online" birth message on startup and the "offline" will/shutdown
/// message. Historically this handler reacted to *both*, which meant a
/// single HA restart could fire two overlapping, unsynchronized calls to
/// this handler: one for "offline" (started while HA is still shutting
/// down or not yet back up) and one for "online" (the one that actually
/// matters). Each call independently sleeps for `HASS_REGISTER_DELAY`
/// before calling `register_with_hass`, and nothing prevented two of
/// these delayed calls from being in flight at once and racing each
/// other's publishes. See https://github.com/wez/govee2mqtt/issues/572.
///
/// Only "online" should ever trigger re-registration, and if multiple
/// "online" messages arrive in quick succession (HA's MQTT connection can
/// flap a few times while other integrations are still loading at boot),
/// only the *last* one should actually run: the generation counter below
/// debounces that by having each pending call check, after its delay,
/// whether a newer status message has superseded it.
async fn mqtt_homeassitant_status(
    Payload(status): Payload<String>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    if status != "online" {
        log::info!("Home Assistant status changed: {status}; ignoring (only 'online' triggers re-registration)");
        return Ok(());
    }

    let my_generation = HASS_STATUS_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    log::info!("Home Assistant status changed: {status}, waiting {HASS_REGISTER_DELAY:?} before re-registering entities");
    tokio::time::sleep(HASS_REGISTER_DELAY).await;

    if HASS_STATUS_GENERATION.load(Ordering::SeqCst) != my_generation {
        log::info!(
            "A newer Home Assistant online message superseded this one; skipping stale re-registration"
        );
        return Ok(());
    }

    let client = state
        .get_hass_client()
        .await
        .context("hass client is not available")?;

    client.register_with_hass(&state).await?;

    Ok(())
}

/// Restores the energy counter state that a previous run saved in the
/// retained counter topic of a plug, see EnergyCounterState. Until that's
/// complete, EnergyMonitoringSensor publishes an empty message to the
/// topic along with its state. MQTT keeps the order of messages within a topic, so once we
/// receive it, any retained state has arrived before it.
async fn mqtt_energy_counter(
    Payload(payload): Payload<String>,
    Params(IdParameter { id }): Params<IdParameter>,
    State(state): State<StateHandle>,
) -> anyhow::Result<()> {
    let Some(device) = state.resolve_device(&id).await else {
        return Ok(());
    };
    let mut device = state.device_mut(&device.sku, &device.id).await;
    if payload.is_empty() {
        device.energy_counter_restored = true;
    } else if let Ok(saved) = serde_json::from_str::<EnergyCounterState>(&payload) {
        device.restore_energy_counter(saved);
    }
    Ok(())
}

async fn run_mqtt_loop(
    state: StateHandle,
    subscriber: Receiver<Event>,
    client: Client,
) -> anyhow::Result<()> {
    // Give LAN disco a chance to get current state before
    // we register with hass
    tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;

    async fn rebuild_router(
        client: &Client,
        state: &StateHandle,
    ) -> anyhow::Result<Arc<MqttRouter<StateHandle>>> {
        let disco_prefix = state.get_hass_disco_prefix().await;
        let mut router: MqttRouter<StateHandle> = MqttRouter::new(client.clone());
        bind_mqtt_command_routes(&mut MqttRouteBind::Live(&mut router), &disco_prefix).await?;
        // The router subscribes at QoS 0, which would downgrade the delivery
        // of the counter state, see HassClient::publish_reliably
        client
            .subscribe("gv2mqtt/energy/+/counter", QoS::AtLeastOnce)
            .await?;

        tokio::time::sleep(HASS_REGISTER_DELAY).await;
        state
            .get_hass_client()
            .await
            .context("mqtt client is not ready")?
            .register_with_hass(state)
            .await
            .context("register_with_hass")?;

        Ok(Arc::new(router))
    }

    let mut router = rebuild_router(&client, &state).await?;
    let mut need_rebuild = false;
    // Canonical device lookup needs the async state mutex. Keep it in a FIFO
    // scheduler task so the broker event loop can continue draining reconnect
    // events while a state mutation temporarily owns that mutex.
    let dispatch_scheduler = start_mqtt_dispatch_scheduler(state.clone());
    let mut disconnected_since: Option<tokio::time::Instant> = None;

    while let Some(event) = next_mqtt_event(&subscriber, disconnected_since).await? {
        note_connection(&state, &event);
        match event {
            Event::Message(msg) => {
                let router = router.clone();
                let dispatch_state = state.clone();
                let topic = msg.topic.clone();
                dispatch_scheduler
                    .send(MqttDispatchRequest {
                        topic,
                        task: Box::pin(async move {
                            if let Err(err) = router.dispatch(msg.clone(), dispatch_state).await {
                                log::error!("While dispatching {msg:?}: {err:#}");
                            }
                        }),
                    })
                    .map_err(|_| anyhow::anyhow!("MQTT dispatch scheduler stopped"))?;
            }
            Event::Disconnected(reason) => {
                log::warn!("MQTT disconnected with reason={reason}");
                need_rebuild = true;
                disconnected_since.get_or_insert_with(tokio::time::Instant::now);
            }
            Event::Connected(status) => {
                log::info!("MQTT connected with status={status}");
                disconnected_since = None;
                if need_rebuild {
                    router = rebuild_router(&client, &state).await?;
                }
            }
        }
    }

    log::info!("subscriber.recv loop terminated");

    Ok(())
}

/// Keeps the health check up to date
fn note_connection(state: &StateHandle, event: &Event) {
    match event {
        Event::Connected(status) => state.set_mqtt_connected(status.is_successful()),
        Event::Disconnected(_) => state.set_mqtt_connected(false),
        Event::Message(_) => {}
    }
}

/// Waits for the next client event. While disconnected, fails if none
/// arrives within `MQTT_RECONNECT_GRACE` of the first disconnect.
/// Returns `None` when the event stream has ended.
async fn next_mqtt_event(
    subscriber: &Receiver<Event>,
    disconnected_since: Option<tokio::time::Instant>,
) -> anyhow::Result<Option<Event>> {
    let event = match disconnected_since {
        Some(since) => {
            match tokio::time::timeout_at(since + MQTT_RECONNECT_GRACE, subscriber.recv()).await {
                Ok(event) => event,
                Err(_) => anyhow::bail!(
                    "MQTT connection was not restored within {MQTT_RECONNECT_GRACE:?}"
                ),
            }
        }
        None => subscriber.recv().await,
    };
    Ok(event.ok())
}

/// A late device is announced once it has been seen twice, this far apart, so
/// that the other sources have had a chance to describe it.
const LATE_DEVICE_INTERVAL: Duration = Duration::from_secs(15);

async fn watch_for_late_devices(state: StateHandle) {
    let mut seen: HashSet<String> = HashSet::new();
    loop {
        tokio::time::sleep(LATE_DEVICE_INTERVAL).await;

        let late = state.unannounced_devices().await;
        let settled: Vec<_> = late
            .iter()
            .filter(|d| seen.contains(&d.id))
            .cloned()
            .collect();
        seen = late.into_iter().map(|d| d.id).collect();

        if settled.is_empty() {
            continue;
        }
        if let Some(client) = state.get_hass_client().await {
            if let Err(err) = client.register_late_devices(&state, &settled).await {
                log::warn!("while adding a device to Home Assistant: {err:#}");
            }
        }
    }
}

pub async fn spawn_hass_integration(
    state: StateHandle,
    args: &HassArguments,
) -> anyhow::Result<()> {
    state.set_temperature_scale(args.temperature_scale()?).await;

    let mqtt_host = args.mqtt_host()?;
    let mqtt_username = args.mqtt_username()?;
    let mqtt_password = args.mqtt_password()?;
    let mqtt_port = args.mqtt_port()?;

    if mqtt_username.is_some() != mqtt_password.is_some() {
        log::error!(
            "MQTT username and password either both need to be set, or both need to be unset"
        );
    }

    let tls_ca = args.mqtt_tls_ca()?;
    if let Some(ca) = &tls_ca {
        log::info!("Using TLS for the mqtt broker, trusting {ca:?}");
    }

    let (client, subscriber) = connect_to_broker(&BrokerConnect {
        host: &mqtt_host,
        port: mqtt_port,
        username: mqtt_username.as_deref(),
        password: mqtt_password.as_deref(),
        tls_ca: tls_ca.as_ref(),
        bind_address: args.mqtt_bind_address.as_deref(),
        // Some brokers reject a "/" in a client id
        client_id: &format!("govee2mqtt-{}", uuid::Uuid::new_v4().simple()),
        will_topic: &availability_topic(),
        timing: ConnectTiming::default(),
    })
    .await?;

    state
        .set_hass_client(HassClient {
            client: client.clone(),
        })
        .await;
    state.set_mqtt_connected(true);

    let disco_prefix = args.hass_discovery_prefix()?;
    state.set_hass_disco_prefix(disco_prefix).await;

    // Periodically re-assert our availability, so that a hass instance which
    // subscribes to the availability topic after we published "online" still
    // learns that we are alive. See HASS_AVAILABILITY_INTERVAL.
    {
        let hass_client = HassClient {
            client: client.clone(),
        };
        tokio::spawn(async move {
            let mut warned = false;
            loop {
                // Sleep first: register_with_hass publishes availability as
                // part of the initial registration, so there is nothing for
                // us to do until that has had a chance to run.
                tokio::time::sleep(HASS_AVAILABILITY_INTERVAL).await;

                match hass_client.publish(availability_topic(), "online").await {
                    Ok(()) => warned = false,
                    Err(err) if !warned => {
                        // Expected while we are disconnected from the broker;
                        // only report the transition into failure so that a
                        // broker outage doesn't spam the log every interval.
                        log::warn!("while re-asserting availability: {err:#}");
                        warned = true;
                    }
                    Err(err) => {
                        log::debug!("while re-asserting availability: {err:#}");
                    }
                }
            }
        });
    }

    tokio::spawn(watch_for_late_devices(state.clone()));

    tokio::spawn(async move {
        let res = run_mqtt_loop(state, subscriber, client).await;
        if let Err(err) = res {
            log::error!("run_mqtt_loop: {err:#}");
            log::error!("FATAL: hass integration will not function.");
            log::error!("Pausing for 30 seconds before terminating.");
            tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
            std::process::exit(1);
        } else {
            log::error!(
                "run_mqtt_loop exited unexpectedly. Terminating so HA can restart the addon."
            );
            std::process::exit(1);
        }
    });

    Ok(())
}

pub fn camel_case_to_space_separated(camel: &str) -> String {
    let mut chars = camel.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut result = first.to_ascii_uppercase().to_string();
    for c in chars {
        if c.is_uppercase() {
            result.push(' ');
        }
        result.push(c);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hass_mqtt::instance::EntityInstance;
    use crate::platform_api::{
        DeviceCapability, DeviceCapabilityKind, DeviceParameters, EnumOption,
    };
    use crate::service::quirks::resolve_quirk;

    fn light_command(json: &str) -> HassLightCommand {
        serde_json::from_str(json).expect("valid light command")
    }

    #[test]
    fn the_effect_none_becomes_a_colour_command() {
        let none = light_command(r#"{"state":"ON","effect":"None"}"#);
        let state = |kelvin, r, g, b| DeviceState {
            on: true,
            on_known: true,
            light_on: Some(true),
            online: None,
            kelvin,
            color: DeviceColor { r, g, b },
            brightness: 50,
            scene: Some("Aurora".to_string()),
            mode: None,
            mode_updated: None,
            source: "LAN API",
            updated: chrono::Utc::now(),
        };
        let range = Some((2700, 6500));
        let run = |state: Option<&DeviceState>, range, rgb| {
            let command = leaving_effect(&none, state, range, rgb);
            assert_eq!(command.effect, None);
            (command.color_temp, command.color.map(|c| (c.r, c.g, c.b)))
        };

        // What the light last reported
        assert_eq!(
            run(Some(&state(4000, 0, 0, 0)), range, true),
            (Some(4000), None)
        );
        assert_eq!(
            run(Some(&state(0, 10, 20, 30)), range, true),
            (None, Some((10, 20, 30)))
        );
        // Nothing reported: warm white, within what the light can show
        assert_eq!(run(None, range, true), (Some(2700), None));
        assert_eq!(run(None, Some((3000, 5000)), true), (Some(3000), None));
        // A light without colour temperature, as a group is
        assert_eq!(run(None, None, true), (None, Some((255, 255, 255))));
        assert_eq!(
            run(Some(&state(4000, 0, 0, 0)), None, true),
            (None, Some((255, 255, 255)))
        );
        assert_eq!(run(None, None, false), (None, None));

        // A colour given with it is the one used
        let red = light_command(r#"{"state":"ON","effect":"None","color":{"r":255,"g":0,"b":0}}"#);
        let command = leaving_effect(&red, Some(&state(4000, 0, 0, 0)), range, true);
        assert_eq!(command.color_temp, None);
        assert_eq!(command.color, Some(DeviceColor { r: 255, g: 0, b: 0 }));
    }

    #[test]
    fn brightness_precedes_explicit_power_on_only_when_off_over_lan() {
        let scene = light_command(r#"{"state":"ON","brightness":1,"effect":"Bonfire"}"#);
        let first = |sku, lan, on| brightness_goes_first(resolve_quirk(sku), lan, on, &scene);
        assert!(first("H619A", true, Some(false)));
        assert!(first("H619C", true, Some(false)));
        assert!(first("H61C3", true, Some(false)));
        assert!(!first("H61A0", true, Some(false)));
        assert!(!first("H619A", true, Some(true)));
        assert!(!first("H619A", true, None));
        assert!(!first("H619A", false, Some(false)));

        let plain = light_command(r#"{"state":"ON","brightness":1}"#);
        let effect = light_command(r#"{"state":"ON","effect":"Bonfire"}"#);
        let fade = light_command(r#"{"state":"ON","brightness":50,"transition":5}"#);
        let before = |sku, cmd| brightness_goes_first(resolve_quirk(sku), true, Some(false), cmd);
        for sku in ["H619A", "H619C"] {
            assert!(before(sku, &plain));
            assert!(before(sku, &fade));
            assert!(!before(sku, &effect), "no brightness to send");
        }
        // Not tried on this one, see `Quirk::brightness_before_power_on`
        assert!(!before("H61C3", &plain));
        assert!(!before("H61C3", &fade));
        assert!(!before("H61A0", &plain));
    }

    /// What goes out first over the LAN for a strip that is off. A command
    /// ends there in a unit test: waiting for the strip's reply needs a
    /// `LanClient`, which binds UDP 4002.
    #[tokio::test]
    async fn a_strip_that_is_off_gets_its_brightness_before_the_power_on() {
        const DIM: &str = r#"{"state":"ON","brightness":1}"#;
        const FADE: &str = r#"{"state":"ON","brightness":50,"transition":5}"#;
        const PLAIN: &str = r#"{"state":"ON"}"#;
        let cases = [
            ("H619C", "H6:19:0C:OF:F0:00:00:01", DIM, "brightness", 1),
            ("H619C", "H6:19:0C:OF:F0:00:00:02", FADE, "brightness", 1),
            ("H619A", "H6:19:0A:OF:F0:00:00:03", DIM, "brightness", 1),
            ("H619A", "H6:19:0A:OF:F0:00:00:04", PLAIN, "turn", 1),
            ("H61C3", "H6:1C:03:OF:F0:00:00:05", DIM, "turn", 1),
            ("H61C3", "H6:1C:03:OF:F0:00:00:06", FADE, "turn", 1),
        ];
        for (sku, id, payload, cmd, value) in cases {
            let (state, sock) = light_with_loopback_lan(sku, id).await;
            state
                .device_mut(sku, id)
                .await
                .set_lan_device_status(crate::lan_api::DeviceStatus {
                    on: false,
                    brightness: 100,
                    ..Default::default()
                });

            let result = apply_light_command(payload, id, &state).await;
            assert!(result.is_err(), "the status poll has no LAN client");

            let mut buf = [0u8; 1500];
            let len = tokio::time::timeout(Duration::from_secs(5), sock.recv(&mut buf))
                .await
                .expect("a command was sent")
                .expect("recv");
            let sent: serde_json::Value = serde_json::from_slice(&buf[..len]).unwrap();
            assert_eq!(
                sent,
                serde_json::json!({"msg": {"cmd": cmd, "data": {"value": value}}}),
                "{sku} {payload}"
            );
        }
    }

    /// fleshinachair/govee2mqtt-revived#70: the segments of an H6079 go over
    /// the LAN, several in one request, and show what was asked for at once
    #[tokio::test]
    async fn the_segments_of_an_h6079_go_over_the_lan() {
        use crate::ble::{
            encode_segment_brightness, encode_segment_rgb, NotifyFloorLampLights,
            NotifySegmentColors, SegmentColor, SegmentRgbLayout,
        };
        const ID: &str = "H6:07:9S:EG:ME:NT:00:01";
        const OFF: &str = r#"{"state":"OFF"}"#;
        const ON: &str = r#"{"state":"ON"}"#;

        let (state, sock) = light_with_loopback_lan("H6079", ID).await;
        {
            let mut lamp = state.device_mut("H6079", ID).await;
            lamp.set_lan_device_status(crate::lan_api::DeviceStatus {
                on: true,
                brightness: 100,
                ..Default::default()
            });
            lamp.set_floor_lamp_lights(NotifyFloorLampLights {
                base: true,
                pillar: true,
            });
            let green = SegmentColor {
                brightness: 100,
                r: 0,
                g: 255,
                b: 0,
            };
            for page in 1..=4 {
                lamp.set_segment_colors(&NotifySegmentColors {
                    page,
                    segments: [green; 4],
                });
            }
        }

        let command = |segment: u32, payload: &str| {
            mqtt_light_segment_command(
                Payload(payload.to_string()),
                Params(IdAndSeg {
                    id: ID.to_string(),
                    segment: segment.to_string(),
                }),
                State(state.clone()),
            )
        };
        let sent = || async {
            let mut buf = [0u8; 1500];
            let len = tokio::time::timeout(Duration::from_secs(5), sock.recv(&mut buf))
                .await
                .expect("a command was sent")
                .expect("recv");
            let message: serde_json::Value = serde_json::from_slice(&buf[..len]).unwrap();
            serde_json::from_value::<Vec<String>>(message["msg"]["data"]["command"].clone())
                .expect("a ptReal command")
        };
        let colour = |segments: &[u32], (r, g, b): (u8, u8, u8)| {
            encode_segment_rgb(SegmentRgbLayout::Rgbic, segments, r, g, b)
                .unwrap()
                .base64()
        };
        let shown = |segment: u32| {
            let state = state.clone();
            async move {
                let lamp = state.device_by_id(ID).await.unwrap();
                let color = lamp.segment_color(segment).unwrap();
                (color.brightness, (color.r, color.g, color.b))
            }
        };

        // Off is black, and two at a time share a request
        let (first, second) = tokio::join!(command(1, OFF), command(12, OFF));
        first.unwrap();
        second.unwrap();
        assert_eq!(sent().await, colour(&[1, 12], (0, 0, 0)));
        assert_eq!(shown(1).await, (100, (0, 0, 0)));
        assert_eq!(shown(12).await, (100, (0, 0, 0)));

        // A plain On brings a black segment back as white
        command(1, ON).await.unwrap();
        assert_eq!(sent().await, colour(&[1], (255, 255, 255)));
        assert_eq!(shown(1).await, (100, (255, 255, 255)));

        command(12, r#"{"state":"ON","color":{"r":215,"g":150,"b":255}}"#)
            .await
            .unwrap();
        assert_eq!(sent().await, colour(&[12], (215, 150, 255)));
        assert_eq!(shown(12).await, (100, (215, 150, 255)));

        command(2, r#"{"state":"ON","brightness":40}"#)
            .await
            .unwrap();
        assert_eq!(
            sent().await,
            encode_segment_brightness(&[2], 40).unwrap().base64()
        );
        assert_eq!(shown(2).await, (40, (0, 255, 0)));

        // Off is not sent to a segment that is dark because the pillar is off,
        // as it could wake it: the next thing to arrive is for the base
        state
            .device_mut("H6079", ID)
            .await
            .set_floor_lamp_lights(NotifyFloorLampLights {
                base: true,
                pillar: false,
            });
        command(1, OFF).await.unwrap();
        command(13, OFF).await.unwrap();
        assert_eq!(sent().await, colour(&[13], (0, 0, 0)));

        // On right after Off, which has not been sent yet, and after a colour
        command(12, OFF).await.unwrap();
        command(12, ON).await.unwrap();
        assert_eq!(sent().await, colour(&[12], (255, 255, 255)));
        command(13, r#"{"state":"ON","color":{"r":215,"g":150,"b":255}}"#)
            .await
            .unwrap();
        command(13, ON).await.unwrap();
        assert_eq!(sent().await, colour(&[13], (215, 150, 255)));
    }

    /// fleshinachair/govee2mqtt-revived#51: Home Assistant sends one command
    /// for each segment, and the commands of a device are carried out one
    /// after another. They still share a request, and what comes after them
    /// waits until it has been sent.
    #[tokio::test]
    async fn queued_segment_commands_share_a_request() {
        use crate::ble::{encode_segment_brightness, encode_segment_rgb, SegmentRgbLayout};
        const ID: &str = "H6:07:9S:EG:ME:NT:00:02";

        let (state, sock) = light_with_loopback_lan("H6079", ID).await;
        state
            .device_mut("H6079", ID)
            .await
            .set_lan_device_status(crate::lan_api::DeviceStatus {
                on: true,
                brightness: 100,
                ..Default::default()
            });
        let scheduler = start_mqtt_dispatch_scheduler(state.clone());
        let send = |topic: String, task: MqttDispatchTask| {
            assert!(scheduler.send(MqttDispatchRequest { topic, task }).is_ok());
        };

        for segment in 0..14 {
            let state = state.clone();
            send(
                format!("gv2mqtt/light/{ID}/command/{segment}"),
                Box::pin(async move {
                    mqtt_light_segment_command(
                        Payload(
                            r#"{"state":"ON","color":{"r":255,"g":0,"b":0},"brightness":40}"#
                                .to_string(),
                        ),
                        Params(IdAndSeg {
                            id: ID.to_string(),
                            segment: segment.to_string(),
                        }),
                        State(state),
                    )
                    .await
                    .expect("the segment command is taken");
                }),
            );
        }
        let (next_tx, next_rx) = tokio::sync::oneshot::channel();
        send(
            format!("gv2mqtt/light/{ID}/command"),
            Box::pin(async move {
                let _ = next_tx.send(());
            }),
        );
        tokio::time::timeout(Duration::from_secs(5), next_rx)
            .await
            .expect("the next command is not held up")
            .expect("the next command runs");

        // By then both requests have arrived, and nothing else has
        let all: Vec<u32> = (0..14).collect();
        for expected in [
            encode_segment_brightness(&all, 40).unwrap().base64(),
            encode_segment_rgb(SegmentRgbLayout::Rgbic, &all, 255, 0, 0)
                .unwrap()
                .base64(),
        ] {
            let mut buf = [0u8; 1500];
            let len = tokio::time::timeout(Duration::from_millis(200), sock.recv(&mut buf))
                .await
                .expect("sent before the next command")
                .expect("recv");
            let message: serde_json::Value = serde_json::from_slice(&buf[..len]).unwrap();
            assert_eq!(
                message["msg"]["data"]["command"],
                serde_json::json!(expected)
            );
        }
        let mut buf = [0u8; 1500];
        assert!(
            tokio::time::timeout(Duration::from_millis(50), sock.recv(&mut buf))
                .await
                .is_err(),
            "one request for the brightness and one for the colour"
        );
    }

    #[test]
    fn colour_after_lan_power_on_waits_only_for_a_quirked_lamp_that_was_off() {
        let quirk = resolve_quirk("H607C");
        let colour =
            light_command(r#"{"state":"ON","color":{"r":255,"g":200,"b":0},"brightness":100}"#);
        let temp = light_command(r#"{"state":"ON","color_temp":2700}"#);
        let effect = light_command(
            r#"{"state":"ON","effect":"Music: Rhythm","color":{"r":0,"g":0,"b":255}}"#,
        );
        let plain_on = light_command(r#"{"state":"ON","brightness":50}"#);

        assert!(power_on_colour_settle(quirk, true, Some(false), &colour).is_some());
        assert!(power_on_colour_settle(quirk, true, Some(false), &temp).is_some());
        // already on, or state unknown: the colour is taken at once
        assert!(power_on_colour_settle(quirk, true, Some(true), &colour).is_none());
        assert!(power_on_colour_settle(quirk, true, None, &colour).is_none());
        // effects and plain power-ons are left as they are
        assert!(power_on_colour_settle(quirk, true, Some(false), &effect).is_none());
        assert!(power_on_colour_settle(quirk, true, Some(false), &plain_on).is_none());
        // cloud paths sequence the power-on themselves
        assert!(power_on_colour_settle(quirk, false, Some(false), &colour).is_none());
        // a lamp without the quirk never waits
        let other = resolve_quirk("H7025");
        assert!(power_on_colour_settle(other, true, Some(false), &colour).is_none());
        assert!(power_on_colour_settle(None, true, Some(false), &colour).is_none());
    }

    #[test]
    fn test_camel_case_to_space_separated() {
        assert_eq!(camel_case_to_space_separated("powerSwitch"), "Power Switch");
        assert_eq!(
            camel_case_to_space_separated("oscillationToggle"),
            "Oscillation Toggle"
        );
    }

    #[test]
    fn test_camel_case_chinese_no_panic() {
        assert_eq!(
            camel_case_to_space_separated("用于三灯头中的第二个"),
            "用于三灯头中的第二个"
        );
    }

    #[test]
    fn a_light_command_with_attributes_is_told_apart() {
        let has = |payload: &str| {
            serde_json::from_str::<HassLightCommand>(payload).map(|c| c.has_attributes())
        };
        assert!(!has(r#"{"state":"ON"}"#).unwrap());
        assert!(!has(r#"{"state":"ON","transition":3}"#).unwrap());
        assert!(has(r#"{"state":"ON","brightness":50}"#).unwrap());
        assert!(has(r#"{"state":"ON","color_temp":4000}"#).unwrap());
        assert!(has(r#"{"state":"ON","color":{"r":1,"g":2,"b":3}}"#).unwrap());
        assert!(has(r#"{"state":"ON","effect":"Sunset"}"#).unwrap());
    }

    #[test]
    fn test_camel_case_empty() {
        assert_eq!(camel_case_to_space_separated(""), "");
    }

    #[test]
    fn test_camel_case_emoji() {
        assert_eq!(camel_case_to_space_separated("🔥lightMode"), "🔥light Mode");
    }

    fn mqtt_handler_basename(stringified: &str) -> &str {
        stringified
            .split("::")
            .map(str::trim)
            .last()
            .unwrap_or(stringified)
    }

    #[test]
    fn mqtt_route_handlers_match_their_patterns() {
        const EXPECTED: &[(&str, &str)] = &[
            ("{hass_disco_prefix}/status", "mqtt_homeassitant_status"),
            ("hass/status", "mqtt_homeassitant_status"),
            ("gv2mqtt/light/:id/command", "mqtt_light_command"),
            (
                "gv2mqtt/light/:id/command/:segment",
                "mqtt_light_segment_command",
            ),
            (
                "gv2mqtt/light/:id/zone/:zone/command",
                "mqtt_zone_light_command",
            ),
            (
                "gv2mqtt/light/:id/part/:part/command",
                "mqtt_lamp_part_command",
            ),
            (
                "gv2mqtt/light/:id/vibrant/:slot/command",
                "mqtt_vibrant_color_command",
            ),
            (
                "gv2mqtt/switch/:id/command/:instance",
                "mqtt_switch_command",
            ),
            ("gv2mqtt/oneclick", "mqtt_oneclick"),
            ("gv2mqtt/purge-caches", "mqtt_purge_caches"),
            (
                "gv2mqtt/:id/request-platform-data",
                "mqtt_request_platform_data",
            ),
            ("gv2mqtt/:id/scene-next", "mqtt_scene_next"),
            ("gv2mqtt/:id/scene-prev", "mqtt_scene_prev"),
            (
                "gv2mqtt/number/:id/command/:mode_name/:work_mode",
                "mqtt_number_command",
            ),
            (
                "gv2mqtt/humidifier/:id/set-mode",
                "mqtt_device_set_work_mode",
            ),
            ("gv2mqtt/:id/set-work-mode", "mqtt_device_set_work_mode"),
            (
                "gv2mqtt/:id/set-music-sensitivity",
                "mqtt_music_sensitivity_command",
            ),
            (
                "gv2mqtt/:id/clear-music-sensitivity",
                "mqtt_clear_music_sensitivity_command",
            ),
            ("gv2mqtt/:id/set-effect-speed", "mqtt_effect_speed_command"),
            (
                "gv2mqtt/:id/set-ripple-flow-rate",
                "mqtt_ripple_flow_rate_command",
            ),
            (
                "gv2mqtt/humidifier/:id/set-target",
                "mqtt_humidifier_set_target",
            ),
            (
                "gv2mqtt/:id/set-temperature/:instance/:units",
                "mqtt_set_temperature",
            ),
            ("gv2mqtt/:id/set-mode-scene", "mqtt_set_mode_scene"),
            ("gv2mqtt/:id/set-hdmi-source", "mqtt_set_hdmi_source"),
            ("gv2mqtt/:id/set-fan-speed", "mqtt_set_fan_speed"),
            ("gv2mqtt/:id/set-screen-sync", "mqtt_set_screen_sync"),
            ("gv2mqtt/:id/set-music-palette", "mqtt_set_music_palette"),
            ("gv2mqtt/fan/:id/set-percentage", "mqtt_fan_set_percentage"),
            ("gv2mqtt/fan/:id/command", "mqtt_fan_command"),
            ("gv2mqtt/energy/:id/counter", "mqtt_energy_counter"),
            ("gv2mqtt/:id/set-auto-stop", "mqtt_set_auto_stop"),
            ("gv2mqtt/:id/set-pixels", "mqtt_set_pixels"),
            ("gv2mqtt/:id/set-group-white", "mqtt_set_group_white"),
            ("gv2mqtt/:id/set-power-memory", "mqtt_set_power_memory"),
            (
                "gv2mqtt/:id/set-brightness-pref",
                "mqtt_set_brightness_pref",
            ),
            ("gv2mqtt/:id/onetap-adjust", "mqtt_onetap_adjust"),
            (
                "gv2mqtt/:id/set-motion-distance",
                "mqtt_set_motion_distance",
            ),
            ("gv2mqtt/:id/set-motion-timeout", "mqtt_set_motion_timeout"),
        ];

        assert_eq!(MQTT_ROUTE_PAIRINGS.len(), EXPECTED.len());
        for (index, ((actual_pattern, actual_handler), (expected_pattern, expected_handler))) in
            MQTT_ROUTE_PAIRINGS.iter().zip(EXPECTED).enumerate()
        {
            assert_eq!(
                *actual_pattern, *expected_pattern,
                "pattern at index {index}"
            );
            assert_eq!(
                mqtt_handler_basename(actual_handler),
                *expected_handler,
                "handler for {expected_pattern} at index {index}"
            );
        }
    }

    /// Exercise the same binding helper used by `rebuild_router` without a
    /// broker. Every inventory topic must be registered even when an optional
    /// handler later rejects a command (for example, music palette opt-in).
    #[tokio::test]
    async fn mqtt_command_routes_register_the_complete_inventory() {
        let mut recorded = Vec::new();
        bind_mqtt_command_routes(&mut MqttRouteBind::Record(&mut recorded), "homeassistant")
            .await
            .expect("recording route bindings cannot fail");

        let mut expected = vec![
            "homeassistant/status".to_string(),
            "hass/status".to_string(),
        ];
        expected.extend(
            crate::hass_mqtt::command_routes::REGISTERED_COMMAND_ROUTES
                .iter()
                .map(|route| (*route).to_string()),
        );
        assert_eq!(recorded, expected);
    }

    #[tokio::test]
    async fn the_status_topic_is_registered_once_when_the_prefix_is_hass() {
        let mut recorded = Vec::new();
        bind_mqtt_command_routes(&mut MqttRouteBind::Record(&mut recorded), "hass")
            .await
            .expect("recording route bindings cannot fail");

        let count = recorded.iter().filter(|r| *r == "hass/status").count();
        assert_eq!(count, 1, "{recorded:?}");
    }

    #[test]
    fn test_scene_cycle_next_from_middle() {
        let scenes: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, Some("B"), 1), 2);
    }

    async fn cycle_catalog_fixture(names: &[&str]) -> StateHandle {
        use crate::service::state::{SceneCatalogCache, SceneCatalogCategory, SceneCatalogEntry};
        let state = Arc::new(crate::service::state::State::new());
        state
            .device_mut("H6062", "cycle-test")
            .await
            .set_scene_catalog(SceneCatalogCache {
                platform_signature: None,
                categories: vec![SceneCatalogCategory {
                    name: "Test scenes".into(),
                    scenes: names
                        .iter()
                        .map(|name| SceneCatalogEntry {
                            name: (*name).into(),
                            icon_urls: vec![],
                            hint: None,
                        })
                        .collect(),
                }],
            });
        state
    }

    #[tokio::test]
    async fn regression_scene_cycle_composes_with_the_executable_catalog() -> anyhow::Result<()> {
        let state = cycle_catalog_fixture(&["", "A", "", "B", ""]).await;
        let device = state.resolve_device_read_only("cycle-test").await?;
        let flat: Vec<String> = state
            .device_list_scenes_categorized(&device)
            .await?
            .into_iter()
            .flat_map(|cat| cat.scenes.into_iter().map(|scene| scene.name))
            .collect();
        assert_eq!(flat, ["A", "B"]);
        for (current, direction, expected) in [
            (None, 1, "A"),
            (None, -1, "B"),
            (Some("unknown"), 1, "A"),
            (Some("unknown"), -1, "B"),
            (Some(""), 1, "A"),
            (Some(""), -1, "B"),
            (Some("a"), 1, "B"),
            (Some("a"), -1, "B"),
            (Some("B"), 1, "A"),
            (Some("B"), -1, "A"),
        ] {
            assert_eq!(
                flat[compute_scene_cycle_index(&flat, current, direction)],
                expected
            );
        }
        assert_eq!(
            state.device_list_scenes(&device).await?,
            flat,
            "selectors and cycling must expose the same executable names"
        );
        Ok(())
    }

    #[tokio::test]
    async fn regression_scene_cycle_keeps_a_real_none_scene() -> anyhow::Result<()> {
        let state = cycle_catalog_fixture(&["", "None", ""]).await;
        let device = state.resolve_device_read_only("cycle-test").await?;
        let scenes = state.device_list_scenes(&device).await?;
        assert_eq!(scenes, ["None"]);
        for current in [None, Some("None"), Some("unknown")] {
            for direction in [-1, 1] {
                assert_eq!(compute_scene_cycle_index(&scenes, current, direction), 0);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn regression_scene_cycle_empty_only_catalog_is_not_executable() -> anyhow::Result<()> {
        let state = cycle_catalog_fixture(&["", ""]).await;
        let device = state.resolve_device_read_only("cycle-test").await?;
        assert!(state.device_list_scenes(&device).await?.is_empty());
        assert!(
            crate::hass_mqtt::select::SceneModeSelect::new(&device, &state)
                .await?
                .is_none()
        );
        for direction in [-1, 1] {
            let error = scene_cycle(&state, "cycle-test", direction)
                .await
                .err()
                .ok_or_else(|| anyhow::anyhow!("empty catalog was accepted"))?;
            assert!(
                error.to_string().contains("No scenes available"),
                "{error:#}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_scene_cycle_prev_from_middle() {
        let scenes: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, Some("B"), -1), 0);
    }

    #[test]
    fn test_scene_cycle_next_wraps_last_to_first() {
        let scenes: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, Some("C"), 1), 0);
    }

    #[test]
    fn test_scene_cycle_prev_wraps_first_to_last() {
        let scenes: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, Some("A"), -1), 2);
    }

    #[test]
    fn test_scene_cycle_no_active_scene_next() {
        let scenes: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, None, 1), 0);
    }

    #[test]
    fn test_scene_cycle_no_active_scene_prev() {
        let scenes: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, None, -1), 2);
    }

    #[test]
    fn test_scene_cycle_case_insensitive() {
        let scenes: Vec<String> = vec!["Sunset".into(), "Rainbow".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, Some("sunset"), 1), 1);
    }

    #[test]
    fn test_scene_cycle_single_scene() {
        let scenes: Vec<String> = vec!["Only".into()];
        assert_eq!(compute_scene_cycle_index(&scenes, Some("Only"), 1), 0);
        assert_eq!(compute_scene_cycle_index(&scenes, Some("Only"), -1), 0);
    }

    #[test]
    fn test_scene_cycle_unknown_scene_treated_as_no_active() {
        let scenes: Vec<String> = vec!["A".into(), "B".into()];
        assert_eq!(
            compute_scene_cycle_index(&scenes, Some("nonexistent"), 1),
            0
        );
    }

    /// The add-on option must reach the bridge under the name the bridge reads.
    /// `music_palette` is declared in three files that nothing else ties
    /// together: a rename in any one of them leaves a toggle in the Home
    /// Assistant UI that silently does nothing.
    #[test]
    fn addon_music_palette_option_is_wired_to_the_env_var_the_bridge_reads() {
        const OPTION: &str = "music_palette";
        const CONFIG: &str = include_str!("../../addon/config.yaml");
        const RUN_SH: &str = include_str!("../../addon/run.sh");
        const TRANSLATIONS: &str = include_str!("../../addon/translations/en.yaml");

        assert!(
            CONFIG.contains(&format!("{OPTION}: \"bool?\"")),
            "addon/config.yaml must declare {OPTION} as an optional bool"
        );
        // Match against live shell only. `contains` on the raw file is
        // satisfied by a commented-out block, so the whole wiring could be
        // deleted with a `#` and this test would still pass.
        let live: Vec<&str> = RUN_SH
            .lines()
            .map(|line| line.split('#').next().unwrap_or("").trim_end())
            .filter(|line| !line.trim().is_empty())
            .collect();
        let live_contains =
            |needle: &str| -> bool { live.iter().any(|line| line.contains(needle)) };

        assert!(
            live_contains(&format!("bashio::config.has_value {OPTION}")),
            "addon/run.sh must read the {OPTION} option in live shell, not a comment"
        );
        assert!(
            live_contains(&format!(
                "{MUSIC_PALETTE_ENV_VAR}=\"$(bashio::config {OPTION})\""
            )),
            "addon/run.sh must read {OPTION} into {MUSIC_PALETTE_ENV_VAR}"
        );
        let export_at = live
            .iter()
            .position(|line| line.contains(&format!("export {MUSIC_PALETTE_ENV_VAR}")))
            .expect("addon/run.sh must export {MUSIC_PALETTE_ENV_VAR} in live shell");
        // An export placed after the bridge launches never reaches it.
        let launch_at = live
            .iter()
            .position(|line| line.contains("exec ") || line.contains("govee serve"))
            .expect("addon/run.sh must launch the bridge");
        assert!(
            export_at < launch_at,
            "addon/run.sh must export {MUSIC_PALETTE_ENV_VAR} before launching the bridge \
             (export at line {export_at}, launch at line {launch_at} of live shell)"
        );
        assert!(
            TRANSLATIONS.contains(&format!("{OPTION}:")),
            "addon/translations/en.yaml must label {OPTION}, or the add-on \
             config page shows a bare key"
        );
    }

    /// `bashio::config.has_value` is true for a boolean `false`, so switching
    /// the add-on toggle OFF exports `GOVEE_MUSIC_PALETTE=false` rather than
    /// leaving the variable unset. Anything but the exact string "true" has to
    /// keep the reverse-engineered LAN palette path disabled.
    #[test]
    fn music_palette_topic_requires_the_env_var_to_be_exactly_true() {
        for off in ["false", "False", "TRUE", "1", "yes", ""] {
            assert!(
                !music_palette_enabled(Some(off)),
                "{off:?} must not enable the topic"
            );
        }
        assert!(!music_palette_enabled(None));
        assert!(music_palette_enabled(Some("true")));
    }

    /// Payload to frames for one style on one SKU, as the topic handler
    /// does it. A device with no readings sends brightness 100.
    fn music_frames(sku: &str, payload: &str) -> anyhow::Result<Vec<String>> {
        let device = ServiceDevice::new(sku, "AA:BB:CC:DD:EE:FF:11:22");
        let command: MusicPaletteCommand = serde_json::from_str(payload)?;
        let (dialect, style) = crate::music::music_style(sku, &command.style)
            .ok_or_else(|| anyhow::anyhow!("unmapped"))?;
        music_palette_frames(&device, dialect, style, &command)
    }

    /// The H8057 Waves write the flood lights accepted, as the Python
    /// reference's test records it, reached from the JSON payload. The
    /// base64 is what `ptReal` carries.
    #[test]
    fn music_palette_payload_reaches_the_fragmented_frames() {
        let frames = music_frames(
            "H8057",
            r##"{"style": "waves", "colors": ["#0000ff", "#00ffff"], "sensitivity": 99}"##,
        )
        .unwrap();
        let hex: Vec<String> = frames
            .iter()
            .map(|frame| {
                data_encoding::BASE64
                    .decode(frame.as_bytes())
                    .unwrap()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect()
            })
            .collect();
        assert_eq!(
            hex,
            [
                format!("330464{}53", "00".repeat(16)),
                format!("a30001024149020000ff00ffff{}55", "00".repeat(6)),
                format!("a3ff{}5c", "00".repeat(17)),
                format!("3305134963{}0f", "00".repeat(14)),
            ]
        );
    }

    /// The H7025 Hopping capture with one colour and the background off:
    /// `background` omitted gives the app's `01 01 01 03` tail.
    #[test]
    fn music_palette_background_defaults_to_off() {
        let frames = music_frames(
            "H7025",
            r##"{"style": "Hopping", "colors": ["#8338ec"], "sensitivity": 99}"##,
        )
        .unwrap();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[1], "owABAkFIAYM47AEBAQMAAAAAAP0=");
    }

    #[test]
    fn music_palette_payload_options_are_checked_per_style() {
        // A background colour only makes sense on a background style.
        assert!(music_frames(
            "H7025",
            r##"{"style": "Sway", "colors": ["#ff0000"], "background": "#0000ff"}"##,
        )
        .is_err());
        assert!(music_frames(
            "H7025",
            r##"{"style": "Star", "colors": ["#ff0000"], "background": "#0000ff"}"##,
        )
        .is_ok());

        // Inline styles carry one colour and the Soft switch.
        let frames = music_frames(
            "H61E5",
            r##"{"style": "Rhythm", "colors": ["#ff0000"], "sensitivity": 99, "calm": true}"##,
        )
        .unwrap();
        assert_eq!(frames.len(), 2);

        // The classic path is unchanged.
        let frames = music_frames(
            "H607C",
            r##"{"style": "Rhythm", "colors": ["#ff0000", "#00ff00"]}"##,
        )
        .unwrap();
        assert_eq!(frames.len(), 3);

        // Eight colours are the fragmented limit; nine are refused.
        let nine: Vec<&str> = vec!["#010203"; 9];
        let payload = serde_json::json!({"style": "Hopping", "colors": nine}).to_string();
        assert!(music_frames("H7025", &payload).is_err());
        assert!(music_frames("H7025", r##"{"style": "Hopping", "colors": []}"##).is_err());
    }

    #[tokio::test]
    async fn mqtt_dispatch_keys_align_all_device_topic_layouts() {
        const DEVICE_ID: &str = "AA:BB:CC:DD:EE:FF:11:22";
        const DEVICE_IP: &str = "192.0.2.44";
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        let mut info = crate::platform_api::test::music_device();
        info.sku = "H9999".to_string();
        info.device = DEVICE_ID.to_string();
        info.device_name = "Dispatch Test Light".to_string();
        {
            let mut device = state.device_mut(&info.sku, &info.device).await;
            device.set_http_device_info(info);
            device.set_lan_device(crate::lan_api::LanDevice {
                ip: std::net::IpAddr::from([192, 0, 2, 44]),
                device: DEVICE_ID.to_string(),
                sku: "H9999".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
        }

        let expected = Some("aabbccddeeff1122".to_string());
        for topic in [
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/request-platform-data",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/scene-next",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/scene-prev",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/set-work-mode",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/set-music-sensitivity",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/clear-music-sensitivity",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/set-temperature/manual/C",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/set-mode-scene",
            "gv2mqtt/AA:BB:CC:DD:EE:FF:11:22/set-music-palette",
            "gv2mqtt/light/AABBCCDDEEFF1122/command",
            "gv2mqtt/light/AABBCCDDEEFF1122/command/3",
            "gv2mqtt/light/AABBCCDDEEFF1122/zone/wall/command",
            "gv2mqtt/switch/AABBCCDDEEFF1122/command/powerSwitch",
            "gv2mqtt/number/AABBCCDDEEFF1122/command/manual/1",
            "gv2mqtt/humidifier/AABBCCDDEEFF1122/set-mode",
            "gv2mqtt/humidifier/AABBCCDDEEFF1122/set-target",
        ] {
            assert_eq!(
                mqtt_device_dispatch_key(&state, topic).await,
                expected,
                "topic {topic} must join the same per-device queue"
            );
        }

        for alias in [
            DEVICE_ID,
            "AABBCCDDEEFF1122",
            "Dispatch Test Light",
            "H9999_1122",
            DEVICE_IP,
        ] {
            let topic = format!("gv2mqtt/{alias}/set-music-sensitivity");
            assert_eq!(
                mqtt_device_dispatch_key(&state, &topic).await,
                expected,
                "alias {alias} must resolve to the canonical device queue"
            );
        }

        for topic in [
            "homeassistant/status",
            "gv2mqtt/AABBCCDDEEFF1122/status",
            "gv2mqtt/availability",
            "gv2mqtt/oneclick",
            "gv2mqtt/purge-caches",
        ] {
            assert_eq!(
                mqtt_device_dispatch_key(&state, topic).await,
                None,
                "global topic {topic} must not be serialized behind a device"
            );
        }

        let mut queues = MqttDispatchQueues::default();
        let (unknown_done_tx, unknown_done_rx) = tokio::sync::oneshot::channel();
        queues
            .enqueue_boxed(
                "gv2mqtt/not-a-device/set-music-sensitivity",
                &state,
                Box::pin(async move {
                    let _ = unknown_done_tx.send(());
                }),
            )
            .await;
        assert!(
            queues.by_device.is_empty(),
            "unknown ids must not retain dispatch workers"
        );
        tokio::time::timeout(Duration::from_secs(1), unknown_done_rx)
            .await
            .expect("an unknown-id command is still dispatched")
            .expect("the unknown-id command reports completion");
    }

    #[tokio::test]
    async fn mqtt_dispatch_queue_keeps_devices_independent() {
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        drop(state.device_mut("H0001", "device-a").await);
        drop(state.device_mut("H0002", "device-b").await);
        let scheduler = start_mqtt_dispatch_scheduler(state);
        let (first_started_tx, first_started_rx) = tokio::sync::oneshot::channel();
        let (release_first_tx, release_first_rx) = tokio::sync::oneshot::channel();
        let (same_device_tx, mut same_device_rx) = tokio::sync::oneshot::channel();
        let (other_device_tx, other_device_rx) = tokio::sync::oneshot::channel();

        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: "gv2mqtt/device-a/set-music-sensitivity".to_string(),
                    task: Box::pin(async move {
                        let _ = first_started_tx.send(());
                        let _ = release_first_rx.await;
                    }),
                })
                .is_ok(),
            "the dispatch scheduler accepts the first device-a command"
        );

        tokio::time::timeout(Duration::from_secs(1), first_started_rx)
            .await
            .expect("the first device-a command starts")
            .expect("the first device-a command reports startup");
        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: "gv2mqtt/light/device-a/command".to_string(),
                    task: Box::pin(async move {
                        let _ = same_device_tx.send(());
                    }),
                })
                .is_ok(),
            "the dispatch scheduler accepts the second device-a command"
        );
        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: "gv2mqtt/light/device-b/command".to_string(),
                    task: Box::pin(async move {
                        let _ = other_device_tx.send(());
                    }),
                })
                .is_ok(),
            "the dispatch scheduler accepts the device-b command"
        );
        tokio::time::timeout(Duration::from_secs(1), other_device_rx)
            .await
            .expect("device-b must not wait for device-a")
            .expect("the device-b command completes");
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut same_device_rx)
                .await
                .is_err(),
            "the second device-a command must wait in FIFO order"
        );

        let _ = release_first_tx.send(());
        tokio::time::timeout(Duration::from_secs(1), same_device_rx)
            .await
            .expect("the queued device-a command proceeds after release")
            .expect("the queued device-a command completes");
    }

    #[tokio::test]
    async fn mqtt_dispatch_queue_survives_a_handler_panic() {
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        drop(state.device_mut("H0001", "device-a").await);
        let scheduler = start_mqtt_dispatch_scheduler(state);
        let (after_panic_tx, after_panic_rx) = tokio::sync::oneshot::channel();

        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: "gv2mqtt/device-a/set-music-sensitivity".to_string(),
                    task: Box::pin(async move {
                        panic!("synthetic handler panic");
                    }),
                })
                .is_ok(),
            "the scheduler accepts the panicking command"
        );
        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: "gv2mqtt/light/device-a/command".to_string(),
                    task: Box::pin(async move {
                        let _ = after_panic_tx.send(());
                    }),
                })
                .is_ok(),
            "the scheduler accepts the command after the panic"
        );

        tokio::time::timeout(Duration::from_secs(1), after_panic_rx)
            .await
            .expect("the device lane continues after a handler panic")
            .expect("the command after the panic reports completion");
    }

    #[tokio::test]
    async fn mqtt_dispatch_applies_sensitivity_before_the_next_music_effect() {
        use crate::platform_api::test::{capture_server, live_path_guard, music_device};

        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let info = music_device();
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        {
            state
                .device_mut(&info.sku, &info.device)
                .await
                .set_http_device_info(info.clone());
        }

        let device = state
            .device_by_id(&info.device)
            .await
            .expect("the music device is in state");
        let topic_id = topic_safe_id(&device);
        let before = captured
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len();
        let (release_sensitivity_tx, release_sensitivity_rx) = tokio::sync::oneshot::channel();
        let (sensitivity_started_tx, sensitivity_started_rx) = tokio::sync::oneshot::channel();
        let (effect_done_tx, mut effect_done_rx) = tokio::sync::oneshot::channel();
        let scheduler = start_mqtt_dispatch_scheduler(state.clone());

        let sensitivity_state = state.clone();
        let sensitivity_id = topic_id.clone();
        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: format!("gv2mqtt/{topic_id}/set-music-sensitivity"),
                    task: Box::pin(async move {
                        let _ = sensitivity_started_tx.send(());
                        let _ = release_sensitivity_rx.await;
                        crate::hass_mqtt::number::mqtt_music_sensitivity_command(
                            Payload("30".to_string()),
                            Params(IdParameter { id: sensitivity_id }),
                            State(sensitivity_state),
                        )
                        .await
                        .expect("the queued sensitivity command succeeds");
                    }),
                })
                .is_ok(),
            "the scheduler accepts the sensitivity command"
        );
        tokio::time::timeout(Duration::from_secs(1), sensitivity_started_rx)
            .await
            .expect("the sensitivity command starts")
            .expect("the sensitivity command reports startup");

        let effect_state = state.clone();
        let effect_id = topic_id.clone();
        assert!(
            scheduler
                .send(MqttDispatchRequest {
                    topic: format!("gv2mqtt/light/{topic_id}/command"),
                    task: Box::pin(async move {
                        let result = mqtt_light_command(
                            Payload(
                                serde_json::json!({
                                    "state": "ON",
                                    "effect": "Music: Rhythm",
                                })
                                .to_string(),
                            ),
                            Params(IdParameter { id: effect_id }),
                            State(effect_state),
                        )
                        .await;
                        let _ = effect_done_tx.send(result);
                    }),
                })
                .is_ok(),
            "the scheduler accepts the Music effect command"
        );

        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut effect_done_rx)
                .await
                .is_err(),
            "the effect must wait for the earlier sensitivity command"
        );
        let _ = release_sensitivity_tx.send(());
        tokio::time::timeout(Duration::from_secs(1), effect_done_rx)
            .await
            .expect("the Music effect proceeds after sensitivity is stored")
            .expect("the effect worker reports completion")
            .expect("the Music effect reaches the capture server");

        let sent = captured.lock().unwrap_or_else(|error| error.into_inner());
        assert_eq!(sent.len(), before + 1, "exactly one Platform request");
        assert_eq!(
            sent[before]["payload"]["capability"]["value"]["sensitivity"], 30,
            "the next Music effect must carry the preceding slider value"
        );
    }

    #[tokio::test]
    async fn music_effect_with_rgb_disables_auto_color_on_the_wire() {
        use crate::platform_api::test::{capture_server, live_path_guard, music_device};

        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let info = music_device();
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        {
            let mut device = state.device_mut(&info.sku, &info.device).await;
            device.set_http_device_info(info.clone());
            device.set_music_sensitivity(42);
        }

        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        mqtt_light_command(
            Payload(
                serde_json::json!({
                    "state": "ON",
                    "effect": "Music: Rhythm",
                    "color": {"r": 0x12, "g": 0x34, "b": 0x56},
                })
                .to_string(),
            ),
            Params(IdParameter {
                id: info.device.clone(),
            }),
            State(state),
        )
        .await
        .expect("the HA light command reaches the capture server");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before + 1, "exactly one request");
        let value = &sent[before]["payload"]["capability"]["value"];
        assert_eq!(value["sensitivity"], 42);
        assert_eq!(value["autoColor"], 0);
        assert_eq!(value["rgb"], 0x123456);
    }

    #[tokio::test]
    async fn ordinary_effect_still_ignores_rgb_in_the_same_command() {
        use crate::platform_api::test::{capture_server, live_path_guard};

        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let info = crate::platform_api::HttpDeviceInfo {
            sku: "H9999".to_string(),
            device: "AA:BB:CC:DD:EE:FF:11:22".to_string(),
            device_name: "Ordinary Scene Test".to_string(),
            device_type: DeviceType::Light,
            capabilities: vec![DeviceCapability {
                kind: DeviceCapabilityKind::Mode,
                instance: "lightScene".to_string(),
                parameters: Some(DeviceParameters::Enum {
                    options: vec![EnumOption {
                        name: "Aurora".to_string(),
                        value: serde_json::json!(7),
                        extras: HashMap::new(),
                    }],
                }),
                alarm_type: None,
                event_state: None,
            }],
        };

        let state: StateHandle = Arc::new(crate::service::state::State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        {
            state
                .device_mut(&info.sku, &info.device)
                .await
                .set_http_device_info(info.clone());
        }

        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        mqtt_light_command(
            Payload(
                serde_json::json!({
                    "state": "ON",
                    "effect": "Aurora",
                    "color": {"r": 0x12, "g": 0x34, "b": 0x56},
                })
                .to_string(),
            ),
            Params(IdParameter {
                id: info.device.clone(),
            }),
            State(state),
        )
        .await
        .expect("the ordinary effect reaches the capture server");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before + 1, "exactly one request");
        let capability = &sent[before]["payload"]["capability"];
        assert_eq!(capability["instance"], "lightScene");
        assert_eq!(capability["value"], 7);
        assert!(capability["value"].get("rgb").is_none());
        assert!(capability["value"].get("autoColor").is_none());
        assert!(capability["value"].get("sensitivity").is_none());
    }

    /// From Home Assistant's command to what is shown after a poll that still
    /// has the old value
    #[tokio::test]
    async fn an_extra_switch_shows_what_it_was_told_after_a_late_poll() {
        use crate::platform_api::test::{capture_server, live_path_guard};
        const ID: &str = "AA:BB:CC:DD:EE:FF:71:12";
        const SWITCH: &str = "oscillationToggle";

        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        let reported = |on: u32| -> crate::platform_api::HttpDeviceState {
            serde_json::from_value(serde_json::json!({
                "sku": "H7111",
                "device": ID,
                "capabilities": [{
                    "type": "devices.capabilities.toggle",
                    "instance": SWITCH,
                    "state": {"value": on}
                }]
            }))
            .expect("a state")
        };
        let option = |name: &str, value: u32| EnumOption {
            name: name.to_string(),
            value: serde_json::json!(value),
            extras: HashMap::new(),
        };
        let mut toggle = DeviceCapability::synthetic_toggle(SWITCH);
        toggle.parameters = Some(DeviceParameters::Enum {
            options: vec![option("on", 1), option("off", 0)],
        });
        {
            let mut fan = state.device_mut("H7111", ID).await;
            fan.set_http_device_info(crate::platform_api::HttpDeviceInfo {
                sku: "H7111".to_string(),
                device: ID.to_string(),
                device_name: "Fan".to_string(),
                device_type: DeviceType::Fan,
                capabilities: vec![toggle],
            });
            fan.set_http_device_state(reported(0));
        }

        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        mqtt_switch_command(
            Payload("ON".to_string()),
            Params(IdAndInst {
                id: ID.to_string(),
                instance: SWITCH.to_string(),
            }),
            State(state.clone()),
        )
        .await
        .expect("the command is accepted");
        let sent = captured.lock().unwrap_or_else(|e| e.into_inner()).len() - before;
        assert_eq!(sent, 1, "one request");

        let shown = || async {
            state
                .device_by_id(ID)
                .await
                .unwrap()
                .requested_toggle(SWITCH)
        };
        state
            .device_mut("H7111", ID)
            .await
            .set_http_device_state(reported(0));
        assert_eq!(shown().await, Some(true));
        state
            .device_mut("H7111", ID)
            .await
            .set_http_device_state(reported(1));
        assert_eq!(shown().await, None, "confirmed: its reports count again");
    }

    /// A device that vanished from the state map between discovery and the
    /// state sweep must be skipped, not turned into an error that aborts the
    /// whole `EntityList::notify_state` loop for every other entity.
    #[tokio::test]
    async fn music_sensitivity_notify_skips_a_device_that_left_the_state_map() {
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        let device = ServiceDevice::new("H607C", "AA:BB:CC:DD:EE:FF:11:22");
        let entity = crate::hass_mqtt::number::MusicSensitivityNumber::new(&device, &state)
            .expect("registered music sensitivity route");
        // Never dropped: destroying a client cancels and joins its network
        // thread, which hangs with MinGW winpthreads on Windows.
        let client = std::mem::ManuallyDrop::new(HassClient {
            client: Client::with_auto_id().expect("mosquitto client"),
        });

        assert!(state.devices().await.is_empty());
        tokio::time::timeout(Duration::from_secs(5), entity.notify_state(&client))
            .await
            .expect("notify must not block")
            .expect("an absent device is skipped, not an error");
    }

    /// Counts how often it is asked for its state, and may fail to give it
    struct AskedEntity {
        asked: Arc<AtomicU64>,
        fails: bool,
    }

    #[async_trait::async_trait]
    impl EntityInstance for AskedEntity {
        async fn publish_config(
            &self,
            _state: &StateHandle,
            _client: &HassClient,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        async fn notify_state(&self, _client: &HassClient) -> anyhow::Result<()> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(!self.fails, "cannot tell");
            Ok(())
        }

        fn unique_id(&self) -> &str {
            "asked"
        }
    }

    /// One entity that cannot report its state must not keep the ones after
    /// it, at startup those of every later device, from reporting theirs.
    #[tokio::test]
    async fn one_failing_entity_does_not_stop_the_others() {
        // Never dropped, see `music_sensitivity_notify_skips_a_device_that_left_the_state_map`
        let client = std::mem::ManuallyDrop::new(HassClient {
            client: Client::with_auto_id().expect("mosquitto client"),
        });
        let asked = Arc::new(AtomicU64::new(0));
        let entity = |fails| AskedEntity {
            asked: asked.clone(),
            fails,
        };

        let mut some_fail = EntityList::new();
        some_fail.add(entity(false));
        some_fail.add(entity(true));
        some_fail.add(entity(false));
        some_fail
            .notify_state(&client)
            .await
            .expect("the others reported");
        assert_eq!(asked.load(Ordering::SeqCst), 3, "all three were asked");

        // As when the broker is gone: the caller has to know
        let mut all_fail = EntityList::new();
        all_fail.add(entity(true));
        all_fail.add(entity(true));
        let err = all_fail.notify_state(&client).await.unwrap_err();
        assert!(format!("{err:#}").contains("cannot tell"), "{err:#}");

        EntityList::new()
            .notify_state(&client)
            .await
            .expect("nothing to report is not a failure");
    }

    /// A zone light whose on/off state is not known returns `Ok` from
    /// `notify_state` without blocking. The client has no broker connection,
    /// so an attempted publish would fail: `Ok` shows none was attempted. The
    /// test does not capture what is published.
    #[tokio::test]
    async fn a_zone_light_with_unknown_zone_state_publishes_nothing() {
        const ID: &str = "H2:80:00:ZO:NE:00:00:21";
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        let device = ServiceDevice::new("H2800", ID);
        drop(state.device_mut("H2800", ID).await);
        let light = crate::hass_mqtt::zone_light::ZoneLight::for_device(
            &device,
            &state,
            device
                .zone_light("desk")
                .expect("the H2800 has a desk light"),
        )
        .expect("zone light");
        // Never dropped, see `music_sensitivity_notify_skips_a_device_that_left_the_state_map`
        let client = std::mem::ManuallyDrop::new(HassClient {
            client: Client::with_auto_id().expect("mosquitto client"),
        });

        tokio::time::timeout(Duration::from_secs(5), light.notify_state(&client))
            .await
            .expect("notify must not block")
            .expect("unknown state is skipped, not an error");
    }

    /// A lamp with a LAN device on a loopback socket, and the socket
    async fn light_with_loopback_lan(sku: &str, id: &str) -> (StateHandle, tokio::net::UdpSocket) {
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind loopback socket");
        crate::lan_api::set_test_cmd_port(id, sock.local_addr().unwrap().port());
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        state
            .device_mut(sku, id)
            .await
            .set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: id.to_string(),
                sku: sku.to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
        (state, sock)
    }

    /// The H2800 does not say what its zone lights show after a main light
    /// command, so the bridge asks for its status, but only while the zone
    /// lights exist as entities (it is reachable over LAN). Other lamps are
    /// left alone.
    #[test]
    fn only_lamps_with_zone_light_entities_want_a_status_refresh() {
        let mut h2800 = ServiceDevice::new("H2800", "H2:80:00:ZO:NE:00:00:22");
        assert!(
            !wants_zone_status_refresh(&h2800),
            "no LAN device, so no zone light entities"
        );
        h2800.set_lan_device(crate::lan_api::LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: "H2:80:00:ZO:NE:00:00:22".to_string(),
            sku: "H2800".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });
        assert!(wants_zone_status_refresh(&h2800));

        let mut h6061 = ServiceDevice::new("H6061", "H6:06:10:ZO:NE:00:00:23");
        h6061.set_lan_device(crate::lan_api::LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: "H6:06:10:ZO:NE:00:00:23".to_string(),
            sku: "H6061".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });
        assert!(!wants_zone_status_refresh(&h6061));
    }

    /// A command that fails asks for no status. The success path needs a
    /// `LanClient`, which binds UDP 4002 and cannot be had in a unit test; it
    /// is checked on the real lamp. Here the brightness is sent over the
    /// loopback socket and then the status poll fails: no LAN client.
    #[tokio::test]
    async fn a_failed_main_light_command_asks_for_no_status() {
        const H2800_ID: &str = "H2:80:00:ZO:NE:00:00:24";
        let (state, _sock) = light_with_loopback_lan("H2800", H2800_ID).await;
        let before = state
            .device_by_id(H2800_ID)
            .await
            .unwrap()
            .mode_change_count();

        let result = mqtt_light_command(
            Payload(r#"{"state":"ON","brightness":50}"#.to_string()),
            Params(IdParameter {
                id: H2800_ID.to_string(),
            }),
            State(state.clone()),
        )
        .await;

        assert!(result.is_err(), "the status poll has no LAN client");
        let after = state
            .device_by_id(H2800_ID)
            .await
            .unwrap()
            .mode_change_count();
        assert_eq!(after, before);
    }

    #[test]
    fn the_broker_connection_is_noted() {
        use mosquitto_rs::{ConnectionStatus, ReasonCode};
        let state: StateHandle = Arc::new(crate::service::state::State::new());
        let after = |event: Event| {
            note_connection(&state, &event);
            state.is_mqtt_connected()
        };
        assert!(after(Event::Connected(ConnectionStatus(0))));
        assert!(!after(Event::Disconnected(ReasonCode(7))));
        assert!(!after(Event::Connected(ConnectionStatus(5))), "refused");
        assert!(after(Event::Connected(ConnectionStatus(0))));
    }

    #[tokio::test]
    async fn next_mqtt_event_gives_up_after_reconnect_grace() {
        let (_tx, rx) = async_channel::unbounded::<Event>();
        let since = tokio::time::Instant::now() - MQTT_RECONNECT_GRACE;
        let res = tokio::time::timeout(Duration::from_secs(5), next_mqtt_event(&rx, Some(since)))
            .await
            .expect("the reconnect deadline was ignored");
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn next_mqtt_event_delivers_queued_event_while_disconnected() {
        let (tx, rx) = async_channel::unbounded();
        tx.send(Event::Connected(mosquitto_rs::ConnectionStatus(0)))
            .await
            .unwrap();
        let since = tokio::time::Instant::now();
        assert!(matches!(
            next_mqtt_event(&rx, Some(since)).await,
            Ok(Some(Event::Connected(_)))
        ));
    }

    #[tokio::test]
    async fn next_mqtt_event_ends_with_the_stream() {
        let (tx, rx) = async_channel::unbounded::<Event>();
        drop(tx);
        assert!(matches!(next_mqtt_event(&rx, None).await, Ok(None)));
    }
}

#[cfg(test)]
mod discovery_prefix_test {
    use super::normalize_discovery_prefix;

    #[test]
    fn blank_means_default_and_slashes_are_trimmed() {
        assert_eq!(normalize_discovery_prefix(None), "homeassistant");
        assert_eq!(normalize_discovery_prefix(Some("  ")), "homeassistant");
        assert_eq!(normalize_discovery_prefix(Some("indigo/")), "indigo");
        assert_eq!(normalize_discovery_prefix(Some("/ha/disco")), "ha/disco");
    }
}

#[cfg(test)]
mod device_availability_test {
    use super::device_availability_payload;

    #[test]
    fn only_an_explicit_offline_report_counts() {
        assert_eq!(device_availability_payload(Some(false), false), "offline");
        assert_eq!(device_availability_payload(Some(true), false), "online");
        assert_eq!(device_availability_payload(None, false), "online");
        assert_eq!(device_availability_payload(None, true), "offline");
        assert_eq!(device_availability_payload(Some(true), true), "offline");
    }
}

#[cfg(test)]
mod transition_test {
    use super::*;

    fn timeout() -> anyhow::Error {
        StatusTimeout {
            ip: std::net::Ipv4Addr::new(192, 168, 1, 20).into(),
        }
        .into()
    }

    #[test]
    fn a_fade_carries_on_when_a_status_reply_is_late() {
        assert!(carry_on_if_unconfirmed(Ok(()), &"lamp", "a step").is_ok());
        assert!(carry_on_if_unconfirmed(Err(timeout()), &"lamp", "a step").is_ok());
        // Still found after the caller has added context to it
        let late = Err(timeout()).context("set brightness");
        assert!(carry_on_if_unconfirmed(late, &"lamp", "a step").is_ok());
    }

    #[test]
    fn a_fade_still_stops_when_a_command_cannot_be_sent() {
        let failed = Err(anyhow::anyhow!("network unreachable"));
        assert!(carry_on_if_unconfirmed(failed, &"lamp", "a step").is_err());
        let other = Err(anyhow::anyhow!(
            "timed out waiting for status from 192.168.1.20"
        ));
        assert!(carry_on_if_unconfirmed(other, &"lamp", "a step").is_err());
    }

    #[test]
    fn the_timeout_keeps_its_message() {
        assert_eq!(
            timeout().to_string(),
            "timed out waiting for status from 192.168.1.20"
        );
    }

    #[test]
    fn transition_seconds_are_clamped() {
        assert_eq!(clamp_transition_seconds(3.0), 3.0);
        assert_eq!(clamp_transition_seconds(-10.0), 0.0);
        assert_eq!(clamp_transition_seconds(100000.0), 3600.0);
        assert_eq!(clamp_transition_seconds(f64::NAN), 0.0);
        assert_eq!(clamp_transition_seconds(f64::INFINITY), 0.0);
    }

    #[test]
    fn transition_plan_hits_step_targets() {
        // A 15s transition gets one step per second, 15 steps total
        let (steps, interval) = transition_plan(Duration::from_secs(15));
        assert_eq!(steps, 15);
        assert_eq!(interval, Duration::from_secs(1));

        // A very long transition is capped at the max step count
        let (steps, interval) = transition_plan(Duration::from_secs(3600));
        assert_eq!(steps, TRANSITION_MAX_STEPS);
        assert_eq!(interval, Duration::from_secs(180));

        // A short transition still respects the minimum interval:
        // 3 seconds yields 3 one-second steps, not 10 sub-second ones
        let (steps, interval) = transition_plan(Duration::from_secs(3));
        assert_eq!(steps, 3);
        assert_eq!(interval, Duration::from_secs(1));

        // Anything shorter than one step degrades to a single final set
        let (steps, _) = transition_plan(Duration::from_millis(500));
        assert_eq!(steps, 1);
        let (steps, interval) = transition_plan(Duration::ZERO);
        assert_eq!((steps, interval), (1, Duration::ZERO));
    }

    #[test]
    fn short_transitions_apply_immediately() {
        assert!(!is_fade(Duration::from_millis(250)));
        assert!(!is_fade(Duration::from_millis(1900)));
        assert!(is_fade(Duration::from_secs(2)));
        assert!(is_fade(Duration::from_secs(3600)));
    }

    #[test]
    fn ramp_values_endpoints_and_monotonicity() {
        let up = ramp_values(10, 100, 10);
        assert_eq!(up.first(), Some(&(1, 19)));
        assert_eq!(up.last(), Some(&(10, 100)));
        assert!(up.windows(2).all(|w| w[0].1 < w[1].1));

        let down = ramp_values(100, 10, 10);
        assert_eq!(down.last(), Some(&(10, 10)));
        assert!(down.windows(2).all(|w| w[0].1 > w[1].1));

        // No-op ramps and degenerate step counts still land exactly on target
        assert_eq!(ramp_values(50, 50, 10), vec![(1, 50)]);
        assert_eq!(ramp_values(0, 100, 0), vec![(1, 100)]);

        // When rounding collapses steps for a tiny range we never emit
        // the same value twice, and each keeps the time it was due
        assert_eq!(ramp_values(10, 12, 20), vec![(1, 10), (5, 11), (15, 12)]);
    }

    #[test]
    fn ramp_steps_are_timed_from_the_start() {
        let started = tokio::time::Instant::now();
        let at = |ms| started + Duration::from_millis(ms);
        let interval = Duration::from_millis(1500);

        assert_eq!(ramp_step_due(started, interval, 1, None), at(1500));
        // A command that was slow to answer does not push the next one back
        assert_eq!(
            ramp_step_due(started, interval, 3, Some(at(3000))),
            at(4500)
        );
        // but a late one keeps the minimum distance to the one before
        assert_eq!(
            ramp_step_due(started, interval, 3, Some(at(4200))),
            at(5200)
        );
    }

    /// A superseded ramp must not touch the device. This device has no way to
    /// be controlled, so any attempt would be an error.
    #[tokio::test]
    async fn a_newer_command_ends_the_ramp() {
        let state = std::sync::Arc::new(crate::service::state::State::new());
        let device = ServiceDevice::new("H9999", "AA:BB");
        drop(state.device_mut("H9999", "AA:BB").await);

        let first = state.resolve_device_for_control_without_poll("AA:BB").await;
        let generation = first.expect("device").generation();
        let ramp = |state: &StateHandle| {
            ramp_brightness(
                state.clone(),
                device.clone(),
                generation,
                1,
                50,
                Duration::ZERO,
            )
        };
        assert!(ramp(&state).await.is_err(), "still current, so it tries");

        drop(state.resolve_device_for_control_without_poll("AA:BB").await);
        assert!(ramp(&state).await.is_ok(), "superseded, so it stops");
    }
}

#[cfg(test)]
mod broker_tls_test {
    use super::*;
    use crate::service::iot::test_broker;
    use std::mem::ManuallyDrop;

    async fn connects(ca_file: &std::path::Path, port: u16) -> bool {
        // Never dropped: destroying a mosquitto client hangs on Windows GNU
        // builds.
        let client = ManuallyDrop::new(
            Client::with_id(&format!("g2m-{}", uuid::Uuid::new_v4().simple()), true).unwrap(),
        );
        classify_ca(ca_file.to_path_buf())
            .unwrap()
            .configure(&client)
            .unwrap();
        let connect = client.connect("localhost", port.into(), Duration::from_secs(60), None);
        matches!(
            tokio::time::timeout(Duration::from_secs(5), connect).await,
            Ok(Ok(_))
        )
    }

    /// wez/govee2mqtt#257: a broker with its own certificate authority
    #[tokio::test]
    async fn the_broker_certificate_is_checked_against_the_configured_ca() {
        let broker = test_broker::start();
        let other = test_broker::start();

        assert!(!connects(&other.ca_file, broker.port).await);
        assert!(connects(&broker.ca_file, broker.port).await);
    }

    #[test]
    fn the_default_port_follows_tls() {
        #[derive(clap::Parser)]
        struct Args {
            #[command(flatten)]
            hass: HassArguments,
        }
        let port = |args: &[&str]| {
            use clap::Parser;
            let line = std::iter::once("govee").chain(args.iter().copied());
            Args::parse_from(line).hass.mqtt_port().unwrap()
        };

        assert_eq!(port(&["--mqtt-port", "1234", "--mqtt-tls"]), 1234);
        // Only meaningful where neither setting comes from the environment
        if std::env::var_os("GOVEE_MQTT_PORT").is_none()
            && std::env::var_os("GOVEE_MQTT_CA").is_none()
            && std::env::var_os("GOVEE_MQTT_TLS").is_none()
        {
            assert_eq!(port(&[]), 1883);
        }
    }
}

#[cfg(test)]
mod late_device_test {
    #[test]
    fn one_based_ranges_parse() {
        assert_eq!(
            parse_one_based_ranges("1-3, 5", 10).unwrap(),
            vec![0, 1, 2, 4]
        );
        assert!(parse_one_based_ranges("0-2", 10).is_err());
        assert!(parse_one_based_ranges("9-11", 10).is_err());
        assert!(parse_one_based_ranges("", 10).is_err());
    }

    #[test]
    fn pixel_command_builds_picture() {
        let command: SetPixelsCommand = serde_json::from_str(
            r##"{"leds":"1-3:ff0000,5:#00ff00","background":"010203","speed":0}"##,
        )
        .unwrap();
        let picture = build_pixel_picture(&command, 90).unwrap();
        assert_eq!(picture.colors[0], ([0xff, 0, 0], vec![0, 1, 2]));
        assert_eq!(picture.colors[1], ([0, 0xff, 0], vec![4]));
        assert_eq!(picture.background, [1, 2, 3]);
        assert_eq!(picture.brightness, 100);
        assert!(build_pixel_picture(&command, 4).is_err());
    }

    use super::*;
    use crate::lan_api::LanDevice;
    use crate::service::state::{SceneCatalogCache, State as ServiceState};
    use std::io::{Read, Write};
    use std::mem::ManuallyDrop;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const EARLY_ID: &str = "AA:BB:CC:DD:EE:FF:00:01";
    const LATE_ID: &str = "AA:BB:CC:DD:EE:FF:00:02";

    type Topics = Arc<Mutex<Vec<String>>>;

    /// Just enough of a broker to accept one client and note what it publishes
    fn serve(listener: TcpListener, topics: Topics) -> std::io::Result<()> {
        let (mut tcp, _) = listener.accept()?;
        loop {
            let mut header = [0u8; 1];
            tcp.read_exact(&mut header)?;
            let (mut length, mut shift) = (0usize, 0);
            loop {
                let mut byte = [0u8; 1];
                tcp.read_exact(&mut byte)?;
                length |= usize::from(byte[0] & 0x7f) << shift;
                shift += 7;
                if byte[0] & 0x80 == 0 {
                    break;
                }
            }
            let mut body = vec![0u8; length];
            tcp.read_exact(&mut body)?;

            match header[0] >> 4 {
                // CONNECT
                1 => tcp.write_all(&[0x20, 0x02, 0x00, 0x00])?,
                // PUBLISH at QoS 0
                3 => {
                    let size = usize::from(u16::from_be_bytes([body[0], body[1]]));
                    let topic = String::from_utf8_lossy(&body[2..2 + size]).to_string();
                    topics.lock().unwrap().push(topic);
                }
                // PINGREQ
                12 => tcp.write_all(&[0xd0, 0x00])?,
                _ => {}
            }
        }
    }

    /// Everything published up to now
    async fn drain(client: &HassClient, topics: &Topics) -> Vec<String> {
        client.publish("test/done", "x").await.unwrap();
        for _ in 0..500 {
            {
                let mut topics = topics.lock().unwrap();
                if topics.iter().any(|t| t == "test/done") {
                    return topics.drain(..).filter(|t| t != "test/done").collect();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the test broker did not receive the messages");
    }

    async fn add_light(state: &StateHandle, id: &str) {
        let mut device = state.device_mut("H607C", id).await;
        device.set_lan_device(LanDevice {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            device: id.to_string(),
            sku: "H607C".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });
        // An empty catalog, so that no scene list is fetched from Govee
        device.set_scene_catalog(SceneCatalogCache {
            platform_signature: None,
            categories: vec![],
        });
    }

    fn configs(topics: &[String]) -> Vec<&String> {
        topics.iter().filter(|t| t.ends_with("/config")).collect()
    }

    #[tokio::test]
    async fn a_light_found_after_registration_is_announced_on_its_own() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let topics = Topics::default();
        let seen = topics.clone();
        std::thread::spawn(move || serve(listener, seen));

        // Never dropped: destroying a mosquitto client hangs on Windows GNU
        // builds.
        let mqtt = ManuallyDrop::new(
            Client::with_id(&format!("g2m-{}", uuid::Uuid::new_v4().simple()), true).unwrap(),
        );
        mqtt.connect("127.0.0.1", port.into(), Duration::from_secs(60), None)
            .await
            .unwrap();
        let client = HassClient {
            client: Client::clone(&mqtt),
        };

        let state: StateHandle = Arc::new(ServiceState::new());
        state
            .set_hass_disco_prefix("homeassistant".to_string())
            .await;
        add_light(&state, EARLY_ID).await;
        assert!(
            state.unannounced_devices().await.is_empty(),
            "nothing is late before the first registration"
        );

        client.register_with_hass(&state).await.unwrap();
        let first = drain(&client, &topics).await;
        assert!(configs(&first)
            .iter()
            .any(|t| t.contains("AABBCCDDEEFF0001")));
        assert!(state.unannounced_devices().await.is_empty());

        add_light(&state, LATE_ID).await;
        let late = state.unannounced_devices().await;
        assert_eq!(late.len(), 1);
        assert_eq!(late[0].id, LATE_ID);

        client.register_late_devices(&state, &late).await.unwrap();
        let added = drain(&client, &topics).await;
        let added_configs = configs(&added);
        assert!(!added_configs.is_empty());
        // Entities of other devices may have been deleted in Home Assistant
        for topic in added_configs {
            assert!(topic.contains("AABBCCDDEEFF0002"), "unexpected {topic}");
        }
        // Availability is not retained, so new entities need to hear it
        assert!(added.contains(&availability_topic()));
        assert!(state.unannounced_devices().await.is_empty());

        // fleshinachair/govee2mqtt-revived#14: a light added to the account
        // while running is on the LAN first and described later
        let info = serde_json::from_value(serde_json::json!({
            "sku": "H607C",
            "device": EARLY_ID,
            "deviceName": "Porch",
            "type": "devices.types.light",
            "capabilities": []
        }))
        .unwrap();
        state
            .device_mut("H607C", EARLY_ID)
            .await
            .set_http_device_info(info);
        let described = state.unannounced_devices().await;
        assert_eq!(described.len(), 1);
        assert_eq!(described[0].id, EARLY_ID);
        assert!(state.was_announced(EARLY_ID).await);

        client
            .register_late_devices(&state, &described)
            .await
            .unwrap();
        let updated = drain(&client, &topics).await;
        let updated_configs = configs(&updated);
        assert!(!updated_configs.is_empty());
        for topic in updated_configs {
            assert!(topic.contains("AABBCCDDEEFF0001"), "unexpected {topic}");
        }
        // Once only
        assert!(state.unannounced_devices().await.is_empty());
    }
}

#[cfg(test)]
mod group_command_test {
    use super::*;
    use crate::platform_api::test::{capture_server, live_path_guard, Captured};
    use crate::platform_api::{from_json, GoveeApiClient, HttpDeviceInfo};

    const GROUP: &str = "group-command-test";

    async fn group_state(base_url: String) -> StateHandle {
        let info: HttpDeviceInfo = from_json(
            r#"{"sku":"GeneralGroup","device":"group-command-test","deviceName":"group",
            "capabilities":[
              {"type":"devices.capabilities.on_off","instance":"powerSwitch",
               "parameters":{"dataType":"ENUM",
                 "options":[{"name":"on","value":1},{"name":"off","value":0}]}},
              {"type":"devices.capabilities.range","instance":"brightness",
               "parameters":{"dataType":"INTEGER","range":{"min":1,"max":100,"precision":1}}},
              {"type":"devices.capabilities.color_setting","instance":"colorRgb",
               "parameters":{"dataType":"INTEGER","range":{"min":0,"max":16777215,"precision":1}}},
              {"type":"devices.capabilities.color_setting","instance":"colorTemperature",
               "parameters":{"dataType":"INTEGER","range":{"min":2700,"max":6500,"precision":1}}}
            ]}"#,
        )
        .unwrap();
        let state: StateHandle = std::sync::Arc::new(crate::service::state::State::new());
        state
            .set_platform_client(GoveeApiClient::new_for_test("test-key", base_url))
            .await;
        state
            .device_mut("GeneralGroup", GROUP)
            .await
            .set_http_device_info(info);
        state
    }

    /// The instance and value of each request since `from`
    fn sent(captured: &Captured, from: usize) -> Vec<(String, i64)> {
        captured.lock().unwrap()[from..]
            .iter()
            .map(|body| {
                let cap = &body["payload"]["capability"];
                (
                    cap["instance"].as_str().unwrap_or_default().to_string(),
                    cap["value"].as_i64().unwrap_or(-1),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_group_is_switched_by_its_power_switch() {
        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let state = group_state(base_url).await;
        let from = captured.lock().unwrap().len();

        for payload in [r#"{"state":"OFF"}"#, r#"{"state":"ON"}"#] {
            apply_light_command(payload, GROUP, &state).await.unwrap();
        }

        assert_eq!(
            sent(&captured, from),
            [
                ("powerSwitch".to_string(), 0),
                ("powerSwitch".to_string(), 1)
            ]
        );
    }
}
