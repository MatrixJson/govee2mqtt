use crate::ble::{
    Base64HexBytes, SegmentRgbLayout, SetElementToggle, SetHumidifierMode,
    SetHumidifierNightlightParams,
};
use crate::frame_switches::FrameSwitch;
use crate::hass_mqtt::light::{colour_without_effect, NO_EFFECT};
use crate::lan_api::{
    scene_effect_packets, Client as LanClient, DeviceColor, LanDevice, StatusTimeout,
};
use crate::light_bars::LightBar;
use crate::music::{DirectStyle, StyleRoute, StyleShape};
use crate::platform_api::{
    rate_limit_of, DeviceCapability, DeviceParameters, DeviceType, GoveeApiClient, HttpDeviceInfo,
    MusicModeSettings, FAN_SPEED_INSTANCE, FAN_TOGGLE_INSTANCE,
};
use crate::scene_speed::SceneSpeed;
use crate::service::account_commands::{Due, ANSWER_DUE};
use crate::service::account_login::AccountLogin;
use crate::service::command_check::{Route, Setting, SETTLED_AFTER};
use crate::service::coordinator::Coordinator;
use crate::service::device::{lan_scenes_wanted, Device, GroupLight};
use crate::service::hass::{topic_safe_id, HassClient};
use crate::service::iot::{new_transaction, IotClient};
use crate::service::iot_drops::{IotDrops, SUSPENDED_FOR};
use crate::service::lamp_command::LampCommand;
use crate::service::poll_backoff::PollBackoff;
use crate::service::quirks::{known_wide_segments_from, restarts_on_lan_power};
use crate::service::segment_batch::{
    as_dimmed_colours, plan_requests, requests_for, Rgb, SegmentRequest, SegmentSetting,
    SegmentWish,
};
use crate::service::segment_resend::MissedSegments;
use crate::temperature::{TemperatureScale, TemperatureValue};
use crate::undoc_api::{DeviceEntry, GoveeUndocumentedApi, LightEffectCategory, LightEffectEntry};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{
    MappedMutexGuard, Mutex, MutexGuard, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore,
};
use tokio::time::{sleep, Duration};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SceneCatalogCategory {
    pub name: String,
    pub scenes: Vec<SceneCatalogEntry>,
}

#[derive(Clone, Debug)]
pub struct SceneCatalogCache {
    /// Platform-capability fingerprint at fetch time. Used to detect when platform
    /// device metadata has arrived/changed so a cached catalog can be refreshed.
    /// `None` too while one of Govee's scene lists is missing, so that it is asked
    /// for again. The response cache keeps that to once in five minutes.
    pub platform_signature: Option<String>,
    pub categories: Vec<SceneCatalogCategory>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SceneCatalogEntry {
    pub name: String,
    pub icon_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// How long segment commands for one device are gathered before they are
/// sent together. Home Assistant sends the commands for
/// a whole light a few milliseconds apart.
const SEGMENT_BATCH_WINDOW: Duration = Duration::from_millis(150);

/// The segment commands of one device that wait to be sent
struct PendingSegments {
    wishes: Vec<SegmentWish>,
    /// Those that are being sent right now
    sending: Vec<SegmentWish>,
    /// Closes once these, and any that join them, have been sent
    sent: tokio::sync::watch::Receiver<()>,
}

/// How a batch of segment commands gets to a light
#[derive(Clone, Copy)]
enum SegmentRoute<'a> {
    Lan(&'a LanDevice, SegmentRgbLayout),
    Cloud(&'a GoveeApiClient, &'a HttpDeviceInfo),
}

impl<'a> SegmentRoute<'a> {
    /// The LAN is faster, but only the cloud is known to light up a segment
    /// that is dark because the lamp, or its part of it, is off. What a lamp
    /// missed goes through the cloud too, in case the LAN is what failed.
    fn choose(
        device: &'a Device,
        client: Option<&'a GoveeApiClient>,
        segments: &[u32],
        is_resend: bool,
    ) -> Option<Self> {
        let cloud = client
            .zip(device.http_device_info.as_ref())
            .map(|(client, info)| Self::Cloud(client, info));
        let lan = device
            .batched_lan_segments()
            .filter(|_| {
                segments
                    .iter()
                    .all(|segment| crate::ble::segment_fits_local_bitmask(*segment))
            })
            .map(|(lan_device, layout)| Self::Lan(lan_device, layout));
        let is_cloud_better = is_resend
            || segments
                .iter()
                .any(|segment| device.segment_wake(*segment).is_some());
        if is_cloud_better {
            cloud.or(lan)
        } else {
            lan.or(cloud)
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Lan(..) => "LAN API",
            Self::Cloud(..) => "Platform API",
        }
    }

    /// How many segments a request can name, for a colour and for a brightness
    fn limits(self) -> (usize, usize) {
        match self {
            // A bit for each, and `choose` checked that they fit
            Self::Lan(..) => (usize::MAX, usize::MAX),
            Self::Cloud(_, info) => (
                info.segments_per_request("segmentedColorRgb"),
                info.segments_per_request("segmentedBrightness"),
            ),
        }
    }

    async fn send(self, request: &SegmentRequest) -> anyhow::Result<()> {
        match (self, request) {
            (Self::Lan(lan_device, layout), SegmentRequest::Colour { segments, rgb }) => {
                let (r, g, b) = *rgb;
                lan_device
                    .send_segments_rgb(layout, segments, DeviceColor { r, g, b })
                    .await
            }
            (Self::Lan(lan_device, _), SegmentRequest::Brightness { segments, percent }) => {
                lan_device
                    .send_segments_brightness(segments, *percent)
                    .await
            }
            (Self::Cloud(client, info), SegmentRequest::Colour { segments, rgb }) => {
                let (r, g, b) = *rgb;
                client.set_segments_rgb(info, segments, r, g, b).await?;
                Ok(())
            }
            (Self::Cloud(client, info), SegmentRequest::Brightness { segments, percent }) => {
                client
                    .set_segments_brightness(info, segments, *percent)
                    .await?;
                Ok(())
            }
        }
    }
}

/// How long the scenes borrowed from a model are kept in memory. They are
/// looked up at every state change of a light, and the library they come from
/// can be megabytes long.
const BORROWED_SCENES_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// How long until a model is asked for again after its scenes could not be read
const BORROWED_SCENES_RETRY: Duration = Duration::from_secs(300);

/// The scenes that lights can borrow from one model
struct BorrowedScenes {
    /// `None` when the model has none that go over the LAN, or when they could
    /// not be read
    category: Option<SceneCatalogCategory>,
    read_again: Instant,
}

#[derive(Default)]
pub struct State {
    /// The models whose scenes other lights are offered as well
    extra_scene_models: Vec<String>,
    /// Their scenes, by model
    borrowed_scenes: Mutex<HashMap<String, BorrowedScenes>>,
    pending_segments: Mutex<HashMap<String, PendingSegments>>,
    /// Who was asked for a status when the IoT connection last dropped. Held
    /// only for a moment at a time, never across an await.
    iot_drops: std::sync::Mutex<IotDrops>,
    devices_by_id: Mutex<HashMap<String, Device>>,
    semaphore_by_id: Mutex<HashMap<String, Arc<Semaphore>>>,
    control_generation_by_id: Mutex<HashMap<String, u64>>,
    music_sensitivity_publish_by_id: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    lan_client: Mutex<Option<LanClient>>,
    platform_client: Mutex<Option<GoveeApiClient>>,
    platform_poll_backoff: Mutex<PollBackoff>,
    undoc_client: Mutex<Option<GoveeUndocumentedApi>>,
    account_login: AccountLogin,
    iot_client: Mutex<Option<IotClient>>,
    hass_client: Mutex<Option<HassClient>>,
    /// Whether the local MQTT broker can be reached
    mqtt_connected: AtomicBool,
    hass_discovery_prefix: Mutex<String>,
    /// The devices that Home Assistant has been told about, each with whether
    /// the Platform API had described it by then.
    /// None until the first registration.
    announced_devices: Mutex<Option<HashMap<String, bool>>>,
    temperature_scale: Mutex<TemperatureScale>,
}

pub type StateHandle = Arc<State>;

impl State {
    pub fn new() -> Self {
        let models = std::env::var("GOVEE_EXTRA_SCENE_MODELS").unwrap_or_default();
        Self {
            extra_scene_models: parse_scene_models(&models),
            ..Self::default()
        }
    }

    /// The models that this device can borrow scenes from
    fn donors<'a>(&'a self, device: &'a Device) -> impl Iterator<Item = &'a str> {
        self.extra_scene_models
            .iter()
            .map(String::as_str)
            .filter(move |sku| {
                !sku.eq_ignore_ascii_case(&device.sku) && device.device_type() == DeviceType::Light
            })
    }

    /// The model and the scene that `label` stands for, if it is the name of a
    /// borrowed scene, such as "Bonfire (H608B)"
    fn borrowed_scene<'a>(
        &'a self,
        device: &'a Device,
        label: &'a str,
    ) -> Option<(&'a str, &'a str)> {
        let (name, model) = label.strip_suffix(')')?.rsplit_once(" (")?;
        self.donors(device)
            .find(|sku| *sku == model)
            .map(|sku| (sku, name))
    }

    /// The scenes that lights can borrow from `model`. The lock is held while
    /// they are read, so that they are read once, not once for each light.
    async fn borrowed_scenes_of(&self, model: &str) -> Option<SceneCatalogCategory> {
        let mut known = self.borrowed_scenes.lock().await;
        let earlier = known.get(model);
        if let Some(earlier) = earlier.filter(|e| Instant::now() < e.read_again) {
            return earlier.category.clone();
        }
        let (category, keep_for) = match GoveeUndocumentedApi::get_scenes_for_device(model).await {
            Ok(library) => {
                let category = borrowed_category(model, &library);
                if category.is_none() {
                    log::warn!("{model} has no scenes for other lights to borrow over the LAN");
                }
                (category, BORROWED_SCENES_KEPT)
            }
            Err(err) => {
                log::warn!("Unable to list the scenes to borrow from {model}: {err:#}");
                let category = earlier.and_then(|e| e.category.clone());
                (category, BORROWED_SCENES_RETRY)
            }
        };
        known.insert(
            model.to_string(),
            BorrowedScenes {
                category: category.clone(),
                read_again: Instant::now() + keep_for,
            },
        );
        category
    }

    pub async fn set_temperature_scale(&self, scale: TemperatureScale) {
        *self.temperature_scale.lock().await = scale;
    }

    pub async fn get_temperature_scale(&self) -> TemperatureScale {
        *self.temperature_scale.lock().await
    }

    pub async fn set_hass_disco_prefix(&self, prefix: String) {
        *self.hass_discovery_prefix.lock().await = prefix;
    }

    pub async fn get_hass_disco_prefix(&self) -> String {
        self.hass_discovery_prefix.lock().await.to_string()
    }

    /// Returns a mutable version of the specified device, creating
    /// an entry for it if necessary.
    pub async fn device_mut(&self, sku: &str, id: &str) -> MappedMutexGuard<'_, Device> {
        let devices = self.devices_by_id.lock().await;
        MutexGuard::map(devices, |devices| {
            devices
                .entry(id.to_string())
                .or_insert_with(|| Device::new(sku, id))
        })
    }

    pub async fn devices(&self) -> Vec<Device> {
        self.devices_by_id.lock().await.values().cloned().collect()
    }

    /// Returns an immutable copy of the specified Device
    pub async fn device_by_id(&self, id: &str) -> Option<Device> {
        let devices = self.devices_by_id.lock().await;
        devices.get(id).cloned()
    }

    /// Read the effective Platform music sensitivity without cloning the
    /// device's capabilities, undocumented metadata, or scene catalog.
    pub(crate) async fn device_music_sensitivity(&self, id: &str) -> Option<u8> {
        self.devices_by_id
            .lock()
            .await
            .get(id)
            .map(Device::music_sensitivity)
    }

    /// Read the raw stored preference while preserving the distinction between
    /// a missing device (`None`) and a device whose value is still unknown
    /// (`Some(None)`).
    pub(crate) async fn device_music_sensitivity_value(&self, id: &str) -> Option<Option<u8>> {
        self.devices_by_id
            .lock()
            .await
            .get(id)
            .map(Device::music_sensitivity_value)
    }

    async fn semaphore_for_device(&self, device: &Device) -> Arc<Semaphore> {
        self.semaphore_by_id
            .lock()
            .await
            .entry(device.id.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone()
    }

    /// Count a new control request. Background work such as a brightness
    /// transition stops once it is no longer the latest.
    async fn next_control_generation(&self, id: &str) -> u64 {
        let mut generations = self.control_generation_by_id.lock().await;
        let generation = generations.entry(id.to_string()).or_default();
        *generation += 1;
        *generation
    }

    pub async fn control_generation(&self, id: &str) -> u64 {
        self.control_generation_by_id
            .lock()
            .await
            .get(id)
            .copied()
            .unwrap_or_default()
    }

    /// Serialize a local preference update with device controls without
    /// scheduling the post-control device poll that [`Self::resolve_device_for_control`]
    /// intentionally creates for actual hardware commands.
    pub(crate) async fn acquire_device_update_permit(
        &self,
        device: &Device,
    ) -> anyhow::Result<OwnedSemaphorePermit> {
        Ok(self
            .semaphore_for_device(device)
            .await
            .acquire_owned()
            .await?)
    }

    /// Order sensitivity state publications without holding the device-control
    /// semaphore across broker I/O. These are distinct invariants: hardware
    /// commands need mutual exclusion, while state echoes need newest-last
    /// publication order.
    pub(crate) async fn lock_music_sensitivity_publication(
        &self,
        device_id: &str,
    ) -> OwnedMutexGuard<()> {
        let lock = self
            .music_sensitivity_publish_by_id
            .lock()
            .await
            .entry(device_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        lock.lock_owned().await
    }

    pub async fn resolve_device_read_only(self: &Arc<Self>, label: &str) -> anyhow::Result<Device> {
        self.resolve_device(label)
            .await
            .ok_or_else(|| anyhow::anyhow!("device '{label}' not found"))
    }

    /// Waits until a new control request for the device may proceed
    async fn begin_turn(&self, device: &Device) -> anyhow::Result<OwnedSemaphorePermit> {
        let semaphore = self.semaphore_for_device(device).await;
        let permit = semaphore.acquire_owned().await?;
        if let Some(device) = self.devices_by_id.lock().await.get_mut(&device.id) {
            device.account_commands.superseded();
            device.outside_changes.commanded(chrono::Utc::now());
            device.off_watch.stop();
        }
        // Which lights are in a group is not known
        if device.is_group() {
            self.note_command_to_any_device().await;
        }
        Ok(permit)
    }

    /// The bridge has sent something that may change any of the devices, such
    /// as a Tap-to-Run shortcut
    pub async fn note_command_to_any_device(&self) {
        let now = chrono::Utc::now();
        for device in self.devices_by_id.lock().await.values_mut() {
            device.outside_changes.commanded(now);
        }
    }

    /// Resolve a device based on its label.
    /// Assuming the device is found, returns a Coordinator, which is a
    /// struct that ensures that only one task at a time can be processing
    /// control requests for a device.
    /// This method will not return until the calling task is permitted
    /// to proceed with its control attempt.
    pub async fn resolve_device_for_control(
        self: &Arc<Self>,
        label: &str,
    ) -> anyhow::Result<Coordinator> {
        let device = self
            .resolve_device(label)
            .await
            .ok_or_else(|| anyhow::anyhow!("device '{label}' not found"))?;
        let generation = self.next_control_generation(&device.id).await;
        let permit = self.begin_turn(&device).await?;
        let (tx, rx) = tokio::sync::oneshot::channel();

        // Schedule a task that will poll the device a short
        // time after the Coordinator is dropped, to reconcile
        // any changed state
        let state = self.clone();
        let device_id = device.id.to_string();
        tokio::spawn(async move {
            let _ = rx.await;
            state.poll_after_control(device_id).await
        });

        Ok(Coordinator::new(device, permit, tx, generation))
    }

    /// Resolve a device for serialized control without scheduling a follow-up poll.
    ///
    /// Segment color/brightness commands are optimistic in Home Assistant. Polling
    /// the platform API after each segment update returns only a device-level light
    /// state rather than the per-segment state, which can make Home Assistant and
    /// subsequent controls reconcile against misleading whole-device color data.
    pub async fn resolve_device_for_control_without_poll(
        self: &Arc<Self>,
        label: &str,
    ) -> anyhow::Result<Coordinator> {
        let device = self
            .resolve_device(label)
            .await
            .ok_or_else(|| anyhow::anyhow!("device '{label}' not found"))?;
        let generation = self.next_control_generation(&device.id).await;
        let permit = self.begin_turn(&device).await?;

        Ok(Coordinator::new_without_poll(device, permit, generation))
    }

    /// Resolve a device using its name, computed name, id or label,
    /// ignoring case.
    pub async fn resolve_device(&self, label: &str) -> Option<Device> {
        let devices = self.devices_by_id.lock().await;

        // Try by id first
        if let Some(device) = devices.get(label) {
            return Some(device.clone());
        }

        for d in devices.values() {
            if d.name().eq_ignore_ascii_case(label)
                || d.id.eq_ignore_ascii_case(label)
                || topic_safe_id(d).eq_ignore_ascii_case(label)
                || d.ip_addr()
                    .map(|ip| ip.to_string().eq_ignore_ascii_case(label))
                    .unwrap_or(false)
                || d.computed_name().eq_ignore_ascii_case(label)
            {
                return Some(d.clone());
            }
        }

        None
    }

    pub async fn note_announced_devices(&self, devices: &[Device]) {
        self.announced_devices
            .lock()
            .await
            .get_or_insert_with(HashMap::new)
            .extend(
                devices
                    .iter()
                    .map(|d| (d.id.clone(), d.http_device_info.is_some())),
            );
    }

    pub async fn was_announced(&self, id: &str) -> bool {
        self.announced_devices
            .lock()
            .await
            .as_ref()
            .is_some_and(|announced| announced.contains_key(id))
    }

    /// Devices that Home Assistant needs to hear about: those that turned up
    /// after it was told about the others, and those the Platform API has only
    /// described since, such as a light added to the account while running.
    /// Empty before the first registration, which covers all of them.
    pub async fn unannounced_devices(&self) -> Vec<Device> {
        let announced = self.announced_devices.lock().await;
        let Some(announced) = announced.as_ref() else {
            return vec![];
        };
        self.devices_by_id
            .lock()
            .await
            .values()
            .filter(|d| {
                d.is_announceable()
                    && match announced.get(&d.id) {
                        None => true,
                        Some(described) => !described && d.http_device_info.is_some(),
                    }
            })
            .cloned()
            .collect()
    }

    pub async fn set_hass_client(&self, client: HassClient) {
        self.hass_client.lock().await.replace(client);
    }

    pub async fn get_hass_client(&self) -> Option<HassClient> {
        self.hass_client.lock().await.clone()
    }

    pub fn set_mqtt_connected(&self, connected: bool) {
        self.mqtt_connected.store(connected, Ordering::Relaxed);
    }

    /// Whether the connection to the local MQTT broker is up
    pub fn is_mqtt_connected(&self) -> bool {
        self.mqtt_connected.load(Ordering::Relaxed)
    }

    pub async fn set_iot_client(&self, client: IotClient) {
        self.iot_client.lock().await.replace(client);
    }

    pub async fn get_iot_client(&self) -> Option<IotClient> {
        self.iot_client.lock().await.clone()
    }

    pub async fn set_lan_client(&self, client: LanClient) {
        self.lan_client.lock().await.replace(client);
    }

    pub async fn get_lan_client(&self) -> Option<LanClient> {
        self.lan_client.lock().await.clone()
    }

    pub async fn set_platform_client(&self, client: GoveeApiClient) {
        self.platform_client.lock().await.replace(client);
    }

    pub async fn get_platform_client(&self) -> Option<GoveeApiClient> {
        self.platform_client.lock().await.clone()
    }

    pub async fn set_undoc_client(&self, client: GoveeUndocumentedApi) {
        self.undoc_client.lock().await.replace(client);
    }

    /// Where the Govee account sign-in stands
    pub fn account_login(&self) -> &AccountLogin {
        &self.account_login
    }

    #[allow(dead_code)]
    pub async fn get_undoc_client(&self) -> Option<GoveeUndocumentedApi> {
        self.undoc_client.lock().await.clone()
    }

    /// The AWS IoT client to send this device a command with. While its
    /// connection is down and the Platform API can carry the command instead,
    /// there is none.
    async fn iot_for_command(&self, device: &Device) -> Option<IotClient> {
        let iot = self.get_iot_client().await?;
        if !iot.is_connected()
            && device.http_device_info.is_some()
            && self.get_platform_client().await.is_some()
        {
            log::info!("AWS IoT is disconnected, so it is not used to control {device}");
            return None;
        }
        Some(iot)
    }

    /// The same for the power, brightness and colour of a light. There is also
    /// none for one that goes on missing what is sent this way.
    async fn iot_for_light(&self, device: &Device) -> Option<IotClient> {
        if device.uses_api_key_for_now()
            && device.http_device_info.is_some()
            && self.get_platform_client().await.is_some()
        {
            return None;
        }
        self.iot_for_command(device).await
    }

    /// Returns what we need to talk to the device via IoT,
    /// if that is possible
    async fn iot_device<'a>(&self, device: &'a Device) -> Option<(IotClient, &'a DeviceEntry)> {
        let iot = self
            .get_iot_client()
            .await
            .filter(IotClient::is_connected)?;
        let info = device.undoc_device_info.as_ref()?;
        iot.is_device_compatible(&info.entry)
            .then_some((iot, &info.entry))
    }

    pub async fn poll_iot_api(self: &Arc<Self>, device: &Device) -> anyhow::Result<bool> {
        let Some((iot, entry)) = self.iot_device(device).await else {
            return Ok(false);
        };
        {
            let mut drops = self.iot_drops();
            let now = Instant::now();
            if drops.is_suspended(&device.id, now) {
                log::trace!("not asking {device} over IoT: it dropped the connection");
                return Ok(false);
            }
            // It takes its turn later, and is not marked as polled
            if drops.is_deferred(&device.id, now) {
                return Ok(true);
            }
            // Before the request, so that a drop is not reported first
            drops.asked(&device.id, now);
        }
        let device_state = device.device_state();
        log::info!("requesting update via IoT MQTT {device} {device_state:?}");
        match iot
            .request_status_update(entry)
            .await
            .context("iot.request_status_update")
        {
            Err(err) => {
                log::error!("Failed: {err:#}");
                Ok(false)
            }
            Ok(()) => {
                // The response will come in async via the mqtt loop in iot.rs
                // However, if the device is offline, nothing will change our state.
                // Let's explicitly mark the device as having been polled so that
                // we don't keep sending a request every minute.
                self.device_mut(&device.sku, &device.id)
                    .await
                    .set_last_polled();
                Ok(true)
            }
        }
    }

    fn iot_drops(&self) -> std::sync::MutexGuard<'_, IotDrops> {
        // A panic elsewhere must not stop the status polls
        self.iot_drops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The IoT connection has dropped. AWS IoT closes a client that publishes
    /// outside its policy, and Govee's account API can go on listing a topic
    /// that this account may no longer write to: asking that device for its
    /// status then drops the connection at every poll round, and the replies
    /// to the other devices asked at that moment are lost (revived#61). The
    /// device asked right before is left alone for a while, and the others are
    /// asked again soon.
    pub async fn note_iot_disconnect(self: &Arc<Self>) {
        let verdict = self.iot_drops().dropped(Instant::now());
        if let Some(id) = &verdict.culprit {
            let name = match self.device_by_id(id).await {
                Some(device) => device.to_string(),
                None => id.clone(),
            };
            log::warn!(
                "The IoT connection dropped right after {name} was asked for its status. \
                 It is not asked over IoT again for {} hours; Govee may no longer allow this \
                 account to write to it. Listing it in GOVEE_IGNORE_DEVICES ends the question.",
                SUSPENDED_FOR.as_secs() / 3600
            );
        }
        if !verdict.unanswered.is_empty() {
            log::info!(
                "{} devices were asked for their status as the IoT connection dropped; \
                 they are asked again, one at a time",
                verdict.unanswered.len()
            );
        }
        for id in &verdict.unanswered {
            if let Some(device) = self.device_by_id(id).await {
                // No longer counted as polled, so that the next pass asks again
                self.device_mut(&device.sku, &device.id).await.last_polled = None;
            }
        }
    }

    /// Hydrate and confirm `ptReal`-backed state over AWS IoT MQTT:
    /// zone (`aa 36`), gradient (`aa 05 15`), and hardware settings
    /// (`aa 41`, `aa 4b`, `aa 48`, `aa 47 01`).
    ///
    /// LAN-enabled devices skip `poll_iot_api`, yet Govee's LAN `devStatus`
    /// reply does not include zone, gradient, or hardware settings registers.
    /// Once IoT pushes and `ptReal` readbacks confirm all fields, no further
    /// periodic polls are sent (subsequent changes arrive via unsolicited IoT
    /// pushes and change-ACK readbacks, while optimistic LAN writes clear the
    /// confirmed flag until IoT confirms them).
    ///
    /// These are reads, so they also run for devices listed in
    /// `GOVEE_NO_IOT_CONTROL`, which only keeps writes off AWS IoT.
    pub async fn poll_pt_real_status(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        let needs_status_snapshot =
            device.lan_device.is_some() && device.zone_status_hydration_needed();

        let extra_queries = pt_real_readback_queries(device);

        if (!needs_status_snapshot && extra_queries.is_empty()) || !device.pt_real_status_poll_due()
        {
            return Ok(());
        }
        let Some((iot, entry)) = self.iot_device(device).await else {
            return Ok(());
        };

        log::trace!("requesting ptReal status/settings hydration via IoT MQTT {device}");
        self.device_mut(&device.sku, &device.id)
            .await
            .set_last_pt_real_status_poll();
        if needs_status_snapshot {
            iot.request_status_update(entry)
                .await
                .context("iot.request_status_update(pt_real status)")?;
        }
        if !extra_queries.is_empty() {
            iot.send_real(entry, extra_queries)
                .await
                .context("iot.send_real(hardware settings)")?;
        }
        Ok(())
    }

    /// Ask an H7145 whether its tank is empty. Govee's service does not carry
    /// the report, and the humidifier sends it only when asked or when it
    /// changes, so it is asked once a minute over the account's connection.
    pub async fn poll_tank_water(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        if !device.tank_water_poll_due() {
            return Ok(());
        }
        let Some((iot, entry)) = self.iot_device(device).await else {
            return Ok(());
        };
        {
            let mut drops = self.iot_drops();
            let now = Instant::now();
            if drops.is_suspended(&device.id, now) || drops.is_deferred(&device.id, now) {
                return Ok(());
            }
            drops.asked(&device.id, now);
        }
        log::trace!("asking {device} for its tank over IoT");
        self.device_mut(&device.sku, &device.id)
            .await
            .set_last_tank_water_poll();
        iot.request_status_update(entry)
            .await
            .context("iot.request_status_update(tank water)")
    }

    /// Ask a light which scene it is playing. A scene picked in the Govee app
    /// can reach the light over Bluetooth, which nothing announces, and the
    /// Platform API does not report it. This is a read over the account's
    /// connection, so it does not use up the Platform API's request limit.
    pub async fn poll_scene(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        if !device.scene_poll_due() {
            return Ok(());
        }
        let Some((iot, entry)) = self.iot_device(device).await else {
            return Ok(());
        };
        {
            let mut drops = self.iot_drops();
            let now = Instant::now();
            if drops.is_suspended(&device.id, now) || drops.is_deferred(&device.id, now) {
                return Ok(());
            }
            drops.asked(&device.id, now);
        }
        log::trace!("asking {device} for its scene over IoT");
        self.device_mut(&device.sku, &device.id)
            .await
            .set_last_scene_poll();
        iot.request_status_update(entry)
            .await
            .context("iot.request_status_update(scene)")
    }

    /// Ask a ceiling fan for the status report that says what its fan and
    /// lights are doing
    pub async fn poll_ceiling_fan(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        if !device.ceiling_fan_poll_due() {
            return Ok(());
        }
        let Some((iot, entry)) = self.iot_device(device).await else {
            return Ok(());
        };
        {
            let mut drops = self.iot_drops();
            let now = Instant::now();
            if drops.is_suspended(&device.id, now) || drops.is_deferred(&device.id, now) {
                return Ok(());
            }
            drops.asked(&device.id, now);
        }
        log::trace!("asking {device} for its fan and lights over IoT");
        self.device_mut(&device.sku, &device.id)
            .await
            .set_last_ceiling_fan_poll();
        iot.request_status_update(entry)
            .await
            .context("iot.request_status_update(ceiling fan)")
    }

    /// Ask an energy monitoring plug for its current readings, which
    /// need a much shorter poll interval than the on/off state.
    /// The replies also carry the on/off state, so while the plug
    /// answers, they keep the regular poll in serve.rs from running.
    pub async fn poll_energy_monitoring(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        // If the plug has stopped answering, report its readings
        // as unknown rather than leaving the last ones in place
        let expired = self
            .device_mut(&device.sku, &device.id)
            .await
            .expire_energy_monitoring();
        if expired {
            self.notify_of_state_change(&device.id).await?;
        }

        if !device.energy_monitoring_poll_due() {
            return Ok(());
        }
        let Some((iot, entry)) = self.iot_device(device).await else {
            return Ok(());
        };

        log::trace!("requesting energy monitoring update via IoT MQTT {device}");
        // Record the attempt up front so that an offline device
        // doesn't get a request on every pass of the poll loop.
        // The response will come in async via the mqtt loop in iot.rs
        self.device_mut(&device.sku, &device.id)
            .await
            .set_last_energy_monitoring_poll();
        iot.request_status_update(entry)
            .await
            .context("iot.request_status_update")
    }

    pub async fn poll_platform_api(self: &Arc<Self>, device: &Device) -> anyhow::Result<bool> {
        if let Some(client) = self.get_platform_client().await {
            if let DeviceType::Other(other) = &device.device_type() {
                // Cannot poll an unknown device
                // <https://github.com/wez/govee2mqtt/issues/391>
                // <https://github.com/wez/govee2mqtt/issues/501>
                // <https://github.com/wez/govee2mqtt/issues/394>
                log::trace!("device {device} cannot be polled because it has type Other: {other}");
                return Ok(false);
            }

            if let Some(wait) = self
                .platform_poll_backoff
                .lock()
                .await
                .remaining(Instant::now())
            {
                log::debug!(
                    "not polling {device}: Govee reported too many requests,                      waiting {}s more",
                    wait.as_secs()
                );
                return Ok(false);
            }

            let device_state = device.device_state();
            log::info!("requesting update via Platform API {device} {device_state:?}");
            if let Some(info) = &device.http_device_info {
                let result = client.get_device_state(info).await;
                {
                    let mut backoff = self.platform_poll_backoff.lock().await;
                    match &result {
                        Ok(_) => backoff.succeeded(),
                        Err(err) => {
                            if let Some(pause) = rate_limit_of(err).and_then(|retry_after| {
                                backoff.rate_limited(Instant::now(), retry_after)
                            }) {
                                log::warn!(
                                    "Govee says there were too many requests.                                      Status polling pauses for {} seconds",
                                    pause.as_secs()
                                );
                            }
                        }
                    }
                }
                if result.is_err() {
                    // Without this, the next pass of the poll loop, 30 seconds
                    // on, asks again, and so on for as long as it fails
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .note_failed_poll(FAILED_POLL_RETRY);
                }
                let http_state = result.context("get_device_state")?;
                log::trace!("updated state for {device}");

                {
                    let mut device = self.device_mut(&device.sku, &device.id).await;
                    device.set_http_device_state(http_state);
                    device.set_last_polled();
                }
                self.notify_of_state_change(&device.id)
                    .await
                    .context("state.notify_of_state_change")?;
                return Ok(true);
            }
        } else {
            log::trace!(
                "device {device} wanted a status update, but there is no platform client available"
            );
        }
        Ok(false)
    }

    /// Sends a command over the LAN and waits until the lamp's status agrees,
    /// see `confirm_lan_command`
    async fn send_lan_command(
        self: &Arc<Self>,
        device: &LanDevice,
        command: LampCommand,
    ) -> anyhow::Result<bool> {
        command.send_over_lan(device).await?;
        self.confirm_lan_command(device, command).await
    }

    /// Waits until the lamp's status agrees with `command`, which was just
    /// sent. While it does not, the command goes out again: a lost packet
    /// would leave the lamp as it was. Returns whether it agreed in time.
    async fn confirm_lan_command(
        self: &Arc<Self>,
        device: &LanDevice,
        command: LampCommand,
    ) -> anyhow::Result<bool> {
        self.await_lan_status(device, command, command.lan_sends())
            .await
    }

    /// `sends` is how often the command may go out over the LAN in all, the one
    /// that was just sent included
    async fn await_lan_status(
        self: &Arc<Self>,
        device: &LanDevice,
        command: LampCommand,
        sends: u32,
    ) -> anyhow::Result<bool> {
        let Some(client) = self.get_lan_client().await else {
            anyhow::bail!("LAN control unavailable: no LAN client connected");
        };
        // A device known to be silent gets one short chance to answer when the
        // cloud can take the command instead
        let mut hurry = client.has_gone_silent(device)
            && match self.device_by_id(&device.device).await {
                Some(device) => self.has_cloud_route(&device).await,
                None => false,
            };
        let first_sent = Instant::now();
        let deadline = first_sent + Duration::from_secs(5);
        let mut sends_left = sends.saturating_sub(1);
        let mut sent = first_sent;
        let mut is_confirmed = false;
        while Instant::now() <= deadline {
            let status = if std::mem::take(&mut hurry) {
                client.query_status_once(device).await?
            } else {
                client.query_status(device).await?
            };
            is_confirmed = command.is_confirmed_by(&status, first_sent.elapsed());
            let is_due = sends_left > 0 && command.lan_resend_due(sent.elapsed(), status.on);
            self.device_mut(&device.sku, &device.device)
                .await
                .set_lan_device_status(status);
            if is_confirmed {
                break;
            }
            if is_due {
                log::info!("{device:?} has not taken {command:?}; sending it again");
                if command == LampCommand::Power(false) {
                    self.device_mut(&device.sku, &device.device)
                        .await
                        .off_watch
                        .sent(chrono::Utc::now());
                }
                command.send_over_lan(device).await?;
                sends_left -= 1;
                sent = Instant::now();
            }
            sleep(Duration::from_millis(100)).await;
        }
        self.notify_of_state_change(&device.device).await?;
        Ok(is_confirmed)
    }

    /// A LAN command failed with `err`. Returns `Ok` if the caller is to send
    /// it through the cloud, because the device gave no answer. Any other
    /// failure, or silence with no cloud to turn to, is returned as it is.
    ///
    /// The device may have taken the command and lost only the answer. That is
    /// why the cloud gets it once, and it is not repeated there.
    async fn turn_to_cloud(
        self: &Arc<Self>,
        device: &Device,
        lan_device: &LanDevice,
        command: LampCommand,
        err: anyhow::Error,
    ) -> anyhow::Result<()> {
        if !is_lan_silence(&err) || !self.has_cloud_route(device).await {
            return Err(err);
        }
        log::warn!("{device} gave no answer over the LAN ({err:#}). Trying the cloud instead");
        self.confirm_cloud_backup_later(device, lan_device, command)
            .await;
        Ok(())
    }

    /// Asks the device over the LAN, in the background, what became of a
    /// command that is about to go through the cloud, so that Home Assistant
    /// does not wait for the next regular poll to show it. The cloud takes a
    /// few seconds, so a status that still disagrees is reported only at the
    /// end. A newer command ends this.
    async fn confirm_cloud_backup_later(
        self: &Arc<Self>,
        device: &Device,
        lan_device: &LanDevice,
        command: LampCommand,
    ) {
        let Some(client) = self.get_lan_client().await else {
            return;
        };
        let generation = self.control_generation(&device.id).await;
        let state = self.clone();
        let device = device.clone();
        let lan_device = lan_device.clone();
        tokio::spawn(async move {
            let sent = Instant::now();
            let mut last = None;
            for delay in CLOUD_BACKUP_CHECKS {
                sleep(delay).await;
                let answer = client.query_status(&lan_device).await;
                if state.control_generation(&device.id).await != generation {
                    return;
                }
                if let Ok(status) = answer {
                    let is_confirmed = command.is_confirmed_by(&status, sent.elapsed());
                    last = Some(status);
                    if is_confirmed {
                        break;
                    }
                }
            }
            let Some(status) = last else {
                return;
            };
            state
                .device_mut(&device.sku, &device.id)
                .await
                .set_lan_device_status(status);
            if let Err(err) = state.notify_of_state_change(&device.id).await {
                log::error!("Failed to report the state of {device}: {err:#}");
            }
        });
    }

    pub async fn device_control<V: Into<JsonValue>>(
        self: &Arc<Self>,
        device: &Device,
        capability: &DeviceCapability,
        value: V,
    ) -> anyhow::Result<()> {
        let value: JsonValue = value.into();
        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to send {value:?} control to {device}");
                client.control_device(info, capability, value).await?;
                return Ok(());
            }
        }

        anyhow::bail!("Unable to use Platform API to control {device}");
    }

    /// Sends a command for a whole light, with its brightness in percent,
    /// through the Govee account, and sees what comes of it. With `is_repeat`
    /// the light has been sent it before, so it is not sent again after this.
    async fn send_account_command(
        self: &Arc<Self>,
        iot: &IotClient,
        device: &Device,
        entry: &DeviceEntry,
        command: LampCommand,
        is_repeat: bool,
    ) -> anyhow::Result<()> {
        let to_send = match command {
            LampCommand::Brightness(percent) => {
                LampCommand::Brightness(device.iot_brightness_to_send(percent))
            }
            other => other,
        };
        let transaction = new_transaction();
        let is_light = device.device_type() == DeviceType::Light;
        if is_light {
            // Before it is sent, as the answer may be quick
            self.device_mut(&device.sku, &device.id)
                .await
                .account_commands
                .sent(&device.id, command, transaction.clone(), is_repeat);
        }
        let sent = iot.send_lamp_command(entry, to_send, &transaction).await;
        if sent.is_err() {
            self.device_mut(&device.sku, &device.id)
                .await
                .account_commands
                .forget(&transaction);
            return sent;
        }
        if let Some(setting) = command.checked_setting() {
            self.note_command(device, Route::Iot, setting).await;
        }
        if is_light {
            self.follow_account_command(device.id.clone(), transaction);
        }
        Ok(())
    }

    /// Counts whether the light answers the command, in the background. With
    /// `GOVEE_REPEAT_MISSED_COMMANDS` it also does something about it if not.
    fn follow_account_command(self: &Arc<Self>, id: String, transaction: String) {
        let state = self.clone();
        tokio::spawn(async move {
            sleep(ANSWER_DUE).await;
            match state.settle_account_command(&id, &transaction).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(err) => {
                    log::warn!("Sending what {id} did not answer: {err:#}");
                    return;
                }
            }
            // It would otherwise say within the next quarter of an hour
            // whether it did as it was told
            sleep(SETTLED_AFTER.saturating_sub(ANSWER_DUE) + Duration::from_secs(1)).await;
            if let Some(device) = state.device_by_id(&id).await {
                if device.command_checks.awaits_account_report() {
                    if let Err(err) = state.poll_iot_api(&device).await {
                        log::warn!("Asking {device} what it shows: {err:#}");
                    }
                }
            }
        });
    }

    /// The answer to a command is due. Returns whether the light should be
    /// asked what it shows, because it said nothing.
    async fn settle_account_command(
        self: &Arc<Self>,
        id: &str,
        transaction: &str,
    ) -> anyhow::Result<bool> {
        let Some(device) = self.device_by_id(id).await else {
            return Ok(false);
        };
        let is_on = |device: &Device| device.device_state().is_some_and(|state| state.on);
        // Taking a turn is only needed to send something. A newer request that
        // is ahead in line then settles the matter.
        let permit = if device
            .account_commands
            .may_repeat(transaction, is_on(&device))
        {
            Some(self.acquire_device_update_permit(&device).await?)
        } else {
            None
        };
        let (due, device) = {
            let mut device = self.device_mut(&device.sku, id).await;
            let lamp_is_on = is_on(&device);
            let due = device
                .account_commands
                .answer_is_due(transaction, lamp_is_on);
            (due, device.clone())
        };
        let command = match due {
            Due::Settled => return Ok(false),
            Due::Repeat(command) if permit.is_some() => command,
            Due::Repeat(_) | Due::Unanswered => {
                return Ok(device.account_commands.repeats_missed());
            }
        };
        if let Some(iot) = self.iot_for_light(&device).await {
            if let Some(info) = &device.undoc_device_info {
                log::info!(
                    "{device} did not answer the command for {command}; \
                     sending it once more through the Govee account"
                );
                self.send_account_command(&iot, &device, &info.entry, command, true)
                    .await?;
            }
        }
        Ok(false)
    }

    async fn note_command(&self, device: &Device, route: Route, setting: Setting) {
        self.device_mut(&device.sku, &device.id)
            .await
            .note_command(route, setting);
    }

    /// The lamp to switch over the LAN. `None` for one that such a command
    /// restarts, if there is another way to switch it.
    async fn lan_for_power<'a>(&self, device: &'a Device) -> Option<&'a LanDevice> {
        let lan_dev = device.lan_device.as_ref()?;
        if !restarts_on_lan_power(&lan_dev.sku, &lan_dev.wifi_version_soft) {
            return Some(lan_dev);
        }
        if !self.has_cloud_route(device).await {
            log::warn!(
                "Switching {device} over the LAN restarts it with firmware {:?}. Sign in to \
                 the Govee account or give an API key to avoid that",
                lan_dev.wifi_version_soft
            );
            return Some(lan_dev);
        }
        None
    }

    /// Whether the Govee account or the API key can carry a power command
    async fn has_cloud_route(&self, device: &Device) -> bool {
        let through_account = device.iot_api_supported() && self.iot_device(device).await.is_some();
        through_account
            || (device.http_device_info.is_some() && self.get_platform_client().await.is_some())
    }

    /// Switches a lamp over the LAN. Returns whether the cloud is to do it next.
    ///
    /// Some lamps answer over the LAN and ignore what they are told there
    /// (fleshinachair/govee2mqtt-revived#87). One that still says it is on after
    /// every "off" is to be switched off through the cloud as well. Not so for
    /// "on": by then somebody may have switched the lamp off by hand.
    async fn switch_over_lan(
        self: &Arc<Self>,
        device: &Device,
        lan_dev: &LanDevice,
        on: bool,
    ) -> anyhow::Result<LanOutcome> {
        self.note_command(device, Route::Lan, Setting::Power(on))
            .await;
        let command = LampCommand::Power(on);
        let is_confirmed = match self.send_lan_command(lan_dev, command).await {
            Ok(is_confirmed) => is_confirmed,
            Err(err) => {
                self.turn_to_cloud(device, lan_dev, command, err).await?;
                return Ok(LanOutcome::Silent);
            }
        };
        if !on {
            self.follow_repeated_off(&device.id).await;
        }
        if is_confirmed || on || !self.has_cloud_route(device).await {
            return Ok(LanOutcome::Done);
        }
        self.device_mut(&device.sku, &device.id)
            .await
            .command_checks
            .lan_power_was_ignored();
        log::warn!(
            "{device} still says it is on after \"off\" went to it {} times over the LAN. \
             Switching it off through Govee's cloud",
            command.lan_sends()
        );
        Ok(LanOutcome::Ignored)
    }

    /// Goes on asking a lamp that needed more than one "off", in the background,
    /// so that the log says whether and when it came back on
    async fn follow_repeated_off(self: &Arc<Self>, id: &str) {
        let was_repeated = |device: &Device| device.off_watch.sends().is_some_and(|n| n > 1);
        if !self
            .device_by_id(id)
            .await
            .is_some_and(|d| was_repeated(&d))
        {
            return;
        }
        let state = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            for delay in [1, 2, 3, 4, 5, 5] {
                sleep(Duration::from_secs(delay)).await;
                // It came back on, or was told something else
                let Some(device) = state.device_by_id(&id).await.filter(was_repeated) else {
                    return;
                };
                state.is_lan_lamp_on(&device).await;
            }
            if let Some(device) = state.device_by_id(&id).await.filter(was_repeated) {
                if device.off_watch.is_off() {
                    log::info!("{device} has stayed off");
                }
            }
        });
    }

    /// Asks a lamp on the LAN whether it is on. `None` if it does not say.
    pub async fn is_lan_lamp_on(self: &Arc<Self>, device: &Device) -> Option<bool> {
        let lan_dev = device.lan_device.as_ref()?;
        let client = self.get_lan_client().await?;
        let status = client.query_status_respecting_breaker(lan_dev).await.ok()?;
        let is_on = status.on;
        self.device_mut(&lan_dev.sku, &lan_dev.device)
            .await
            .set_lan_device_status(status);
        if let Err(err) = self.notify_of_state_change(&lan_dev.device).await {
            log::warn!("Unable to report the status of {device}: {err:#}");
        }
        Some(is_on)
    }

    /// Asks a lamp on the LAN that was switched another way what it shows now
    async fn read_back_power(self: &Arc<Self>, device: &Device, on: bool) {
        if let Some(lan_dev) = &device.lan_device {
            let command = LampCommand::Power(on);
            if let Err(err) = self.await_lan_status(lan_dev, command, 1).await {
                log::warn!("While asking {device} for its status: {err:#}");
            }
        }
    }

    pub async fn device_light_power_on(
        self: &Arc<Self>,
        device: &Device,
        on: bool,
    ) -> anyhow::Result<()> {
        if self
            .try_humidifier_set_nightlight(device, |p| p.on = on)
            .await?
        {
            return Ok(());
        }

        let instance_name = device
            .get_light_power_toggle_instance_name()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Unsupported light-only power command for {device}. \
                     Please share the device metadata and state if you report this issue"
                )
            })?;

        let mut lan_was_silent = false;
        if let Some(lan_dev) = self.lan_for_power(device).await {
            log::info!("Using LAN API to set {device} light power state");
            match self.switch_over_lan(device, lan_dev, on).await? {
                LanOutcome::Done => return Ok(()),
                LanOutcome::Ignored => {}
                LanOutcome::Silent => lan_was_silent = true,
            }
        }

        if device.iot_api_supported() {
            if let Some(iot) = self.iot_for_light(device).await {
                if let Some(info) = &device.undoc_device_info {
                    log::info!("Using IoT API to set {device} light power state");
                    let command = LampCommand::Power(on);
                    self.send_account_command(&iot, device, &info.entry, command, lan_was_silent)
                        .await?;
                    if !lan_was_silent {
                        self.read_back_power(device, on).await;
                    }
                    return Ok(());
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} light {instance_name} state");
                let result = client.set_toggle_state(info, instance_name, on).await?;
                self.note_command(device, Route::Platform, Setting::Power(on))
                    .await;
                if device.is_h7129() {
                    if let Some(params) = self
                        .device_mut(&device.sku, &device.id)
                        .await
                        .nightlight_state
                        .as_mut()
                    {
                        params.on = on;
                    }
                }
                self.apply_platform_control_result(device, &result).await;
                self.assume_group_power(device, on).await;
                if !lan_was_silent {
                    self.read_back_power(device, on).await;
                }
                return Ok(());
            }
        }

        anyhow::bail!("Unable to control light power state for {device}");
    }

    /// Sets the speed of a ceiling fan by the name Govee gives it, and starts
    /// the fan if it is not known to run. An H1310 starts by itself, but only
    /// its reports say so, and those need a Govee account.
    pub async fn device_set_fan_speed(
        self: &Arc<Self>,
        device: &Device,
        name: &str,
    ) -> anyhow::Result<()> {
        let info = device.http_device_info.as_ref().ok_or_else(|| {
            anyhow::anyhow!("{device} is not listed by the Platform API, so it has no fan speeds")
        })?;
        let capability = info
            .capability_by_instance(FAN_SPEED_INSTANCE)
            .ok_or_else(|| anyhow::anyhow!("{device} has no fan speeds"))?;
        let value = capability
            .enum_parameter_by_name(name)
            .ok_or_else(|| anyhow::anyhow!("{device} has no fan speed called {name:?}"))?;
        let client = self.get_platform_client().await.ok_or_else(|| {
            anyhow::anyhow!("Setting the fan speed of {device} needs a Govee API key")
        })?;

        log::info!("Using Platform API to set {device} fan to {name}");
        client.control_device(info, capability, value).await?;
        if let Ok(speed) = u8::try_from(value) {
            self.device_mut(&device.sku, &device.id)
                .await
                .note_fan_speed_request(speed);
            crate::service::hass::recheck_request_later(
                self.clone(),
                device.id.clone(),
                FAN_SPEED_INSTANCE.to_string(),
                Device::is_fan_speed_request_overruled,
            );
        }
        self.notify_of_state_change(&device.id).await?;

        let can_start = info.capability_by_instance(FAN_TOGGLE_INSTANCE).is_some();
        if can_start && crate::hass_mqtt::ceiling_fan::is_on(device) != Some(true) {
            crate::service::hass::set_platform_toggle(self, device, FAN_TOGGLE_INSTANCE, true)
                .await?;
        }
        Ok(())
    }

    /// Choose the HDMI input of a sync box, by the name Govee gives it
    pub async fn device_set_hdmi_source(
        self: &Arc<Self>,
        device: &Device,
        name: &str,
    ) -> anyhow::Result<()> {
        let info = device.http_device_info.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "{device} is not listed by the Platform API, so it has no HDMI input to choose"
            )
        })?;
        let (capability, inputs) = info
            .hdmi_source_inputs()
            .ok_or_else(|| anyhow::anyhow!("{device} has no HDMI input to choose"))?;
        let value = inputs
            .iter()
            .find(|(input, _)| input.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
            .ok_or_else(|| anyhow::anyhow!("{device} has no HDMI input called {name:?}"))?;
        let client = self.get_platform_client().await.ok_or_else(|| {
            anyhow::anyhow!("Choosing the HDMI input of {device} needs a Govee API key")
        })?;

        log::info!("Using Platform API to set {device} HDMI input to {name}");
        let result = client.control_device(info, capability, value).await?;
        self.apply_platform_control_result(device, &result).await;
        Ok(())
    }

    pub async fn device_power_on(
        self: &Arc<Self>,
        device: &Device,
        on: bool,
    ) -> anyhow::Result<()> {
        let mut lan_was_silent = false;
        if let Some(lan_dev) = self.lan_for_power(device).await {
            log::info!("Using LAN API to set {device} power state");
            match self.switch_over_lan(device, lan_dev, on).await? {
                LanOutcome::Done => return Ok(()),
                LanOutcome::Ignored => {}
                LanOutcome::Silent => lan_was_silent = true,
            }
        }

        if device.iot_api_supported() {
            if let Some(iot) = self.iot_for_light(device).await {
                if let Some(info) = &device.undoc_device_info {
                    log::info!("Using IoT API to set {device} power state");
                    let command = LampCommand::Power(on);
                    self.send_account_command(&iot, device, &info.entry, command, lan_was_silent)
                        .await?;
                    if !lan_was_silent {
                        self.read_back_power(device, on).await;
                    }
                    return Ok(());
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} power state");
                let result = client.set_power_state(info, on).await?;
                self.note_command(device, Route::Platform, Setting::Power(on))
                    .await;
                self.apply_platform_control_result(device, &result).await;
                self.assume_group_power(device, on).await;
                if !lan_was_silent {
                    self.read_back_power(device, on).await;
                }
                return Ok(());
            }
        }

        anyhow::bail!("Unable to control power state for {device}");
    }

    /// Enter (`on`) or exit (`!on`) the camera "video mode" of an
    /// Envisual/DreamView TV backlight (e.g. H6098). Govee exposes no toggle
    /// capability for this, so we send a captured raw frame over the LAN API if
    /// the device is LAN-reachable, otherwise over the AWS IoT (`ptReal`) path.
    pub async fn device_set_video_mode(
        self: &Arc<Self>,
        device: &Device,
        on: bool,
    ) -> anyhow::Result<()> {
        let commands = if on {
            crate::ble::video_mode_on_frame_for_sku(&device.sku)
        } else {
            crate::ble::video_mode_off_frame()
        }
        .base64();

        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to set {device} video mode -> {on}");
            lan_dev.send_real(commands).await?;
            return Ok(());
        }

        if let Some(iot) = self.get_iot_client().await {
            if let Some(info) = &device.undoc_device_info {
                log::info!("Using IoT API to set {device} video mode -> {on}");
                iot.send_real(&info.entry, commands).await?;
                return Ok(());
            }
        }

        anyhow::bail!("Unable to set video mode for {device}: no LAN or IoT path available");
    }

    /// Choose how a TV backlight (the H6099) follows the screen, over the LAN
    /// if it answers there, otherwise through AWS IoT, which needs the Govee
    /// account to be signed in. Govee reports nothing back for it.
    pub async fn device_set_screen_sync(
        self: &Arc<Self>,
        device: &Device,
        mode: crate::ble::ScreenSyncMode,
    ) -> anyhow::Result<()> {
        let commands = mode.frame().base64();
        let label = mode.label();

        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to set {device} screen sync to {label}");
            lan_dev.send_real(commands).await?;
            return Ok(());
        }

        if let Some(iot) = self.get_iot_client().await {
            if let Some(info) = &device.undoc_device_info {
                log::info!("Using IoT API to set {device} screen sync to {label}");
                iot.send_real(&info.entry, commands).await?;
                return Ok(());
            }
        }

        anyhow::bail!(
            "Unable to set screen sync for {device}: it needs the Govee account signed in, \
             as it does not answer on the LAN"
        );
    }

    pub async fn device_set_brightness(
        self: &Arc<Self>,
        device: &Device,
        percent: u8,
    ) -> anyhow::Result<()> {
        self.set_brightness(device, percent, true).await
    }

    /// Sets the brightness for a step of a fade, which the next step soon
    /// replaces. A LAN device that gives no answer is left at that: the cloud
    /// limits the number of commands, and would be late with this one.
    pub async fn device_set_fade_step(
        self: &Arc<Self>,
        device: &Device,
        percent: u8,
    ) -> anyhow::Result<()> {
        self.set_brightness(device, percent, false).await
    }

    /// Boxed, because this lies so deep inside other futures that the compiler
    /// otherwise gives up on whether they are all `Send`
    fn set_brightness<'a>(
        self: &'a Arc<Self>,
        device: &'a Device,
        percent: u8,
        cloud_backup: bool,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(self.set_brightness_impl(device, percent, cloud_backup))
    }

    async fn set_brightness_impl(
        self: &Arc<Self>,
        device: &Device,
        percent: u8,
        cloud_backup: bool,
    ) -> anyhow::Result<()> {
        if self
            .try_humidifier_set_nightlight(device, |p| {
                p.brightness = percent;
                p.on = true;
            })
            .await?
        {
            return Ok(());
        }

        let mut lan_was_silent = false;
        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to set {device} brightness");
            self.note_command(device, Route::Lan, Setting::Brightness(percent))
                .await;
            let command = LampCommand::Brightness(percent);
            match self.send_lan_command(lan_dev, command).await {
                Ok(_) => return Ok(()),
                Err(err) if !cloud_backup => return Err(err),
                Err(err) => {
                    self.turn_to_cloud(device, lan_dev, command, err).await?;
                    lan_was_silent = true;
                }
            }
        }

        let through_platform = device.prefers_platform_brightness()
            && device.http_device_info.is_some()
            && self.get_platform_client().await.is_some();
        if device.iot_api_supported() && !through_platform {
            if let Some(iot) = self.iot_for_light(device).await {
                if let Some(info) = &device.undoc_device_info {
                    log::info!("Using IoT API to set {device} brightness");
                    let command = LampCommand::Brightness(percent);
                    self.send_account_command(&iot, device, &info.entry, command, lan_was_silent)
                        .await?;
                    return Ok(());
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} brightness");
                client.set_brightness(info, percent).await?;
                self.note_command(device, Route::Platform, Setting::Brightness(percent))
                    .await;
                self.assume_group_light(device, GroupLight::Brightness(percent))
                    .await;
                return Ok(());
            }
        }
        anyhow::bail!("Unable to control brightness for {device}");
    }

    pub async fn device_set_color_temperature(
        self: &Arc<Self>,
        device: &Device,
        kelvin: u32,
    ) -> anyhow::Result<()> {
        self.forget_wide_segments(device).await;
        let mut lan_was_silent = false;
        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to set {device} color temperature");
            let command = LampCommand::Kelvin(kelvin);
            let sending = command.send_over_lan(lan_dev).await;
            // Clear before confirming, which emits the state notification: the scene
            // must already be cleared or HA briefly sees the new color + old scene.
            {
                let mut canonical = self.device_mut(&device.sku, &device.id).await;
                canonical.set_active_scene(None);
                // The same goes for the part lights of a lamp that has them
                let parts =
                    crate::lamp_parts::after_whole_lamp_white(&device.sku, kelvin, |slug| {
                        canonical.lamp_part_state(slug)
                    });
                for (slug, part_state) in parts {
                    canonical.set_lamp_part_state(slug, part_state);
                }
            }
            let confirmed = match sending {
                Ok(()) => self.confirm_lan_command(lan_dev, command).await,
                Err(err) => Err(err),
            };
            match confirmed {
                Ok(_) => return Ok(()),
                Err(err) => self.turn_to_cloud(device, lan_dev, command, err).await?,
            }
            lan_was_silent = true;
        }

        if device.iot_api_supported() {
            if let Some(iot) = self.iot_for_light(device).await {
                if let Some(info) = &device.undoc_device_info {
                    log::info!("Using IoT API to set {device} color temperature");
                    let command = LampCommand::Kelvin(kelvin);
                    self.send_account_command(&iot, device, &info.entry, command, lan_was_silent)
                        .await?;
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .set_active_scene(None);
                    return Ok(());
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} color temperature");
                client.set_color_temperature(info, kelvin).await?;
                self.device_mut(&device.sku, &device.id)
                    .await
                    .set_active_scene(None);
                self.assume_group_light(device, GroupLight::Kelvin(kelvin))
                    .await;
                return Ok(());
            }
        }
        anyhow::bail!("Unable to control color temperature for {device}");
    }

    /// Turn one light element/zone of a multi-element fixture on or off.
    ///
    /// Fixtures with `zone_toggles` (e.g. H2800's 3-zone `33 36`) prefer local
    /// LAN `ptReal`, then AWS IoT `ptReal` (when not disabled by
    /// `GOVEE_NO_IOT_CONTROL`), before falling back to the Platform API.
    /// Other multi-element fixtures (such as H1270/H1250's `33 30`, whose
    /// Platform API `mainLightToggle`/`backgroundLightToggle` report success
    /// without changing the light) keep using `get_iot_client()` directly so
    /// an IoT outage or missing topic surfaces as an error instead of falling
    /// through to a silent Platform no-op.
    pub async fn device_set_element_toggle(
        self: &Arc<Self>,
        device: &Device,
        instance: &str,
        on: bool,
    ) -> anyhow::Result<()> {
        if device.supports_zone_toggles() {
            if let Some(zone) = crate::ble::ZoneToggle::from_instance(instance) {
                if let Ok(command) = Base64HexBytes::encode_for_sku(
                    &device.sku,
                    &SetElementToggle {
                        element: zone.element_index(),
                        on,
                    },
                ) {
                    if let Some(lan_dev) = &device.lan_device {
                        log::info!("Using LAN API to set {device} {instance} to {on}");
                        lan_dev.send_real(command.base64()).await?;
                        self.device_mut(&device.sku, &device.id)
                            .await
                            .set_zone_toggle(zone, on);
                        return Ok(());
                    }

                    if device.iot_api_supported() {
                        if let Some(iot) = self.iot_for_command(device).await {
                            if let Some(info) = &device.undoc_device_info {
                                if iot.is_device_compatible(&info.entry) {
                                    log::info!("Using IoT API to set {device} {instance} to {on}");
                                    iot.send_real(&info.entry, command.base64()).await?;
                                    self.device_mut(&device.sku, &device.id)
                                        .await
                                        .set_zone_toggle(zone, on);
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let element = match instance {
                "mainLightToggle" => Some(0),
                "backgroundLightToggle" => Some(1),
                _ => None,
            };

            if let Some(element) = element {
                // encode_for_sku only resolves a codec for SKUs the packet is
                // known to work on, so it doubles as the capability check
                if let Ok(command) =
                    Base64HexBytes::encode_for_sku(&device.sku, &SetElementToggle { element, on })
                {
                    if let Some(iot) = self.get_iot_client().await {
                        if let Some(info) = &device.undoc_device_info {
                            log::info!("Using IoT API to set {device} {instance} to {on}");
                            iot.send_real(&info.entry, command.base64()).await?;
                            self.device_mut(&device.sku, &device.id)
                                .await
                                .set_element_toggle(element, on);
                            return Ok(());
                        }
                    }
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} {instance} to {on}");
                client.set_toggle_state(info, instance, on).await?;
                self.device_mut(&device.sku, &device.id)
                    .await
                    .set_floor_lamp_toggle(instance, on);
                self.device_mut(&device.sku, &device.id)
                    .await
                    .assume_ceiling_fan_toggle(instance, on);
                if let Some(zone) = crate::ble::ZoneToggle::from_instance(instance) {
                    // Clear any stale LAN/IoT cached state so Platform API's
                    // own `http_device_state` remains authoritative instead of
                    // being overridden by an older cache value in `notify_state`.
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .clear_zone_toggle(zone);
                }
                return Ok(());
            }
        }

        anyhow::bail!("Unable to set {instance} for {device}");
    }

    /// Switches one bar of a pair of light bars. See `light_bars` for what the
    /// lamp makes of it.
    pub async fn device_set_light_bar(
        self: &Arc<Self>,
        device: &Device,
        bar: LightBar,
        on: bool,
    ) -> anyhow::Result<()> {
        let bars = device.lit_bars_after(bar, on);
        if bars.is_dark() {
            return self.device_power_on(device, false).await;
        }
        let what = format!("set {} to {on}", bar.instance());
        self.send_pt_real_lan_or_iot(device, bars.command().base64(), &what)
            .await?;
        // After the bars: a lamp that is switched on first lights both
        if !device.device_state().is_some_and(|state| state.on) {
            self.device_power_on(device, true).await?;
        }
        Ok(())
    }

    /// Turns a switch on or off that the device takes as a frame of the Govee
    /// app, through the Govee account
    pub async fn device_set_frame_switch(
        self: &Arc<Self>,
        device: &Device,
        switch: &FrameSwitch,
        on: bool,
    ) -> anyhow::Result<()> {
        let instance = switch.instance;
        if device.iot_control_allowed() {
            if let Some((iot, entry)) = self.iot_device(device).await {
                log::info!("Using IoT API to set {device} {instance} to {on}");
                let frames = switch.frames(on, device.oscillation_arc());
                iot.send_real(entry, frames.pt_real).await?;
                if let Some(commands) = frames.multi_sync {
                    if let Err(err) = iot.send_multi_sync(entry, commands).await {
                        log::warn!("Repeating {instance} for {device}: {err:#}");
                    }
                }
                return Ok(());
            }
        }

        // What was always done, in case a firmware takes it
        if switch.is_advertised {
            if let Some(client) = self.get_platform_client().await {
                if let Some(info) = &device.http_device_info {
                    log::warn!(
                        "Using Platform API to set {device} {instance} to {on}, which this \
                         model is known to ignore. It works through the Govee account: \
                         set the email and password of the account"
                    );
                    client.set_toggle_state(info, instance, on).await?;
                    return Ok(());
                }
            }
        }

        anyhow::bail!(
            "Unable to set {instance} for {device}: it needs the Govee account signed in \
             and connected"
        );
    }

    /// Turn gradient blending (`gradientToggle`) on or off.
    ///
    /// Fixtures with `zone_toggles` and a registered `SetGradientToggle` codec
    /// (e.g. H2800 `33 a3 <on>`) prefer LAN `ptReal`, then AWS IoT `ptReal`
    /// (when not disabled by `GOVEE_NO_IOT_CONTROL`), before falling back to
    /// the Platform API.
    pub async fn device_set_gradient_toggle(
        self: &Arc<Self>,
        device: &Device,
        on: bool,
    ) -> anyhow::Result<()> {
        if device.supports_gradient_toggle() {
            if let Ok(command) =
                Base64HexBytes::encode_for_sku(&device.sku, &crate::ble::SetGradientToggle { on })
            {
                if let Some(lan_dev) = &device.lan_device {
                    log::info!("Using LAN API to set {device} gradientToggle to {on}");
                    lan_dev.send_real(command.base64()).await?;
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .set_gradient_state(on);
                    return Ok(());
                }

                if device.iot_api_supported() {
                    if let Some(iot) = self.iot_for_command(device).await {
                        if let Some(info) = &device.undoc_device_info {
                            if iot.is_device_compatible(&info.entry) {
                                log::info!("Using IoT API to set {device} gradientToggle to {on}");
                                iot.send_real(&info.entry, command.base64()).await?;
                                self.device_mut(&device.sku, &device.id)
                                    .await
                                    .set_gradient_state(on);
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} gradientToggle to {on}");
                client
                    .set_toggle_state(info, crate::ble::GRADIENT_TOGGLE_INSTANCE, on)
                    .await?;
                // Clear any stale LAN/IoT cached state so Platform API's own
                // `http_device_state` remains authoritative instead of being
                // overridden by an older cache value (and avoid populating the
                // cache for non-zone devices like H6199).
                self.device_mut(&device.sku, &device.id)
                    .await
                    .clear_gradient_state();
                return Ok(());
            }
        }

        anyhow::bail!("Unable to set gradientToggle for {device}");
    }

    async fn send_pt_real_lan_or_iot(
        self: &Arc<Self>,
        device: &Device,
        commands: Vec<String>,
        label: &str,
    ) -> anyhow::Result<()> {
        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to {label} for {device}");
            lan_dev.send_real(commands).await?;
            return Ok(());
        }

        if device.iot_api_supported() {
            if let Some((iot, entry)) = self.iot_device(device).await {
                log::info!("Using IoT API to {label} for {device}");
                iot.send_real(entry, commands).await?;
                return Ok(());
            }
        }

        anyhow::bail!("Unable to {label} for {device}: no LAN or IoT path available");
    }

    /// The other way round, for frames that were tried through the account and
    /// not over the LAN. Says which way it went.
    async fn send_pt_real_account_or_lan(
        &self,
        device: &Device,
        commands: Vec<String>,
        label: &str,
    ) -> anyhow::Result<ScenePath> {
        if device.iot_control_allowed() {
            if let Some((iot, entry)) = self.iot_device(device).await {
                log::info!("Using IoT API to {label} for {device}");
                iot.send_real(entry, commands).await?;
                return Ok(ScenePath::Account);
            }
        }

        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to {label} for {device}");
            lan_dev.send_real(commands).await?;
            return Ok(ScenePath::Lan);
        }

        anyhow::bail!(
            "Unable to {label} for {device}: it needs the Govee account signed in and \
             connected, or LAN control"
        );
    }

    pub async fn device_set_power_memory(
        self: &Arc<Self>,
        device: &Device,
        mode: u8,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(mode <= 2, "power-off memory mode must be 0..=2, got {mode}");
        let command =
            Base64HexBytes::encode_for_sku(&device.sku, &crate::ble::SetPowerMemory { mode })?;
        self.send_pt_real_lan_or_iot(
            device,
            command.base64(),
            &format!("set power-off memory to {mode}"),
        )
        .await?;
        self.device_mut(&device.sku, &device.id)
            .await
            .set_power_memory(mode);
        Ok(())
    }

    pub async fn device_set_brightness_pref(
        self: &Arc<Self>,
        device: &Device,
        pref: u8,
    ) -> anyhow::Result<()> {
        let clamped = pref.clamp(1, 100);
        let previous_brightness = device.device_state().map(|s| s.brightness);
        let command = Base64HexBytes::encode_for_sku(
            &device.sku,
            &crate::ble::SetBrightnessPref { pref: clamped },
        )?;
        self.send_pt_real_lan_or_iot(
            device,
            command.base64(),
            &format!("set ambient brightness preference to {clamped}"),
        )
        .await?;
        self.device_mut(&device.sku, &device.id)
            .await
            .set_brightness_pref(clamped);
        self.schedule_recalibration_refresh(device.id.clone(), previous_brightness);
        Ok(())
    }

    pub async fn device_trigger_onetap_adjust(
        self: &Arc<Self>,
        device: &Device,
    ) -> anyhow::Result<()> {
        let previous_brightness = device.device_state().map(|s| s.brightness);
        let command =
            Base64HexBytes::encode_for_sku(&device.sku, &crate::ble::TriggerOneTapAdjust {})?;
        self.send_pt_real_lan_or_iot(device, command.base64(), "trigger one-tap adjust")
            .await?;
        self.schedule_recalibration_refresh(device.id.clone(), previous_brightness);
        Ok(())
    }

    /// Schedule a non-blocking status refresh after an ambient-sensor
    /// recalibration (`One-Tap Adjust` or `Ambient Brightness Preference`).
    /// The lightbar fades down, samples ambient light, and fades to the new
    /// brightness over ~2–3 seconds, so querying immediately would read the
    /// stale value.
    fn schedule_recalibration_refresh(
        self: &Arc<Self>,
        device_id: String,
        previous_brightness: Option<u8>,
    ) {
        let state = Arc::clone(self);
        tokio::spawn(async move {
            sleep(Duration::from_millis(3000)).await;
            let Some(device) = state.device_by_id(&device_id).await else {
                return;
            };
            match state
                .refresh_status_after_recalibration(&device, previous_brightness)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    // Brightness unchanged on LAN (calibration fade may still
                    // be settling); re-check once more before giving up.
                    sleep(Duration::from_millis(1500)).await;
                    if let Some(device) = state.device_by_id(&device_id).await {
                        if let Err(err) = state
                            .refresh_status_after_recalibration(&device, None)
                            .await
                        {
                            log::debug!(
                                "Delayed recalibration status refresh failed for {device}: {err:#}"
                            );
                        }
                    }
                }
                Err(err) => {
                    log::debug!("Recalibration status refresh failed for {device}: {err:#}");
                }
            }
        });
    }

    /// Query the latest brightness/power state after an ambient recalibration.
    /// Returns `Ok(true)` when refreshed (or no retry is needed) and
    /// `Ok(false)` when a LAN query returned the exact `previous_brightness`
    /// and a single follow-up check should be attempted.
    async fn refresh_status_after_recalibration(
        self: &Arc<Self>,
        device: &Device,
        previous_brightness: Option<u8>,
    ) -> anyhow::Result<bool> {
        if let (Some(lan_dev), Some(client)) = (&device.lan_device, self.get_lan_client().await) {
            // Post-command confirmation poll: intentionally uses ungated
            // `query_status` (same contract as `confirm_lan_command`).
            let status = client.query_status(lan_dev).await?;
            let settled = previous_brightness.is_none_or(|prev| status.brightness != prev);
            self.device_mut(&lan_dev.sku, &lan_dev.device)
                .await
                .set_lan_device_status(status);
            self.notify_of_state_change(&lan_dev.device).await?;
            return Ok(settled);
        }

        // A status request is a read, which `GOVEE_NO_IOT_CONTROL` allows.
        if let Some((iot, entry)) = self.iot_device(device).await {
            iot.request_status_update(entry)
                .await
                .context("iot.request_status_update(recalibration)")?;
        }

        Ok(true)
    }

    async fn wait_for_button_indicator_readback(
        &self,
        device_id: &str,
        before_seq: u64,
        timeout: Duration,
    ) -> Option<crate::ble::ButtonIndicatorConfig> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(d) = self.device_by_id(device_id).await {
                if d.hardware_settings.button_indicator_read_seq != before_seq {
                    return d.hardware_settings.button_indicator;
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn refresh_button_indicator_via_iot(
        self: &Arc<Self>,
        device: &Device,
        timeout: Duration,
    ) -> Option<crate::ble::ButtonIndicatorConfig> {
        let (iot, entry) = self.iot_device(device).await?;
        let before_seq = self
            .device_by_id(&device.id)
            .await
            .map(|d| d.hardware_settings.button_indicator_read_seq)
            .unwrap_or(device.hardware_settings.button_indicator_read_seq);
        if let Err(err) = iot
            .send_real(entry, crate::ble::query_button_indicator().base64())
            .await
        {
            log::debug!("Failed to query button indicator config for {device}: {err:#}");
            return None;
        }
        self.wait_for_button_indicator_readback(&device.id, before_seq, timeout)
            .await
    }

    pub async fn device_set_button_indicator(
        self: &Arc<Self>,
        device: &Device,
        on: bool,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            device.pt_real_writable(),
            "Unable to set button indicator to {on} for {device}: no LAN or IoT path available"
        );
        // The cached copy may be one the bridge wrote itself, but every such
        // write started from a readback, so the app's indicator schedule in
        // `tail` always comes from the lamp. Never write from a default: a
        // zeroed tail clears that schedule.
        let existing = self
            .device_by_id(&device.id)
            .await
            .and_then(|d| d.hardware_settings.button_indicator)
            .or(device.hardware_settings.button_indicator);

        let mut cfg = match existing {
            Some(cfg) => cfg,
            None => {
                if !device.pt_real_readable() {
                    anyhow::bail!(
                        "button indicator settings for {device} require AWS IoT so the \
                         indicator schedule saved by the Govee app can be read before writing"
                    );
                }
                match self
                    .refresh_button_indicator_via_iot(device, Duration::from_secs(2))
                    .await
                {
                    Some(fresh) => fresh,
                    None => {
                        if self.iot_device(device).await.is_some() {
                            anyhow::bail!(
                                "button indicator settings have not been read from {device} \
                                 yet; requested current settings over IoT — retry shortly to \
                                 preserve the indicator schedule"
                            );
                        }
                        anyhow::bail!(
                            "button indicator settings have not been read from {device} yet \
                             and AWS IoT is not connected; refusing to overwrite the \
                             indicator schedule"
                        );
                    }
                }
            }
        };
        cfg.on = on;

        let command =
            Base64HexBytes::encode_for_sku(&device.sku, &crate::ble::SetButtonIndicator(cfg))?;
        self.send_pt_real_lan_or_iot(
            device,
            command.base64(),
            &format!("set button indicator to {on}"),
        )
        .await?;
        self.device_mut(&device.sku, &device.id)
            .await
            .set_button_indicator(cfg);
        Ok(())
    }

    async fn wait_for_radar_readback(
        &self,
        device_id: &str,
        before_seq: u64,
        timeout: Duration,
    ) -> Option<crate::ble::H2800RadarConfig> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(d) = self.device_by_id(device_id).await {
                if d.hardware_settings.radar_config_read_seq != before_seq {
                    return d.hardware_settings.radar_config;
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Ask AWS IoT for a fresh `aa 47 01` readback and wait briefly for it
    /// to arrive, narrowing the window where an out-of-band Govee app
    /// schedule edit could be overwritten by a Home Assistant write.
    async fn refresh_radar_config_via_iot(
        self: &Arc<Self>,
        device: &Device,
        timeout: Duration,
    ) -> Option<crate::ble::H2800RadarConfig> {
        let (iot, entry) = self.iot_device(device).await?;
        let before_seq = self
            .device_by_id(&device.id)
            .await
            .map(|d| d.hardware_settings.radar_config_read_seq)
            .unwrap_or(device.hardware_settings.radar_config_read_seq);
        if let Err(err) = iot
            .send_real(entry, crate::ble::query_h2800_radar_config().base64())
            .await
        {
            log::debug!("Failed to query fresh H2800 radar config for {device}: {err:#}");
            return None;
        }
        self.wait_for_radar_readback(&device.id, before_seq, timeout)
            .await
    }

    async fn device_update_radar_config<F: FnOnce(&mut crate::ble::H2800RadarConfig)>(
        self: &Arc<Self>,
        device: &Device,
        label: &str,
        apply: F,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            device.pt_real_writable(),
            "Unable to {label} for {device}: no LAN or IoT path available"
        );
        let current = self.device_by_id(&device.id).await;
        let existing = current
            .as_ref()
            .and_then(|d| d.hardware_settings.radar_config)
            .or(device.hardware_settings.radar_config);
        let refresh_due = current
            .as_ref()
            .map(|d| d.radar_config_refresh_due())
            .unwrap_or_else(|| device.radar_config_refresh_due());
        // Reading over AWS IoT is allowed for devices listed in
        // `GOVEE_NO_IOT_CONTROL`; the write itself then goes over LAN.
        let readable = device.pt_real_readable();

        // Only wait for a fresh `aa 47 01` IoT readback when the cache is
        // empty or older than the freshness window; normal edits rely on the
        // cached config kept fresh by `a3 5e 01` change-ACK readbacks so we do
        // not hold the device permit for 2 s on every motion adjustment.
        let needs_refresh = existing.is_none() || refresh_due;
        let fresh = if readable && needs_refresh {
            self.refresh_radar_config_via_iot(device, Duration::from_secs(2))
                .await
        } else {
            None
        };

        let mut cfg = match fresh.or(existing) {
            Some(cfg) => {
                if fresh.is_none() && needs_refresh && self.iot_device(device).await.is_some() {
                    log::debug!(
                        "Fresh H2800 radar readback timed out for {device}; using cached config"
                    );
                }
                cfg
            }
            None => {
                // Never synthesize a default schedule: `aa 47 01` carries both
                // the user's app schedule and other bytes the Govee app saved
                // with it, which must be read back from the device before any
                // write.
                if !readable {
                    anyhow::bail!(
                        "H2800 motion settings for {device} require AWS IoT so the current \
                         schedule and the fields the Govee app saved can be read before writing"
                    );
                }
                if self.iot_device(device).await.is_some() {
                    anyhow::bail!(
                        "H2800 motion settings have not been read from {device} yet; \
                         requested current settings over IoT — retry shortly to avoid \
                         overwriting your schedule"
                    );
                }
                anyhow::bail!(
                    "H2800 motion settings have not been read from {device} yet and \
                     AWS IoT is not connected; refusing to overwrite your schedule \
                     with defaults"
                );
            }
        };
        apply(&mut cfg);

        let command =
            Base64HexBytes::encode_for_sku(&device.sku, &crate::ble::SetH2800RadarConfig(cfg))?;
        self.send_pt_real_lan_or_iot(device, command.base64(), label)
            .await?;
        self.device_mut(&device.sku, &device.id)
            .await
            .set_radar_config(cfg);
        Ok(())
    }

    pub async fn device_set_motion_mode(
        self: &Arc<Self>,
        device: &Device,
        on: bool,
    ) -> anyhow::Result<()> {
        self.device_update_radar_config(device, &format!("set motion mode to {on}"), |cfg| {
            cfg.enabled = on
        })
        .await
    }

    pub async fn device_set_motion_distance(
        self: &Arc<Self>,
        device: &Device,
        distance_code: u8,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            matches!(
                distance_code,
                crate::ble::H2800RadarConfig::DISTANCE_80CM
                    | crate::ble::H2800RadarConfig::DISTANCE_150CM
            ),
            "motion distance code must be 2 (80cm) or 3 (1.5m), got {distance_code}"
        );
        self.device_update_radar_config(
            device,
            &format!("set motion distance code to {distance_code}"),
            |cfg| cfg.distance_code = distance_code,
        )
        .await
    }

    pub async fn device_set_motion_timeout(
        self: &Arc<Self>,
        device: &Device,
        delay_seconds: u16,
    ) -> anyhow::Result<()> {
        let clamped = delay_seconds.clamp(
            crate::ble::H2800RadarConfig::MIN_DELAY_SECONDS,
            crate::ble::H2800RadarConfig::MAX_DELAY_SECONDS,
        );
        self.device_update_radar_config(
            device,
            &format!("set motion timeout to {clamped}s"),
            |cfg| cfg.delay_seconds = clamped,
        )
        .await
    }

    // FIXME: this function probably shouldn't exist here
    async fn try_humidifier_set_nightlight<F: Fn(&mut SetHumidifierNightlightParams)>(
        self: &Arc<Self>,
        device: &Device,
        apply: F,
    ) -> anyhow::Result<bool> {
        let mut params: SetHumidifierNightlightParams =
            device.nightlight_state.unwrap_or_default().into();
        (apply)(&mut params);

        if let Ok(command) = Base64HexBytes::encode_for_sku(&device.sku, &params) {
            if let Some(iot) = self.iot_for_command(device).await {
                if let Some(info) = &device.undoc_device_info {
                    log::info!("Using IoT API to set {device} color");
                    iot.send_real(&info.entry, command.base64()).await?;
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    pub async fn humidifier_set_parameter(
        self: &Arc<Self>,
        device: &Device,
        work_mode: i64,
        value: i64,
    ) -> anyhow::Result<()> {
        if let Ok(command) = Base64HexBytes::encode_for_sku(
            &device.sku,
            &SetHumidifierMode {
                mode: work_mode as u8,
                param: value as u8,
            },
        ) {
            if let Some(iot) = self.iot_for_command(device).await {
                if let Some(info) = &device.undoc_device_info {
                    iot.send_real(&info.entry, command.base64()).await?;
                    return Ok(());
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                client.set_work_mode(info, work_mode, value).await?;
                // Don't publish the last report again while the next is on
                // its way
                if device.is_h7129() {
                    let mut device = self.device_mut(&device.sku, &device.id).await;
                    device.set_purifier_work_mode(0, work_mode as u8);
                    device.set_purifier_work_mode(work_mode as u8, value as u8);
                }
                return Ok(());
            }
        }
        anyhow::bail!("Unable to control humidifier parameter work_mode={work_mode} for {device}");
    }

    pub async fn device_set_color_rgb(
        self: &Arc<Self>,
        device: &Device,
        r: u8,
        g: u8,
        b: u8,
    ) -> anyhow::Result<()> {
        if self
            .try_humidifier_set_nightlight(device, |p| {
                p.r = r;
                p.g = g;
                p.b = b;
                p.on = true;
            })
            .await?
        {
            return Ok(());
        }
        self.forget_wide_segments(device).await;

        let mut lan_was_silent = false;
        if let Some(lan_dev) = &device.lan_device {
            let command = LampCommand::Colour(DeviceColor { r, g, b });
            log::info!("Using LAN API to set {device} color");
            let sending = command.send_over_lan(lan_dev).await;
            // Clear before confirming, which emits the state notification: the scene
            // must already be cleared or HA briefly sees the new color + old scene.
            self.device_mut(&device.sku, &device.id)
                .await
                .set_active_scene(None);
            let confirmed = match sending {
                Ok(()) => self.confirm_lan_command(lan_dev, command).await,
                Err(err) => Err(err),
            };
            match confirmed {
                Ok(_) => return Ok(()),
                Err(err) => self.turn_to_cloud(device, lan_dev, command, err).await?,
            }
            lan_was_silent = true;
        }

        if device.iot_api_supported() {
            if let Some(iot) = self.iot_for_light(device).await {
                if let Some(info) = &device.undoc_device_info {
                    log::info!("Using IoT API to set {device} color");
                    let command = LampCommand::Colour(DeviceColor { r, g, b });
                    self.send_account_command(&iot, device, &info.entry, command, lan_was_silent)
                        .await?;
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .set_active_scene(None);
                    return Ok(());
                }
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} color");
                client.set_color_rgb(info, r, g, b).await?;
                self.device_mut(&device.sku, &device.id)
                    .await
                    .set_active_scene(None);
                let color = crate::lan_api::DeviceColor { r, g, b };
                self.assume_group_light(device, GroupLight::Colour(color))
                    .await;
                return Ok(());
            }
        }
        anyhow::bail!("Unable to control color for {device}");
    }

    pub async fn device_set_segment_rgb(
        self: &Arc<Self>,
        device: &Device,
        segment: u32,
        r: u8,
        g: u8,
        b: u8,
    ) -> anyhow::Result<()> {
        let wish = SegmentWish {
            segment,
            rgb: Some((r, g, b)),
            brightness: None,
        };
        if self.goes_wide(device, &wish).await {
            return self.send_wide_segments(device, &[wish]).await;
        }
        if let Some(lan_dev) = &device.lan_device {
            match device.local_segment_protocol() {
                Some(protocol)
                    if crate::ble::segment_fits_local_bitmask(segment)
                        && protocol.segment_rgb_layout().is_some() =>
                {
                    if let Some(layout) = protocol.segment_rgb_layout() {
                        let color = crate::lan_api::DeviceColor { r, g, b };
                        log::info!("Using LAN API to set {device} segment {segment} color");
                        lan_dev.send_segment_rgb(layout, segment, color).await?;
                        return Ok(());
                    }
                }
                Some(crate::service::quirks::LocalSegmentProtocol::GroupMaskPtReal)
                    if segment < crate::ble::GROUP_MASK_MAX_GROUPS =>
                {
                    let color = crate::lan_api::DeviceColor { r, g, b };
                    log::info!("Using LAN API to set {device} group {segment} color");
                    lan_dev.send_groups_rgb(&[segment], color).await?;
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} segment {segment} color");
                client.set_segment_rgb(info, segment, r, g, b).await?;
                return Ok(());
            }
        }

        anyhow::bail!("Unable to control segment {segment} color for {device}");
    }

    pub async fn device_set_segment_brightness(
        self: &Arc<Self>,
        device: &Device,
        segment: u32,
        percent: u8,
    ) -> anyhow::Result<()> {
        let wish = SegmentWish {
            segment,
            rgb: None,
            brightness: Some(percent),
        };
        if self.goes_wide(device, &wish).await {
            return self.send_wide_segments(device, &[wish]).await;
        }
        if let Some(lan_dev) = &device.lan_device {
            match device.local_segment_protocol() {
                Some(protocol)
                    if crate::ble::segment_fits_local_bitmask(segment)
                        && protocol.segment_rgb_layout().is_some() =>
                {
                    if let Some(layout) = protocol.segment_rgb_layout() {
                        if percent == 0 {
                            // On H6061 and H2800, brightness=0 leaves a dim glow; rgb=(0,0,0) turns the segment off.
                            log::info!("Using LAN API to turn {device} segment {segment} off");
                            lan_dev
                                .send_segment_rgb(
                                    layout,
                                    segment,
                                    crate::lan_api::DeviceColor { r: 0, g: 0, b: 0 },
                                )
                                .await?;
                        } else {
                            log::info!(
                                "Using LAN API to set {device} segment {segment} brightness to {percent}%"
                            );
                            lan_dev.send_segment_brightness(segment, percent).await?;
                        }
                        return Ok(());
                    }
                }
                Some(crate::service::quirks::LocalSegmentProtocol::GroupMaskPtReal)
                    if segment < crate::ble::GROUP_MASK_MAX_GROUPS =>
                {
                    log::info!(
                        "Using LAN API to set {device} group {segment} brightness to {percent}%"
                    );
                    lan_dev.send_groups_brightness(&[segment], percent).await?;
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} segment {segment} brightness");
                client
                    .set_segment_brightness(info, segment, percent)
                    .await?;
                return Ok(());
            }
        }

        anyhow::bail!("Unable to control segment {segment} brightness for {device}");
    }

    /// Tells Home Assistant, once, that a device has been silent long enough
    /// for its Status to read Missing. Nothing else would: a silent device
    /// changes nothing to be published, so its Status kept its last value.
    pub async fn report_if_missing(self: &Arc<Self>, device: &Device) {
        let Some(newest) = device.missing_report_due(chrono::Utc::now()) else {
            return;
        };
        self.device_mut(&device.sku, &device.id)
            .await
            .missing_reported_for = Some(newest);
        if let Err(err) = self.notify_of_state_change(&device.id).await {
            log::warn!("while reporting {device} as missing: {err:#}");
        }
    }

    /// Sets one segment's colour, brightness or both, together with the other
    /// segment commands for the same device that arrive within a moment.
    ///
    /// Returns before they are sent. The commands of a device are carried out
    /// one after another, so waiting here would keep the next one from joining.
    /// What must not overtake them waits for `segments_sent`.
    pub async fn batch_segment(self: &Arc<Self>, device_id: &str, wish: SegmentWish) {
        let mut pending = self.pending_segments.lock().await;
        if let Some(waiting) = pending.get_mut(device_id) {
            // An error means that the task below is gone, as after a panic
            if waiting.sent.has_changed().is_ok() {
                waiting.wishes.push(wish);
                return;
            }
        }
        let (sending, sent) = tokio::sync::watch::channel(());
        pending.insert(
            device_id.to_string(),
            PendingSegments {
                wishes: vec![wish],
                sending: vec![],
                sent,
            },
        );
        let state = self.clone();
        let id = device_id.to_string();
        tokio::spawn(async move {
            state.send_pending_segments(&id).await;
            drop(sending);
        });
    }

    /// The colour that a segment is about to get, if a command for it is still
    /// on its way
    pub async fn waiting_segment_rgb(&self, device_id: &str, segment: u32) -> Option<Rgb> {
        let pending = self.pending_segments.lock().await;
        let pending = pending.get(device_id)?;
        pending
            .sending
            .iter()
            .chain(&pending.wishes)
            .filter(|wish| wish.segment == segment)
            .filter_map(|wish| wish.rgb)
            .next_back()
    }

    /// Waits until the segment commands that were given for a device so far
    /// have been sent
    pub async fn segments_sent(self: &Arc<Self>, label: &str) {
        if self.pending_segments.lock().await.is_empty() {
            return;
        }
        let Some(device) = self.resolve_device(label).await else {
            return;
        };
        let sent = self
            .pending_segments
            .lock()
            .await
            .get(&device.id)
            .map(|pending| pending.sent.clone());
        if let Some(mut sent) = sent {
            // Nothing is ever sent through it, so this ends when it closes
            let _ = sent.changed().await;
        }
    }

    async fn send_pending_segments(self: &Arc<Self>, device_id: &str) {
        loop {
            sleep(SEGMENT_BATCH_WINDOW).await;
            let wishes = match self.pending_segments.lock().await.get_mut(device_id) {
                Some(pending) => {
                    pending.sending = std::mem::take(&mut pending.wishes);
                    pending.sending.clone()
                }
                None => return,
            };
            if let Err(err) = self.send_segment_wishes(device_id, &wishes).await {
                log::error!("While setting segments of {device_id}: {err:#}");
            }

            // More may have arrived while those were being sent
            let mut pending = self.pending_segments.lock().await;
            match pending.get_mut(device_id) {
                Some(more) if !more.wishes.is_empty() => more.sending.clear(),
                _ => {
                    pending.remove(device_id);
                    return;
                }
            }
        }
    }

    /// Sends `wishes` in as few requests as possible. A request that fails is
    /// logged and does not keep the others from being sent.
    async fn send_segment_wishes(
        self: &Arc<Self>,
        device_id: &str,
        wishes: &[SegmentWish],
    ) -> anyhow::Result<()> {
        let device = self
            .resolve_device_for_control_without_poll(device_id)
            .await?;
        let mut wide = vec![];
        let mut others = vec![];
        for wish in wishes {
            if self.goes_wide(&device, wish).await {
                wide.push(*wish);
            } else {
                others.push(*wish);
            }
        }
        let wishes = others;
        if !wide.is_empty() {
            if let Err(err) = self.send_wide_segments(&device, &wide).await {
                log::error!("While setting segments of {device}: {err:#}");
            }
        }
        if wishes.is_empty() {
            return Ok(());
        }
        let client = self.get_platform_client().await;
        let segments: Vec<u32> = wishes.iter().map(|wish| wish.segment).collect();
        let route = SegmentRoute::choose(&device, client.as_ref(), &segments, false)
            .ok_or_else(|| anyhow::anyhow!("Unable to control the segments of {device}"))?;

        let (colour_limit, brightness_limit) = route.limits();
        let requests = plan_requests(&wishes, colour_limit, brightness_limit);
        self.send_segment_requests(&device, route, &requests, true)
            .await;
        Ok(())
    }

    /// Whether this is for `send_wide_segments`. A model that is only expected
    /// to need that keeps the Platform API while the Govee account is not
    /// connected, as such a light may ignore the frame over the LAN, and for a
    /// segment to dim whose colour is not known.
    async fn goes_wide(&self, device: &Device, wish: &SegmentWish) -> bool {
        if !device.needs_wide_mask(wish.segment) {
            return false;
        }
        if known_wide_segments_from(&device.sku).is_some() {
            return true;
        }
        let has_colour = wish.rgb.is_some() || device.wide_segment(wish.segment).is_some();
        has_colour && device.iot_control_allowed() && self.iot_device(device).await.is_some()
    }

    /// Before a command for the whole light, which changes them too
    async fn forget_wide_segments(&self, device: &Device) {
        if device.needs_wide_mask(u32::MAX) {
            self.device_mut(&device.sku, &device.id)
                .await
                .forget_wide_segments();
        }
    }

    /// Sets segments that the Platform API cannot set one by one, see
    /// `Device::needs_wide_mask`. Never through the Platform API: that would
    /// change the whole light.
    async fn send_wide_segments(
        self: &Arc<Self>,
        device: &Device,
        wishes: &[SegmentWish],
    ) -> anyhow::Result<()> {
        // An earlier batch may have changed them since `device` was read
        let current = self.device_by_id(&device.id).await;
        let current = current.as_ref().unwrap_or(device);
        let (colours, unknown) = as_dimmed_colours(wishes, |segment| current.wide_segment(segment));
        if !unknown.is_empty() {
            log::warn!(
                "Segments {unknown:?} of {device} are dimmed by their colour, which is \
                 not known yet. Choose a colour for them first"
            );
        }
        let settings: Vec<(u32, SegmentSetting)> = colours
            .iter()
            .map(|(segment, color)| (*segment, SegmentSetting::Colour(color.dimmed())))
            .collect();
        for request in requests_for(&settings, usize::MAX, usize::MAX) {
            let SegmentSetting::Colour(rgb) = request.setting() else {
                continue;
            };
            let segments = request.segments();
            let commands = crate::ble::encode_wide_segment_rgb(segments, rgb)?.base64();
            self.send_pt_real_account_or_lan(
                device,
                commands,
                &format!("set segments {segments:?} color"),
            )
            .await?;
            let mut canonical = self.device_mut(&device.sku, &device.id).await;
            let now = Instant::now();
            for (segment, color) in &colours {
                if segments.contains(segment) {
                    canonical.note_sent_wide_segment(*segment, *color, now);
                }
            }
            // A solid per-segment color ends any scene the bridge had applied
            canonical.set_active_scene(None);
        }
        Ok(())
    }

    /// Errors are logged. If `is_checked`, a segment command that the lamp
    /// turns out to have missed is sent once more, for a lamp that reports its
    /// segments.
    async fn send_segment_requests(
        self: &Arc<Self>,
        device: &Coordinator,
        route: SegmentRoute<'_>,
        requests: &[SegmentRequest],
        is_checked: bool,
    ) {
        let mut sent_any = false;
        let mut recoloured = false;
        for request in requests {
            let what = match request {
                SegmentRequest::Colour { .. } => "color",
                SegmentRequest::Brightness { .. } => "brightness",
            };
            log::info!(
                "Using {} to set {device} segments {:?} {what}",
                route.name(),
                request.segments()
            );
            match route.send(request).await {
                Ok(()) => {
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .note_sent_segments(
                            request,
                            device.generation(),
                            is_checked,
                            Instant::now(),
                        );
                    sent_any = true;
                    recoloured |= matches!(request.setting(), SegmentSetting::Colour(_));
                }
                Err(err) => {
                    log::error!(
                        "Unable to set {device} segments {:?}: {err:#}",
                        request.segments()
                    );
                }
            }
        }

        // A solid per-segment color ends any scene the bridge had applied
        if recoloured {
            self.device_mut(&device.sku, &device.id)
                .await
                .set_active_scene(None);
        }
        // The lamp announces a change that it carried out, which leads to a
        // status request, but not one that it missed
        if sent_any && device.reports_segment_colors_as_state() {
            self.request_status_soon(device).await;
        }
    }

    /// Asks the lamp for its status, once it has announced no change of mode
    /// for a moment
    async fn request_status_soon(self: &Arc<Self>, device: &Device) {
        let count = self
            .device_mut(&device.sku, &device.id)
            .await
            .note_mode_change();
        self.request_status_after_mode_change(&device.id, count);
    }

    /// Sends once more the segment commands that the lamp's own report shows
    /// it missed, in the background. The lamp is asked for its status again
    /// afterwards, whatever became of it, as its segments are shown in Home
    /// Assistant the way they were asked for until then.
    pub fn resend_missed_segments(self: &Arc<Self>, device_id: &str, missed: MissedSegments) {
        let state = self.clone();
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            if let Err(err) = state.send_missed_segments(&device_id, &missed).await {
                log::warn!("Sending the segments that {device_id} missed: {err:#}");
            }
            if let Some(device) = state.device_by_id(&device_id).await {
                state.request_status_soon(&device).await;
            }
        });
    }

    /// Returns false if the lamp was given another command since the segment
    /// commands: that one owns the decision.
    async fn send_missed_segments(
        self: &Arc<Self>,
        device_id: &str,
        missed: &MissedSegments,
    ) -> anyhow::Result<bool> {
        // Before taking a turn, which would end a fade that has begun since
        if self.control_generation(device_id).await != missed.generation {
            return Ok(false);
        }
        let device = self
            .resolve_device_for_control_without_poll(device_id)
            .await?;
        if device.generation() != missed.generation.wrapping_add(1) {
            return Ok(false);
        }
        let client = self.get_platform_client().await;
        let segments: Vec<u32> = missed
            .settings
            .iter()
            .map(|(segment, _)| *segment)
            .collect();
        let route = SegmentRoute::choose(&device, client.as_ref(), &segments, true)
            .context("neither the Platform API nor the LAN can reach its segments")?;
        log::info!(
            "{device} reports that it missed a command for segments {segments:?}; \
             sending it once more"
        );
        let (colour_limit, brightness_limit) = route.limits();
        let requests = requests_for(&missed.settings, colour_limit, brightness_limit);
        self.send_segment_requests(&device, route, &requests, false)
            .await;
        Ok(true)
    }

    /// Real white on whole groups (H706 family), over LAN.
    pub async fn device_set_group_white(
        self: &Arc<Self>,
        device: &Device,
        groups: &[u32],
        kelvin: u32,
    ) -> anyhow::Result<()> {
        let lan_dev = device
            .lan_device
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("{device} is not reachable over LAN"))?;
        anyhow::ensure!(
            device.local_segment_protocol()
                == Some(crate::service::quirks::LocalSegmentProtocol::GroupMaskPtReal),
            "{device} has no known local group protocol"
        );
        log::info!("Using LAN API to set {device} groups {groups:?} to {kelvin}K white");
        lan_dev.send_groups_white(groups, kelvin).await?;
        // Like a per-segment colour, group white ends any scene.
        self.device_mut(&device.sku, &device.id)
            .await
            .set_active_scene(None);
        Ok(())
    }

    /// Sends one H2800 zone light command, over LAN only, and records what it
    /// did. There is no LAN power-on: with the lamp off, the zone-on frame
    /// itself turns it on, with only that zone lit.
    pub async fn device_send_zone_light(
        self: &Arc<Self>,
        device: &Device,
        zone: &crate::service::quirks::ZoneLightSpec,
        plan: &crate::hass_mqtt::zone_light::ZoneLightPlan,
    ) -> anyhow::Result<()> {
        let lan_dev = device.lan_device.as_ref().ok_or_else(|| {
            anyhow::anyhow!("{device} is not reachable over LAN; its zone lights are LAN-only")
        })?;
        let frames = plan.frames(&device.sku, zone)?;
        if !frames.is_empty() {
            log::info!(
                "Using LAN API to send {device} a {} zone light command",
                zone.slug
            );
            lan_dev.send_real(frames).await?;
        }

        let mut canonical = self.device_mut(&device.sku, &device.id).await;
        for (toggled, on) in &plan.toggles {
            canonical.set_zone_toggle(*toggled, *on);
        }
        if plan.wakes_lamp {
            // The zone-on frame turned the lamp on; without this the lamp
            // stays recorded as off and the zone reads as off
            canonical.assume_lamp_on();
            for other in device.zone_lights() {
                if other.slug != zone.slug {
                    canonical.set_zone_toggle(other.toggle, false);
                }
            }
        }
        let positions = zone.positions();
        if let Some((r, g, b)) = plan.rgb {
            canonical.assume_segment_rgb(positions.clone(), r, g, b);
        }
        if let Some(percent) = plan.brightness {
            canonical.assume_segment_brightness(positions, percent);
        }
        if let Some(kelvin) = plan.kelvin {
            canonical.set_zone_kelvin(zone.slug, kelvin);
        }
        if plan.ends_scene() {
            canonical.set_active_scene(None);
        }
        Ok(())
    }

    /// A per-light picture (H706 family), over LAN.
    pub async fn device_set_pixel_picture(
        self: &Arc<Self>,
        device: &Device,
        picture: &crate::ble::PixelPicture,
    ) -> anyhow::Result<()> {
        let lan_dev = device
            .lan_device
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("{device} is not reachable over LAN"))?;
        anyhow::ensure!(
            device.local_segment_protocol()
                == Some(crate::service::quirks::LocalSegmentProtocol::GroupMaskPtReal),
            "{device} has no known per-light picture protocol"
        );
        log::info!(
            "Using LAN API to send {device} a picture of {} lights",
            picture.light_count
        );
        lan_dev.send_pixel_picture(picture).await?;
        self.device_mut(&device.sku, &device.id)
            .await
            .set_active_scene(None);
        Ok(())
    }

    /// Number of lights, from the account (`ic`), else 5 per group.
    pub fn light_count_for(device: &Device) -> Option<u16> {
        if let Some(ic) = device
            .undoc_device_info
            .as_ref()
            .and_then(|info| info.entry.device_ext.device_settings.ic)
            .filter(|&ic| ic > 0 && ic <= 256)
        {
            return Some(ic as u16);
        }
        device
            .supports_segmented_rgb()
            .map(|range| (range.len() as u16).saturating_mul(5))
            .filter(|&n| n > 0)
    }

    pub async fn poll_after_control(self: &Arc<Self>, id: String) {
        let Some(device) = self.device_by_id(&id).await else {
            return;
        };

        let iot_available = self
            .get_iot_client()
            .await
            .is_some_and(|iot| iot.is_connected());

        if device.pollable_via_iot() && iot_available {
            return;
        }
        if device.pollable_via_lan() {
            return;
        }

        // Add a slight delay, as the status returned
        // by the platform API isn't guaranteed to be
        // coherent with the command we just issued
        // right away :-/
        // If the state still contradicts a command the Platform API just
        // accepted, poll again a little later (wez/govee2mqtt#695).
        for delay in [5u64, 10, 15] {
            sleep(Duration::from_secs(delay)).await;
            let Some(device) = self.device_by_id(&id).await else {
                return;
            };
            log::info!("Polling {device} to get latest state after control");
            if let Err(err) = self.poll_platform_api(&device).await {
                log::error!("Polling {device} failed: {err:#}");
                return;
            }
            match self.device_by_id(&id).await {
                Some(device)
                    if device.has_pending_platform_control()
                        || device.has_unsettled_toggle()
                        || device.awaits_scene_power() =>
                {
                    continue
                }
                _ => return,
            }
        }
    }

    /// When the Platform API reports a control request as successful,
    /// report the new state to hass at once. Otherwise the hass toggle
    /// flips back while we wait for the follow-up poll.
    async fn apply_platform_control_result(
        self: &Arc<Self>,
        device: &Device,
        result: &crate::platform_api::ControlDeviceResponseCapability,
    ) {
        if result.state.pointer("/status").and_then(|s| s.as_str()) != Some("success") {
            return;
        }
        let applied = self
            .device_mut(&device.sku, &device.id)
            .await
            .apply_platform_control(&result.instance, result.value.clone());
        if applied {
            if let Err(err) = self.notify_of_state_change(&device.id).await {
                log::error!("Failed to report control result for {device}: {err:#}");
            }
        }
    }

    /// Notes what a group was just asked to show, and reports it. Any other
    /// device is left alone.
    async fn assume_group_light(self: &Arc<Self>, device: &Device, light: GroupLight) {
        if !device.is_group() {
            return;
        }
        self.device_mut(&device.sku, &device.id)
            .await
            .assume_group_light(light);
        if let Err(err) = self.notify_of_state_change(&device.id).await {
            log::error!("Failed to report what {device} was asked to show: {err:#}");
        }
    }

    /// Govee reports no status for a group, so what the bridge last asked it
    /// to do stands in for one. That lets Home Assistant and the web page offer
    /// "off" once a group has been turned on. Any other device is left alone.
    pub async fn assume_group_power(self: &Arc<Self>, device: &Device, on: bool) {
        if !device.is_group() {
            return;
        }
        self.device_mut(&device.sku, &device.id)
            .await
            .assume_group_power(on);
        if let Err(err) = self.notify_of_state_change(&device.id).await {
            log::error!("Failed to report the assumed power state of {device}: {err:#}");
        }
    }

    pub async fn device_list_scenes(&self, device: &Device) -> anyhow::Result<Vec<String>> {
        // TODO: some plumbing to maintain offline scene controls for preferred-LAN control
        // Flatten the cached categorized catalog to a flat name list so this path shares
        // the same `scene_catalog_cache` as `device_list_scenes_categorized()` rather than
        // hitting the Govee API on every call.
        let catalog = self.device_list_scenes_categorized(device).await?;
        let names = catalog
            .into_iter()
            .flat_map(|cat| cat.scenes.into_iter().map(|scene| scene.name))
            .collect();
        Ok(sort_and_dedup_scenes(names))
    }

    /// Clears every device's in-memory scene-catalog cache. The MQTT cache-purge
    /// button only recreates the on-disk cache; without this, a stale scene catalog
    /// would survive a purge and only clear on a full restart.
    pub async fn clear_scene_catalogs(&self) {
        for device in self.devices_by_id.lock().await.values_mut() {
            device.clear_scene_catalog();
        }
        self.borrowed_scenes.lock().await.clear();
    }

    /// Returns the scene catalog with category structure preserved.
    /// Unlike `device_list_scenes()` which returns a flat `Vec<String>`,
    /// this preserves category groupings and icon URLs from the Govee API.
    /// Results are cached in the Device struct after first fetch.
    pub async fn device_list_scenes_categorized(
        &self,
        device: &Device,
    ) -> anyhow::Result<Vec<SceneCatalogCategory>> {
        let device = self
            .device_by_id(&device.id)
            .await
            .unwrap_or_else(|| device.clone());
        // A borrowed scene only plays over the LAN. A light that is not there
        // is not offered any: the Next Scene button would stop for good at the
        // first one, as it fails.
        let donors: Vec<&str> = if device.lan_device.is_some() {
            self.donors(&device).collect()
        } else {
            vec![]
        };
        let mut categories = match self.native_scene_catalog(&device).await {
            Ok(categories) => categories,
            Err(err) if donors.is_empty() => return Err(err),
            Err(err) => {
                log::warn!("Unable to list native scenes for {device}: {err:#}");
                vec![]
            }
        };
        for model in donors {
            categories.extend(self.borrowed_scenes_of(model).await);
        }
        Ok(categories)
    }

    async fn native_scene_catalog(
        &self,
        device: &Device,
    ) -> anyhow::Result<Vec<SceneCatalogCategory>> {
        let mut cached = device.scene_catalog_cache().cloned();
        if let Some(cached) = &mut cached {
            retain_executable_scenes(&mut cached.categories);
        }

        if let Some(cached) = &cached {
            if !self.should_refresh_scene_catalog(device, cached).await {
                return Ok(cached.categories.clone());
            }
        }

        let mut catalog = match self.fetch_scene_catalog(device).await {
            Ok(catalog) => catalog,
            Err(err) => {
                if let Some(cached) = cached {
                    log::warn!(
                        "Scene catalog refresh failed for {device}: {err:#}; using cached catalog"
                    );
                    return Ok(cached.categories);
                }
                return Err(err);
            }
        };
        // Normalize before testing emptiness so an empty-only upstream catalog
        // uses the same cached fallback and recovery rules as an empty response.
        retain_executable_scenes(&mut catalog.categories);

        // On refresh, keep the cached scenes if the fresh fetch came back empty (e.g. a
        // transient upstream failure) rather than serving an empty list. The fresh
        // `platform_signature` is still adopted below so the refresh check settles
        // instead of refetching on every state notification. (The platform-vs-undoc
        // source tradeoff is handled inside `fetch_scene_catalog`, which uses the
        // platform names as the authoritative spine and enriches them with undoc
        // icons/hints — so a refresh never drops controllable scenes or their media.)
        if let Some(cached) = &cached {
            if catalog.categories.is_empty() && !cached.categories.is_empty() {
                catalog.categories = cached.categories.clone();
            }
        }

        // Cache the (possibly preserved) catalog so the platform-signature refresh
        // check stabilizes. A still-empty result is left uncached so a device whose
        // metadata hasn't loaded yet isn't pinned to "no scenes".
        if !catalog.categories.is_empty() {
            let (names_by_code, with_speed) =
                self.index_scene_library(device, &catalog.categories).await;
            let mut canonical = self.device_mut(&device.sku, &device.id).await;
            // One without some of its scenes does not replace a whole one
            if catalog.platform_signature.is_none() {
                let mut whole = canonical
                    .scene_catalog_cache()
                    .filter(|cached| cached.platform_signature.is_some())
                    .map(|cached| cached.categories.clone())
                    .unwrap_or_default();
                retain_executable_scenes(&mut whole);
                if !whole.is_empty() {
                    return Ok(whole);
                }
            }
            canonical.set_scene_catalog(catalog.clone());
            canonical.set_scene_names_by_code(names_by_code);
            canonical.set_effects_with_speed(with_speed);
        }

        Ok(catalog.categories)
    }

    /// Which scene of the catalog each scene code stands for, for reading the
    /// scene a light reports, and which scenes have a speed to set. Both lists
    /// come from the response cache, as fetching the catalog has just asked
    /// for them.
    async fn index_scene_library(
        &self,
        device: &Device,
        categories: &[SceneCatalogCategory],
    ) -> (HashMap<u16, String>, HashSet<String>) {
        let Ok(library) = GoveeUndocumentedApi::get_scenes_for_device(&device.sku).await else {
            return Default::default();
        };
        let platform_scenes = match (
            self.get_platform_client().await,
            device.http_device_info.as_ref(),
        ) {
            (Some(client), Some(info)) => {
                let scenes = client.get_scene_caps(info).await;
                scenes.unwrap_or_default().caps
            }
            _ => vec![],
        };
        // Matched to the library as `library_effect` will when sending
        let for_sending: &[DeviceCapability] = if device.avoid_platform_api() {
            &[]
        } else {
            &platform_scenes
        };
        let with_speed = categories
            .iter()
            .flat_map(|category| &category.scenes)
            .filter(|scene| {
                lan_scene_effect(&library, for_sending, &scene.name, lan_scenes_wanted())
                    .is_some_and(|effect| {
                        SceneSpeed::of(&effect.scence_param, &effect.speed_info).is_some()
                    })
            })
            .map(|scene| scene.name.clone())
            .collect();
        (
            index_scene_names_by_code(&library, &platform_scenes, categories),
            with_speed,
        )
    }

    /// A light has announced a change of mode without saying what to: ask it
    /// for its status, which names the scene. Several changes in a row lead
    /// to one request, after the last of them.
    pub fn request_status_after_mode_change(self: &Arc<Self>, device_id: &str, count: u64) {
        let state = self.clone();
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            sleep(MODE_CHANGE_SETTLE).await;
            let Some(device) = state.device_by_id(&device_id).await else {
                return;
            };
            if device.mode_change_count() != count {
                return;
            }
            // Not `poll_iot_api`: that marks the device as polled, which
            // would put off the regular poll of a light that is read through
            // the Platform API
            let Some((iot, entry)) = state.iot_device(&device).await else {
                return;
            };
            log::debug!("Asking {device} for its status after a mode change");
            if let Err(err) = iot.request_status_update(entry).await {
                log::warn!("Asking {device} for its status after a mode change: {err:#}");
            }
        });
    }

    /// The H2800 ends its scene when a white zone changes. Starts the scene
    /// again over LAN, a moment later, from its beginning. `generation` is the
    /// control generation of the zone command that ended the scene; any later
    /// command through the bridge cancels the restart, as it owns the decision.
    pub fn restore_scene_after_zone_change(self: &Arc<Self>, device_id: &str, generation: u64) {
        let state = self.clone();
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            sleep(crate::hass_mqtt::zone_light::ZONE_SCENE_RESTORE_DELAY).await;
            let Some(device) = state.device_by_id(&device_id).await else {
                return;
            };
            // Taken after the sleep, not across it: it would block the
            // commands.
            let permit = match state.acquire_device_update_permit(&device).await {
                Ok(permit) => permit,
                Err(err) => {
                    log::warn!("Restarting the scene of {device}: {err:#}");
                    return;
                }
            };
            if state.control_generation(&device_id).await != generation {
                // A later command owns the decision. It takes its generation
                // before it waits for the permit, so it may still be waiting
                // behind this task: the permit is handed out in order, so
                // going to the back of the queue lets it run first.
                drop(permit);
                let _permit = match state.acquire_device_update_permit(&device).await {
                    Ok(permit) => permit,
                    Err(err) => {
                        log::warn!("Restarting the scene of {device}: {err:#}");
                        return;
                    }
                };
                // If it did not chain from the pending restore, the name
                // shown for it is gone.
                let withdrawn = state
                    .device_mut(&device.sku, &device.id)
                    .await
                    .withdraw_pending_scene_restore(generation);
                if withdrawn {
                    if let Err(err) = state.notify_of_state_change(&device_id).await {
                        log::warn!("Publishing the state of {device} after a cancelled scene restart: {err:#}");
                    }
                }
                return;
            }
            let _permit = permit;
            let name = {
                let mut canonical = state.device_mut(&device.sku, &device.id).await;
                canonical.take_pending_scene_restore()
            };
            let Some(name) = name else {
                return;
            };
            if let Err(err) = state.restart_scene_over_lan(&device_id, &name).await {
                log::warn!("Restarting scene '{name}' of {device_id}: {err:#}");
            }
            // Also when it was given up: the shown scene name falls back to
            // the truth
            if let Err(err) = state.notify_of_state_change(&device_id).await {
                log::warn!("Publishing the state of {device} after a scene restart: {err:#}");
            }
        });
    }

    /// Starts the scene again, if the lamp is on with no scene and can be
    /// reached over LAN. `Ok` also when there was nothing to do.
    async fn restart_scene_over_lan(&self, device_id: &str, name: &str) -> anyhow::Result<()> {
        let Some(device) = self.device_by_id(device_id).await else {
            return Ok(());
        };
        let on = device.device_state().map(|s| s.on) == Some(true);
        if !on || device.active_scene_name().is_some() {
            return Ok(());
        }
        let Some(lan_dev) = device.lan_device.as_ref() else {
            return Ok(());
        };
        match device.direct_music_style(name) {
            // Automatic colours: a fixed colour given with the effect is not
            // remembered
            Some(style) => {
                self.send_music_style(&device, style, device.music_sensitivity(), None)
                    .await?;
            }
            None => self.send_scene_over_lan(&device, lan_dev, name).await?,
        }
        self.device_mut(&device.sku, &device.id)
            .await
            .set_active_scene(Some(name));
        Ok(())
    }

    /// Sends a scene over LAN: the library effect that the offered name
    /// stands for (see `lan_scene_effect`)
    async fn send_scene_over_lan(
        &self,
        device: &Device,
        lan_dev: &LanDevice,
        name: &str,
    ) -> anyhow::Result<()> {
        let effect = self.library_effect(device, name).await?;
        log::info!("Using LAN API to set {device} to scene {name}");
        lan_dev.set_scene_effect(name, &effect).await
    }

    /// The effect of the scene library that the offered scene `name` stands
    /// for (see `lan_scene_effect`)
    async fn library_effect(
        &self,
        device: &Device,
        name: &str,
    ) -> anyhow::Result<LightEffectEntry> {
        if let Some((model, scene)) = self.borrowed_scene(device, name) {
            let library = GoveeUndocumentedApi::get_scenes_for_device(model)
                .await
                .with_context(|| format!("loading {name} for {device}"))?;
            return lan_scene_effect(&library, &[], scene, lan_scenes_wanted())
                .cloned()
                .with_context(|| format!("scene {name} has no LAN form for {device}"));
        }
        let library = GoveeUndocumentedApi::get_scenes_for_device(&device.sku).await?;
        // A device that avoids the Platform API is offered the library's names
        let platform_scenes = match (
            self.get_platform_client().await,
            device.http_device_info.as_ref(),
        ) {
            (Some(client), Some(info)) if !device.avoid_platform_api() => {
                let scenes = client.get_scene_caps(info).await.unwrap_or_else(|err| {
                    log::debug!("Scene list of {device} for LAN: {err:#}");
                    Default::default()
                });
                scenes.caps
            }
            _ => vec![],
        };
        lan_scene_effect(&library, &platform_scenes, name, lan_scenes_wanted())
            .cloned()
            .with_context(|| format!("scene {name} has no LAN form for {device}"))
    }

    /// Sends the active effect again at another speed. The Platform API has no
    /// speed, so the effect goes over LAN, or else AWS IoT, as the scene
    /// library has it with its speed bytes changed. The animation starts over.
    ///
    /// The caller holds the device's permit.
    pub async fn device_set_effect_speed(
        self: &Arc<Self>,
        device_id: &str,
        percent: u8,
    ) -> anyhow::Result<()> {
        // Read under the permit: a command that held it may have changed the
        // effect
        let device = self
            .device_by_id(device_id)
            .await
            .with_context(|| format!("device {device_id} not found"))?;
        let off = device
            .device_state()
            .is_some_and(|state| !state.light_on.unwrap_or(state.on));
        let name = device
            .active_scene_name()
            .filter(|_| !off && device.effect_speed().is_some())
            .with_context(|| format!("{device} is not playing an effect with a speed"))?
            .to_string();

        let mut effect = self.library_effect(&device, &name).await?;
        let speed = SceneSpeed::of(&effect.scence_param, &effect.speed_info)
            .with_context(|| format!("effect {name} has no speed to set on {device}"))?;
        effect.scence_param = speed.at(percent);

        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to set {device} effect {name} to speed {percent}%");
            lan_dev.set_scene_effect(&name, &effect).await?;
        } else {
            let (iot, entry) = self
                .iot_device(&device)
                .await
                .filter(|_| device.iot_api_supported())
                .with_context(|| {
                    format!("the speed of {device} needs the LAN API or AWS IoT to reach it")
                })?;
            log::info!("Using IoT API to set {device} effect {name} to speed {percent}%");
            iot.send_real(entry, scene_effect_packets(&device.sku, &effect)?)
                .await?;
        }

        {
            let mut canonical = self.device_mut(&device.sku, &device.id).await;
            canonical.set_active_scene(Some(&name));
            canonical.set_effect_speed(percent);
        }
        if let Err(err) = self.notify_of_state_change(&device.id).await {
            log::warn!("Unable to report the effect speed of {device}: {err:#}");
        }
        Ok(())
    }

    /// Fetches the scene catalog from the Govee API (no caching).
    async fn fetch_scene_catalog(&self, device: &Device) -> anyhow::Result<SceneCatalogCache> {
        let platform_client = self.get_platform_client().await;
        let mut platform_signature = platform_client
            .as_ref()
            .and_then(|_| scene_platform_signature(device));

        // Platform API is the authoritative set of controllable scene names but carries
        // no icons/hints. When it returns names, use them as the spine and enrich each
        // with icon/hint metadata from the undocumented API, matched by name. Scenes with
        // no undoc match still appear (without a thumbnail); undoc-only scenes the platform
        // can't drive are intentionally dropped. This is strictly >= using either source
        // alone: it never hides a controllable scene and never loses a thumbnail that exists.
        if let Some(client) = platform_client {
            if let Some(info) = &device.http_device_info {
                let (names, has_all) = client.scene_names(info).await?;
                if !has_all {
                    platform_signature = None;
                }
                let mut names = sort_and_dedup_scenes(names);
                names.retain(|name| fan_speed_called(device, name).is_none());
                if !names.is_empty() {
                    let media = scene_media_by_name(&device.sku).await;
                    return Ok(SceneCatalogCache {
                        platform_signature,
                        categories: vec![SceneCatalogCategory {
                            name: "All".to_string(),
                            scenes: enrich_scene_names(names, &media),
                        }],
                    });
                }
            }
        }

        // No platform names available — fall back to the undocumented catalog wholesale
        // (preserves its real category groupings, icons, and hints).
        if let Ok(categories) = GoveeUndocumentedApi::get_scenes_for_device(&device.sku).await {
            let mut result = vec![];
            for cat in categories {
                let mut scenes = vec![];
                for scene in cat.scenes {
                    // Same validity filter as device_list_scenes():
                    // include only if at least one LightEffectEntry has scene_code != 0
                    let valid = scene
                        .light_effects
                        .iter()
                        .any(|effect| effect.scene_code != 0);
                    if valid {
                        scenes.push(SceneCatalogEntry {
                            name: scene.scene_name,
                            icon_urls: scene.icon_urls,
                            hint: if scene.scenes_hint.is_empty() {
                                None
                            } else {
                                Some(scene.scenes_hint)
                            },
                        });
                    }
                }
                if !scenes.is_empty() {
                    result.push(SceneCatalogCategory {
                        name: cat.category_name,
                        scenes,
                    });
                }
            }
            return Ok(SceneCatalogCache {
                platform_signature,
                categories: result,
            });
        }

        Ok(SceneCatalogCache {
            platform_signature,
            categories: vec![],
        })
    }

    /// Whether the scenes in hand may not be all of the scenes that the device
    /// has now, as one of Govee's lists could not be had
    pub async fn lacks_scenes(&self, device_id: &str) -> bool {
        let Some(device) = self.device_by_id(device_id).await else {
            return false;
        };
        match device.scene_catalog_cache() {
            Some(catalog) => self.should_refresh_scene_catalog(&device, catalog).await,
            None => false,
        }
    }

    async fn should_refresh_scene_catalog(
        &self,
        device: &Device,
        cache: &SceneCatalogCache,
    ) -> bool {
        if self.get_platform_client().await.is_none() {
            return false;
        }

        let current_signature = scene_platform_signature(device);
        current_signature.is_some() && cache.platform_signature != current_signature
    }

    pub async fn device_set_target_temperature(
        self: &Arc<Self>,
        device: &Device,
        instance_name: &str,
        target: TemperatureValue,
    ) -> anyhow::Result<()> {
        if let Some(client) = self.get_platform_client().await {
            if let Some(info) = &device.http_device_info {
                log::info!("Using Platform API to set {device} target temperature to {target}");
                client
                    .set_target_temperature(info, instance_name, target, device.auto_stop)
                    .await?;
                return Ok(());
            }
        }

        anyhow::bail!("Unable to set temperature for {device}");
    }

    pub async fn device_set_scene(
        self: &Arc<Self>,
        device: &Device,
        scene: &str,
    ) -> anyhow::Result<()> {
        self.device_set_scene_with_music_color(device, scene, None)
            .await
    }

    /// Ends the effect by sending a single colour, see
    /// [`colour_without_effect`]
    pub async fn device_end_effect(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        let colour = colour_without_effect(
            device.device_state().as_ref(),
            device.get_color_temperature_range(),
            device.supports_rgb(),
        );
        match colour {
            (_, Some(kelvin)) => self.device_set_color_temperature(device, kelvin).await,
            (Some(color), None) => {
                self.device_set_color_rgb(device, color.r, color.g, color.b)
                    .await
            }
            (None, None) => Ok(()),
        }
    }

    /// Set a scene, optionally carrying the Platform API's single music-mode
    /// colour. The colour only has meaning for `Music:` effects; other scene
    /// and LAN paths retain their existing behaviour.
    pub async fn device_set_scene_with_music_color(
        self: &Arc<Self>,
        device: &Device,
        scene: &str,
        music_color: Option<DeviceColor>,
    ) -> anyhow::Result<()> {
        if scene == NO_EFFECT {
            return self.device_end_effect(device).await;
        }
        // No longer offered as an effect, but automations may use it as one
        if let Some(speed) = fan_speed_called(device, scene) {
            return self.device_set_fan_speed(device, &speed).await;
        }
        self.forget_wide_segments(device).await;
        let path = self.send_scene(device, scene, music_color).await?;
        // A scene is not read back, so report it now rather than at the next
        // poll, which can be half a minute away
        if let Err(err) = self.notify_of_state_change(&device.id).await {
            log::warn!("Unable to report the new scene of {device}: {err:#}");
        }
        self.announce_scene_applied(device, scene, path);
        Ok(())
    }

    /// Tells the broker that a scene has been applied, on
    /// `gv2mqtt/<id>/scene-applied`, as `{"scene": name, "via": path}`.
    /// Not retained. Over the Platform API it goes out once Govee has accepted
    /// the request, through the Govee account once it is sent, as Govee says
    /// nothing back; over the LAN once the light has answered a status query
    /// after the scene packet, so that it is the light that is vouching for it.
    /// A light that does not answer gets no event.
    ///
    /// Runs in the background, as the device's permit is held by the caller.
    fn announce_scene_applied(self: &Arc<Self>, device: &Device, scene: &str, path: ScenePath) {
        let state = Arc::clone(self);
        let device = device.clone();
        let scene = scene.to_string();
        tokio::spawn(async move {
            if path == ScenePath::Lan {
                let answered = match (state.get_lan_client().await, &device.lan_device) {
                    (Some(client), Some(lan_dev)) => client.query_status(lan_dev).await.is_ok(),
                    _ => false,
                };
                if !answered {
                    log::debug!("{device} did not answer after scene {scene}: no event");
                    return;
                }
            }
            let Some(hass) = state.get_hass_client().await else {
                return;
            };
            let topic = format!("gv2mqtt/{}/scene-applied", topic_safe_id(&device));
            if let Err(err) = hass
                .publish_obj(topic, scene_applied_event(&scene, path))
                .await
            {
                log::warn!("Unable to report that scene {scene} was applied to {device}: {err:#}");
            }
        });
    }

    /// Paints the lamp with the blend of its Vibrant colours, over LAN, and
    /// records Vibrant as its effect. See `lamp_painting`.
    pub async fn device_paint_vibrant(self: &Arc<Self>, device: &Device) -> anyhow::Result<()> {
        // The colours may have changed since the caller read the device
        let slots = match self.device_by_id(&device.id).await {
            Some(current) => current.vibrant_slots(),
            None => device.vibrant_slots(),
        };
        let lan_dev = device
            .lan_device
            .as_ref()
            .with_context(|| format!("{device} is not reachable over LAN"))?;
        let packets = crate::lamp_painting::vibrant_packets(&device.sku, &slots)
            .with_context(|| format!("no painting for {device}: no colour is switched on"))?;
        log::info!("Using LAN API to paint {device} with its Vibrant colours");
        // A painting does not switch the lamp on
        if device.device_state().is_some_and(|s| !s.on) {
            self.device_power_on(device, true).await?;
        }
        let frames: Vec<String> = packets
            .into_iter()
            .flat_map(|packet| Base64HexBytes::with_bytes(packet).base64())
            .collect();
        lan_dev.send_real(frames).await?;
        self.device_mut(&device.sku, &device.id)
            .await
            .set_active_scene(Some(crate::lamp_painting::VIBRANT_EFFECT));
        Ok(())
    }

    /// Sends a scene by whichever way this device takes it, and says which
    /// way that was
    async fn send_scene(
        self: &Arc<Self>,
        device: &Device,
        scene: &str,
        music_color: Option<DeviceColor>,
    ) -> anyhow::Result<ScenePath> {
        // Not a scene of Govee's: the bridge paints the lamp itself
        if scene == crate::lamp_painting::VIBRANT_EFFECT
            && device.lan_device.is_some()
            && crate::lamp_painting::can_paint(&device.sku)
        {
            self.device_paint_vibrant(device).await?;
            return Ok(ScenePath::Lan);
        }
        if self.borrowed_scene(device, scene).is_some() {
            let lan = device.lan_device.as_ref().with_context(|| {
                format!("Borrowed scene {scene} requires a LAN connection to {device}")
            })?;
            self.send_scene_over_lan(device, lan, scene)
                .await
                .with_context(|| format!("sending {scene} over LAN to {device}"))?;
            self.device_mut(&device.sku, &device.id)
                .await
                .set_active_scene(Some(scene));
            return Ok(ScenePath::Lan);
        }
        // TODO: some plumbing to maintain offline scene controls for preferred-LAN control
        if let Some(style) = device.direct_music_style(scene) {
            // Read fresh, as the Platform API path below does
            let sensitivity = self
                .device_music_sensitivity(&device.id)
                .await
                .unwrap_or_else(|| device.music_sensitivity());
            match self
                .send_music_style(device, style, sensitivity, music_color)
                .await
            {
                Ok(path) => {
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .set_active_scene(Some(scene));
                    return Ok(path);
                }
                Err(err) => {
                    log::info!("Not directly: {err:#}; using the Platform API for {device}");
                }
            }
        }

        if device.scene_goes_over_lan_first(scene) {
            if let Some(lan_dev) = &device.lan_device {
                // With scenes kept off the cloud, a scene of the library that
                // fails over the LAN fails; only a scene that has no LAN form
                // goes on to the Platform API. The library may itself be
                // waiting on Govee's cloud, so it gets longer.
                let lan_only = device.scene_is_lan_only(scene);
                let limit = if lan_only {
                    LAN_ONLY_LOOKUP_LIMIT
                } else {
                    LAN_SCENE_LOOKUP_LIMIT
                };
                let effect = tokio::time::timeout(limit, self.library_effect(device, scene))
                    .await
                    .unwrap_or_else(|_| {
                        Err(anyhow::anyhow!(
                            "the scene library took longer than {limit:?}"
                        ))
                    });
                match effect {
                    Ok(effect) => {
                        log::info!("Using LAN API to set {device} to scene {scene}");
                        match lan_dev.set_scene_effect(scene, &effect).await {
                            Ok(()) => {
                                self.device_mut(&device.sku, &device.id)
                                    .await
                                    .set_active_scene(Some(scene));
                                return Ok(ScenePath::Lan);
                            }
                            Err(err) if lan_only => {
                                return Err(err).with_context(|| {
                                    format!("sending scene {scene} over the LAN to {device}")
                                });
                            }
                            Err(err) => {
                                log::info!(
                                    "Not over LAN: {err:#}; using the Platform API for {device}"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        log::info!("Not over LAN: {err:#}; using the Platform API for {device}");
                    }
                }
            }
        }

        let avoid_platform_api = device.avoid_platform_api();

        if !avoid_platform_api {
            if let Some(client) = self.get_platform_client().await {
                if let Some(info) = &device.http_device_info {
                    log::info!("Using Platform API to set {device} to scene {scene}");
                    let settings = if let Some(style) = scene.strip_prefix("Music: ") {
                        if crate::music::direct_music_style(&device.sku, style)
                            .is_some_and(|found| found.route == StyleRoute::AccountFirst)
                        {
                            log::warn!(
                                "The Platform API is known to make this model go dark \
                                 instead. It works through the Govee account: set the \
                                 email and password of the account"
                            );
                        }
                        // Music styles carry the stored sensitivity preference:
                        // it cannot be sent on its own, so it rides the style
                        // change. Read it fresh rather than from `device`:
                        // callers hold a snapshot cloned before they acquire the
                        // per-device permit, so a queued slider write would
                        // otherwise be lost.
                        let sensitivity = self
                            .device_music_sensitivity(&device.id)
                            .await
                            .unwrap_or_else(|| device.music_sensitivity());
                        let rgb = music_color.map(|color| {
                            ((color.r as u32) << 16) | ((color.g as u32) << 8) | color.b as u32
                        });
                        MusicModeSettings { sensitivity, rgb }
                    } else {
                        // Ordinary scenes ignore music-only settings and avoid
                        // touching the canonical device map on this hot path.
                        MusicModeSettings::default()
                    };
                    client
                        .set_scene_by_name_with_music_settings(info, scene, settings)
                        .await?;
                    self.device_mut(&device.sku, &device.id)
                        .await
                        .set_active_scene(Some(scene));
                    return Ok(ScenePath::Platform);
                }
            }
        }

        if let Some(lan_dev) = &device.lan_device {
            self.send_scene_over_lan(device, lan_dev, scene).await?;

            self.device_mut(&device.sku, &device.id)
                .await
                .set_active_scene(Some(scene));
            return Ok(ScenePath::Lan);
        }

        anyhow::bail!("Unable to set scene for {device}");
    }

    /// Switches a light to a music style with the `33 05 13` frame, with
    /// automatic colours, or one colour when `colour` is given. Says which way
    /// it went.
    async fn send_music_style(
        &self,
        device: &Device,
        DirectStyle { route, style }: DirectStyle,
        sensitivity: u8,
        colour: Option<DeviceColor>,
    ) -> anyhow::Result<ScenePath> {
        // Of the styles that go through the account, only the older ones have
        // room for a colour. The others bring their own.
        let takes_colour = route == StyleRoute::Lan || style.shape == StyleShape::Inline;
        let command = crate::ble::SetMusicStyle {
            style: style.profile,
            sensitivity: sensitivity.min(100),
            parameter: style.lan_parameter,
            colour: colour.filter(|_| takes_colour).map(|c| [c.r, c.g, c.b]),
        };
        let encoded = Base64HexBytes::encode_for_sku("Generic:Light", &command)?.base64();
        let label = format!("set music style {} (sensitivity {sensitivity})", style.name);
        match route {
            StyleRoute::AccountFirst => {
                self.send_pt_real_account_or_lan(device, encoded, &label)
                    .await
            }
            StyleRoute::Lan => {
                let lan_dev = device
                    .lan_device
                    .as_ref()
                    .with_context(|| format!("{device} is not on the LAN"))?;
                log::info!("Using LAN API to {label} for {device}");
                lan_dev.send_real(encoded).await?;
                Ok(ScenePath::Lan)
            }
        }
    }

    /// A new music sensitivity takes effect at once where the light plays a
    /// style it can be switched to over LAN: the style is sent again with it,
    /// with automatic colours. `Ok(false)` when nothing was sent.
    pub async fn resend_music_style_with_sensitivity(
        &self,
        device_id: &str,
        sensitivity: u8,
    ) -> anyhow::Result<bool> {
        let Some(device) = self.device_by_id(device_id).await else {
            return Ok(false);
        };
        let permit = self.acquire_device_update_permit(&device).await?;
        // Read again under the permit: a command that held it may have
        // replaced the style (a scene, a colour) or switched the light off
        let Some(device) = self.device_by_id(device_id).await else {
            return Ok(false);
        };
        let on = device.device_state().map(|s| s.on) == Some(true);
        let Some(style) = device
            .active_scene_name()
            .and_then(|effect| device.direct_music_style(effect))
            .filter(|_| on)
        else {
            return Ok(false);
        };
        let sent = self
            .send_music_style(&device, style, sensitivity, None)
            .await;
        drop(permit);
        sent.map(|_| true)
    }

    /// Program music mode with a caller-chosen palette. LAN-only: the
    /// frames ride `ptReal`, and no other transport is verified for them
    /// (docs/MUSIC_MODE.md). The burst is UDP without acknowledgement, so
    /// it is sent twice, like the Govee app does — the sequence is
    /// idempotent, and a lost burst otherwise means a silently ignored
    /// command.
    pub async fn device_set_music_palette(
        self: &Arc<Self>,
        device: &Device,
        encoded: Vec<String>,
    ) -> anyhow::Result<()> {
        if let Some(lan_dev) = &device.lan_device {
            log::info!("Using LAN API to set {device} music palette");
            lan_dev.send_real(encoded.clone()).await?;
            sleep(Duration::from_millis(300)).await;
            lan_dev.send_real(encoded).await?;
            // The device no longer shows whatever scene the bridge last
            // applied; music mode replaces it.
            self.device_mut(&device.sku, &device.id)
                .await
                .set_active_scene(None);
            return Ok(());
        }

        anyhow::bail!(
            "Unable to set music palette for {device}: it was not discovered \
             on the LAN. Music palettes are LAN-only; check that LAN Control \
             is enabled for this device in the Govee Home app"
        );
    }

    // Take care not to call this while you hold a mutable device
    // reference, as that will deadlock!
    pub async fn notify_of_state_change(self: &Arc<Self>, device_id: &str) -> anyhow::Result<()> {
        let Some(canonical_device) = self.device_by_id(device_id).await else {
            anyhow::bail!("Device not found: {device_id}");
        };

        if let Some(hass) = self.get_hass_client().await {
            hass.advise_hass_of_light_state(&canonical_device, self)
                .await?;
        }

        Ok(())
    }
}

/// How long to wait before each look, over the LAN, at what became of a
/// command that went through the cloud instead
const CLOUD_BACKUP_CHECKS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// Whether a LAN command failed because the device could not be reached or did
/// not answer, rather than for a reason that the cloud would share
fn is_lan_silence(err: &anyhow::Error) -> bool {
    err.is::<StatusTimeout>() || err.is::<std::io::Error>()
}

/// What came of a power command that went over the LAN
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LanOutcome {
    Done,
    /// The lamp answers, but says it did not follow. The cloud is next.
    Ignored,
    /// The lamp gave no answer, so it may have followed. The cloud is next.
    Silent,
}

fn retain_executable_scenes(categories: &mut Vec<SceneCatalogCategory>) {
    for category in categories.iter_mut() {
        category.scenes.retain(|scene| !scene.name.is_empty());
    }
    categories.retain(|category| !category.scenes.is_empty());
}

fn parse_scene_models(value: &str) -> Vec<String> {
    let mut models: Vec<_> = value
        .split(',')
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    models.sort();
    models.dedup();
    models
}

fn borrowed_category(model: &str, library: &[LightEffectCategory]) -> Option<SceneCatalogCategory> {
    let mut seen = HashSet::new();
    let mut scenes = vec![];
    let allow_zero = lan_scenes_wanted();
    for scene in library.iter().flat_map(|cat| &cat.scenes) {
        let name = &scene.scene_name;
        if name.trim().is_empty()
            || !seen.insert(name)
            || lan_scene_effect(library, &[], name, allow_zero).is_none()
        {
            continue;
        }
        scenes.push(SceneCatalogEntry {
            name: format!("{name} ({model})"),
            icon_urls: scene.icon_urls.clone(),
            hint: (!scene.scenes_hint.is_empty()).then(|| scene.scenes_hint.clone()),
        });
    }
    (!scenes.is_empty()).then(|| SceneCatalogCategory {
        name: model.to_string(),
        scenes,
    })
}

pub fn sort_and_dedup_scenes(mut scenes: Vec<String>) -> Vec<String> {
    scenes.sort_by_key(|s| s.to_ascii_lowercase());
    scenes.dedup();
    scenes
}

fn scene_platform_signature(device: &Device) -> Option<String> {
    let info = device.http_device_info.as_ref()?;
    let mut capabilities: Vec<_> = info
        .capabilities
        .iter()
        .map(|cap| format!("{:?}:{}", cap.kind, cap.instance))
        .collect();
    capabilities.sort();
    Some(format!(
        "{}:{}:{}",
        info.sku,
        info.device,
        capabilities.join("|")
    ))
}

/// Best-effort map of scene name (lowercased) -> (icon_urls, hint) from the
/// undocumented API, used to enrich the authoritative platform scene list. Returns
/// an empty map when the undocumented API is unavailable, so enrichment degrades to
/// platform-names-only rather than failing. The first occurrence of a name wins.
async fn scene_media_by_name(sku: &str) -> HashMap<String, (Vec<String>, Option<String>)> {
    let mut media = HashMap::new();
    if let Ok(categories) = GoveeUndocumentedApi::get_scenes_for_device(sku).await {
        for cat in categories {
            for scene in cat.scenes {
                let hint = if scene.scenes_hint.is_empty() {
                    None
                } else {
                    Some(scene.scenes_hint)
                };
                media
                    .entry(scene.scene_name.to_ascii_lowercase())
                    .or_insert((scene.icon_urls, hint));
            }
        }
    }
    media
}

/// How long to wait after a light announces a change of mode before asking for
/// its status. Longer than the time a status report is distrusted for after a
/// command from the bridge (`SCENE_COMMAND_SETTLE` in device.rs).
const MODE_CHANGE_SETTLE: Duration = Duration::from_secs(3);

/// The code an H2800 reports for every scene set through the Platform API,
/// which is how the bridge sets scenes first. A library scene with this code
/// is not named from a report: the light may be playing any scene.
const PLATFORM_API_SCENE_CODE: u16 = 100;

/// The `ptReal` registers to ask a device for, because their state is
/// unknown or not confirmed: hardware settings, and the gradient
fn pt_real_readback_queries(device: &Device) -> Vec<String> {
    let mut queries = Vec::new();
    if device.supports_hardware_settings() {
        if device.hardware_settings.power_memory.is_none()
            || !device.hardware_settings.power_memory_confirmed
        {
            queries.extend(crate::ble::query_power_memory().base64());
        }
        if device.hardware_settings.brightness_pref.is_none()
            || !device.hardware_settings.brightness_pref_confirmed
        {
            queries.extend(crate::ble::query_brightness_pref().base64());
        }
        if device.hardware_settings.button_indicator.is_none()
            || !device.hardware_settings.button_indicator_confirmed
        {
            queries.extend(crate::ble::query_button_indicator().base64());
        }
        if device.hardware_settings.radar_config.is_none()
            || !device.hardware_settings.radar_config_confirmed
        {
            queries.extend(crate::ble::query_h2800_radar_config().base64());
        }
    }
    // The status report carries the gradient only while the light shows
    // plain colours (`aa 05 15 <on>`); during a scene or music it is missing,
    // and asking for the status again never brings it. `aa a3` is answered
    // in any mode (seen on an H2800).
    if device.supports_zone_toggles()
        && (device.gradient_state.is_none() || !device.gradient_state_confirmed)
    {
        queries.extend(crate::ble::query_gradient_state().base64());
    }
    queries
}

/// How long after a failed Platform API poll the device is polled again
const FAILED_POLL_RETRY: chrono::Duration = chrono::Duration::seconds(300);

/// How long a scene that goes over LAN first may wait for the scene library
/// before the Platform API takes over
const LAN_SCENE_LOOKUP_LIMIT: Duration = Duration::from_secs(3);

/// The same, where scenes are kept off the cloud (`GOVEE_LAN_SCENES_ONLY`): a
/// lookup that gives up would send the scene to the cloud after all
const LAN_ONLY_LOOKUP_LIMIT: Duration = Duration::from_secs(15);

/// How a scene reached the light
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScenePath {
    Lan,
    /// Through the Govee account
    Account,
    Platform,
}

impl ScenePath {
    fn label(self) -> &'static str {
        match self {
            ScenePath::Lan => "lan",
            ScenePath::Account => "account",
            ScenePath::Platform => "platform",
        }
    }
}

/// The payload of `gv2mqtt/<id>/scene-applied`
fn scene_applied_event(scene: &str, path: ScenePath) -> JsonValue {
    serde_json::json!({"scene": scene, "via": path.label()})
}

/// The library effect to send over LAN for a scene name offered in Home
/// Assistant. A Platform API name stands for the library effect with its
/// `paramId`, as in `index_scene_names_by_code`, so "Aurora-A" and
/// "Aurora-B" reach their own variants. A Platform API name without one (a
/// DIY scene, for instance) has no LAN form. With no Platform API data the
/// library's own scene names are the ones offered. Codes 0 and 100 are not
/// sent, as `index_scene_names_by_code` never names them; where the variant
/// has one, the first sendable effect of its scene is used instead.
///
/// With `built_in_code_zero`, a built-in effect (see
/// [`LightEffectEntry::is_built_in_effect`]) with code 0 is sent too: it is a
/// real effect on the H6871, but not known to be on every model, so this is
/// only asked for where the user has chosen to have scenes sent over LAN.
fn lan_scene_effect<'a>(
    library: &'a [LightEffectCategory],
    platform_scenes: &[DeviceCapability],
    name: &str,
    built_in_code_zero: bool,
) -> Option<&'a LightEffectEntry> {
    let sendable = |effect: &LightEffectEntry| {
        (effect.scene_code != 0 || (built_in_code_zero && effect.is_built_in_effect()))
            && effect.scene_code != PLATFORM_API_SCENE_CODE
    };
    let effects = || {
        library
            .iter()
            .flat_map(|category| &category.scenes)
            .flat_map(|scene| {
                scene
                    .light_effects
                    .iter()
                    .map(move |effect| (scene, effect))
            })
    };
    let by_scene_name = |scene_name: &str| {
        effects()
            .find(|(scene, effect)| scene.scene_name == scene_name && sendable(effect))
            .map(|(_, effect)| effect)
    };
    let option = platform_scenes
        .iter()
        .filter_map(|cap| match &cap.parameters {
            Some(DeviceParameters::Enum { options }) => Some(options),
            _ => None,
        })
        .flatten()
        .find(|option| option.name == name);
    match option {
        Some(option) => {
            let param_id = option.value.get("paramId").and_then(JsonValue::as_u64)?;
            let (scene, effect) =
                effects().find(|(_, effect)| u64::from(effect.scence_param_id) == param_id)?;
            if sendable(effect) {
                Some(effect)
            } else {
                by_scene_name(&scene.scene_name)
            }
        }
        None => by_scene_name(name),
    }
}

/// Maps the scene codes of Govee's scene library to the names in `categories`,
/// which are the ones Home Assistant offers.
///
/// The Platform API can name a scene differently from the library, so a
/// library entry is matched to the Platform API's by `paramId` first, and by
/// its own name otherwise. A code that would stand for two names is left out.
fn index_scene_names_by_code(
    library: &[LightEffectCategory],
    platform_scenes: &[DeviceCapability],
    categories: &[SceneCatalogCategory],
) -> HashMap<u16, String> {
    let offered: HashSet<&str> = categories
        .iter()
        .flat_map(|category| category.scenes.iter().map(|scene| scene.name.as_str()))
        .collect();

    let mut platform_name_by_param: HashMap<u64, &str> = HashMap::new();
    for cap in platform_scenes {
        if let Some(DeviceParameters::Enum { options }) = &cap.parameters {
            for option in options {
                if let Some(param_id) = option.value.get("paramId").and_then(JsonValue::as_u64) {
                    platform_name_by_param
                        .entry(param_id)
                        .or_insert(option.name.as_str());
                }
            }
        }
    }

    let mut names: HashMap<u16, &str> = HashMap::new();
    let mut ambiguous = HashSet::new();
    for scene in library.iter().flat_map(|category| &category.scenes) {
        for effect in &scene.light_effects {
            // Code 0 is a scene like any other: the H2800's "Sunrise"
            if effect.scene_code == PLATFORM_API_SCENE_CODE {
                continue;
            }
            let name = platform_name_by_param
                .get(&u64::from(effect.scence_param_id))
                .copied()
                .unwrap_or(scene.scene_name.as_str());
            if !offered.contains(name) {
                continue;
            }
            let known = *names.entry(effect.scene_code).or_insert(name);
            if known != name {
                ambiguous.insert(effect.scene_code);
            }
        }
    }

    names
        .into_iter()
        .filter(|(code, _)| !ambiguous.contains(code))
        .map(|(code, name)| (code, name.to_string()))
        .collect()
}

/// Builds scene entries from the authoritative platform name list, attaching undoc
/// icon/hint metadata where the name matches (case-insensitively). Every platform
/// name yields exactly one entry; a name with no media match still appears with empty
/// media. Undoc-only names (not in `names`) are not represented — the platform decides
/// the controllable set.
fn enrich_scene_names(
    names: Vec<String>,
    media: &HashMap<String, (Vec<String>, Option<String>)>,
) -> Vec<SceneCatalogEntry> {
    names
        .into_iter()
        .map(|name| {
            let (icon_urls, hint) = media
                .get(&name.to_ascii_lowercase())
                .cloned()
                .unwrap_or_default();
            SceneCatalogEntry {
                name,
                icon_urls,
                hint,
            }
        })
        .collect()
}

/// Govee's name for the speed of a ceiling fan that `name` stands for. Govee
/// lists the speeds among the effects of the fan's light, which they are not:
/// the fan entity and the Fan Speed select set them.
fn fan_speed_called(device: &Device, name: &str) -> Option<String> {
    if !device.is_ceiling_fan() {
        return None;
    }
    device
        .http_device_info
        .as_ref()?
        .fan_speed_names()
        .into_iter()
        .find(|speed| speed.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan_api::DeviceStatus as LanDeviceStatus;
    use crate::platform_api::test::SceneCatalogFixture;
    use crate::platform_api::DeviceCapabilityKind;
    use crate::service::account_commands::AccountCommands;

    fn test_scene_catalog_cache(
        platform_signature: Option<String>,
        scene_name: &str,
    ) -> SceneCatalogCache {
        SceneCatalogCache {
            platform_signature,
            categories: vec![SceneCatalogCategory {
                name: "All".to_string(),
                scenes: vec![SceneCatalogEntry {
                    name: scene_name.to_string(),
                    icon_urls: vec![],
                    hint: None,
                }],
            }],
        }
    }

    /// One category of Govee's scene library, with `(name, [(paramId, code)])`
    /// per scene
    fn scene_library(scenes: &[(&str, &[(u32, u16)])]) -> Vec<LightEffectCategory> {
        let scenes: Vec<JsonValue> = scenes
            .iter()
            .map(|(name, effects)| {
                let effects: Vec<JsonValue> = effects
                    .iter()
                    .map(|(param_id, code)| {
                        serde_json::json!({
                            "scenceParamId": param_id,
                            "scenceName": "",
                            "scenceParam": "",
                            "sceneCode": code,
                            "specialEffect": [],
                            "cmdVersion": 6,
                            "sceneType": 6,
                            "diyEffectCode": [],
                            "diyEffectStr": "",
                            "rules": [],
                            "speedInfo": {},
                        })
                    })
                    .collect();
                serde_json::json!({
                    "sceneId": 1,
                    "iconUrls": [],
                    "sceneName": name,
                    "analyticName": name,
                    "sceneType": 6,
                    "sceneCode": 0,
                    "scenceCategoryId": 1,
                    "popUpPrompt": 0,
                    "scenesHint": "",
                    "rule": {},
                    "lightEffects": effects,
                    "voiceUrl": "",
                    "createTime": 0,
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!([{
            "categoryId": 1,
            "categoryName": "Life",
            "scenes": scenes,
        }]))
        .unwrap()
    }

    #[test]
    fn borrowed_labels_only_match_other_configured_models_on_lights() {
        let state = State {
            extra_scene_models: parse_scene_models(" h608b, H619a, , H608B "),
            ..State::default()
        };
        let light = Device::new("H619A", "light");
        assert!(parse_scene_models(" , ").is_empty());
        assert_eq!(state.donors(&light).collect::<Vec<_>>(), ["H608B"]);
        let humidifier = Device::new("H7160", "mist");
        assert!(state.donors(&humidifier).next().is_none());
        assert_eq!(state.borrowed_scene(&light, "Bonfire"), None);
        assert_eq!(state.borrowed_scene(&light, "Bonfire (H619A)"), None);
        assert_eq!(state.borrowed_scene(&light, "Bonfire (H6008)"), None);
        assert_eq!(
            state.borrowed_scene(&light, "Bonfire (H608B)"),
            Some(("H608B", "Bonfire"))
        );

        let library = scene_library(&[
            ("Bonfire", &[(1, 5746)]),
            ("Bonfire", &[(2, 5746)]),
            ("Mysterious", &[(3, 5787)]),
            ("Platform only", &[(4, 100)]),
            (" ", &[(5, 1)]),
        ]);
        let scenes = borrowed_category("H608B", &library).unwrap().scenes;
        assert_eq!(scenes.len(), 2);
        assert_eq!(scenes[0].name, "Bonfire (H608B)");
        assert_eq!(scenes[1].name, "Mysterious (H608B)");
    }

    fn test_lan_device(id: &str) -> LanDevice {
        LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: id.to_string(),
            sku: "H619A".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        }
    }

    #[tokio::test]
    async fn borrowed_scenes_are_read_once_and_kept() {
        let mut donor =
            SceneCatalogFixture::new(&[], scene_library(&[("Bonfire", &[(1, 5746)])])).await;
        let target = SceneCatalogFixture::new(&["Native"], vec![]).await;
        let (mut state, device) = state_with_scene_fixture(&target).await;
        let model = donor.info.sku.clone();
        state.extra_scene_models = vec![model.clone()];
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_lan_device(test_lan_device(&device.id));
        let bonfire = [format!("Bonfire ({model})"), "Native".to_string()];
        let forest = [format!("Forest ({model})"), "Native".to_string()];
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), bonfire);

        // From memory, not from the library
        let library = scene_library(&[("Forest", &[(2, 5747)])]);
        donor.replace_library(library.clone()).await;
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), bonfire);

        // Due to be read again, but that fails: the ones known stay
        let read_again = |state: &State| {
            let mut known = state.borrowed_scenes.try_lock().unwrap();
            known.get_mut(&model).unwrap().read_again = Instant::now();
        };
        donor.fail_library().await;
        read_again(&state);
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), bonfire);

        // A failure is not followed by another attempt at the next state change
        donor.replace_library(library).await;
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), bonfire);
        read_again(&state);
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), forest);

        // The Purge Caches button drops them
        donor
            .replace_library(scene_library(&[("Bonfire", &[(1, 5746)])]))
            .await;
        state.clear_scene_catalogs().await;
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), bonfire);

        // A model without scenes adds nothing, and takes nothing away
        donor.replace_library(vec![]).await;
        state.clear_scene_catalogs().await;
        assert_eq!(state.device_list_scenes(&device).await.unwrap(), ["Native"]);
    }

    #[tokio::test]
    async fn borrowed_bonfire_uses_lan_even_with_a_platform_client() {
        use crate::platform_api::test::{capture_server, live_path_guard};

        let _guard = live_path_guard();
        let (_, captured) = capture_server();
        let mut library = scene_library(&[("Bonfire", &[(1, 5746)])]);
        let effect = &mut library[0].scenes[0].light_effects[0];
        effect.scene_type = 2;
        let param = "BRokAAABAgFBJQOAFBQC4woB/zkHFwDtEwD3ABokAAABAgFJJwOAFBQCgBQB/0cHFwD5AACAAB0AAAABAgGqBAPaCgoA9BQC/wAA/0AHAACAAACAABokAAABAgFNJQOAFBQCgBQB/xcHFQD8AACAAB0AAgUBAAFcNgPiCgoA9BQC/xwH/0AHAACAAACAAA==";
        effect.scence_param = param.to_string();
        let packets = scene_effect_packets("H619A", effect).unwrap();
        assert_eq!(packets, scene_effect_packets("H619C", effect).unwrap());
        assert_eq!(
            packets,
            [
                "owABCQIFGiQAAAECAUElA4AUFHc=",
                "owEC4woB/zkHFwDtEwD3ABokAKk=",
                "owIAAQIBSScDgBQUAoAUAf9HB2Y=",
                "owMXAPkAAIAAHQAAAAECAaoEA3w=",
                "owTaCgoA9BQC/wAA/0AHAACAAFg=",
                "owUAgAAaJAAAAQIBTSUDgBQUAvM=",
                "owaAFAH/FwcVAPwAAIAAHQACBaw=",
                "owcBAAFcNgPiCgoA9BQC/xwH/9Y=",
                "o/9ABwAAgAAAgAAAAAAAAAAAABs=",
                "MwUEchYAAAAAAAAAAAAAAAAAAFY=",
            ]
        );

        let donor = SceneCatalogFixture::new(&[], library).await;
        let target = SceneCatalogFixture::new(&["Native"], vec![]).await;
        let (mut state, mut device) = state_with_scene_fixture(&target).await;
        state.extra_scene_models = vec![donor.info.sku.clone()];
        let state = Arc::new(state);
        let label = format!("Bonfire ({})", donor.info.sku);
        let names = state.device_list_scenes(&device).await.unwrap();
        assert_eq!(names, ["Native"], "nothing to borrow off the LAN");
        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        let err = state.device_set_scene(&device, &label).await.unwrap_err();
        assert!(err.to_string().contains("requires a LAN connection"));

        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        crate::lan_api::set_test_cmd_port(&device.id, sock.local_addr().unwrap().port());
        device.set_lan_device(test_lan_device(&device.id));
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_lan_device(test_lan_device(&device.id));
        let names = state.device_list_scenes(&device).await.unwrap();
        assert!(names.contains(&label));
        assert!(names.iter().any(|name| name == "Native"));
        let cached = state.device_by_id(&device.id).await.unwrap();
        let catalog = cached.scene_catalog_cache().unwrap();
        assert_eq!(catalog.categories.len(), 1);
        assert_eq!(catalog.categories[0].scenes[0].name, "Native");

        let unknown = format!("Unknown ({})", donor.info.sku);
        let err = state.device_set_scene(&device, &unknown).await.unwrap_err();
        assert!(format!("{err:#}").contains("has no LAN form"));
        assert_no_datagram(&sock).await;

        state.device_set_scene(&device, &label).await.unwrap();
        assert_eq!(recv_lan_pt_real(&sock).await, packets);
        let current = state.device_by_id(&device.id).await.unwrap();
        assert_eq!(current.active_scene_name(), Some(label.as_str()));
        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before);
    }

    fn platform_scene_options(options: &[(&str, u32)]) -> Vec<DeviceCapability> {
        let options: Vec<JsonValue> = options
            .iter()
            .map(|(name, param_id)| {
                serde_json::json!({"name": name, "value": {"id": 1, "paramId": param_id}})
            })
            .collect();
        vec![serde_json::from_value(serde_json::json!({
            "type": "devices.capabilities.dynamic_scene",
            "instance": "lightScene",
            "parameters": {"dataType": "ENUM", "options": options},
        }))
        .unwrap()]
    }

    fn offered_scenes(names: &[&str]) -> Vec<SceneCatalogCategory> {
        vec![SceneCatalogCategory {
            name: "All".to_string(),
            scenes: names
                .iter()
                .map(|name| SceneCatalogEntry {
                    name: name.to_string(),
                    icon_urls: vec![],
                    hint: None,
                })
                .collect(),
        }]
    }

    /// revived#60: an H6871's Sunrise is a built-in effect with code 0 (and
    /// Sunset code 1), and plays over LAN. Elsewhere code 0 means no code.
    #[test]
    fn a_built_in_effect_with_code_zero_is_sent_only_when_asked() {
        let mut library = scene_library(&[
            ("Sunrise", &[(1, 0)]),
            ("Sunset", &[(2, 1)]),
            ("Other", &[(3, 0)]),
            ("With Parameter", &[(4, 0)]),
        ]);
        for scene in library.iter_mut().flat_map(|category| &mut category.scenes) {
            for effect in &mut scene.light_effects {
                // Built in: scene type 0 and no parameters
                if scene.scene_name != "Other" {
                    effect.scene_type = 0;
                }
                if scene.scene_name == "With Parameter" {
                    effect.scence_param = "owABBQ==".to_string();
                }
            }
        }
        let code = |name, asked| {
            lan_scene_effect(&library, &[], name, asked).map(|effect| effect.scene_code)
        };

        assert_eq!(code("Sunrise", false), None);
        assert_eq!(code("Sunrise", true), Some(0));
        assert_eq!(code("Sunset", false), Some(1));
        assert_eq!(code("Sunset", true), Some(1));
        // Another scene type, or a parameter, is not a built-in effect
        assert_eq!(code("Other", true), None);
        assert_eq!(code("With Parameter", true), None);
    }

    /// revived#59: what a listener on `scene-applied` receives
    #[test]
    fn the_scene_applied_event_names_the_scene_and_the_way_it_went() {
        assert_eq!(
            scene_applied_event("Sunrise", ScenePath::Lan),
            serde_json::json!({"scene": "Sunrise", "via": "lan"})
        );
        assert_eq!(
            scene_applied_event("Wave", ScenePath::Platform),
            serde_json::json!({"scene": "Wave", "via": "platform"})
        );
    }

    /// Over LAN, an offered name reaches the variant it stands for. The
    /// codes and ids are an H2800's.
    #[test]
    fn lan_scenes_are_picked_by_the_platform_variant() {
        let library = scene_library(&[
            ("Neon City", &[(44189, 33305)]),
            ("Aurora", &[(44199, 33315), (44257, 33373)]),
            ("Sunrise", &[(44100, 0)]),
            // The undoc list names a scene by its first effect, here one
            // that cannot be sent
            ("Late", &[(44400, 0), (44401, 33401)]),
        ]);
        let mut platform = platform_scene_options(&[
            ("Late", 44400),
            ("Neon City", 44189),
            ("Aurora", 44199),
            ("Aurora-A", 44199),
            ("Aurora-B", 44257),
            ("Sunrise", 44100),
        ]);
        // A DIY scene has no paramId, even with a library scene's name
        platform.push(
            serde_json::from_value(serde_json::json!({
                "type": "devices.capabilities.dynamic_scene",
                "instance": "diyScene",
                "parameters": {"dataType": "ENUM", "options": [
                    {"name": "Neon Town", "value": 7}
                ]},
            }))
            .unwrap(),
        );
        let code = |platform: &[DeviceCapability], name| {
            lan_scene_effect(&library, platform, name, false).map(|effect| effect.scene_code)
        };

        assert_eq!(code(&platform, "Neon City"), Some(33305));
        assert_eq!(code(&platform, "Aurora"), Some(33315));
        assert_eq!(code(&platform, "Aurora-A"), Some(33315));
        assert_eq!(code(&platform, "Aurora-B"), Some(33373));
        assert_eq!(code(&platform, "Sunrise"), None);
        assert_eq!(code(&platform, "Late"), Some(33401));
        assert_eq!(code(&platform, "Neon Town"), None);
        assert_eq!(code(&platform, "No Such Scene"), None);
        // With no Platform API data the library names stand
        assert_eq!(code(&[], "Aurora"), Some(33315));
        assert_eq!(code(&[], "Aurora-B"), None);
    }

    /// The codes and ids are an H2800's. Home Assistant offers the Platform
    /// API's names, so a scene the two sources name differently has to be
    /// found by its id.
    #[test]
    fn scene_codes_map_to_the_names_home_assistant_offers() {
        let library = scene_library(&[
            ("Neon City", &[(44189, 33305)]),
            ("Leisure", &[(44193, 33309)]),
            ("Aurora", &[(44199, 33315), (44257, 33373)]),
            ("Tomato Timer", &[(44657, 0)]),
            ("Gone", &[(44300, 33400)]),
        ]);
        let platform = platform_scene_options(&[
            ("Neon Town", 44189),
            ("Aurora-A", 44199),
            ("Aurora-B", 44257),
        ]);
        let offered = offered_scenes(&["Neon Town", "Leisure", "Aurora-A", "Aurora-B"]);

        assert_eq!(
            index_scene_names_by_code(&library, &platform, &offered),
            HashMap::from([
                (33305, "Neon Town".to_string()),
                (33309, "Leisure".to_string()),
                (33315, "Aurora-A".to_string()),
                (33373, "Aurora-B".to_string()),
            ])
        );

        // With no Platform API the library's own names are the ones offered
        let offered = offered_scenes(&["Neon City", "Leisure", "Aurora"]);
        assert_eq!(
            index_scene_names_by_code(&library, &[], &offered),
            HashMap::from([
                (33305, "Neon City".to_string()),
                (33309, "Leisure".to_string()),
                (33315, "Aurora".to_string()),
                (33373, "Aurora".to_string()),
            ])
        );
    }

    #[test]
    fn scene_code_shared_by_two_names_is_left_out() {
        let library = scene_library(&[
            ("Sunrise", &[(1, 500)]),
            ("Sunset", &[(2, 500)]),
            ("Forest", &[(3, 212)]),
            // What a light reports for any scene set through the Platform API
            ("Party", &[(4, 100)]),
        ]);
        let offered = offered_scenes(&["Sunrise", "Sunset", "Forest", "Party"]);
        assert_eq!(
            index_scene_names_by_code(&library, &[], &offered),
            HashMap::from([(212, "Forest".to_string())])
        );
    }

    /// An H2800 reports `aa 05 04 00 00` for "Sunrise"
    #[test]
    fn scene_code_zero_is_named_too() {
        let library = scene_library(&[("Sunrise", &[(1, 0)]), ("Sunset", &[(2, 1)])]);
        let offered = offered_scenes(&["Sunrise", "Sunset"]);
        assert_eq!(
            index_scene_names_by_code(&library, &[], &offered),
            HashMap::from([(0, "Sunrise".to_string()), (1, "Sunset".to_string())])
        );
    }

    fn dynamic_scene_capability(instance: &str) -> DeviceCapability {
        DeviceCapability {
            kind: DeviceCapabilityKind::DynamicScene,
            instance: instance.to_string(),
            parameters: None,
            alarm_type: None,
            event_state: None,
        }
    }

    fn http_device_info(id: &str, instance: &str) -> HttpDeviceInfo {
        HttpDeviceInfo {
            sku: "H6001".to_string(),
            device: id.to_string(),
            device_name: "Test Light".to_string(),
            device_type: DeviceType::Light,
            capabilities: vec![dynamic_scene_capability(instance)],
        }
    }

    #[test]
    fn test_scene_catalog_entry_hint_serde_round_trip() {
        // hint: Some should serialize with "hint" field present
        let entry_with_hint = SceneCatalogEntry {
            name: "Karst Cave".to_string(),
            icon_urls: vec!["https://example.com/icon.png".to_string()],
            hint: Some("Calm green tones".to_string()),
        };
        let json = serde_json::to_string(&entry_with_hint).unwrap();
        assert!(json.contains("\"hint\":\"Calm green tones\""));
        let deserialized: SceneCatalogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.hint, Some("Calm green tones".to_string()));

        // hint: None should omit the "hint" field entirely (skip_serializing_if)
        let entry_no_hint = SceneCatalogEntry {
            name: "Sunset Glow".to_string(),
            icon_urls: vec![],
            hint: None,
        };
        let json = serde_json::to_string(&entry_no_hint).unwrap();
        assert!(!json.contains("hint"));
        // Deserializing JSON without "hint" field should produce None (serde default)
        let deserialized: SceneCatalogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.hint, None);
    }

    #[test]
    fn test_enrich_scene_names_uses_platform_spine_with_undoc_media() {
        // Platform is the authoritative controllable set; undoc supplies icons/hints.
        let mut media = HashMap::new();
        media.insert(
            "aurora".to_string(),
            (
                vec!["https://example.com/aurora.png".to_string()],
                Some("calm".to_string()),
            ),
        );
        // Undoc has a scene the platform does NOT list — it must be dropped.
        media.insert(
            "undoc only".to_string(),
            (vec!["https://example.com/x.png".to_string()], None),
        );

        // Platform lists "Aurora" (matches, case-insensitively via "AURORA") and
        // "Music: Energic" (platform-only, no undoc media).
        let names = vec!["AURORA".to_string(), "Music: Energic".to_string()];
        let scenes = enrich_scene_names(names, &media);

        // Exactly the platform set, in platform order. Undoc-only scene not present.
        assert_eq!(scenes.len(), 2);
        assert_eq!(scenes[0].name, "AURORA");
        assert_eq!(
            scenes[0].icon_urls,
            vec!["https://example.com/aurora.png".to_string()]
        );
        assert_eq!(scenes[0].hint.as_deref(), Some("calm"));

        // Platform-only scene survives (controllable) but carries no thumbnail.
        assert_eq!(scenes[1].name, "Music: Energic");
        assert!(scenes[1].icon_urls.is_empty());
        assert_eq!(scenes[1].hint, None);

        assert!(!scenes
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case("undoc only")));
    }

    #[test]
    fn test_scene_catalog_entry_hint_empty_string_convention() {
        // The convention: empty scenes_hint from API becomes None, non-empty becomes Some.
        // This tests the pattern used in fetch_scene_catalog.
        let empty_hint = "";
        let result: Option<String> = if empty_hint.is_empty() {
            None
        } else {
            Some(empty_hint.to_string())
        };
        assert_eq!(result, None);

        let non_empty_hint = "Gentle pulsing warmth";
        let result: Option<String> = if non_empty_hint.is_empty() {
            None
        } else {
            Some(non_empty_hint.to_string())
        };
        assert_eq!(result, Some("Gentle pulsing warmth".to_string()));
    }

    #[test]
    fn test_sort_and_dedup_scenes() {
        let scenes = vec![
            "Sunset".to_string(),
            "aurora".to_string(),
            "Blaze".to_string(),
            "aurora".to_string(),
            "Sunset".to_string(),
        ];
        let result = sort_and_dedup_scenes(scenes);
        assert_eq!(result, vec!["aurora", "Blaze", "Sunset"]);
    }

    /// wez/govee2mqtt#747
    #[tokio::test]
    async fn a_lamp_that_a_lan_power_command_restarts_is_switched_through_the_cloud() {
        const ID: &str = "H6:0A:6R:ES:TA:RT:00:01";
        let state: StateHandle = Arc::new(State::new());
        let seen = lan_lamp(&state, "H60A6", ID, "1.00.48", 0).await;
        let device = state.device_by_id(ID).await.unwrap();

        // Without an account or API key there is only the LAN
        state.device_power_on(&device, false).await.unwrap();
        assert_eq!(std::mem::take(&mut *seen.lock().unwrap()).len(), 1);

        let (base_url, captured) = spawn_platform_control_mock().await;
        state
            .set_platform_client(GoveeApiClient::new_for_test("test-key", base_url))
            .await;
        state.device_mut("H60A6", ID).await.set_http_device_info(
            serde_json::from_value(serde_json::json!({
                "sku": "H60A6",
                "device": ID,
                "deviceName": "Ceiling",
                "type": "devices.types.light",
                "capabilities": [{
                    "type": "devices.capabilities.on_off",
                    "instance": "powerSwitch",
                    "parameters": {"dataType": "ENUM", "options": [
                        {"name": "on", "value": 1}, {"name": "off", "value": 0}
                    ]}
                }],
            }))
            .unwrap(),
        );
        let device = state.device_by_id(ID).await.unwrap();
        state.device_power_on(&device, false).await.unwrap();
        state.device_light_power_on(&device, false).await.unwrap();
        assert_eq!(captured.lock().await.len(), 2);
        assert_eq!(*seen.lock().unwrap(), []);
        // Everything else still goes over the LAN
        state.device_set_brightness(&device, 40).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// fleshinachair/govee2mqtt-revived#87
    #[tokio::test]
    async fn a_lamp_that_ignores_off_over_the_lan_is_switched_off_through_the_cloud() {
        // What the lamp gets over the LAN, and what the Platform API gets
        async fn switch(
            id: &str,
            missed: std::ops::Range<usize>,
            has_api_key: bool,
            switches: &[bool],
            light_only: bool,
        ) -> (
            Vec<JsonValue>,
            Vec<JsonValue>,
            crate::service::command_check::Tally,
        ) {
            let state: StateHandle = Arc::new(State::new());
            let seen = lan_lamp_missing(&state, "H70A1", id, "1.06.24", missed).await;
            let (base_url, captured) = spawn_platform_control_mock().await;
            if has_api_key {
                state
                    .set_platform_client(GoveeApiClient::new_for_test("test-key", base_url))
                    .await;
            }
            state.device_mut("H70A1", id).await.set_http_device_info(
                serde_json::from_value(serde_json::json!({
                    "sku": "H70A1",
                    "device": id,
                    "deviceName": "Outdoor",
                    "type": "devices.types.light",
                    "capabilities": [{
                        "type": "devices.capabilities.on_off",
                        "instance": "powerSwitch",
                        "parameters": {"dataType": "ENUM", "options": [
                            {"name": "on", "value": 1}, {"name": "off", "value": 0}
                        ]}
                    }],
                }))
                .unwrap(),
            );
            for on in switches {
                let device = state.device_by_id(id).await.unwrap();
                if light_only {
                    state.device_light_power_on(&device, *on).await.unwrap();
                } else {
                    state.device_power_on(&device, *on).await.unwrap();
                }
            }
            let lan = seen
                .lock()
                .unwrap()
                .iter()
                .map(|(_, data)| data["value"].clone())
                .collect();
            let cloud = captured
                .lock()
                .await
                .iter()
                .map(|request| request["payload"]["capability"]["value"].clone())
                .collect();
            let device = state.device_by_id(id).await.unwrap();
            let tally = device.command_checks.tallies().get("power_lan").copied();
            (lan, cloud, tally.unwrap_or_default())
        }

        // They wait for the lamp, so all at once
        let (ignored, light_only, late, on, no_cloud) = tokio::join!(
            switch("H7:0A:1I:GN:OR:ES:00:01", 0..9, true, &[false], false),
            switch("H7:0A:1I:GN:OR:ES:00:02", 0..9, true, &[false], true),
            switch("H7:0A:1I:GN:OR:ES:00:03", 0..2, true, &[false], false),
            switch("H7:0A:1I:GN:OR:ES:00:04", 1..9, true, &[false, true], false),
            switch("H7:0A:1I:GN:OR:ES:00:05", 0..9, false, &[false], false),
        );
        for (lan, cloud, tally) in [ignored, light_only] {
            assert_eq!(lan, [0, 0, 0]);
            assert_eq!(cloud, [0]);
            assert_eq!((tally.followed, tally.not_followed), (0, 1));
        }
        // The third "off" worked
        assert_eq!(late.0, [0, 0, 0]);
        assert!(late.1.is_empty());
        assert_eq!((late.2.followed, late.2.not_followed), (1, 0));
        // "On" is never sent another way
        assert_eq!(on.0, [0, 1, 1, 1]);
        assert!(on.1.is_empty());
        // Without an account or API key it stays as it was
        assert_eq!(no_cloud.0, [0, 0, 0]);
    }

    /// fleshinachair/govee2mqtt-revived#87
    #[tokio::test]
    async fn a_lamp_that_needed_two_offs_is_watched_for_coming_back_on() {
        // How often it came back on, when something else switches it on
        async fn came_back_on(id: &str, missed: usize) -> u32 {
            let state: StateHandle = Arc::new(State::new());
            lan_lamp(&state, "H70A1", id, "1.06.24", missed).await;
            let device = state.device_by_id(id).await.unwrap();
            state.device_power_on(&device, false).await.unwrap();
            let lamp = device.lan_device.clone().unwrap();
            lamp.send_turn(true).await.unwrap();
            // It is asked 1 and 3 seconds later
            sleep(Duration::from_millis(3500)).await;
            let device = state.device_by_id(id).await.unwrap();
            device.off_watch.came_back_on()
        }
        let (repeated, first_time) = tokio::join!(
            came_back_on("H7:0A:1B:AC:KO:N0:00:01", 1),
            came_back_on("H7:0A:1B:AC:KO:N0:00:02", 0),
        );
        assert_eq!(repeated, 1);
        assert_eq!(first_time, 0, "a lamp that obeyed is not asked more often");
    }

    type SeenCommands = Arc<std::sync::Mutex<Vec<(String, JsonValue)>>>;

    /// A lamp on the loopback that is on and answers status queries. It takes
    /// no notice of the first `missed` commands. Returns the commands it got.
    async fn lan_lamp(
        state: &StateHandle,
        sku: &str,
        id: &str,
        firmware: &str,
        missed: usize,
    ) -> SeenCommands {
        lan_lamp_missing(state, sku, id, firmware, 0..missed).await
    }

    /// The same, with the first and last command it takes no notice of
    async fn lan_lamp_missing(
        state: &StateHandle,
        sku: &str,
        id: &str,
        firmware: &str,
        missed: std::ops::Range<usize>,
    ) -> SeenCommands {
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(id, sock.local_addr().unwrap().port());
        let client = LanClient::for_test(crate::lan_api::LanQueryPolicy::default());
        state.set_lan_client(client.clone()).await;
        state.device_mut(sku, id).await.set_lan_device(LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: id.to_string(),
            sku: sku.to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: firmware.to_string(),
        });

        let seen = SeenCommands::default();
        let commands = seen.clone();
        tokio::spawn(async move {
            let mut shows = LanDeviceStatus {
                on: true,
                brightness: 100,
                ..Default::default()
            };
            let mut nth = 0;
            let mut buf = [0u8; 2048];
            while let Ok((len, from)) = sock.recv_from(&mut buf).await {
                let json: JsonValue = serde_json::from_slice(&buf[..len]).unwrap();
                let command = json["msg"]["cmd"].as_str().unwrap().to_string();
                let data = json["msg"]["data"].clone();
                if command == "devStatus" {
                    client.hear_for_test(from.ip(), shows.clone()).await;
                    continue;
                }
                commands
                    .lock()
                    .unwrap()
                    .push((command.clone(), data.clone()));
                nth += 1;
                if missed.contains(&(nth - 1)) {
                    continue;
                }
                match command.as_str() {
                    "turn" => shows.on = data["value"] == 1,
                    "brightness" => shows.brightness = data["value"].as_u64().unwrap() as u8,
                    "colorwc" => {
                        shows.color = serde_json::from_value(data["color"].clone()).unwrap();
                        shows.color_temperature_kelvin =
                            data["colorTemInKelvin"].as_u64().unwrap() as u32;
                    }
                    "ptReal" => {}
                    other => panic!("unexpected {other}"),
                }
            }
        });
        seen
    }

    /// From Home Assistant's switch to what the lamp is sent, and what the
    /// switches show
    #[tokio::test]
    async fn one_light_bar_is_switched_without_the_other() {
        use crate::light_bars::LitBars;
        const ID: &str = "H6:04:6B:AR:S0:00:00:01";
        let state: StateHandle = Arc::new(State::new());
        let seen = lan_lamp(&state, "H6046", ID, "", 0).await;
        let switch = async |instance: &str, command: &str| {
            crate::service::hass::apply_switch_command(command, ID, instance, &state)
                .await
                .unwrap();
            // Bar commands are not answered, so the lamp may read them later
            sleep(Duration::from_millis(50)).await;
            std::mem::take(&mut *seen.lock().unwrap())
        };
        let report = async |bits: u8| {
            let mut lamp = state.device_mut("H6046", ID).await;
            lamp.set_lit_bars(LitBars::from_bits(bits));
        };
        let bars = |bits: u8| {
            let frame = Base64HexBytes::with_bytes(vec![0x33, 0x33, bits]).base64();
            (
                "ptReal".to_string(),
                serde_json::json!({ "command": frame }),
            )
        };
        let turn = |on: u8| ("turn".to_string(), serde_json::json!({ "value": on }));

        // Before the lamp has said which bars are lit: it is on, so both are
        let device = state.device_by_id(ID).await.unwrap();
        state.device_power_on(&device, true).await.unwrap();
        seen.lock().unwrap().clear();
        assert_eq!(switch("leftBar", "OFF").await, [bars(0x10)]);
        report(0x10).await;

        // Commands in a row, before the lamp has confirmed any of them
        assert_eq!(switch("leftBar", "ON").await, [bars(0x11)]);
        assert_eq!(switch("rightBar", "OFF").await, [bars(0x01)]);
        // An older report does not turn the switch back
        report(0x11).await;
        let device = state.device_by_id(ID).await.unwrap();
        assert_eq!(device.requested_toggle("rightBar"), Some(false));

        // The last bar takes the lamp with it, so that the light is off too
        assert_eq!(switch("leftBar", "OFF").await, [turn(0)]);
        // Nothing that was told before counts for a lamp that is off, and the
        // bar comes before the power: otherwise both light up for a moment
        assert_eq!(switch("rightBar", "ON").await, [bars(0x10), turn(1)]);
        report(0x10).await;

        // Switched off and on as a whole, which lights both. The last report
        // is from while it was off.
        let device = state.device_by_id(ID).await.unwrap();
        state.device_power_on(&device, false).await.unwrap();
        report(0x00).await;
        state.device_power_on(&device, true).await.unwrap();
        seen.lock().unwrap().clear();
        assert_eq!(switch("rightBar", "OFF").await, [bars(0x01)]);
    }

    #[tokio::test]
    async fn a_lamp_switched_off_during_a_fade_stays_off() {
        const FADE: &str = r#"{"state":"ON","brightness":10,"transition":3}"#;
        async fn commands_of_a_fade(id: &str, is_woken: bool) -> Vec<String> {
            let state: StateHandle = Arc::new(State::new());
            let seen = lan_lamp(&state, "H6072", id, "", 0).await;
            let device = state.device_by_id(id).await.unwrap();
            let lamp = device.lan_device.as_ref().unwrap();
            // As the Govee app does it, which the bridge is not told about
            let switch_off = || LampCommand::Power(false).send_over_lan(lamp);
            if !is_woken {
                switch_off().await.unwrap();
            }
            from_home_assistant(&state, id, FADE).await;
            if is_woken {
                sleep(Duration::from_millis(1500)).await;
                switch_off().await.unwrap();
                sleep(Duration::from_millis(2500)).await;
            } else {
                sleep(Duration::from_secs(4)).await;
            }
            assert!(!state.is_lan_lamp_on(&device).await.unwrap());
            let seen = seen.lock().unwrap();
            seen.iter().map(|(command, _)| command.clone()).collect()
        }
        let (switched_off, never_on) = tokio::join!(
            commands_of_a_fade("FA:DE:OF:FD:UR:IN:G0:01", true),
            commands_of_a_fade("FA:DE:NE:VE:RO:NE:00:02", false),
        );
        assert_eq!(switched_off, ["brightness", "brightness", "turn"]);
        // One that a brightness does not wake gets all of the steps
        let brightness = ["brightness"; 4];
        assert_eq!(never_on, [&["turn"][..], &brightness[..]].concat());
    }

    /// Something else that switches a light is told from the bridge, a group
    /// and a Tap-to-Run shortcut
    #[tokio::test]
    async fn a_light_that_something_else_switched_is_counted() {
        async fn switched_off(id: &str, by_bridge: impl AsyncFnOnce(&StateHandle)) -> u32 {
            let state: StateHandle = Arc::new(State::new());
            lan_lamp(&state, "H6072", id, "", 0).await;
            let device = state.device_by_id(id).await.unwrap();
            assert_eq!(state.is_lan_lamp_on(&device).await, Some(true));
            by_bridge(&state).await;
            // As the Govee app, or a group or shortcut, does it
            let lamp = device.lan_device.as_ref().unwrap();
            LampCommand::Power(false).send_over_lan(lamp).await.unwrap();
            assert_eq!(state.is_lan_lamp_on(&device).await, Some(false));
            let device = state.device_by_id(id).await.unwrap();
            device.outside_changes.counts().switched_off
        }

        assert_eq!(switched_off("OU:TS:ID:E0:00:01", async |_| ()).await, 1);
        const ID: &str = "OU:TS:ID:E0:00:02";
        let by_command = switched_off(ID, async |state| {
            from_home_assistant(state, ID, r#"{"state":"OFF"}"#).await;
        });
        assert_eq!(by_command.await, 0);
        let by_group = switched_off("OU:TS:ID:E0:00:03", async |state| {
            drop(state.device_mut("SameModeGroup", "1234567").await);
            drop(
                state
                    .resolve_device_for_control_without_poll("1234567")
                    .await,
            );
        });
        assert_eq!(by_group.await, 0);
        let by_shortcut = switched_off("OU:TS:ID:E0:00:04", async |state| {
            let item = serde_json::json!({"name": "Movie", "entries": [], "feasts": []});
            let item = serde_json::from_value(item).unwrap();
            crate::service::one_click::run_one_click(state, &item)
                .await
                .unwrap();
        });
        assert_eq!(by_shortcut.await, 0);
    }

    /// Watching a device must never switch or change it, whatever it shows:
    /// only questions go out, over any route and for every model.
    #[tokio::test]
    async fn a_device_that_is_only_watched_gets_nothing_but_questions() {
        use axum::{Json, Router};
        type Asked = Arc<std::sync::Mutex<Vec<String>>>;

        // Every path is answered, so that none goes unseen
        let asked = Asked::default();
        let paths = asked.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri| async move {
            paths.lock().unwrap().push(uri.path().to_string());
            Json(serde_json::json!({
                "requestId": "test", "code": 200, "msg": "success",
                "payload": {"sku": "H0000", "device": "00:00", "capabilities": [{
                    "type": "devices.capabilities.on_off",
                    "instance": "powerSwitch",
                    "state": {"value": 1},
                }]},
            }))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let api = GoveeApiClient::new_for_test("test-key", url);

        let client = mosquitto_rs::Client::with_id("g2m-only-watched", true).unwrap();
        let (iot, published) = IotClient::recording_for_test(client);
        // Never dropped: destroying a mosquitto client hangs on Windows GNU
        // builds.
        std::mem::forget(iot.clone());

        // Two that are not in the table: fleshinachair/govee2mqtt-revived#87
        // and the TV light of #88
        let mut models: Vec<(String, DeviceType)> = ["H70A1", "H605B"]
            .map(|sku| (sku.to_string(), DeviceType::Light))
            .into();
        models.extend(
            crate::service::quirks::known_quirks()
                .filter(|quirk| !quirk.ble_only)
                .map(|quirk| (quirk.sku.to_string(), quirk.device_type.clone())),
        );
        assert!(models.iter().any(|(sku, _)| sku == "H6062"));

        let long_ago = chrono::Utc::now() - chrono::Duration::hours(1);
        for (number, (sku, device_type)) in models.iter().enumerate() {
            for has_lan in [false, true] {
                let id = format!("WA:TC:HE:D0:{}:{number:06}", u8::from(has_lan));
                let state: StateHandle = Arc::new(State::new());
                state.set_iot_client(iot.clone()).await;
                state.set_platform_client(api.clone()).await;
                let seen = if has_lan {
                    Some(lan_lamp(&state, sku, &id, "", 0).await)
                } else {
                    None
                };
                {
                    let mut device = state.device_mut(sku, &id).await;
                    device.set_undoc_device_info(test_undoc_entry(sku, &id), None);
                    device.set_http_device_info(HttpDeviceInfo {
                        sku: sku.clone(),
                        device: id.clone(),
                        device_name: "Watched".to_string(),
                        device_type: device_type.clone(),
                        capabilities: vec![],
                    });
                }
                // Nothing is known yet, then it is off, and then it is on
                for on in [None, Some(false), Some(true)] {
                    if let Some(on) = on {
                        let mut device = state.device_mut(sku, &id).await;
                        device.set_active_scene(Some("Aurora"));
                        device.set_iot_device_status(LanDeviceStatus {
                            on,
                            brightness: 75,
                            mode: Some(21),
                            ..Default::default()
                        });
                        device.last_iot_device_status_update = Some(long_ago);
                        device.last_http_device_state_update = None;
                        device.last_lan_device_status_update = None;
                        device.last_polled = Some(long_ago);
                    }
                    let device = state.device_by_id(&id).await.unwrap();
                    crate::commands::serve::poll_single_device(&state, &device)
                        .await
                        .unwrap_or_else(|err| panic!("{sku}: {err:#}"));
                }
                if let Some(seen) = seen {
                    assert_eq!(*seen.lock().unwrap(), [], "{sku}");
                }
            }
        }

        // A light that announces a change is asked what it shows, 3 s later
        let state: StateHandle = Arc::new(State::new());
        const ID: &str = "WA:TC:HE:D0:CH:AN:GE:01";
        state.set_iot_client(iot.clone()).await;
        let count = {
            let mut device = state.device_mut("H6062", ID).await;
            device.set_undoc_device_info(test_undoc_entry("H6062", ID), None);
            device.note_mode_change()
        };
        let before = published.lock().unwrap().len();
        state.request_status_after_mode_change(ID, count);
        sleep(MODE_CHANGE_SETTLE + Duration::from_millis(500)).await;

        let published = published.lock().unwrap();
        assert_eq!(published.len(), before + 1);
        assert!(before > models.len(), "only {before} questions");
        for msg in published.iter() {
            let is_question = msg["cmd"] == "status"
                || msg["data"]["command"].as_array().is_some_and(|frames| {
                    // Frames that read begin with aa, the others with 33 or 3a
                    let reads = |frame: &JsonValue| {
                        data_encoding::BASE64
                            .decode(frame.as_str().unwrap().as_bytes())
                            .unwrap()[0]
                            == 0xaa
                    };
                    !frames.is_empty() && frames.iter().all(reads)
                });
            assert!(is_question, "{msg}");
        }
        let asked = asked.lock().unwrap();
        assert!(!asked.is_empty());
        for path in asked.iter() {
            assert_eq!(path, "/router/api/v1/device/state");
        }
    }

    #[tokio::test]
    async fn what_a_lamp_missed_over_the_lan_is_sent_again() {
        const ID: &str = "H6:07:2M:IS:SE:D0:00:01";
        let state: StateHandle = Arc::new(State::new());
        let seen = lan_lamp(&state, "H6072", ID, "", 1).await;
        let device = state.device_by_id(ID).await.unwrap();

        // The first one is lost
        state.device_set_color_rgb(&device, 1, 2, 3).await.unwrap();
        let shown = state
            .device_by_id(ID)
            .await
            .unwrap()
            .device_state()
            .unwrap();
        assert_eq!(shown.color, DeviceColor { r: 1, g: 2, b: 3 });
        let commands = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(commands.len(), 2, "{commands:?}");
        assert_eq!(commands[0], commands[1]);

        // These arrive, and go out once
        state.device_set_brightness(&device, 40).await.unwrap();
        state
            .device_set_color_temperature(&device, 4000)
            .await
            .unwrap();
        state.device_power_on(&device, false).await.unwrap();
        let commands: Vec<String> = seen.lock().unwrap().iter().map(|c| c.0.clone()).collect();
        assert_eq!(commands, ["brightness", "colorwc", "turn"]);
    }

    /// A light that is only reached through the Govee account, and what it is
    /// sent. It has answered a command before.
    async fn account_light(
        state: &StateHandle,
        id: &str,
        repeat_missed: bool,
    ) -> crate::service::iot::Published {
        let client = mosquitto_rs::Client::with_id(&format!("g2m-{id}"), true).unwrap();
        let (iot, published) = IotClient::recording_for_test(client);
        // Never dropped: destroying a mosquitto client hangs on Windows GNU
        // builds.
        std::mem::forget(iot.clone());
        state.set_iot_client(iot).await;
        let mut device = state.device_mut("H6072", id).await;
        device.set_undoc_device_info(test_undoc_entry("H6072", id), None);
        device.set_iot_device_status(LanDeviceStatus {
            on: true,
            brightness: 100,
            ..Default::default()
        });
        device.account_commands = AccountCommands::new(repeat_missed);
        device
            .account_commands
            .sent(id, LampCommand::Power(true), "v_0".to_string(), false);
        device.note_account_report(Some("v_0"), true);
        published
    }

    /// The last message to the light: its command, value and transaction
    fn last_sent(published: &crate::service::iot::Published) -> (String, JsonValue, String) {
        let published = published.lock().unwrap();
        let msg = published.last().expect("a message to the light");
        let text = |key: &str| msg[key].as_str().unwrap().to_string();
        (text("cmd"), msg["data"].clone(), text("transaction"))
    }

    async fn from_home_assistant(state: &StateHandle, id: &str, payload: &str) {
        crate::service::hass::apply_light_command(payload, id, state)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_command_that_the_light_does_not_answer_is_sent_once_more() {
        const ID: &str = "AC:C0:UN:TR:EP:EA:T0:01";
        let state = Arc::new(State::new());
        let published = account_light(&state, ID, true).await;

        for (payload, cmd, value) in [
            (
                r#"{"state":"ON","brightness":20}"#,
                "brightness",
                serde_json::json!({"val": 20}),
            ),
            (r#"{"state":"OFF"}"#, "turn", serde_json::json!({"val": 0})),
        ] {
            published.lock().unwrap().clear();
            from_home_assistant(&state, ID, payload).await;
            let first = last_sent(&published);
            assert_eq!((first.0.as_str(), &first.1), (cmd, &value));

            assert!(!state.settle_account_command(ID, &first.2).await.unwrap());
            assert_eq!(published.lock().unwrap().len(), 2);
            let second = last_sent(&published);
            assert_eq!((&second.0, &second.1), (&first.0, &first.1));
            assert_ne!(second.2, first.2);

            // After that the light is asked what it shows
            assert!(state.settle_account_command(ID, &second.2).await.unwrap());
            assert_eq!(published.lock().unwrap().len(), 2);
        }

        // An answered one is left at that
        from_home_assistant(&state, ID, r#"{"state":"OFF"}"#).await;
        let (_, _, transaction) = last_sent(&published);
        state
            .device_mut("H6072", ID)
            .await
            .note_account_report(Some(&transaction), true);
        assert!(!state
            .settle_account_command(ID, &transaction)
            .await
            .unwrap());
        assert_eq!(published.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn an_unanswered_command_is_left_alone_when_it_is_overtaken_or_the_setting_is_off() {
        const ID: &str = "AC:C0:UN:TR:EP:EA:T0:02";
        let state = Arc::new(State::new());
        let published = account_light(&state, ID, true).await;
        let dim = r#"{"state":"ON","brightness":20}"#;

        from_home_assistant(&state, ID, dim).await;
        let (_, _, transaction) = last_sent(&published);
        // Such as a scene
        drop(state.resolve_device_for_control_without_poll(ID).await);
        assert!(state
            .settle_account_command(ID, &transaction)
            .await
            .unwrap());
        assert_eq!(published.lock().unwrap().len(), 1);

        const OTHER: &str = "AC:C0:UN:TR:EP:EA:T0:03";
        let published = account_light(&state, OTHER, false).await;
        from_home_assistant(&state, OTHER, dim).await;
        let (_, _, transaction) = last_sent(&published);
        assert!(!state
            .settle_account_command(OTHER, &transaction)
            .await
            .unwrap());
        assert_eq!(published.lock().unwrap().len(), 1);
        // But it is counted
        let light = state.device_by_id(OTHER).await.unwrap();
        assert_eq!(light.account_commands.answers().silent, 1);
    }

    /// The LAN may have delivered it and lost only the answer, so the account
    /// gets it once, even where missed commands are repeated
    #[tokio::test]
    async fn a_command_that_the_lan_did_not_answer_goes_to_the_account_once() {
        const ID: &str = "AC:C0:UN:TR:EP:EA:T0:05";
        let state = Arc::new(State::new());
        let published = account_light(&state, ID, true).await;
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        crate::lan_api::set_test_cmd_port(ID, sock.local_addr().unwrap().port());
        state
            .set_lan_client(LanClient::for_test(crate::lan_api::LanQueryPolicy {
                attempts: 2,
                initial_backoff: Duration::from_millis(20),
            }))
            .await;
        state
            .device_mut("H6072", ID)
            .await
            .set_lan_device(LanDevice {
                sku: "H6072".to_string(),
                ip: "127.0.0.1".parse().unwrap(),
                ..test_lan_device(ID)
            });

        for (payload, cmd) in [
            (r#"{"state":"ON","brightness":20}"#, "brightness"),
            (r#"{"state":"OFF"}"#, "turn"),
        ] {
            published.lock().unwrap().clear();
            from_home_assistant(&state, ID, payload).await;
            let (sent, _, transaction) = last_sent(&published);
            assert_eq!(sent, cmd);
            state
                .settle_account_command(ID, &transaction)
                .await
                .unwrap();
            assert_eq!(published.lock().unwrap().len(), 1, "{cmd}");
        }
    }

    /// From Home Assistant's command to what is shown after a poll that still
    /// has the old value. fleshinachair/govee2mqtt-revived#85
    #[tokio::test]
    async fn a_scene_started_on_a_dark_light_outlives_a_late_poll() {
        use axum::{routing::post, Json, Router};
        const ID: &str = "SC:EN:EL:AT:EP:OL:L0:01";

        let app = Router::new()
            .route(
                "/router/api/v1/device/control",
                post(|Json(body): Json<JsonValue>| async move {
                    let mut capability = body["payload"]["capability"].clone();
                    capability["state"] = serde_json::json!({"status": "success"});
                    Json(serde_json::json!({
                        "requestId": "test", "code": 200, "msg": "success",
                        "capability": capability,
                    }))
                }),
            )
            .route(
                "/router/api/v1/device/state",
                post(|| async {
                    Json(serde_json::json!({
                        "requestId": "test", "code": 200, "msg": "success",
                        "payload": {"sku": "H6602", "device": ID, "capabilities": [{
                            "type": "devices.capabilities.on_off",
                            "instance": "powerSwitch",
                            "state": {"value": 0},
                        }]},
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let state = Arc::new(State::new());
        state
            .set_platform_client(GoveeApiClient::new_for_test("test-key", url))
            .await;
        state.device_mut("H6602", ID).await.set_http_device_info(
            serde_json::from_value(serde_json::json!({
                "sku": "H6602",
                "device": ID,
                "deviceName": "Sync box",
                "type": "devices.types.light",
                "capabilities": [{
                    "type": "devices.capabilities.on_off",
                    "instance": "powerSwitch",
                    "parameters": {"dataType": "ENUM", "options": [
                        {"name": "on", "value": 1}, {"name": "off", "value": 0}
                    ]}
                }, {
                    "type": "devices.capabilities.mode",
                    "instance": "lightScene",
                    "parameters": {"dataType": "ENUM", "options": [
                        {"name": "Aurora", "value": 7}
                    ]}
                }],
            }))
            .unwrap(),
        );
        let shown_after_poll = || async {
            let device = state.device_by_id(ID).await.unwrap();
            state.poll_platform_api(&device).await.unwrap();
            let device = state.device_by_id(ID).await.unwrap();
            let shown = device.device_state().unwrap();
            (shown.on, shown.scene, device.awaits_scene_power())
        };
        assert_eq!(shown_after_poll().await, (false, None, false));

        from_home_assistant(&state, ID, r#"{"state":"ON","effect":"Aurora"}"#).await;
        assert_eq!(
            shown_after_poll().await,
            (true, Some("Aurora".to_string()), true)
        );

        from_home_assistant(&state, ID, r#"{"state":"OFF"}"#).await;
        assert_eq!(shown_after_poll().await, (false, None, false));
    }

    #[tokio::test]
    async fn a_light_that_goes_on_missing_commands_is_controlled_with_the_api_key() {
        const ID: &str = "AC:C0:UN:TR:EP:EA:T0:04";
        let state = Arc::new(State::new());
        let published = account_light(&state, ID, true).await;
        let (base_url, captured) = spawn_platform_control_mock().await;
        state
            .set_platform_client(GoveeApiClient::new_for_test("test-key", base_url))
            .await;
        {
            let mut device = state.device_mut("H6072", ID).await;
            device.set_http_device_info(
                serde_json::from_value(serde_json::json!({
                    "sku": "H6072",
                    "device": ID,
                    "deviceName": "Floor lamp",
                    "type": "devices.types.light",
                    "capabilities": [{
                        "type": "devices.capabilities.on_off",
                        "instance": "powerSwitch",
                        "parameters": {"dataType": "ENUM", "options": [
                            {"name": "on", "value": 1}, {"name": "off", "value": 0}
                        ]}
                    }],
                }))
                .unwrap(),
            );
        }
        from_home_assistant(&state, ID, r#"{"state":"OFF"}"#).await;
        assert_eq!(published.lock().unwrap().len(), 1);
        assert_eq!(captured.lock().await.len(), 0);

        state
            .device_mut("H6072", ID)
            .await
            .account_commands
            .missed(3, Default::default(), true, Instant::now())
            .expect("it changes to the API key");
        from_home_assistant(&state, ID, r#"{"state":"OFF"}"#).await;
        assert_eq!(published.lock().unwrap().len(), 1);
        assert_eq!(captured.lock().await.len(), 1);
    }

    #[test]
    fn test_sort_and_dedup_scenes_empty() {
        let result = sort_and_dedup_scenes(vec![]);
        assert!(result.is_empty());
    }

    #[test]
    fn test_sort_and_dedup_scenes_case_insensitive_order() {
        // Verify case-insensitive sorting keeps correct order
        let scenes = vec!["Zelda".to_string(), "alpha".to_string(), "Beta".to_string()];
        let result = sort_and_dedup_scenes(scenes);
        assert_eq!(result, vec!["alpha", "Beta", "Zelda"]);
    }

    #[test]
    fn test_scene_catalog_category_serde_round_trip() {
        let category = SceneCatalogCategory {
            name: "Nature".to_string(),
            scenes: vec![
                SceneCatalogEntry {
                    name: "Forest".to_string(),
                    icon_urls: vec!["https://example.com/forest.png".to_string()],
                    hint: Some("Deep greens".to_string()),
                },
                SceneCatalogEntry {
                    name: "Ocean".to_string(),
                    icon_urls: vec![],
                    hint: None,
                },
            ],
        };
        let json = serde_json::to_string(&category).unwrap();
        let deserialized: SceneCatalogCategory = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "Nature");
        assert_eq!(deserialized.scenes.len(), 2);
        assert_eq!(deserialized.scenes[0].hint, Some("Deep greens".to_string()));
        assert_eq!(deserialized.scenes[1].hint, None);
    }

    #[tokio::test]
    async fn commands_leave_a_disconnected_iot_client_for_the_platform_api() {
        use std::sync::atomic::Ordering;

        // Never dropped: destroying a mosquitto client hangs on Windows GNU
        // builds.
        let state = std::mem::ManuallyDrop::new(State::new());
        let client = mosquitto_rs::Client::with_id("g2m-fallback-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        state.set_iot_client(iot).await;

        let mut device = Device::new("H6072", "AA:BB:CC:DD:EE:FF:11:22");
        device.http_device_info = Some(crate::platform_api::HttpDeviceInfo {
            sku: device.sku.clone(),
            device: device.id.clone(),
            device_name: "Test Light".to_string(),
            device_type: crate::platform_api::DeviceType::Light,
            capabilities: vec![],
        });

        connected.store(false, Ordering::Relaxed);
        assert!(
            state.iot_for_command(&device).await.is_some(),
            "with no other way to reach the device, IoT is still tried"
        );

        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new("key"))
            .await;
        assert!(state.iot_for_command(&device).await.is_none());

        connected.store(true, Ordering::Relaxed);
        assert!(state.iot_for_command(&device).await.is_some());
    }

    #[tokio::test]
    async fn test_state_temperature_scale_default() {
        let state = State::new();
        let scale = state.get_temperature_scale().await;
        // Default should be Celsius
        assert!(matches!(scale, TemperatureScale::Celsius));
    }

    #[tokio::test]
    async fn test_state_temperature_scale_round_trip() {
        let state = State::new();
        state
            .set_temperature_scale(TemperatureScale::Fahrenheit)
            .await;
        let scale = state.get_temperature_scale().await;
        assert!(matches!(scale, TemperatureScale::Fahrenheit));
    }

    #[tokio::test]
    async fn test_state_hass_disco_prefix_default_empty() {
        let state = State::new();
        let prefix = state.get_hass_disco_prefix().await;
        assert_eq!(prefix, "");
    }

    #[tokio::test]
    async fn test_state_hass_disco_prefix_round_trip() {
        let state = State::new();
        state
            .set_hass_disco_prefix("homeassistant".to_string())
            .await;
        let prefix = state.get_hass_disco_prefix().await;
        assert_eq!(prefix, "homeassistant");
    }

    #[tokio::test]
    async fn test_state_device_mut_creates_device() {
        let state = State::new();
        {
            let _device = state.device_mut("H6001", "AA:BB:CC:DD:EE:FF").await;
        }
        let devices = state.devices().await;
        assert_eq!(devices.len(), 1);
    }

    #[tokio::test]
    async fn test_state_devices_empty_by_default() {
        let state = State::new();
        let devices = state.devices().await;
        assert!(devices.is_empty());
    }

    #[tokio::test]
    async fn local_device_updates_share_the_control_semaphore() {
        let state = State::new();
        let device = Device::new("H607C", "AA:BB:CC:DD:EE:FF");
        let first = state
            .acquire_device_update_permit(&device)
            .await
            .expect("first update permit");

        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                state.acquire_device_update_permit(&device)
            )
            .await
            .is_err(),
            "a second update for the same device must wait"
        );

        drop(first);
        let _second = tokio::time::timeout(
            Duration::from_secs(1),
            state.acquire_device_update_permit(&device),
        )
        .await
        .expect("the next update must proceed after release")
        .expect("second update permit");
    }

    #[tokio::test]
    async fn test_scene_catalog_reads_canonical_cache_for_stale_clone() {
        let state = State::new();
        let stale_clone = Device::new("H6001", "AA:BB:CC:DD:EE:FF");
        {
            let mut canonical = state.device_mut("H6001", "AA:BB:CC:DD:EE:FF").await;
            canonical.set_scene_catalog(test_scene_catalog_cache(None, "Aurora"));
        }

        let catalog = state
            .device_list_scenes_categorized(&stale_clone)
            .await
            .unwrap();

        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].scenes[0].name, "Aurora");
    }

    fn mixed_scene_catalog() -> SceneCatalogCache {
        SceneCatalogCache {
            platform_signature: None,
            categories: serde_json::from_value(serde_json::json!([
                {"name": "Nature", "scenes": [
                    {"name": "", "icon_urls": [], "hint": "not executable"},
                    {"name": "None", "icon_urls": ["https://example.com/scene.png"],
                     "hint": "scene metadata"}
                ]},
                {"name": "Empty", "scenes": [{"name": "", "icon_urls": []}]},
                {"name": "Exact names", "scenes": [
                    {"name": " AURORA ", "icon_urls": ["https://example.com/scene.png"],
                     "hint": "scene metadata"}
                ]},
                {"name": "Already empty", "scenes": []}
            ]))
            .unwrap(),
        }
    }

    fn assert_executable_scene_catalog(catalog: &[SceneCatalogCategory]) {
        assert_eq!(
            serde_json::to_value(catalog).unwrap(),
            serde_json::json!([
                {"name": "Nature", "scenes": [
                    {"name": "None", "icon_urls": ["https://example.com/scene.png"],
                     "hint": "scene metadata"}
                ]},
                {"name": "Exact names", "scenes": [
                    {"name": " AURORA ", "icon_urls": ["https://example.com/scene.png"],
                     "hint": "scene metadata"}
                ]}
            ]),
            "remove empty entries/categories without losing names, order, grouping or media"
        );
    }

    #[test]
    fn only_the_speeds_of_a_ceiling_fan_are_taken_for_speeds() {
        let info: HttpDeviceInfo = crate::platform_api::from_json(include_str!(
            "../../test-data/h1310_platform_metadata.json"
        ))
        .unwrap();
        let mut fan = Device::new("H1310", "AA:BB");
        assert_eq!(fan_speed_called(&fan, "Speed 1"), None, "nothing is listed");

        fan.http_device_info = Some(info.clone());
        assert_eq!(
            fan_speed_called(&fan, "Speed 6").as_deref(),
            Some("Speed 6")
        );
        assert_eq!(
            fan_speed_called(&fan, "speed 1").as_deref(),
            Some("Speed 1")
        );
        for effect in ["Aurora", "Speed 7"] {
            assert_eq!(fan_speed_called(&fan, effect), None);
        }

        let mut lamp = Device::new("H6072", "AA:BB");
        lamp.http_device_info = Some(info);
        assert_eq!(fan_speed_called(&lamp, "Speed 1"), None);
    }

    fn undoc_scene(name: &str, code: u16) -> crate::undoc_api::LightEffectScene {
        serde_json::from_value(serde_json::json!({
            "sceneId": 1, "sceneName": name, "analyticName": "fixture",
            "iconUrls": ["https://example.com/scene.png"],
            "sceneType": 0, "sceneCode": 0, "scenceCategoryId": 1,
            "popUpPrompt": 0, "scenesHint": "scene metadata", "rule": null,
            "voiceUrl": "", "createTime": 0,
            "lightEffects": [{
                "scenceParamId": 1, "scenceName": name, "scenceParam": "",
                "sceneCode": code, "specialEffect": [], "cmdVersion": null,
                "sceneType": 0, "diyEffectCode": [], "diyEffectStr": "",
                "rules": [], "speedInfo": null
            }]
        }))
        .unwrap()
    }

    async fn state_with_scene_fixture(fixture: &SceneCatalogFixture) -> (State, Device) {
        let state = State::new();
        state.set_platform_client(fixture.client.clone()).await;
        let device = {
            let mut device = state
                .device_mut(&fixture.info.sku, &fixture.info.device)
                .await;
            device.set_http_device_info(fixture.info.clone());
            device.clone()
        };
        (state, device)
    }

    #[tokio::test]
    async fn regression_scene_catalog_cache_hit_filters_empty_names_and_keeps_metadata() {
        let state = State::new();
        let stale = Device::new("TEST-CATALOG", "cached-scene-fixture");
        state
            .device_mut(&stale.sku, &stale.id)
            .await
            .set_scene_catalog(mixed_scene_catalog());

        let catalog = state.device_list_scenes_categorized(&stale).await.unwrap();
        assert_executable_scene_catalog(&catalog);
        assert_eq!(
            state.device_list_scenes(&stale).await.unwrap(),
            vec![" AURORA ", "None"]
        );
    }

    #[tokio::test]
    async fn regression_scene_catalog_empty_only_cache_returns_no_categories_or_names() {
        let state = State::new();
        let device = Device::new("TEST-CATALOG", "empty-cache-fixture");
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_scene_catalog(test_scene_catalog_cache(None, ""));

        assert!(state
            .device_list_scenes_categorized(&device)
            .await
            .unwrap()
            .is_empty());
        assert!(state.device_list_scenes(&device).await.unwrap().is_empty());
        assert!(
            state
                .device_by_id(&device.id)
                .await
                .unwrap()
                .scene_catalog_cache()
                .is_some(),
            "normalization must not invalidate an existing cache"
        );
    }

    #[tokio::test]
    async fn regression_scene_catalog_refresh_error_filters_cached_fallback() {
        let fixture = SceneCatalogFixture::new(&[], vec![]).await;
        fixture.fail_platform_refresh().await;
        let (state, device) = state_with_scene_fixture(&fixture).await;
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_scene_catalog(mixed_scene_catalog());

        let catalog = state.device_list_scenes_categorized(&device).await.unwrap();
        assert_executable_scene_catalog(&catalog);
        let canonical = state.device_by_id(&device.id).await.unwrap();
        assert_eq!(
            canonical.scene_catalog_cache().unwrap().platform_signature,
            None,
            "a failed refresh must not adopt a successful-refresh signature"
        );
    }

    #[tokio::test]
    async fn scenes_without_their_diy_list_are_offered_until_it_is_back() {
        let fixture = SceneCatalogFixture::new(&[], vec![]).await;
        let (state, device) = state_with_scene_fixture(&fixture).await;
        let scenes = || async { state.device_list_scenes(&device).await.unwrap() };

        fixture.answer("scene-list", Some(&["Bonfire"])).await;
        fixture.answer("scene-list-diy", None).await;
        assert_eq!(scenes().await, ["Bonfire"]);
        assert!(state.lacks_scenes(&device.id).await);

        // No restart is needed once Govee sends it again
        fixture.answer("scene-list-diy", Some(&["Mine"])).await;
        assert_eq!(scenes().await, ["Bonfire", "Mine"]);
        assert!(!state.lacks_scenes(&device.id).await);

        // Changed metadata makes the bridge read the lists again. If one fails
        // then, the whole catalog stays.
        fixture.answer("scene-list-diy", None).await;
        let mut info = fixture.info.clone();
        let mut snapshot = info.capabilities[0].clone();
        snapshot.instance = "snapshot".to_string();
        info.capabilities.push(snapshot);
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_http_device_info(info);
        for _ in 0..2 {
            assert_eq!(scenes().await, ["Bonfire", "Mine"]);
            assert!(state.lacks_scenes(&device.id).await);
        }

        fixture.answer("scene-list-diy", Some(&["Yours"])).await;
        assert_eq!(scenes().await, ["Bonfire", "Yours"]);
        assert!(!state.lacks_scenes(&device.id).await);
    }

    #[tokio::test]
    async fn regression_scene_catalog_undoc_filters_empty_and_keeps_grouping_and_media() {
        let mut undoc: Vec<_> = mixed_scene_catalog()
            .categories
            .into_iter()
            .enumerate()
            .map(|(index, category)| crate::undoc_api::LightEffectCategory {
                category_id: index as u32,
                category_name: category.name,
                scenes: category
                    .scenes
                    .into_iter()
                    .map(|scene| undoc_scene(&scene.name, 1))
                    .collect(),
            })
            .collect();
        undoc[0].scenes.push(undoc_scene("Zero code", 0));
        let fixture = SceneCatalogFixture::new(&[], undoc).await;
        let state = State::new();
        let device = Device::new(&fixture.info.sku, &fixture.info.device);

        let catalog = state.device_list_scenes_categorized(&device).await.unwrap();
        assert_executable_scene_catalog(&catalog);
        let canonical = state.device_by_id(&device.id).await.unwrap();
        assert_executable_scene_catalog(&canonical.scene_catalog_cache().unwrap().categories);
    }

    #[tokio::test]
    async fn regression_scene_catalog_platform_fetch_filters_empty_and_keeps_media() {
        let fixture = SceneCatalogFixture::new(
            &["", "AURORA", "None"],
            vec![crate::undoc_api::LightEffectCategory {
                category_id: 1,
                category_name: "Nature".to_string(),
                scenes: vec![undoc_scene("", 1), undoc_scene("aurora", 1)],
            }],
        )
        .await;
        let (state, device) = state_with_scene_fixture(&fixture).await;

        let catalog = state.device_list_scenes_categorized(&device).await.unwrap();
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].name, "All");
        let names: Vec<_> = catalog[0].scenes.iter().map(|s| s.name.as_str()).collect();
        // The undoc API also contributes a lowercase name via get_scene_caps;
        // preserve that existing exact-name deduplication behavior.
        assert_eq!(names, vec!["AURORA", "aurora", "None"]);
        for scene in &catalog[0].scenes[..2] {
            assert_eq!(scene.icon_urls, vec!["https://example.com/scene.png"]);
            assert_eq!(scene.hint.as_deref(), Some("scene metadata"));
        }
        assert!(catalog[0].scenes[2].icon_urls.is_empty());
        assert_eq!(catalog[0].scenes[2].hint, None);
        let canonical = state.device_by_id(&device.id).await.unwrap();
        assert_eq!(
            serde_json::to_value(&canonical.scene_catalog_cache().unwrap().categories).unwrap(),
            serde_json::to_value(&catalog).unwrap(),
            "freshly stored catalogs must already be executable"
        );
    }

    #[tokio::test]
    async fn regression_scene_catalog_empty_platform_result_stays_uncached_and_recovers() {
        let fixture = SceneCatalogFixture::new(&[""], vec![]).await;
        let (state, device) = state_with_scene_fixture(&fixture).await;

        assert!(state
            .device_list_scenes_categorized(&device)
            .await
            .unwrap()
            .is_empty());
        assert!(state
            .device_by_id(&device.id)
            .await
            .unwrap()
            .scene_catalog_cache()
            .is_none());

        let mut info = fixture.info.clone();
        if let Some(crate::platform_api::DeviceParameters::Enum { options }) =
            &mut info.capabilities[0].parameters
        {
            options[0].name = "Aurora".to_string();
        }
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_http_device_info(info);
        assert_eq!(
            state.device_list_scenes(&device).await.unwrap(),
            vec!["Aurora"]
        );
    }

    #[tokio::test]
    async fn regression_scene_catalog_empty_refresh_preserves_cache_and_adopts_signature() {
        let fixture = SceneCatalogFixture::new(&[""], vec![]).await;
        let (state, device) = state_with_scene_fixture(&fixture).await;
        state
            .device_mut(&device.sku, &device.id)
            .await
            .set_scene_catalog(mixed_scene_catalog());

        let catalog = state.device_list_scenes_categorized(&device).await.unwrap();
        assert_executable_scene_catalog(&catalog);
        let canonical = state.device_by_id(&device.id).await.unwrap();
        let cached = canonical.scene_catalog_cache().unwrap();
        assert_executable_scene_catalog(&cached.categories);
        assert_eq!(cached.platform_signature, scene_platform_signature(&device));
        assert!(!state.should_refresh_scene_catalog(&canonical, cached).await);
    }

    #[tokio::test]
    async fn regression_scene_catalog_empty_undoc_result_stays_uncached() {
        let fixture = SceneCatalogFixture::new(
            &[],
            vec![crate::undoc_api::LightEffectCategory {
                category_id: 1,
                category_name: "Empty".to_string(),
                scenes: vec![undoc_scene("", 1), undoc_scene("Zero code", 0)],
            }],
        )
        .await;
        let state = State::new();
        let device = Device::new(&fixture.info.sku, &fixture.info.device);
        drop(state.device_mut(&device.sku, &device.id).await);

        assert!(state
            .device_list_scenes_categorized(&device)
            .await
            .unwrap()
            .is_empty());
        assert!(state
            .device_by_id(&device.id)
            .await
            .unwrap()
            .scene_catalog_cache()
            .is_none());
    }

    #[tokio::test]
    async fn test_clear_scene_catalogs_drops_cached_catalog() {
        let state = State::new();
        {
            let mut canonical = state.device_mut("H6001", "AA:BB:CC:DD:EE:FF").await;
            canonical.set_scene_catalog(test_scene_catalog_cache(None, "Aurora"));
        }
        assert!(state
            .device_by_id("AA:BB:CC:DD:EE:FF")
            .await
            .unwrap()
            .scene_catalog_cache()
            .is_some());

        state.clear_scene_catalogs().await;

        assert!(state
            .device_by_id("AA:BB:CC:DD:EE:FF")
            .await
            .unwrap()
            .scene_catalog_cache()
            .is_none());
    }

    #[tokio::test]
    async fn test_scene_catalog_refreshes_when_platform_metadata_arrives() {
        let state = State::new();
        state
            .set_platform_client(GoveeApiClient::new("test-key"))
            .await;

        let mut device = Device::new("H6001", "AA:BB:CC:DD:EE:FF");
        device.http_device_info = Some(http_device_info(&device.id, "lightScene"));
        let stale_undoc_cache = test_scene_catalog_cache(None, "Fallback");

        assert!(
            state
                .should_refresh_scene_catalog(&device, &stale_undoc_cache)
                .await
        );

        let current_cache = SceneCatalogCache {
            platform_signature: scene_platform_signature(&device),
            ..stale_undoc_cache
        };

        assert!(
            !state
                .should_refresh_scene_catalog(&device, &current_cache)
                .await
        );
    }

    /// Drives `device_set_scene` end to end against the capture server and
    /// reads the sensitivity back off the wire.
    ///
    /// The two tests that lived here re-implemented the `match` inside
    /// `device_set_scene` in the test body, so they passed no matter what the
    /// production code did. A test that cannot fail is worse than no test.
    ///
    /// What it guards: the `Device` a control command holds is a clone taken by
    /// `resolve_device_for_control` *before* it acquires the per-device permit,
    /// so a slider write landing while the command queues is absent from it.
    #[tokio::test]
    async fn device_set_scene_sends_the_freshly_stored_sensitivity() {
        use crate::platform_api::test::{capture_server, live_path_guard, music_device};

        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();

        let info = music_device();
        let state: StateHandle = Arc::new(State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;

        {
            let mut d = state.device_mut(&info.sku, &info.device).await;
            d.set_http_device_info(info.clone());
        }
        let snapshot = state
            .device_by_id(&info.device)
            .await
            .expect("device is in the map");

        // The slider write lands AFTER the caller took its snapshot.
        {
            let mut d = state.device_mut(&info.sku, &info.device).await;
            d.set_music_sensitivity(42);
        }
        assert_eq!(
            snapshot.music_sensitivity(),
            crate::platform_api::DEFAULT_MUSIC_SENSITIVITY,
            "the snapshot must still hold the stale value"
        );

        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        state
            .device_set_scene(&snapshot, "Music: Rhythm")
            .await
            .expect("device_set_scene succeeds against the capture server");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before + 1, "exactly one request");
        assert_eq!(
            sent[before]["payload"]["capability"]["value"]["sensitivity"], 42,
            "device_set_scene must re-read the preference, not trust its stale snapshot"
        );
    }

    #[tokio::test]
    async fn device_set_scene_uses_snapshot_sensitivity_if_device_left_state() {
        use crate::platform_api::test::{capture_server, live_path_guard, music_device};

        let _serialized = live_path_guard();
        let (base_url, captured) = capture_server();
        let info = music_device();
        let state: StateHandle = Arc::new(State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;

        let mut snapshot = Device::new(&info.sku, &info.device);
        snapshot.set_http_device_info(info);
        snapshot.set_music_sensitivity(7);
        assert!(state.device_by_id(&snapshot.id).await.is_none());

        let before = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
        state
            .device_set_scene(&snapshot, "Music: Rhythm")
            .await
            .expect("a detached snapshot still carries enough data for the request");

        let sent = captured.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(sent.len(), before + 1, "exactly one request");
        assert_eq!(
            sent[before]["payload"]["capability"]["value"]["sensitivity"], 7,
            "the fallback must use the caller's snapshot"
        );
    }

    async fn recv_lan_pt_real(sock: &tokio::net::UdpSocket) -> Vec<String> {
        let mut buf = [0u8; 2048];
        let (len, _) =
            tokio::time::timeout(std::time::Duration::from_secs(2), sock.recv_from(&mut buf))
                .await
                .expect("timed out waiting for LAN ptReal UDP packet")
                .expect("recv_from failed");
        let json: serde_json::Value =
            serde_json::from_slice(&buf[..len]).expect("valid JSON LAN payload");
        assert_eq!(json["msg"]["cmd"], "ptReal");
        serde_json::from_value(json["msg"]["data"]["command"].clone())
            .expect("ptReal command array")
    }

    #[tokio::test]
    async fn h2800_and_h706_lan_segment_and_zone_routing_over_udp() {
        const H2800_ID: &str = "H2:80:00:TE:ST:00:00:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        let port = sock.local_addr().unwrap().port();
        crate::lan_api::set_test_cmd_port(H2800_ID, port);

        let state: StateHandle = Arc::new(State::new());
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: H2800_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
        }
        let device = state.device_by_id(H2800_ID).await.unwrap();

        // Segment RGB (seg 0, #123456) -> RGBIC bitmask at bytes 12..=13
        state
            .device_set_segment_rgb(&device, 0, 0x12, 0x34, 0x56)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            crate::ble::encode_segment_rgb(
                crate::ble::SegmentRgbLayout::Rgbic,
                &[0],
                0x12,
                0x34,
                0x56,
            )
            .unwrap()
            .base64()
        );

        // Segment brightness 42% (seg 0)
        state
            .device_set_segment_brightness(&device, 0, 42)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            crate::ble::encode_segment_brightness(&[0], 42)
                .unwrap()
                .base64()
        );

        // Segment brightness 0% -> RGBIC RGB (0,0,0) with bitmask at bytes 12..=13
        state
            .device_set_segment_brightness(&device, 8, 0)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            crate::ble::encode_segment_rgb(crate::ble::SegmentRgbLayout::Rgbic, &[8], 0, 0, 0)
                .unwrap()
                .base64()
        );

        // Zone toggle: deskLightToggle ON -> 33 36 02 01, leaving other zones None
        state
            .device_set_element_toggle(&device, "deskLightToggle", true)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &SetElementToggle {
                    element: crate::ble::ZoneToggle::Desk.element_index(),
                    on: true,
                }
            )
            .unwrap()
            .base64()
        );
        let updated = state.device_by_id(H2800_ID).await.unwrap();
        assert_eq!(
            updated.zone_state,
            crate::service::device::ZoneState {
                ambient: None,
                wall_wash: None,
                desk: Some(true),
            }
        );

        // Gradient toggle ON -> 33 a3 01
        state
            .device_set_gradient_toggle(&device, true)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku("H2800", &crate::ble::SetGradientToggle { on: true })
                .unwrap()
                .base64()
        );
        assert_eq!(
            state.device_by_id(H2800_ID).await.unwrap().gradient_state,
            Some(true)
        );

        // H2800 must not match H1270's mainLightToggle element index.
        assert!(state
            .device_set_element_toggle(&device, "mainLightToggle", true)
            .await
            .is_err());

        // Regression check: H706 GroupMaskPtReal must still route group 0..15
        // colour and brightness through its group frames, never Hexa/Rgbic frames.
        const H706_ID: &str = "H7:06:00:GR:OU:P0:00:01";
        let h706_sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket for H706");
        crate::lan_api::set_test_cmd_port(H706_ID, h706_sock.local_addr().unwrap().port());
        let mut h706 = Device::new("H706A", H706_ID);
        h706.set_lan_device(crate::lan_api::LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: H706_ID.to_string(),
            sku: "H706A".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });
        state
            .device_set_segment_rgb(&h706, 2, 0xaa, 0xbb, 0xcc)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&h706_sock).await,
            crate::ble::encode_group_rgb(&[2], 0xaa, 0xbb, 0xcc)
                .unwrap()
                .base64()
        );
        state
            .device_set_segment_brightness(&h706, 2, 0)
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&h706_sock).await,
            crate::ble::encode_group_brightness(&[2], 0)
                .unwrap()
                .base64()
        );

        // Without LAN, IoT, or Platform API, commands fail cleanly.
        let offline = Device::new("H2800", "H2:80:00:OF:FL:IN:E0:01");
        assert!(state
            .device_set_segment_rgb(&offline, 0, 255, 0, 0)
            .await
            .is_err());
        assert!(state
            .device_set_element_toggle(&offline, "ambientLightToggle", true)
            .await
            .is_err());
        assert!(state
            .device_set_gradient_toggle(&offline, false)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn h2800_hardware_settings_route_over_lan_and_preserve_radar_schedule() {
        const H2800_ID: &str = "H2:80:00:SE:TT:IN:GS:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        let port = sock.local_addr().unwrap().port();
        crate::lan_api::set_test_cmd_port(H2800_ID, port);

        let state: StateHandle = Arc::new(State::new());
        let custom_schedule = crate::ble::H2800RadarConfig {
            enabled: false,
            start_hour: 8,
            start_minute: 30,
            duration_hours: 10,
            duration_minutes: 15,
            days_mask: 0x9f,
            distance_code: crate::ble::H2800RadarConfig::DISTANCE_80CM,
            delay_seconds: 15,
            ..crate::ble::H2800RadarConfig::default()
        };
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: H2800_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            d.set_radar_config_from_iot(custom_schedule);
        }
        let device = state.device_by_id(H2800_ID).await.unwrap();

        // Power-Off Memory -> Stay Off (2)
        state.device_set_power_memory(&device, 2).await.unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku("H2800", &crate::ble::SetPowerMemory { mode: 2 })
                .unwrap()
                .base64()
        );
        assert_eq!(
            state
                .device_by_id(H2800_ID)
                .await
                .unwrap()
                .hardware_settings
                .power_memory,
            Some(2)
        );
        assert!(state.device_set_power_memory(&device, 3).await.is_err());

        // Ambient Brightness Preference -> 65
        state.device_set_brightness_pref(&device, 65).await.unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku("H2800", &crate::ble::SetBrightnessPref { pref: 65 })
                .unwrap()
                .base64()
        );
        assert_eq!(
            state
                .device_by_id(H2800_ID)
                .await
                .unwrap()
                .hardware_settings
                .brightness_pref,
            Some(65)
        );

        // One-Tap Adjust -> 33 4b 03 01
        state.device_trigger_onetap_adjust(&device).await.unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku("H2800", &crate::ble::TriggerOneTapAdjust {})
                .unwrap()
                .base64()
        );

        // Button Indicator -> OFF preserves schedule tail bytes from IoT readback
        let indicator_tail = [0, 0, 0, 0, 0x17, 0x3b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_button_indicator_from_iot(crate::ble::ButtonIndicatorConfig {
                on: true,
                tail: indicator_tail,
            });
        }
        state
            .device_set_button_indicator(&device, false)
            .await
            .unwrap();
        let expected_indicator = crate::ble::ButtonIndicatorConfig {
            on: false,
            tail: indicator_tail,
        };
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &crate::ble::SetButtonIndicator(expected_indicator)
            )
            .unwrap()
            .base64()
        );
        assert_eq!(
            state
                .device_by_id(H2800_ID)
                .await
                .unwrap()
                .hardware_settings
                .button_indicator,
            Some(expected_indicator)
        );

        // Motion Mode ON -> preserves custom schedule/days/distance and even an
        // out-of-range delay_seconds (15s) reported by the lamp untouched.
        state.device_set_motion_mode(&device, true).await.unwrap();
        let expected_after_on = crate::ble::H2800RadarConfig {
            enabled: true,
            ..custom_schedule
        };
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &crate::ble::SetH2800RadarConfig(expected_after_on)
            )
            .unwrap()
            .base64()
        );

        // Motion Distance -> 1.5m (code 3), preserving enabled=true and custom schedule
        state
            .device_set_motion_distance(&device, crate::ble::H2800RadarConfig::DISTANCE_150CM)
            .await
            .unwrap();
        let expected_after_dist = crate::ble::H2800RadarConfig {
            distance_code: crate::ble::H2800RadarConfig::DISTANCE_150CM,
            ..expected_after_on
        };
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &crate::ble::SetH2800RadarConfig(expected_after_dist)
            )
            .unwrap()
            .base64()
        );

        // Motion Timeout -> 10s clamps to firmware minimum 30s, preserving all other fields
        state.device_set_motion_timeout(&device, 10).await.unwrap();
        let expected_after_timeout = crate::ble::H2800RadarConfig {
            delay_seconds: 30,
            ..expected_after_dist
        };
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &crate::ble::SetH2800RadarConfig(expected_after_timeout)
            )
            .unwrap()
            .base64()
        );
        assert_eq!(
            state
                .device_by_id(H2800_ID)
                .await
                .unwrap()
                .hardware_settings
                .radar_config,
            Some(expected_after_timeout)
        );
    }

    /// An H2800 whose LAN packets go to the returned loopback socket
    async fn h2800_on_loopback(id: &str) -> (StateHandle, tokio::net::UdpSocket) {
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(id, sock.local_addr().unwrap().port());
        let state: StateHandle = Arc::new(State::new());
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

    #[tokio::test]
    async fn a_music_effect_goes_over_lan_and_a_new_sensitivity_follows_it() {
        const ID: &str = "H2:80:00:MU:SI:C0:00:01";
        let (state, sock) = h2800_on_loopback(ID).await;
        // The lamp is on
        state
            .device_mut("H2800", ID)
            .await
            .set_lan_device_status(LanDeviceStatus {
                on: true,
                brightness: 100,
                color: DeviceColor { r: 0, g: 0, b: 0 },
                color_temperature_kelvin: 0,
                ..Default::default()
            });
        let device = state.device_by_id(ID).await.unwrap();
        let frame = |style: u8, sensitivity: u8, parameter: u8| {
            Base64HexBytes::encode_for_sku(
                "Generic:Light",
                &crate::ble::SetMusicStyle {
                    style,
                    sensitivity,
                    parameter,
                    colour: None,
                },
            )
            .unwrap()
            .base64()
        };

        state
            .device_set_scene_with_music_color(&device, "Music: Rolling", None)
            .await
            .unwrap();
        // The default sensitivity, and the parameter byte of Rolling
        assert_eq!(recv_lan_pt_real(&sock).await, frame(0x32, 100, 0x0b));
        assert_eq!(
            state.device_by_id(ID).await.unwrap().active_scene_name(),
            Some("Music: Rolling")
        );

        assert!(state
            .resend_music_style_with_sensitivity(ID, 40)
            .await
            .unwrap());
        assert_eq!(recv_lan_pt_real(&sock).await, frame(0x32, 40, 0x0b));

        // With a scene playing, a new sensitivity sends nothing
        state
            .device_mut("H2800", ID)
            .await
            .set_active_scene(Some("Neon City"));
        assert!(!state
            .resend_music_style_with_sensitivity(ID, 60)
            .await
            .unwrap());
        assert_no_datagram(&sock).await;

        // With the lamp off, nothing either
        state
            .device_mut("H2800", ID)
            .await
            .set_active_scene(Some("Music: Rolling"));
        state
            .device_mut("H2800", ID)
            .await
            .set_lan_device_status(LanDeviceStatus {
                on: false,
                brightness: 100,
                color: DeviceColor { r: 0, g: 0, b: 0 },
                color_temperature_kelvin: 0,
                ..Default::default()
            });
        assert!(!state
            .resend_music_style_with_sensitivity(ID, 60)
            .await
            .unwrap());
        assert_no_datagram(&sock).await;
    }

    /// wez/govee2mqtt#442: a style from the Platform API makes an H6022 go dark
    #[tokio::test]
    async fn an_h6022_gets_its_music_style_without_the_platform_api() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:22";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(ID, sock.local_addr().unwrap().port());
        let state: StateHandle = Arc::new(State::new());
        for sku in ["H6022", "H612F"] {
            let mut device = Device::new(sku, ID);
            assert_eq!(device.direct_music_style("Music: Rhythm"), None, "{sku}");
            // The account is enough
            device.set_undoc_device_info(test_undoc_entry(sku, ID), None);
            assert!(device.direct_music_style("Music: Rhythm").is_some());
            // It is not connected here, so the LAN stands in for it
            device.set_lan_device(LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: ID.to_string(),
                sku: sku.to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            let effect = |name: &str| device.direct_music_style(name).unwrap();
            let red = Some(DeviceColor { r: 255, g: 0, b: 0 });

            let path = state
                .send_music_style(&device, effect("Music: Rhythm"), 50, red)
                .await
                .unwrap();
            assert_eq!(path, ScenePath::Lan);
            let frame = |bytes: &[u8]| Base64HexBytes::with_bytes(bytes.to_vec()).base64();
            assert_eq!(
                recv_lan_pt_real(&sock).await,
                frame(&[0x33, 0x05, 0x13, 0x03, 50, 0, 1, 255, 0, 0])
            );
            if sku == "H612F" {
                state
                    .send_music_style(&device, effect("Music: Shiny"), 25, red)
                    .await
                    .unwrap();
                assert_eq!(
                    recv_lan_pt_real(&sock).await,
                    frame(&[0x33, 0x05, 0x13, 0x31, 25])
                );
            }
        }
    }

    #[tokio::test]
    async fn a_music_effect_with_a_colour_goes_over_lan_with_that_colour() {
        const ID: &str = "H2:80:00:MU:SI:C0:00:02";
        let (state, sock) = h2800_on_loopback(ID).await;
        let device = state.device_by_id(ID).await.unwrap();
        state
            .device_set_scene_with_music_color(
                &device,
                "Music: Energic",
                Some(DeviceColor { r: 0, g: 255, b: 0 }),
            )
            .await
            .unwrap();
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "Generic:Light",
                &crate::ble::SetMusicStyle {
                    style: 0x53,
                    sensitivity: 100,
                    parameter: 0x01,
                    colour: Some([0, 255, 0]),
                },
            )
            .unwrap()
            .base64()
        );
    }

    async fn assert_no_datagram(sock: &tokio::net::UdpSocket) {
        let mut buf = [0u8; 2048];
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                sock.recv_from(&mut buf)
            )
            .await
            .is_err(),
            "no second datagram expected"
        );
    }

    #[tokio::test]
    async fn a_zone_light_command_is_one_lan_packet() {
        use crate::ble::{SegmentColor, ZoneToggle};
        use crate::hass_mqtt::zone_light::ZoneLightPlan;
        const ID: &str = "H2:80:00:ZO:NE:00:00:01";
        let (state, sock) = h2800_on_loopback(ID).await;
        state
            .device_mut("H2800", ID)
            .await
            .set_active_scene(Some("Aurora"));
        let device = state.device_by_id(ID).await.unwrap();
        let plan = ZoneLightPlan {
            wakes_lamp: false,
            toggles: vec![(ZoneToggle::WallWash, true)],
            rgb: Some((1, 2, 3)),
            kelvin: None,
            brightness: Some(40),
        };

        state
            .device_send_zone_light(&device, device.zone_light("wall").unwrap(), &plan)
            .await
            .unwrap();

        assert_eq!(
            recv_lan_pt_real(&sock).await,
            plan.frames("H2800", device.zone_light("wall").unwrap())
                .unwrap()
        );
        assert_no_datagram(&sock).await;
        let after = state.device_by_id(ID).await.unwrap();
        assert_eq!(after.zone_state.wall_wash, Some(true));
        let lit = Some(SegmentColor {
            brightness: 40,
            r: 1,
            g: 2,
            b: 3,
        });
        assert_eq!(after.segment_color(8), lit);
        assert_eq!(after.segment_color(15), lit);
        assert_eq!(after.segment_color(7), None);
        assert_eq!(after.segment_color(16), None);
        assert_eq!(after.active_scene_name(), None);
    }

    #[tokio::test]
    async fn a_later_command_that_did_not_chain_withdraws_the_shown_scene() {
        use crate::hass_mqtt::zone_light::ZONE_SCENE_RESTORE_DELAY;
        const ID: &str = "H2:80:00:ZO:NE:00:00:07";
        let state: StateHandle = Arc::new(State::new());
        state
            .device_mut("H2800", ID)
            .await
            .set_lan_device_status(LanDeviceStatus {
                on: true,
                brightness: 50,
                color: DeviceColor::default(),
                color_temperature_kelvin: 0,
                mode: None,
            });
        state
            .resolve_device_for_control_without_poll(ID)
            .await
            .unwrap();
        // Generation 1 set the pending restore; a later command (2) did not
        state
            .device_mut("H2800", ID)
            .await
            .set_pending_scene_restore("Aurora", 1);
        state
            .resolve_device_for_control_without_poll(ID)
            .await
            .unwrap();
        let shown = |device: Device| device.device_state().unwrap().scene;
        assert_eq!(
            shown(state.device_by_id(ID).await.unwrap()).as_deref(),
            Some("Aurora")
        );

        state.restore_scene_after_zone_change(ID, 1);
        tokio::time::sleep(ZONE_SCENE_RESTORE_DELAY + Duration::from_millis(100)).await;

        let after = state.device_by_id(ID).await.unwrap();
        assert_eq!(after.pending_scene_restore(Duration::from_secs(60)), None);
        assert_eq!(shown(after), None);
    }

    #[tokio::test]
    async fn a_later_zone_command_keeps_the_pending_scene_it_chained_from() {
        use crate::hass_mqtt::zone_light::ZONE_SCENE_RESTORE_DELAY;
        const ID: &str = "H2:80:00:ZO:NE:00:00:04";
        let state: StateHandle = Arc::new(State::new());
        state
            .device_mut("H2800", ID)
            .await
            .set_pending_scene_restore("Aurora", 2);
        // Two commands: generations 1 and 2
        for _ in 0..2 {
            state
                .resolve_device_for_control_without_poll(ID)
                .await
                .unwrap();
        }
        assert_eq!(state.control_generation(ID).await, 2);

        state.restore_scene_after_zone_change(ID, 1);
        tokio::time::sleep(ZONE_SCENE_RESTORE_DELAY + Duration::from_millis(100)).await;
        // The task found the value owned by the later command: left alone
        assert_eq!(
            state
                .device_mut("H2800", ID)
                .await
                .take_pending_scene_restore()
                .as_deref(),
            Some("Aurora")
        );
    }

    #[tokio::test]
    async fn a_lamp_that_is_off_or_shows_a_scene_gets_no_restore() {
        use crate::hass_mqtt::zone_light::ZONE_SCENE_RESTORE_DELAY;
        const OFF: &str = "H2:80:00:ZO:NE:00:00:05";
        const SCENE: &str = "H2:80:00:ZO:NE:00:00:06";
        let (state, sock) = h2800_on_loopback(OFF).await;

        // No known state: not on
        state
            .device_mut("H2800", OFF)
            .await
            .set_pending_scene_restore("Aurora", 1);
        state
            .resolve_device_for_control_without_poll(OFF)
            .await
            .unwrap();
        state.restore_scene_after_zone_change(OFF, 1);
        tokio::time::sleep(ZONE_SCENE_RESTORE_DELAY + Duration::from_millis(100)).await;
        let after = state.device_by_id(OFF).await.unwrap();
        assert_eq!(after.pending_scene_restore(Duration::from_secs(60)), None);
        assert_eq!(after.active_scene_name(), None);
        assert_no_datagram(&sock).await;

        // On, and a scene is shown
        crate::lan_api::set_test_cmd_port(SCENE, sock.local_addr().unwrap().port());
        {
            let mut device = state.device_mut("H2800", SCENE).await;
            device.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: SCENE.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            device.assume_lamp_on();
            device.set_active_scene(Some("Sunset"));
            device.set_pending_scene_restore("Aurora", 1);
        }
        state
            .resolve_device_for_control_without_poll(SCENE)
            .await
            .unwrap();
        state.restore_scene_after_zone_change(SCENE, 1);
        tokio::time::sleep(ZONE_SCENE_RESTORE_DELAY + Duration::from_millis(100)).await;
        let after = state.device_by_id(SCENE).await.unwrap();
        assert_eq!(after.active_scene_name(), Some("Sunset"));
        assert_no_datagram(&sock).await;
    }

    #[tokio::test]
    async fn a_zone_only_command_keeps_the_scene_and_a_missing_lan_device_sends_nothing() {
        use crate::ble::ZoneToggle;
        use crate::hass_mqtt::zone_light::ZoneLightPlan;
        const ID: &str = "H2:80:00:ZO:NE:00:00:02";
        let (state, sock) = h2800_on_loopback(ID).await;
        state
            .device_mut("H2800", ID)
            .await
            .set_active_scene(Some("Aurora"));
        let device = state.device_by_id(ID).await.unwrap();
        let off = ZoneLightPlan {
            toggles: vec![(ZoneToggle::Desk, false)],
            ..Default::default()
        };

        state
            .device_send_zone_light(&device, device.zone_light("desk").unwrap(), &off)
            .await
            .unwrap();

        recv_lan_pt_real(&sock).await;
        assert_no_datagram(&sock).await;
        let after = state.device_by_id(ID).await.unwrap();
        assert_eq!(after.active_scene_name(), Some("Aurora"));
        assert_eq!(after.zone_state.desk, Some(false));

        // A second H2800 with no LAN device
        let no_lan = Device::new("H2800", "H2:80:00:ZO:NE:00:00:03");
        let err = state
            .device_send_zone_light(&no_lan, no_lan.zone_light("desk").unwrap(), &off)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("LAN-only"), "{err:#}");
        assert_no_datagram(&sock).await;
    }

    #[tokio::test]
    async fn a_zone_light_that_wakes_the_lamp_sends_one_packet_and_records_the_other_zones_off() {
        use crate::ble::ZoneToggle;
        use crate::hass_mqtt::zone_light::ZoneLightPlan;
        const ID: &str = "H2:80:00:ZO:NE:00:00:04";
        let (state, sock) = h2800_on_loopback(ID).await;
        {
            let mut d = state.device_mut("H2800", ID).await;
            for zone in ZoneToggle::ALL {
                d.set_zone_toggle(zone, true);
            }
        }
        let device = state.device_by_id(ID).await.unwrap();
        let plan = ZoneLightPlan {
            wakes_lamp: true,
            toggles: vec![(ZoneToggle::Desk, true)],
            brightness: Some(30),
            ..Default::default()
        };

        state
            .device_send_zone_light(&device, device.zone_light("desk").unwrap(), &plan)
            .await
            .unwrap();

        // One ptReal: the Desk toggle frame, then the brightness frame, and
        // no `turn` command
        let frames = recv_lan_pt_real(&sock).await;
        assert_eq!(
            frames,
            plan.frames("H2800", device.zone_light("desk").unwrap())
                .unwrap()
        );
        assert_eq!(frames.len(), 2);
        assert_no_datagram(&sock).await;
        assert_eq!(
            state.device_by_id(ID).await.unwrap().zone_state,
            crate::service::device::ZoneState {
                ambient: Some(false),
                wall_wash: Some(false),
                desk: Some(true),
            }
        );
    }

    fn platform_toggle_cap(instance: &str) -> crate::platform_api::DeviceCapability {
        crate::platform_api::from_json(format!(
            r#"{{
                "type": "devices.capabilities.toggle",
                "instance": "{instance}",
                "parameters": {{
                    "dataType": "ENUM",
                    "options": [
                        {{"name": "on", "value": 1}},
                        {{"name": "off", "value": 0}}
                    ]
                }}
            }}"#
        ))
        .unwrap()
    }

    fn test_undoc_entry(sku: &str, id: &str) -> crate::undoc_api::DeviceEntry {
        test_undoc_entry_with_settings(sku, id, &format!(r#"{{\"topic\":\"GA/test-{sku}\"}}"#))
    }

    fn test_undoc_entry_with_settings(
        sku: &str,
        id: &str,
        device_settings_json: &str,
    ) -> crate::undoc_api::DeviceEntry {
        crate::platform_api::from_json(format!(
            r#"{{
                "attributesId": 0,
                "device": "{id}",
                "deviceExt": {{
                    "deviceSettings": "{device_settings_json}",
                    "extResources": "{{}}",
                    "lastDeviceData": "{{}}"
                }},
                "deviceName": "Test {sku}",
                "goodsType": 0,
                "groupId": 0,
                "sku": "{sku}",
                "spec": "",
                "supportScene": 0,
                "versionHard": "1.0",
                "versionSoft": "1.0"
            }}"#
        ))
        .unwrap()
    }

    async fn spawn_platform_control_mock(
    ) -> (String, Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>) {
        use axum::{extract::State as AxumState, routing::post, Json, Router};

        type Captured = Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>;

        async fn control(
            AxumState(captured): AxumState<Captured>,
            Json(body): Json<serde_json::Value>,
        ) -> Json<serde_json::Value> {
            let cap_type = body["payload"]["capability"]["type"]
                .as_str()
                .unwrap_or("devices.capabilities.toggle")
                .to_string();
            let instance = body["payload"]["capability"]["instance"]
                .as_str()
                .unwrap_or("unknown")
                .to_string();
            let value = body["payload"]["capability"]["value"].clone();
            captured.lock().await.push(body);
            Json(serde_json::json!({
                "requestId": "test",
                "code": 200,
                "msg": "success",
                "capability": {
                    "type": cap_type,
                    "instance": instance,
                    "value": value,
                    "state": {},
                },
            }))
        }

        let captured: Captured = Arc::new(tokio::sync::Mutex::new(vec![]));
        let app = Router::new()
            .route("/router/api/v1/device/control", post(control))
            .with_state(captured.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock platform control server");
        let addr = listener.local_addr().expect("mock local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), captured)
    }

    /// Verifies H2800 radar schedule protection when AWS IoT is configured:
    /// - `pt_real_status_poll_due` is initially true and resets after stamping.
    /// - Before `aa 47 01` has been read back, updating motion settings refuses
    ///   to write fabricated defaults over LAN so the user's app schedule is
    ///   not overwritten.
    #[tokio::test]
    async fn h2800_radar_update_refuses_to_overwrite_unread_schedule_when_iot_configured() {
        use std::sync::atomic::Ordering;

        const H2800_ID: &str = "H2:80:00:WI:PE:GD:00:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        let port = sock.local_addr().unwrap().port();
        crate::lan_api::set_test_cmd_port(H2800_ID, port);

        // Never dropped: destroying a mosquitto client hangs on Windows builds.
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        let client = mosquitto_rs::Client::with_id("g2m-h2800-wipe-guard-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        state.set_iot_client(iot).await;

        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            assert!(d.pt_real_status_poll_due());
            d.set_last_pt_real_status_poll();
            assert!(!d.pt_real_status_poll_due());

            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: H2800_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            d.set_undoc_device_info(test_undoc_entry("H2800", H2800_ID), None);
        }
        let device = state.device_by_id(H2800_ID).await.unwrap();

        // While IoT is disconnected and radar config is unread, refuse to write.
        connected.store(false, Ordering::Relaxed);
        let err = state
            .device_set_motion_timeout(&device, 120)
            .await
            .expect_err("must not overwrite unread radar schedule while IoT is offline");
        assert!(err.to_string().contains("schedule"), "unexpected: {err:#}");

        // While IoT is connected and radar config is still unread, also refuse
        // to send a default schedule over LAN.
        connected.store(true, Ordering::Relaxed);
        let err = state
            .device_set_motion_mode(&device, true)
            .await
            .expect_err("must not overwrite unread radar schedule before aa 47 01 arrives");
        assert!(err.to_string().contains("schedule"), "unexpected: {err:#}");

        // Confirm zero LAN UDP packets were emitted by either rejected command.
        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), sock.recv(&mut buf))
                .await
                .is_err(),
            "rejected radar update must not emit any LAN UDP packet"
        );
    }

    /// Verifies toggle transport fallbacks and cache isolation across SKUs:
    /// - Platform fallback in `device_set_gradient_toggle` does not populate
    ///   `device.gradient_state` on non-zone lights (e.g. H6199).
    /// - Platform fallback clears stale LAN/IoT zone and gradient caches on
    ///   zone-toggle devices (e.g. H2800) when IoT is disconnected.
    /// - H1270 does not send `33 30` over untested LAN UDP.
    #[tokio::test]
    async fn toggle_fallbacks_preserve_platform_state_and_isolate_h1270_from_lan() {
        use std::sync::atomic::Ordering;

        let (base_url, captured) = spawn_platform_control_mock().await;

        // Never dropped: destroying a mosquitto client hangs on Windows builds.
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;

        // Non-zone light (H6199) gradient toggle over Platform must not set `gradient_state`.
        const H6199_ID: &str = "H6:19:90:00:00:00:00:01";
        {
            let mut d = state.device_mut("H6199", H6199_ID).await;
            d.http_device_info = Some(crate::platform_api::HttpDeviceInfo {
                sku: "H6199".to_string(),
                device: H6199_ID.to_string(),
                device_name: "RGBIC Strip".to_string(),
                device_type: crate::platform_api::DeviceType::Light,
                capabilities: vec![platform_toggle_cap("gradientToggle")],
            });
        }
        let h6199 = state.device_by_id(H6199_ID).await.unwrap();
        state
            .device_set_gradient_toggle(&h6199, true)
            .await
            .unwrap();
        assert_eq!(
            state.device_by_id(H6199_ID).await.unwrap().gradient_state,
            None,
            "Platform fallback must not cache gradient_state on non-zone devices"
        );

        // H2800 with disconnected IoT and Platform info (no LAN) falls back
        // cleanly to Platform API and clears stale zone/gradient cache entries.
        let client = mosquitto_rs::Client::with_id("g2m-toggle-fallback-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        connected.store(false, Ordering::Relaxed);
        state.set_iot_client(iot).await;

        const H2800_PLAT_ID: &str = "H2:80:00:PL:AT:00:00:01";
        {
            let mut d = state.device_mut("H2800", H2800_PLAT_ID).await;
            d.set_undoc_device_info(test_undoc_entry("H2800", H2800_PLAT_ID), None);
            d.set_zone_toggle(crate::ble::ZoneToggle::Desk, true);
            d.set_zone_toggle(crate::ble::ZoneToggle::Ambient, true);
            d.set_gradient_state(false);
            d.http_device_info = Some(crate::platform_api::HttpDeviceInfo {
                sku: "H2800".to_string(),
                device: H2800_PLAT_ID.to_string(),
                device_name: "Monitor Light Bar".to_string(),
                device_type: crate::platform_api::DeviceType::Light,
                capabilities: vec![
                    platform_toggle_cap("deskLightToggle"),
                    platform_toggle_cap("gradientToggle"),
                ],
            });
        }
        let h2800 = state.device_by_id(H2800_PLAT_ID).await.unwrap();
        state
            .device_set_element_toggle(&h2800, "deskLightToggle", false)
            .await
            .unwrap();
        state
            .device_set_gradient_toggle(&h2800, true)
            .await
            .unwrap();

        let h2800_after = state.device_by_id(H2800_PLAT_ID).await.unwrap();
        assert_eq!(
            h2800_after.zone_state.desk, None,
            "Platform fallback must clear stale zone_state for the toggled zone"
        );
        assert_eq!(
            h2800_after.zone_state.ambient,
            Some(true),
            "Platform fallback must leave unrelated zone caches untouched"
        );
        assert_eq!(
            h2800_after.gradient_state, None,
            "Platform fallback must clear stale gradient_state"
        );
        assert_eq!(
            captured.lock().await.len(),
            3,
            "H6199 gradient + H2800 desk + H2800 gradient should all reach Platform API"
        );

        // H1270 with a LAN device (and no IoT/Platform info) must not send
        // `33 30` over LAN UDP.
        const H1270_ID: &str = "H1:27:00:00:00:00:00:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket for H1270");
        crate::lan_api::set_test_cmd_port(H1270_ID, sock.local_addr().unwrap().port());
        let mut h1270 = Device::new("H1270", H1270_ID);
        h1270.set_lan_device(crate::lan_api::LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: H1270_ID.to_string(),
            sku: "H1270".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        });
        assert!(
            state
                .device_set_element_toggle(&h1270, "mainLightToggle", true)
                .await
                .is_err(),
            "H1270 without IoT or Platform info must not fall back to LAN ptReal"
        );
        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), sock.recv(&mut buf))
                .await
                .is_err(),
            "H1270 must emit zero LAN UDP packets for element toggles"
        );
    }

    /// A gradient that is unknown, or not confirmed, is asked for directly
    #[test]
    fn an_unknown_gradient_is_asked_for() {
        let gradient = crate::ble::query_gradient_state().base64();
        let asks_gradient = |device: &Device| pt_real_readback_queries(device).ends_with(&gradient);

        let mut device = Device::new("H2800", "H2:80:00:GR:AD:00:00:01");
        assert!(asks_gradient(&device));
        device.set_gradient_state(true);
        assert!(
            asks_gradient(&device),
            "an optimistic write is not confirmed"
        );
        device.set_gradient_state_from_iot(true);
        assert!(!asks_gradient(&device));

        // A model without zone toggles is not asked
        let other = Device::new("H6061", "H2:80:00:GR:AD:00:00:02");
        assert!(!asks_gradient(&other));
    }

    #[tokio::test]
    async fn poll_pt_real_status_hydrates_and_confirms_optimistic_lan_writes() {
        use std::sync::atomic::Ordering;

        // Never dropped: destroying a mosquitto client hangs on Windows builds.
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        let client = mosquitto_rs::Client::with_id("g2m-zone-status-hydrate-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        connected.store(true, Ordering::Relaxed);
        state.set_iot_client(iot).await;

        // Combined (LAN + IoT) with unknown zone/gradient state: requests an
        // initial IoT status snapshot despite LAN skipping `poll_iot_api`.
        const LAN_IOT_ID: &str = "H2:80:00:ST:AT:US:00:01";
        {
            let mut d = state.device_mut("H2800", LAN_IOT_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: LAN_IOT_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            d.set_undoc_device_info(test_undoc_entry("H2800", LAN_IOT_ID), None);
        }
        let lan_iot_dev = state.device_by_id(LAN_IOT_ID).await.unwrap();
        let err = state
            .poll_pt_real_status(&lan_iot_dev)
            .await
            .expect_err("unconnected test mosquitto client should surface publish error");
        assert!(
            err.to_string()
                .contains("iot.request_status_update(pt_real status)"),
            "LAN+IoT H2800 must request an initial IoT status snapshot, got: {err:#}"
        );
        assert!(
            !state
                .device_by_id(LAN_IOT_ID)
                .await
                .unwrap()
                .pt_real_status_poll_due(),
            "poll timestamp must be stamped to avoid tight retry loops"
        );

        // Once all zones, gradient, and hardware settings are hydrated,
        // `poll_pt_real_status` stops polling altogether.
        const HYDRATED_ID: &str = "H2:80:00:ST:AT:US:00:03";
        {
            let mut d = state.device_mut("H2800", HYDRATED_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: HYDRATED_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            d.set_undoc_device_info(test_undoc_entry("H2800", HYDRATED_ID), None);
            d.set_zone_state(crate::ble::NotifyZoneState {
                ambient: true,
                wall_wash: false,
                desk: true,
            });
            d.set_gradient_state_from_iot(true);
            d.set_power_memory_from_iot(2);
            d.set_brightness_pref_from_iot(50);
            d.set_button_indicator_from_iot(crate::ble::ButtonIndicatorConfig {
                on: true,
                tail: [0; 16],
            });
            d.set_radar_config_from_iot(crate::ble::H2800RadarConfig::default());
        }
        let hydrated_dev = state.device_by_id(HYDRATED_ID).await.unwrap();
        state
            .poll_pt_real_status(&hydrated_dev)
            .await
            .expect("fully hydrated and IoT-confirmed device should not trigger extra IoT polls");

        // An unconfirmed optimistic LAN write marks the state unconfirmed so
        // `poll_pt_real_status` asks IoT again to correct a lost datagram or
        // unpowered light bar once it comes back online.
        {
            let mut d = state.device_mut("H2800", HYDRATED_ID).await;
            d.set_zone_toggle(crate::ble::ZoneToggle::Desk, false);
        }
        let unconfirmed_dev = state.device_by_id(HYDRATED_ID).await.unwrap();
        let err = state
            .poll_pt_real_status(&unconfirmed_dev)
            .await
            .expect_err("unconfirmed LAN write must re-enable IoT status confirmation poll");
        assert!(
            err.to_string()
                .contains("iot.request_status_update(pt_real status)"),
            "expected IoT confirmation poll after unconfirmed LAN write, got: {err:#}"
        );

        // An unconfirmed power-off memory / brightness preference write also
        // queries `aa 41 02` / `aa 4b 02` directly via `send_real` even when
        // zones and gradient are already confirmed.
        const SETTINGS_ONLY_ID: &str = "H2:80:00:ST:AT:US:00:04";
        {
            let mut d = state.device_mut("H2800", SETTINGS_ONLY_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: SETTINGS_ONLY_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            d.set_undoc_device_info(test_undoc_entry("H2800", SETTINGS_ONLY_ID), None);
            d.set_zone_state(crate::ble::NotifyZoneState {
                ambient: true,
                wall_wash: false,
                desk: true,
            });
            d.set_gradient_state_from_iot(true);
            d.set_power_memory(1);
            d.set_brightness_pref_from_iot(50);
            d.set_button_indicator_from_iot(crate::ble::ButtonIndicatorConfig {
                on: true,
                tail: [0; 16],
            });
            d.set_radar_config_from_iot(crate::ble::H2800RadarConfig::default());
        }
        let settings_only_dev = state.device_by_id(SETTINGS_ONLY_ID).await.unwrap();
        let err = state
            .poll_pt_real_status(&settings_only_dev)
            .await
            .expect_err("unconfirmed power memory must query hardware settings via send_real");
        assert!(
            err.to_string().contains("iot.send_real(hardware settings)"),
            "expected direct send_real query for unconfirmed power memory, got: {err:#}"
        );

        // IoT-only (no LAN): `poll_iot_api` already calls `request_status_update`,
        // so `poll_pt_real_status` skips the status snapshot and goes straight to
        // `send_real` for missing hardware settings registers.
        const IOT_ONLY_ID: &str = "H2:80:00:ST:AT:US:00:02";
        {
            let mut d = state.device_mut("H2800", IOT_ONLY_ID).await;
            d.set_undoc_device_info(test_undoc_entry("H2800", IOT_ONLY_ID), None);
        }
        let iot_only_dev = state.device_by_id(IOT_ONLY_ID).await.unwrap();
        let err = state
            .poll_pt_real_status(&iot_only_dev)
            .await
            .expect_err("unconnected test mosquitto client should surface publish error");
        assert!(
            err.to_string().contains("iot.send_real(hardware settings)"),
            "IoT-only H2800 should skip duplicate request_status_update, got: {err:#}"
        );
    }

    #[tokio::test]
    async fn h2800_recalibration_refresh_requests_iot_status_without_lan_client() {
        use std::sync::atomic::Ordering;

        const H2800_ID: &str = "H2:80:00:RE:CA:L0:00:01";
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        let mut device = Device::new("H2800", H2800_ID);
        device.set_undoc_device_info(test_undoc_entry("H2800", H2800_ID), None);

        // With neither LAN client nor IoT client, refresh is a clean no-op.
        assert!(state
            .refresh_status_after_recalibration(&device, Some(50))
            .await
            .unwrap());

        // With a connected IoT client and no LAN client, refresh requests an
        // IoT status update so HA receives the recalibrated brightness.
        let client = mosquitto_rs::Client::with_id("g2m-h2800-recal-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        connected.store(true, Ordering::Relaxed);
        state.set_iot_client(iot).await;

        let err = state
            .refresh_status_after_recalibration(&device, Some(50))
            .await
            .expect_err("unconnected test mosquitto client should surface publish error");
        assert!(
            err.to_string()
                .contains("iot.request_status_update(recalibration)"),
            "expected IoT recalibration status refresh, got: {err:#}"
        );
    }

    /// Without AWS IoT (LAN-only), all radar mutations (`Motion Mode`,
    /// `Motion Distance`, `Motion Timeout`) and Button Indicator writes must
    /// be refused with zero LAN packets, so neither schedule saved by the
    /// Govee app can be overwritten.
    #[tokio::test]
    async fn h2800_without_iot_refuses_radar_and_button_indicator_writes() {
        const H2800_ID: &str = "H2:80:00:NO:IO:T0:00:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        let port = sock.local_addr().unwrap().port();
        crate::lan_api::set_test_cmd_port(H2800_ID, port);

        let state: StateHandle = Arc::new(State::new());
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: H2800_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
        }
        let device = state.device_by_id(H2800_ID).await.unwrap();

        let err = state
            .device_set_motion_mode(&device, true)
            .await
            .expect_err("motion mode must be refused without AWS IoT readback");
        assert!(
            err.to_string().contains("require AWS IoT"),
            "unexpected error: {err:#}"
        );
        let err = state
            .device_set_motion_timeout(&device, 300)
            .await
            .expect_err("timeout edit must be refused without AWS IoT readback");
        assert!(
            err.to_string().contains("require AWS IoT"),
            "unexpected error: {err:#}"
        );
        let err = state
            .device_set_motion_distance(&device, crate::ble::H2800RadarConfig::DISTANCE_150CM)
            .await
            .expect_err("distance edit must be refused without AWS IoT readback");
        assert!(
            err.to_string().contains("require AWS IoT"),
            "unexpected error: {err:#}"
        );
        let err = state
            .device_set_button_indicator(&device, true)
            .await
            .expect_err("button indicator must be refused without AWS IoT readback");
        assert!(
            err.to_string().contains("require AWS IoT"),
            "unexpected error: {err:#}"
        );

        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), sock.recv(&mut buf))
                .await
                .is_err(),
            "refused no-IoT radar and indicator edits must emit zero LAN UDP packets"
        );
    }

    /// Without the account, a fan's oscillation goes out the way it always did,
    /// and a switch that Govee does not list is refused
    #[tokio::test]
    async fn a_frame_switch_without_the_account() {
        use crate::frame_switches::{frame_switch, OSCILLATION_INSTANCE};
        const FAN_ID: &str = "AA:BB:CC:DD:EE:FF:71:07";

        let (base_url, captured) = spawn_platform_control_mock().await;
        let state: StateHandle = Arc::new(State::new());
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        let device = |sku: &str, instance: &str| {
            let mut device = Device::new(sku, FAN_ID);
            device.set_http_device_info(HttpDeviceInfo {
                sku: sku.to_string(),
                device: FAN_ID.to_string(),
                device_name: "Fixture".to_string(),
                device_type: crate::platform_api::DeviceType::Fan,
                capabilities: vec![platform_toggle_cap(instance)],
            });
            device
        };

        let switch = frame_switch("H7107", OSCILLATION_INSTANCE).unwrap();
        state
            .device_set_frame_switch(&device("H7107", OSCILLATION_INSTANCE), switch, true)
            .await
            .unwrap();
        assert_eq!(captured.lock().await.len(), 1);

        let switch = frame_switch("H7124", "displayToggle").unwrap();
        let refused = state
            .device_set_frame_switch(&device("H7124", "powerSwitch"), switch, true)
            .await;
        assert!(refused.is_err());
        assert_eq!(captured.lock().await.len(), 1, "nothing more was sent");
    }

    /// On H1270, the Platform API acknowledges `mainLightToggle` /
    /// `backgroundLightToggle` without changing the light. When AWS IoT is
    /// disconnected or the account entry has no IoT topic,
    /// `device_set_element_toggle` must surface the IoT error rather than
    /// falling through to a silent Platform no-op.
    #[tokio::test]
    async fn h1270_element_toggle_errors_when_iot_disconnected_or_topic_missing() {
        use std::sync::atomic::Ordering;

        let (base_url, captured) = spawn_platform_control_mock().await;

        // Never dropped: destroying a mosquitto client hangs on Windows builds.
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;

        let client = mosquitto_rs::Client::with_id("g2m-h1270-iot-down-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        connected.store(false, Ordering::Relaxed);
        state.set_iot_client(iot).await;

        // Disconnected IoT client -> errors instead of falling back to Platform.
        const H1270_ID: &str = "H1:27:00:IO:TD:OW:N0:01";
        {
            let mut d = state.device_mut("H1270", H1270_ID).await;
            d.set_undoc_device_info(test_undoc_entry("H1270", H1270_ID), None);
            d.http_device_info = Some(crate::platform_api::HttpDeviceInfo {
                sku: "H1270".to_string(),
                device: H1270_ID.to_string(),
                device_name: "H1270 Fixture".to_string(),
                device_type: crate::platform_api::DeviceType::Light,
                capabilities: vec![platform_toggle_cap("mainLightToggle")],
            });
        }
        let h1270 = state.device_by_id(H1270_ID).await.unwrap();
        assert!(
            state
                .device_set_element_toggle(&h1270, "mainLightToggle", true)
                .await
                .is_err(),
            "H1270 must surface the IoT disconnect error rather than falling back to Platform"
        );

        // Connected IoT client but missing device topic -> still errors loudly
        // instead of falling through to Platform.
        connected.store(true, Ordering::Relaxed);
        const H1270_NO_TOPIC: &str = "H1:27:00:NO:TO:PI:C0:01";
        {
            let mut d = state.device_mut("H1270", H1270_NO_TOPIC).await;
            d.set_undoc_device_info(
                test_undoc_entry_with_settings("H1270", H1270_NO_TOPIC, "{}"),
                None,
            );
            d.http_device_info = Some(crate::platform_api::HttpDeviceInfo {
                sku: "H1270".to_string(),
                device: H1270_NO_TOPIC.to_string(),
                device_name: "H1270 No Topic".to_string(),
                device_type: crate::platform_api::DeviceType::Light,
                capabilities: vec![platform_toggle_cap("mainLightToggle")],
            });
        }
        let h1270_no_topic = state.device_by_id(H1270_NO_TOPIC).await.unwrap();
        assert!(
            state
                .device_set_element_toggle(&h1270_no_topic, "mainLightToggle", true)
                .await
                .is_err(),
            "H1270 with missing IoT topic must fail loudly rather than falling back to Platform"
        );
        assert!(
            captured.lock().await.is_empty(),
            "H1270 must not hit the Platform no-op toggle endpoint"
        );
    }

    /// Listing a device in `GOVEE_NO_IOT_CONTROL` keeps every write off AWS
    /// IoT (zone and gradient toggles fall through to the Platform API,
    /// hardware settings to LAN), while reads over AWS IoT carry on.
    #[tokio::test]
    async fn no_iot_control_reads_over_iot_but_writes_only_over_lan() {
        use std::sync::atomic::Ordering;

        struct RestoreNoIotControl(Option<String>);
        impl Drop for RestoreNoIotControl {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("GOVEE_NO_IOT_CONTROL", v),
                    None => std::env::remove_var("GOVEE_NO_IOT_CONTROL"),
                }
            }
        }

        const H2800_NO_IOT_ID: &str = "H2:80:00:NO:IO:TC:00:01";
        let _restore = RestoreNoIotControl(std::env::var("GOVEE_NO_IOT_CONTROL").ok());
        std::env::set_var("GOVEE_NO_IOT_CONTROL", H2800_NO_IOT_ID.replace(':', ""));

        let (base_url, captured) = spawn_platform_control_mock().await;

        // Never dropped: destroying a mosquitto client hangs on Windows builds.
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;

        // Connected IoT client (would error on publish if chosen).
        let client = mosquitto_rs::Client::with_id("g2m-h2800-no-iot-ctrl-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        connected.store(true, Ordering::Relaxed);
        state.set_iot_client(iot).await;

        {
            let mut d = state.device_mut("H2800", H2800_NO_IOT_ID).await;
            d.set_undoc_device_info(test_undoc_entry("H2800", H2800_NO_IOT_ID), None);
            d.http_device_info = Some(crate::platform_api::HttpDeviceInfo {
                sku: "H2800".to_string(),
                device: H2800_NO_IOT_ID.to_string(),
                device_name: "Monitor Light Bar".to_string(),
                device_type: crate::platform_api::DeviceType::Light,
                capabilities: vec![
                    platform_toggle_cap("deskLightToggle"),
                    platform_toggle_cap("gradientToggle"),
                ],
            });
        }
        let device = state.device_by_id(H2800_NO_IOT_ID).await.unwrap();
        assert!(!device.iot_api_supported());

        state
            .device_set_element_toggle(&device, "deskLightToggle", true)
            .await
            .expect("GOVEE_NO_IOT_CONTROL must bypass IoT and use Platform API");
        state
            .device_set_gradient_toggle(&device, true)
            .await
            .expect("GOVEE_NO_IOT_CONTROL must bypass IoT for gradientToggle too");
        assert_eq!(captured.lock().await.len(), 2);

        // With `GOVEE_NO_IOT_CONTROL`, no LAN, and no Platform API, all 4
        // synthetic zone/gradient switches and all 7 hardware/radar entities
        // must be omitted (no LAN path and IoT control is opted out).
        let mut no_lan_no_platform = Device::new("H2800", H2800_NO_IOT_ID);
        no_lan_no_platform.set_undoc_device_info(test_undoc_entry("H2800", H2800_NO_IOT_ID), None);
        {
            let mut d = state.device_mut("H2800", H2800_NO_IOT_ID).await;
            d.set_scene_catalog(SceneCatalogCache {
                platform_signature: None,
                categories: vec![],
            });
        }
        let mut entities = crate::hass_mqtt::instance::EntityList::new();
        crate::hass_mqtt::enumerator::enumerate_entities_for_device(
            &no_lan_no_platform,
            &state,
            &mut entities,
        )
        .await
        .expect("enumeration must succeed");
        let id = crate::service::hass::topic_safe_id(&no_lan_no_platform);
        let uids: std::collections::BTreeSet<&str> = entities.unique_ids().into_iter().collect();
        for suffix in [
            "ambientLightToggle",
            "wallWashingLightToggle",
            "deskLightToggle",
            "gradientToggle",
            "power-memory",
            "brightness-pref",
            "onetap-adjust",
            "buttonIndicator",
            "motionMode",
            "motion-distance",
            "motion-timeout",
        ] {
            let uid = format!("gv2mqtt-{id}-{suffix}");
            assert!(
                !uids.contains(uid.as_str()),
                "GOVEE_NO_IOT_CONTROL without LAN or Platform must omit {uid}"
            );
        }

        // With `GOVEE_NO_IOT_CONTROL`, LAN, and an IoT topic, every entity can
        // be written over LAN, and the motion settings can be read over IoT
        // first, so all 7 hardware entities and the 4 toggles are announced.
        let lan_device = crate::lan_api::LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: H2800_NO_IOT_ID.to_string(),
            sku: "H2800".to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        };
        let mut lan_with_topic = no_lan_no_platform.clone();
        lan_with_topic.set_lan_device(lan_device.clone());
        let mut lan_entities = crate::hass_mqtt::instance::EntityList::new();
        crate::hass_mqtt::enumerator::enumerate_entities_for_device(
            &lan_with_topic,
            &state,
            &mut lan_entities,
        )
        .await
        .expect("enumeration with LAN must succeed");
        let lan_uids: std::collections::BTreeSet<&str> =
            lan_entities.unique_ids().into_iter().collect();
        for suffix in [
            "ambientLightToggle",
            "wallWashingLightToggle",
            "deskLightToggle",
            "gradientToggle",
            "power-memory",
            "brightness-pref",
            "onetap-adjust",
            "buttonIndicator",
            "motionMode",
            "motion-distance",
            "motion-timeout",
        ] {
            let uid = format!("gv2mqtt-{id}-{suffix}");
            assert!(
                lan_uids.contains(uid.as_str()),
                "GOVEE_NO_IOT_CONTROL with LAN and an IoT topic must expose {uid}"
            );
        }

        // With LAN but no IoT topic, nothing can be read first, so the motion
        // settings are not announced; the blind settings still are.
        let mut lan_no_topic = Device::new("H2800", H2800_NO_IOT_ID);
        lan_no_topic.set_undoc_device_info(
            test_undoc_entry_with_settings("H2800", H2800_NO_IOT_ID, "{}"),
            None,
        );
        lan_no_topic.set_lan_device(lan_device.clone());
        assert!(!lan_no_topic.pt_real_readable());
        let mut no_topic_entities = crate::hass_mqtt::instance::EntityList::new();
        crate::hass_mqtt::enumerator::enumerate_entities_for_device(
            &lan_no_topic,
            &state,
            &mut no_topic_entities,
        )
        .await
        .expect("enumeration with LAN and no topic must succeed");
        let no_topic_uids: std::collections::BTreeSet<&str> =
            no_topic_entities.unique_ids().into_iter().collect();
        for suffix in ["power-memory", "brightness-pref", "onetap-adjust"] {
            let uid = format!("gv2mqtt-{id}-{suffix}");
            assert!(no_topic_uids.contains(uid.as_str()), "must expose {uid}");
        }
        for suffix in ["motionMode", "motion-distance", "motion-timeout"] {
            let uid = format!("gv2mqtt-{id}-{suffix}");
            assert!(!no_topic_uids.contains(uid.as_str()), "must omit {uid}");
        }

        // Reads still go over AWS IoT for a listed device. The test client is
        // not linked to a broker, so each publish fails, and the error shows
        // that the read was attempted.
        let err = state
            .poll_pt_real_status(&device)
            .await
            .expect_err("listed devices still read hardware settings over IoT");
        assert!(
            format!("{err:#}").contains("iot.send_real(hardware settings)"),
            "unexpected error: {err:#}"
        );
        let err = state
            .refresh_status_after_recalibration(&device, Some(50))
            .await
            .expect_err("listed devices still read status over IoT");
        assert!(
            format!("{err:#}").contains("iot.request_status_update(recalibration)"),
            "unexpected error: {err:#}"
        );
        let ack_queries = crate::service::iot::settings_change_ack_readbacks_from_json(
            &device,
            r#"{
                "sku": "H2800",
                "device": "H2:80:00:NO:IO:TC:00:01",
                "cmd": "ptReal",
                "state": {},
                "op": { "command": ["o14BAAAAAAAAAAAAAAAAAAAAAPw="] }
            }"#,
        )
        .unwrap();
        assert_eq!(
            ack_queries,
            crate::ble::query_h2800_radar_config().base64(),
            "change-ACK readbacks are reads and stay on for listed devices"
        );

        // Writes never go over AWS IoT for a listed device without LAN.
        let err = state.device_set_power_memory(&device, 1).await.expect_err(
            "hardware settings write without LAN must not use IoT under GOVEE_NO_IOT_CONTROL",
        );
        assert!(
            err.to_string().contains("no LAN or IoT path available"),
            "unexpected error: {err:#}"
        );
        let err = state
            .device_set_motion_mode(&device, true)
            .await
            .expect_err("motion mode write without LAN must not use IoT");
        assert!(
            err.to_string().contains("no LAN or IoT path available"),
            "unexpected error: {err:#}"
        );
        let err = state
            .device_set_button_indicator(&device, true)
            .await
            .expect_err("button indicator write without LAN must not use IoT");
        assert!(
            err.to_string().contains("no LAN or IoT path available"),
            "unexpected error: {err:#}"
        );
        let indicator_ack = Base64HexBytes::with_bytes(vec![0x33, 0x48, 0x00]).base64();
        let ack_queries = crate::service::iot::settings_change_ack_readbacks_from_json(
            &device,
            &format!(
                r#"{{
                    "sku": "H2800",
                    "device": "H2:80:00:NO:IO:TC:00:01",
                    "cmd": "ptReal",
                    "state": {{}},
                    "op": {{ "command": ["{}"] }}
                }}"#,
                indicator_ack[0]
            ),
        )
        .unwrap();
        assert_eq!(ack_queries, crate::ble::query_button_indicator().base64());

        // With LAN, the motion settings are written over LAN from the copy
        // read over IoT, keeping the schedule.
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(H2800_NO_IOT_ID, sock.local_addr().unwrap().port());
        let custom = crate::ble::H2800RadarConfig {
            enabled: false,
            start_hour: 8,
            start_minute: 30,
            duration_hours: 10,
            duration_minutes: 15,
            days_mask: 0x9f,
            distance_code: crate::ble::H2800RadarConfig::DISTANCE_80CM,
            delay_seconds: 45,
            ..crate::ble::H2800RadarConfig::default()
        };
        {
            let mut d = state.device_mut("H2800", H2800_NO_IOT_ID).await;
            d.set_lan_device(lan_device);
            d.set_radar_config_from_iot(custom);
        }
        let device = state.device_by_id(H2800_NO_IOT_ID).await.unwrap();
        state
            .device_set_motion_mode(&device, true)
            .await
            .expect("listed device with LAN writes motion settings over LAN");
        let after_on = crate::ble::H2800RadarConfig {
            enabled: true,
            ..custom
        };
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku("H2800", &crate::ble::SetH2800RadarConfig(after_on))
                .unwrap()
                .base64()
        );

        // When the copy is old, the bridge tries to read it again over IoT.
        // If that gets no answer, the cached copy is written.
        {
            let mut d = state.device_mut("H2800", H2800_NO_IOT_ID).await;
            d.hardware_settings.radar_config_read_at =
                Some(chrono::Utc::now() - chrono::Duration::minutes(10));
        }
        let device = state.device_by_id(H2800_NO_IOT_ID).await.unwrap();
        state
            .device_set_motion_distance(&device, crate::ble::H2800RadarConfig::DISTANCE_150CM)
            .await
            .expect("a failed readback falls back to the cached copy");
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &crate::ble::SetH2800RadarConfig(crate::ble::H2800RadarConfig {
                    distance_code: crate::ble::H2800RadarConfig::DISTANCE_150CM,
                    ..after_on
                })
            )
            .unwrap()
            .base64()
        );

        // The Button Indicator is written over LAN from the copy read over
        // IoT, keeping the schedule the Govee app saved after the on/off byte.
        let indicator_tail = [0, 0, 0, 0, 0x17, 0x3b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        {
            let mut d = state.device_mut("H2800", H2800_NO_IOT_ID).await;
            d.set_button_indicator_from_iot(crate::ble::ButtonIndicatorConfig {
                on: true,
                tail: indicator_tail,
            });
        }
        let device = state.device_by_id(H2800_NO_IOT_ID).await.unwrap();
        state
            .device_set_button_indicator(&device, false)
            .await
            .expect("listed device with LAN writes the indicator over LAN");
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            Base64HexBytes::encode_for_sku(
                "H2800",
                &crate::ble::SetButtonIndicator(crate::ble::ButtonIndicatorConfig {
                    on: false,
                    tail: indicator_tail,
                })
            )
            .unwrap()
            .base64()
        );

        // With no copy read yet, the bridge asks over IoT and, without an
        // answer, refuses instead of writing a zeroed schedule.
        {
            let mut d = state.device_mut("H2800", H2800_NO_IOT_ID).await;
            d.hardware_settings.button_indicator = None;
        }
        let device = state.device_by_id(H2800_NO_IOT_ID).await.unwrap();
        let err = state
            .device_set_button_indicator(&device, true)
            .await
            .expect_err("no indicator write before a readback");
        assert!(
            err.to_string().contains("have not been read"),
            "unexpected error: {err:#}"
        );
        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), sock.recv(&mut buf))
                .await
                .is_err(),
            "a refused indicator write must emit zero LAN UDP packets"
        );
    }

    /// When Govee is unreachable at startup, `serve.rs` populates
    /// `undoc_device_info` from cache without starting an IoT client. Toggling
    /// Motion Mode in that state must refuse to write without an IoT readback
    /// so an app-configured schedule is not overwritten.
    #[tokio::test]
    async fn h2800_offline_startup_with_cached_undoc_info_refuses_motion_mode_without_iot_client() {
        const H2800_ID: &str = "H2:80:00:OF:FL:ST:00:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(H2800_ID, sock.local_addr().unwrap().port());

        let state: StateHandle = Arc::new(State::new());
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_lan_device(crate::lan_api::LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: H2800_ID.to_string(),
                sku: "H2800".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
            d.set_undoc_device_info(test_undoc_entry("H2800", H2800_ID), None);
        }
        let device = state.device_by_id(H2800_ID).await.unwrap();
        assert!(state.get_iot_client().await.is_none());

        let err = state
            .device_set_motion_mode(&device, true)
            .await
            .expect_err("offline startup with cached undoc_device_info must refuse default write");
        assert!(
            err.to_string().contains("AWS IoT is not connected"),
            "unexpected error: {err:#}"
        );

        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), sock.recv(&mut buf))
                .await
                .is_err(),
            "rejected offline-startup Motion Mode must emit zero LAN UDP packets"
        );
    }

    /// Verifies that the inline radar readback waiter distinguishes genuine
    /// IoT `aa 47 01` readbacks (which advance `radar_config_read_seq` and
    /// stamp `radar_config_read_at`) from local optimistic writes and returns
    /// the newly arrived schedule.
    #[tokio::test]
    async fn h2800_radar_readback_waiter_adopts_fresh_iot_config_and_ignores_local_writes() {
        const H2800_ID: &str = "H2:80:00:FR:ES:H0:00:01";
        let state: StateHandle = Arc::new(State::new());
        let stale = crate::ble::H2800RadarConfig {
            enabled: true,
            start_hour: 8,
            start_minute: 0,
            duration_hours: 10,
            duration_minutes: 0,
            days_mask: 0x9f,
            distance_code: crate::ble::H2800RadarConfig::DISTANCE_80CM,
            delay_seconds: 60,
            ..crate::ble::H2800RadarConfig::default()
        };
        let fresh_from_app = crate::ble::H2800RadarConfig {
            reserved_head: [0, 0, 0, 1, 0],
            next_weekday: 5,
            start_hour: 9,
            duration_hours: 12,
            ..stale
        };
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_radar_config(stale);
        }
        let dev_before = state.device_by_id(H2800_ID).await.unwrap();
        let before_seq = dev_before.hardware_settings.radar_config_read_seq;
        assert_eq!(before_seq, 0);
        assert!(
            dev_before.radar_config_refresh_due(),
            "local-only config with no IoT readback timestamp should require a refresh"
        );

        // Local optimistic write does not advance read_seq, so waiter times out.
        {
            let mut d = state.device_mut("H2800", H2800_ID).await;
            d.set_radar_config(crate::ble::H2800RadarConfig {
                delay_seconds: 90,
                ..stale
            });
        }
        assert_eq!(
            state
                .wait_for_radar_readback(H2800_ID, before_seq, Duration::from_millis(60))
                .await,
            None
        );

        // Concurrent IoT `aa 47 01` readback advances read_seq, stamps freshness, and wakes waiter.
        let state_bg = Arc::clone(&state);
        tokio::spawn(async move {
            sleep(Duration::from_millis(30)).await;
            state_bg
                .device_mut("H2800", H2800_ID)
                .await
                .set_radar_config_from_iot(fresh_from_app);
        });
        let readback = state
            .wait_for_radar_readback(H2800_ID, before_seq, Duration::from_secs(1))
            .await;
        assert_eq!(readback, Some(fresh_from_app));
        assert!(
            !state
                .device_by_id(H2800_ID)
                .await
                .unwrap()
                .radar_config_refresh_due(),
            "fresh IoT readback must skip redundant 2 s waits on subsequent motion edits"
        );
    }

    /// A batch that cannot be sent is over with all the same: here there is
    /// neither a LAN nor a cloud to send it through, or no such device
    #[tokio::test]
    async fn a_segment_batch_that_fails_holds_nothing_up() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:A1";
        let state: StateHandle = Arc::new(State::new());
        drop(state.device_mut("H60A1", ID).await);
        let wish = |segment| SegmentWish {
            segment,
            rgb: Some((255, 0, 0)),
            brightness: Some(10),
        };

        // Another device has none to wait for
        state.segments_sent(ID).await;

        for id in [ID, "no-such-device"] {
            let err = state.send_segment_wishes(id, &[wish(0)]).await.unwrap_err();
            assert!(!format!("{err:#}").is_empty());

            for segment in 0..3 {
                state.batch_segment(id, wish(segment)).await;
            }
            assert_eq!(state.pending_segments.lock().await[id].wishes.len(), 3);
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            state.segments_sent(ID).await;
            while !state.pending_segments.lock().await.is_empty() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the batches are cleared");
    }

    /// The task that sends a batch can only disappear by a panic. The next
    /// command then starts another one.
    #[tokio::test]
    async fn a_segment_command_does_not_join_a_batch_that_nobody_sends() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:A2";
        let state: StateHandle = Arc::new(State::new());
        drop(state.device_mut("H60A1", ID).await);
        let wish = SegmentWish {
            segment: 0,
            rgb: Some((255, 0, 0)),
            brightness: None,
        };
        let (_, sent) = tokio::sync::watch::channel(());
        state.pending_segments.lock().await.insert(
            ID.to_string(),
            PendingSegments {
                wishes: vec![wish; 2],
                sending: vec![],
                sent,
            },
        );

        state.batch_segment(ID, wish).await;
        assert_eq!(state.pending_segments.lock().await[ID].wishes.len(), 1);
        tokio::time::timeout(Duration::from_secs(5), state.segments_sent(ID))
            .await
            .expect("the new batch is sent");
        assert!(state.pending_segments.lock().await.is_empty());
    }

    /// revived#73: owners of the H6054 disagree on its scale, and only the
    /// Platform API takes a percentage from all of them. What goes over AWS IoT
    /// fails here, as the test client has no connection.
    #[tokio::test]
    async fn h6054_brightness_goes_through_the_platform_api() {
        let (base_url, captured) = spawn_platform_control_mock().await;
        // Never dropped: destroying a mosquitto client hangs on Windows builds.
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        let client = mosquitto_rs::Client::with_id("g2m-h6054-brightness-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        connected.store(true, std::sync::atomic::Ordering::Relaxed);
        state.set_iot_client(iot).await;

        let set_brightness = |sku: &'static str, id: &'static str| {
            let state = state.clone();
            async move {
                {
                    let mut lamp = state.device_mut(sku, id).await;
                    lamp.set_undoc_device_info(test_undoc_entry(sku, id), None);
                    lamp.set_http_device_info(
                        serde_json::from_value(serde_json::json!({
                            "sku": sku,
                            "device": id,
                            "deviceName": "Lamp",
                            "type": "devices.types.light",
                            "capabilities": [{
                                "type": "devices.capabilities.range",
                                "instance": "brightness",
                                "parameters": {
                                    "dataType": "INTEGER",
                                    "unit": "unit.percent",
                                    "range": {"min": 1, "max": 100, "precision": 1}
                                }
                            }]
                        }))
                        .unwrap(),
                    );
                }
                let lamp = state.device_by_id(id).await.unwrap();
                state.device_set_brightness(&lamp, 70).await
            }
        };
        let sent = || async {
            let mut requests = captured.lock().await;
            requests
                .drain(..)
                .map(|request| request["payload"]["capability"]["value"].clone())
                .collect::<Vec<_>>()
        };

        const H6054: &str = "AA:BB:CC:DD:EE:FF:60:56";
        const H6117: &str = "AA:BB:CC:DD:EE:FF:61:19";

        // Without an API key there is only AWS IoT
        assert!(set_brightness("H6054", H6054).await.is_err());

        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        set_brightness("H6054", H6054).await.unwrap();
        assert_eq!(sent().await, vec![serde_json::json!(70)]);

        // An H6117 only once it has shown to use a scale of its own
        assert!(set_brightness("H6117", H6117).await.is_err());
        assert!(sent().await.is_empty());
        state
            .device_mut("H6117", H6117)
            .await
            .note_reported_brightness(179, crate::service::device::BrightnessSource::Platform);
        set_brightness("H6117", H6117).await.unwrap();
        assert_eq!(sent().await, vec![serde_json::json!(70)]);
    }

    /// A light on a loopback socket that takes LAN commands, with a LAN client
    /// that hears nothing by itself. The socket has to be kept.
    async fn light_with_silent_lan(
        id: &str,
    ) -> (StateHandle, LanClient, Device, tokio::net::UdpSocket) {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        crate::lan_api::set_test_cmd_port(id, sock.local_addr().unwrap().port());
        let state: StateHandle = Arc::new(State::new());
        let client = LanClient::for_test(crate::lan_api::LanQueryPolicy {
            attempts: 2,
            initial_backoff: Duration::from_millis(20),
        });
        state.set_lan_client(client.clone()).await;
        {
            let mut light = state.device_mut("H1310", id).await;
            light.set_lan_device(LanDevice {
                sku: "H1310".to_string(),
                ip: "127.0.0.1".parse().unwrap(),
                ..test_lan_device(id)
            });
            light.set_http_device_info(
                serde_json::from_value(serde_json::json!({
                    "sku": "H1310",
                    "device": id,
                    "deviceName": "Light",
                    "type": "devices.types.light",
                    "capabilities": [
                        {
                            "type": "devices.capabilities.on_off",
                            "instance": "powerSwitch",
                            "parameters": {
                                "dataType": "ENUM",
                                "options": [
                                    {"name": "on", "value": 1},
                                    {"name": "off", "value": 0}
                                ]
                            }
                        },
                        {
                            "type": "devices.capabilities.range",
                            "instance": "brightness",
                            "parameters": {
                                "dataType": "INTEGER",
                                "unit": "unit.percent",
                                "range": {"min": 1, "max": 100, "precision": 1}
                            }
                        },
                        {
                            "type": "devices.capabilities.color_setting",
                            "instance": "colorRgb",
                            "parameters": {
                                "dataType": "INTEGER",
                                "range": {"min": 0, "max": 16777215, "precision": 1}
                            }
                        },
                        {
                            "type": "devices.capabilities.color_setting",
                            "instance": "colorTemperatureK",
                            "parameters": {
                                "dataType": "INTEGER",
                                "range": {"min": 2700, "max": 6500, "precision": 1}
                            }
                        }
                    ]
                }))
                .unwrap(),
            );
        }
        let light = state.device_by_id(id).await.unwrap();
        (state, client, light, sock)
    }

    #[tokio::test]
    async fn a_light_silent_on_the_lan_gets_its_command_through_the_cloud() {
        let (state, _client, light, _sock) = light_with_silent_lan("AA:BB:CC:DD:EE:FF:13:10").await;

        // Without a cloud, the caller hears that nothing was confirmed
        let err = state.device_light_power_on(&light, true).await.unwrap_err();
        assert!(err.is::<StatusTimeout>(), "{err:#}");

        let (base_url, captured) = spawn_platform_control_mock().await;
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        state.device_light_power_on(&light, true).await.unwrap();
        state.device_power_on(&light, false).await.unwrap();
        state.device_set_brightness(&light, 40).await.unwrap();
        state
            .device_set_color_temperature(&light, 3000)
            .await
            .unwrap();
        state.device_set_color_rgb(&light, 1, 2, 3).await.unwrap();

        // The cloud limits the number of commands, so it gets no fade steps
        let err = state.device_set_fade_step(&light, 50).await.unwrap_err();
        assert!(err.is::<StatusTimeout>(), "{err:#}");

        let sent: Vec<_> = captured
            .lock()
            .await
            .iter()
            .map(|request| {
                let capability = &request["payload"]["capability"];
                (
                    capability["instance"].as_str().unwrap().to_string(),
                    capability["value"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            sent,
            [
                ("powerSwitch".to_string(), 1),
                ("powerSwitch".to_string(), 0),
                ("brightness".to_string(), 40),
                ("colorTemperatureK".to_string(), 3000),
                ("colorRgb".to_string(), 0x010203),
            ]
        );
    }

    /// Every tap would otherwise wait for a light that is known to be silent
    #[tokio::test]
    async fn a_light_known_to_be_silent_gets_one_short_chance_on_the_lan() {
        async fn status_queries(sock: &tokio::net::UdpSocket) -> usize {
            let mut buf = [0u8; 1024];
            let mut count = 0;
            while let Ok((len, _)) = sock.try_recv_from(&mut buf) {
                if String::from_utf8_lossy(&buf[..len]).contains("devStatus") {
                    count += 1;
                }
            }
            count
        }

        let (state, client, light, sock) = light_with_silent_lan("AA:BB:CC:DD:EE:FF:13:13").await;
        for _ in 0..3 {
            assert!(!client.has_gone_silent(light.lan_device.as_ref().unwrap()));
            assert!(state.device_light_power_on(&light, true).await.is_err());
        }
        assert!(client.has_gone_silent(light.lan_device.as_ref().unwrap()));
        sock.readable().await.unwrap();
        assert_eq!(status_queries(&sock).await, 6);

        // With nothing but the LAN, it is still asked as often as ever
        assert!(state.device_light_power_on(&light, true).await.is_err());
        sock.readable().await.unwrap();
        assert_eq!(status_queries(&sock).await, 2);

        let (base_url, captured) = spawn_platform_control_mock().await;
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        state.device_light_power_on(&light, true).await.unwrap();
        sock.readable().await.unwrap();
        assert_eq!(status_queries(&sock).await, 1);
        assert_eq!(captured.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn a_light_that_answers_on_the_lan_is_left_to_it() {
        let (state, client, light, sock) = light_with_silent_lan("AA:BB:CC:DD:EE:FF:13:11").await;
        let (base_url, captured) = spawn_platform_control_mock().await;
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        let answering = tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                let (len, _) = sock.recv_from(&mut buf).await.unwrap();
                if String::from_utf8_lossy(&buf[..len]).contains("devStatus") {
                    let status = LanDeviceStatus {
                        on: true,
                        brightness: 40,
                        ..LanDeviceStatus::default()
                    };
                    client
                        .hear_for_test("127.0.0.1".parse().unwrap(), status)
                        .await;
                }
            }
        });

        state.device_light_power_on(&light, true).await.unwrap();
        state.device_set_brightness(&light, 40).await.unwrap();
        assert!(captured.lock().await.is_empty());
        answering.abort();
    }

    /// Home Assistant shows what the light did with a command that the cloud
    /// carried, without waiting for the next regular poll
    #[tokio::test]
    async fn the_result_of_a_cloud_backup_is_read_over_the_lan() {
        let id = "AA:BB:CC:DD:EE:FF:13:12";
        let (state, client, light, _sock) = light_with_silent_lan(id).await;
        let (base_url, _captured) = spawn_platform_control_mock().await;
        state
            .set_platform_client(crate::platform_api::GoveeApiClient::new_for_test(
                "test-key", base_url,
            ))
            .await;
        state.device_set_brightness(&light, 40).await.unwrap();

        let seen = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let status = LanDeviceStatus {
                    on: true,
                    brightness: 40,
                    ..LanDeviceStatus::default()
                };
                client
                    .hear_for_test("127.0.0.1".parse().unwrap(), status)
                    .await;
                let light = state.device_by_id(id).await.unwrap();
                if light.device_state().is_some_and(|s| s.brightness == 40) {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(seen.is_ok(), "the light was not asked again");
    }

    /// revived#70: what a lamp missed is not sent again once it has been given
    /// something else to do
    #[tokio::test]
    async fn a_later_command_owns_the_segments_that_were_missed() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:79";
        let state: StateHandle = Arc::new(State::new());
        drop(state.device_mut("H6079", ID).await);
        let missed = |generation| MissedSegments {
            generation,
            settings: vec![(6, SegmentSetting::Colour((0, 0, 0)))],
        };

        let segment_command = state
            .resolve_device_for_control_without_poll(ID)
            .await
            .unwrap();
        let generation = segment_command.generation();
        drop(segment_command);

        // Nothing since: it would be sent, if there were a cloud to send it to
        let err = state
            .send_missed_segments(ID, &missed(generation))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("Platform API"), "{err:#}");

        // That attempt counted as a command, as any other one does
        let later = state.control_generation(ID).await;
        assert_eq!(later, generation + 1);
        assert!(!state
            .send_missed_segments(ID, &missed(generation))
            .await
            .unwrap());
        assert_eq!(state.control_generation(ID).await, later);
    }

    /// fleshinachair/govee2mqtt-revived#70
    #[test]
    fn segment_commands_go_over_the_lan_unless_the_cloud_is_better() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:79";
        let info = |sku: &str| -> HttpDeviceInfo {
            serde_json::from_value(serde_json::json!({
                "sku": sku,
                "device": ID,
                "deviceName": "Lamp",
                "type": "devices.types.light",
                "capabilities": [],
            }))
            .unwrap()
        };
        let lan_device = |sku: &str| LanDevice {
            ip: "127.0.0.1".parse().unwrap(),
            device: ID.to_string(),
            sku: sku.to_string(),
            ble_version_hard: String::new(),
            ble_version_soft: String::new(),
            wifi_version_hard: String::new(),
            wifi_version_soft: String::new(),
        };
        let client = GoveeApiClient::new("test-key");
        let route = |device: &Device, has_client: bool, segments: &[u32], is_resend: bool| {
            let client = has_client.then_some(&client);
            SegmentRoute::choose(device, client, segments, is_resend).map(SegmentRoute::name)
        };
        let lan = Some("LAN API");
        let cloud = Some("Platform API");

        let mut lamp = Device::new("H6079", ID);
        assert_eq!(route(&lamp, true, &[0], false), None);
        assert!(!lamp.batches_segments());
        lamp.set_http_device_info(info("H6079"));
        assert_eq!(route(&lamp, true, &[0], false), cloud);
        assert!(lamp.batches_segments());

        lamp.set_lan_device(lan_device("H6079"));
        lamp.set_lan_device_status(LanDeviceStatus {
            on: true,
            brightness: 100,
            ..Default::default()
        });
        assert!(lamp.batches_segments());
        assert_eq!(route(&lamp, true, &[0, 13], false), lan);
        // What the lamp missed over the LAN, if there is another way
        assert_eq!(route(&lamp, true, &[0, 13], true), cloud);
        assert_eq!(route(&lamp, false, &[0, 13], true), lan);
        // More than the LAN request can name
        assert_eq!(route(&lamp, true, &[0, 16], false), cloud);
        assert_eq!(route(&lamp, false, &[0, 16], false), None);

        // A dark part of the lamp, which the cloud is known to light up
        lamp.set_floor_lamp_lights(crate::ble::NotifyFloorLampLights {
            base: true,
            pillar: false,
        });
        assert_eq!(route(&lamp, true, &[0], false), cloud);
        assert_eq!(route(&lamp, false, &[0], false), lan);
        assert_eq!(route(&lamp, true, &[9], false), lan);
        lamp.set_lan_device_status(LanDeviceStatus::default());
        assert_eq!(route(&lamp, true, &[9], false), cloud);

        // A model that does not report its segments is left as it was: sent at
        // once where its segments work over the LAN, else through the cloud
        for (sku, is_batched) in [("H6061", false), ("H6199", true)] {
            let mut other = Device::new(sku, ID);
            other.set_http_device_info(info(sku));
            other.set_lan_device(lan_device(sku));
            assert_eq!(other.batches_segments(), is_batched, "{sku}");
            assert_eq!(route(&other, true, &[0], false), cloud, "{sku}");
        }
    }

    /// wez/govee2mqtt#733: bulb 17 and up of an H7026 are set one by one, and
    /// never through the Platform API, which would colour the whole string
    #[tokio::test]
    async fn the_far_bulbs_of_an_h7026_are_set_one_by_one() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:70:26";
        let (base_url, captured) = spawn_platform_control_mock().await;
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(ID, sock.local_addr().unwrap().port());
        let state: StateHandle = Arc::new(State::new());
        state
            .set_platform_client(GoveeApiClient::new_for_test("test-key", base_url))
            .await;
        let segments = |instance: &str, field: &str| {
            serde_json::json!({
                "type": "devices.capabilities.segment_color_setting",
                "instance": instance,
                "parameters": {"dataType": "STRUCT", "fields": [
                    {"fieldName": "segment", "dataType": "Array", "required": true,
                     "size": {"min": 1, "max": 30}, "elementRange": {"min": 0, "max": 29},
                     "elementType": "INTEGER"},
                    {"fieldName": field, "dataType": "INTEGER", "required": true,
                     "range": {"min": 0, "max": 16777215, "precision": 1}}
                ]}
            })
        };
        let info: HttpDeviceInfo = serde_json::from_value(serde_json::json!({
            "sku": "H7026",
            "device": ID,
            "deviceName": "String",
            "type": "devices.types.light",
            "capabilities": [
                segments("segmentedColorRgb", "rgb"),
                segments("segmentedBrightness", "brightness"),
            ],
        }))
        .unwrap();
        {
            let mut string = state.device_mut("H7026", ID).await;
            string.set_http_device_info(info);
            assert_eq!(string.supports_segmented_rgb(), Some(0..30));
            assert!(string.batches_segments() && string.needs_wide_mask(16));
            string.set_lan_device(LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: ID.to_string(),
                sku: "H7026".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });
        }
        let wish = |segment, rgb, brightness| SegmentWish {
            segment,
            rgb,
            brightness,
        };
        let frame = |segments: &[u32], rgb| {
            crate::ble::encode_wide_segment_rgb(segments, rgb)
                .unwrap()
                .base64()
        };

        // Bulb 16 the way it always was, and 17 and 30 in one frame
        let red = Some((255, 0, 0));
        state
            .send_segment_wishes(ID, &[15, 16, 29].map(|segment| wish(segment, red, None)))
            .await
            .unwrap();
        assert_eq!(recv_lan_pt_real(&sock).await, frame(&[16, 29], (255, 0, 0)));
        let sent = captured.lock().await.clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].pointer("/payload/capability/value/segment"),
            Some(&serde_json::json!([15]))
        );

        // Dimmed by its colour, and one without a known colour is left alone
        state
            .send_segment_wishes(ID, &[wish(16, None, Some(20)), wish(17, None, Some(20))])
            .await
            .unwrap();
        assert_eq!(recv_lan_pt_real(&sock).await, frame(&[16], (51, 0, 0)));
        assert_no_datagram(&sock).await;

        // The string reports what it shows. Its own colour is not dimmed twice,
        // and one chosen in the Govee app counts.
        let shows = |r: u8, g: u8| crate::ble::NotifySegmentColors {
            page: 5,
            segments: [(r, 0), (0, g), (0, 0), (0, 0)].map(|(r, g)| crate::ble::SegmentColor {
                brightness: 100,
                r,
                g,
                b: 0,
            }),
        };
        state
            .device_mut("H7026", ID)
            .await
            .set_segment_colors(&shows(51, 200));
        state
            .send_segment_wishes(ID, &[wish(16, None, Some(100)), wish(17, None, Some(50))])
            .await
            .unwrap();
        assert_eq!(recv_lan_pt_real(&sock).await, frame(&[16], (255, 0, 0)));
        assert_eq!(recv_lan_pt_real(&sock).await, frame(&[17], (0, 100, 0)));

        // The other way in, and nothing more went to Govee's cloud
        let string = state.device_by_id(ID).await.unwrap();
        state
            .device_set_segment_rgb(&string, 20, 1, 2, 3)
            .await
            .unwrap();
        assert_eq!(recv_lan_pt_real(&sock).await, frame(&[20], (1, 2, 3)));
        assert_eq!(captured.lock().await.len(), 1);

        // A colour for the whole string changes them too
        state.forget_wide_segments(&string).await;
        let string = state.device_by_id(ID).await.unwrap();
        assert_eq!(string.wide_segment(16), None);
    }

    /// wez/govee2mqtt#473: a light that is only expected to need the app's
    /// frame gets it while the Govee account is connected
    #[tokio::test]
    async fn far_segments_of_other_lights_go_through_the_account_if_there_is_one() {
        const ID: &str = "H7:02:BF:AR:SE:G0:00:01";
        let (base_url, captured) = spawn_platform_control_mock().await;
        // Never dropped: destroying a mosquitto client hangs on Windows builds
        let state: std::mem::ManuallyDrop<StateHandle> =
            std::mem::ManuallyDrop::new(Arc::new(State::new()));
        state
            .set_platform_client(GoveeApiClient::new_for_test("test-key", base_url))
            .await;
        let segments = |instance: &str, field: &str| {
            serde_json::json!({
                "type": "devices.capabilities.segment_color_setting",
                "instance": instance,
                "parameters": {"dataType": "STRUCT", "fields": [
                    {"fieldName": "segment", "dataType": "Array", "required": true,
                     "size": {"min": 1, "max": 30}, "elementRange": {"min": 0, "max": 29},
                     "elementType": "INTEGER"},
                    {"fieldName": field, "dataType": "INTEGER", "required": true,
                     "range": {"min": 0, "max": 16777215, "precision": 1}}
                ]}
            })
        };
        let info: HttpDeviceInfo = serde_json::from_value(serde_json::json!({
            "sku": "H702B",
            "device": ID,
            "deviceName": "String",
            "type": "devices.types.light",
            "capabilities": [
                segments("segmentedColorRgb", "rgb"),
                segments("segmentedBrightness", "brightness"),
            ],
        }))
        .unwrap();
        {
            let mut string = state.device_mut("H702B", ID).await;
            string.set_http_device_info(info);
            string.set_undoc_device_info(test_undoc_entry("H702B", ID), None);
        }
        let colour = SegmentWish {
            segment: 20,
            rgb: Some((255, 0, 0)),
            brightness: None,
        };
        let dimmed = SegmentWish {
            segment: 20,
            rgb: None,
            brightness: Some(20),
        };

        // No account: the way it always was
        state.send_segment_wishes(ID, &[colour]).await.unwrap();
        let sent = captured.lock().await.clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].pointer("/payload/capability/value/segment"),
            Some(&serde_json::json!([20]))
        );

        let client = mosquitto_rs::Client::with_id("g2m-far-segments-test", true).unwrap();
        let (iot, connected) = IotClient::for_test(client);
        state.set_iot_client(iot).await;
        let string = state.device_by_id(ID).await.unwrap();
        assert!(state.goes_wide(&string, &colour).await);
        let near = SegmentWish {
            segment: 15,
            ..colour
        };
        assert!(!state.goes_wide(&string, &near).await);

        // There is no colour to dim yet
        assert!(!state.goes_wide(&string, &dimmed).await);
        let red = crate::ble::SegmentColor {
            brightness: 100,
            r: 255,
            g: 0,
            b: 0,
        };
        state
            .device_mut("H702B", ID)
            .await
            .note_sent_wide_segment(20, red, Instant::now());
        let string = state.device_by_id(ID).await.unwrap();
        assert!(state.goes_wide(&string, &dimmed).await);

        connected.store(false, Ordering::SeqCst);
        assert!(!state.goes_wide(&string, &colour).await);
    }

    /// Without the Platform API, what the lamp missed is sent over the LAN
    /// again, and only that
    #[tokio::test]
    async fn missed_segments_go_over_the_lan_without_a_cloud_client() {
        const ID: &str = "H6:07:9M:IS:SE:D0:00:01";
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral loopback UDP socket");
        crate::lan_api::set_test_cmd_port(ID, sock.local_addr().unwrap().port());
        let state: StateHandle = Arc::new(State::new());
        state
            .device_mut("H6079", ID)
            .await
            .set_lan_device(LanDevice {
                ip: "127.0.0.1".parse().unwrap(),
                device: ID.to_string(),
                sku: "H6079".to_string(),
                ble_version_hard: String::new(),
                ble_version_soft: String::new(),
                wifi_version_hard: String::new(),
                wifi_version_soft: String::new(),
            });

        let missed = MissedSegments {
            generation: state.control_generation(ID).await,
            settings: vec![
                (6, SegmentSetting::Colour((0, 0, 0))),
                (11, SegmentSetting::Colour((0, 0, 0))),
            ],
        };
        assert!(state.send_missed_segments(ID, &missed).await.unwrap());
        assert_eq!(
            recv_lan_pt_real(&sock).await,
            crate::ble::encode_segment_rgb(SegmentRgbLayout::Rgbic, &[6, 11], 0, 0, 0)
                .unwrap()
                .base64()
        );
    }

    /// revived#61: the replies of the devices asked as the IoT connection
    /// dropped are lost, so they must not count as polled
    #[tokio::test]
    async fn devices_asked_as_the_iot_connection_dropped_are_asked_again() {
        const IDS: [&str; 2] = ["AA:BB:CC:DD:EE:FF:60:09", "AA:BB:CC:DD:EE:FF:60:0A"];
        let state: StateHandle = Arc::new(State::new());
        for id in IDS {
            state.device_mut("H6009", id).await.set_last_polled();
            state.iot_drops().asked(id, Instant::now());
        }

        state.note_iot_disconnect().await;

        for id in IDS {
            let device = state.device_by_id(id).await.unwrap();
            assert!(device.last_polled.is_none(), "{id} is asked again");
            // Nobody can be blamed yet
            assert!(!state.iot_drops().is_suspended(id, Instant::now()));
        }
    }

    /// revived#61: a device asked alone as the connection dropped is the one
    /// that dropped it, and is left alone
    #[tokio::test]
    async fn a_device_asked_alone_as_the_iot_connection_dropped_is_left_alone() {
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:09";
        let state: StateHandle = Arc::new(State::new());
        state.device_mut("H6009", ID).await.set_last_polled();
        state.iot_drops().asked(ID, Instant::now());

        state.note_iot_disconnect().await;

        assert!(state.iot_drops().is_suspended(ID, Instant::now()));
        // It was not asked again, as it is not going to answer
        let device = state.device_by_id(ID).await.unwrap();
        assert!(device.last_polled.is_some());
    }
}
