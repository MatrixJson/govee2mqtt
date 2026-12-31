use crate::ble::{
    Base64HexBytes, GoveeBlePacket, HumidifierAutoMode, LightModeReport, NotifyHumidifierMode,
    NotifyPurifierNightlightEffect,
};
use crate::lan_api::{DeviceColor, DeviceStatus};
use crate::platform_api::{from_json, DeviceType};
use crate::service::command_check::Route;
use crate::service::device::{BrightnessSource, Device, SOLID_COLOUR_MODE};
use crate::service::lamp_command::LampCommand;
use crate::service::segment_resend::MissedSegments;
use crate::service::state::StateHandle;
use crate::undoc_api::{DeviceEntry, LoginAccountResponse, ParsedOneClick};
use crate::UndocApiArguments;
use anyhow::Context;
use async_channel::Receiver;
use chrono::Utc;
use mosquitto_rs::{Event, QoS};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value as JsonValue};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::timeout;

#[derive(Clone)]
pub struct IotClient {
    client: mosquitto_rs::Client,
    /// Kept up to date by the subscriber loop, and shared with every clone
    connected: Arc<AtomicBool>,
    /// Takes the messages in place of a broker
    #[cfg(test)]
    published: Option<Published>,
}

/// The `msg` of each message, in a test
#[cfg(test)]
pub(crate) type Published = Arc<std::sync::Mutex<Vec<JsonValue>>>;

impl IotClient {
    /// Whether a command published now would reach Govee
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// A client that has never been connected to anything, and a handle to
    /// say whether it is
    #[cfg(test)]
    pub(crate) fn for_test(client: mosquitto_rs::Client) -> (Self, Arc<AtomicBool>) {
        let connected = Arc::new(AtomicBool::new(true));
        (
            Self {
                client,
                connected: connected.clone(),
                published: None,
            },
            connected,
        )
    }

    /// A client that keeps what it is told to publish to a device
    #[cfg(test)]
    pub(crate) fn recording_for_test(client: mosquitto_rs::Client) -> (Self, Published) {
        let (mut iot, _) = Self::for_test(client);
        let published = Published::default();
        iot.published = Some(published.clone());
        (iot, published)
    }

    pub fn is_device_compatible(&self, device: &DeviceEntry) -> bool {
        device.device_ext.device_settings.topic.is_some()
    }

    pub async fn request_status_update(&self, device: &DeviceEntry) -> anyhow::Result<()> {
        let msg = json!({
            "cmd": "status",
            "cmdVersion": 2,
            "transaction": new_transaction(),
            "type": 0,
        });
        self.publish(device, msg).await
    }

    /// A brightness is a percentage for most models, see
    /// `Device::iot_brightness_to_send`. A light may answer with a report that
    /// carries the same `transaction`, which has to be a new one.
    pub async fn send_lamp_command(
        &self,
        device: &DeviceEntry,
        command: LampCommand,
        transaction: &str,
    ) -> anyhow::Result<()> {
        log::trace!("sending {command:?} to {}", device.device);
        let (cmd, data) = command.iot_message(&device.sku);
        self.send_command(device, cmd, data, transaction)
            .await
            .with_context(|| format!("sending {command:?} through AWS IoT"))
    }

    async fn send_command(
        &self,
        device: &DeviceEntry,
        cmd: &str,
        data: JsonValue,
        transaction: &str,
    ) -> anyhow::Result<()> {
        let msg = json!({
            "cmd": cmd,
            "data": data,
            "cmdVersion": 0,
            "transaction": transaction,
            "type": 1,
        });
        self.publish(device, msg).await
    }

    async fn publish(&self, device: &DeviceEntry, msg: JsonValue) -> anyhow::Result<()> {
        let device_topic = device.device_topic()?;
        #[cfg(test)]
        if let Some(published) = &self.published {
            published.lock().unwrap().push(msg);
            return Ok(());
        }
        let payload = serde_json::to_string(&json!({ "msg": msg }))?;
        self.client
            .publish(device_topic, payload, QoS::AtMostOnce, false)
            .await?;
        Ok(())
    }

    pub async fn send_real(
        &self,
        device: &DeviceEntry,
        commands: Vec<String>,
    ) -> anyhow::Result<()> {
        self.send_frames("ptReal", device, commands)
            .await
            .context("IotClient::send_real")
    }

    /// The message in which some devices report and take what they share with
    /// the Govee app, such as the oscillation of a fan
    pub async fn send_multi_sync(
        &self,
        device: &DeviceEntry,
        commands: Vec<String>,
    ) -> anyhow::Result<()> {
        self.send_frames("multiSync", device, commands)
            .await
            .context("IotClient::send_multi_sync")
    }

    async fn send_frames(
        &self,
        cmd: &str,
        device: &DeviceEntry,
        commands: Vec<String>,
    ) -> anyhow::Result<()> {
        log::trace!("{cmd} for {} to {commands:?}", device.device);
        let data = json!({ "command": commands });
        self.send_command(device, cmd, data, &new_transaction())
            .await
    }

    pub async fn activate_one_click(&self, item: &ParsedOneClick) -> anyhow::Result<()> {
        anyhow::ensure!(
            !item.entries.is_empty(),
            "{} has nothing that can be sent. Govee gives no command for some              actions, such as DreamView ones",
            item.name
        );
        for entry in &item.entries {
            for command in &entry.msgs {
                // Govee IoT dedupes on transaction; the stored one-click
                // transactions are stale, so mint fresh ones per publish.
                let mut command = command.clone();
                refresh_transactions(&mut command);
                self.client
                    .publish(
                        entry.topic.as_str(),
                        serde_json::to_string(&command)?,
                        QoS::AtMostOnce,
                        false,
                    )
                    .await
                    .context("sending OneClick")?;
            }
        }
        Ok(())
    }
}

/// How long we give libmosquitto to re-establish a dropped IoT connection
/// before we give up on that client and build a fresh one.
///
/// libmosquitto's own reconnect normally succeeds within a couple of
/// seconds, but it does not always try: when the broker drops the TCP
/// connection without a TLS close_notify, OpenSSL 3 reports
/// `unexpected eof while reading` as a protocol error, libmosquitto sets
/// `errno = EPROTO`, and `mosquitto_loop_forever` treats that as fatal and
/// returns. The loop thread exits, nothing reconnects, and the only
/// visible trace is a single `IoT disconnected` warning.
pub(crate) const IOT_RECONNECT_GRACE: Duration = Duration::from_secs(60);

/// Delay before building a replacement IoT client; doubles on each
/// consecutive failure up to `IOT_RESTART_MAX_DELAY`.
const IOT_RESTART_MIN_DELAY: Duration = Duration::from_secs(5);
const IOT_RESTART_MAX_DELAY: Duration = Duration::from_secs(300);

/// A connected IoT client together with its event stream
struct IotSession {
    client: mosquitto_rs::Client,
    subscriptions: Receiver<Event>,
    acct: LoginAccountResponse,
    connected: Arc<AtomicBool>,
}

pub async fn start_iot_client(
    args: &UndocApiArguments,
    state: StateHandle,
    acct: Option<LoginAccountResponse>,
) -> anyhow::Result<()> {
    let session = connect_iot_client(args, &state, acct).await?;

    let args = args.clone();
    tokio::spawn(async move {
        run_iot_supervisor(args, state, session).await;
    });

    Ok(())
}

async fn connect_iot_client(
    args: &UndocApiArguments,
    state: &StateHandle,
    acct: Option<LoginAccountResponse>,
) -> anyhow::Result<IotSession> {
    // Not the one that signs in: see `GoveeUndocumentedApi::not_for_sign_in`
    let client = args.api_client()?.not_for_sign_in();
    let acct = match acct {
        Some(a) => a,
        None => client.login_account_cached().await?,
    };
    log::trace!("{acct:#?}");
    let res = client.get_iot_key(&acct.token).await?;
    log::trace!("{res:#?}");

    let key_bytes = data_encoding::BASE64.decode(res.p12.as_bytes())?;

    log::trace!("parsing IoT PFX key");
    let container = p12::PFX::parse(&key_bytes).context("PFX::parse")?;
    for key in container.key_bags(&res.p12_pass).context("key_bags")? {
        let priv_key = openssl::pkey::PKey::private_key_from_der(&key).context("from_der")?;
        let pem = priv_key
            .private_key_to_pem_pkcs8()
            .context("to_pem_pkcs8")?;
        std::fs::write(&args.govee_iot_key, &pem)?;
    }
    for cert in container.cert_bags(&res.p12_pass).context("cert_bags")? {
        let cert = openssl::x509::X509::from_der(&cert).context("x509 from der")?;
        let pem = cert.to_pem().context("cert.to_pem")?;
        std::fs::write(&args.govee_iot_cert, &pem)?;
    }

    let client = mosquitto_rs::Client::with_id(
        &format!(
            "AP/{account_id}/{id}",
            account_id = *acct.account_id,
            id = uuid::Uuid::new_v4().simple()
        ),
        true,
    )
    .context("new client")?;
    client
        .configure_tls(
            Some(&args.amazon_root_ca),
            None::<&std::path::Path>,
            Some(&args.govee_iot_cert),
            Some(&args.govee_iot_key),
            None,
        )
        .context("configure_tls")?;
    log::trace!("Connecting to IoT {} port 8883", res.endpoint);
    let status = timeout(
        Duration::from_secs(60),
        client.connect(&res.endpoint, 8883, Duration::from_secs(120), None),
    )
    .await
    .with_context(|| format!("timeout connecting to IoT {}:8883 in AWS", res.endpoint))?
    .with_context(|| format!("failed to connect to IoT {}:8883 in AWS", res.endpoint))?;
    log::info!("Connected to IoT: {}:8883 {status}", res.endpoint);

    let subscriptions = client
        .subscriber()
        .context("subscriber was already taken")?;

    let connected = Arc::new(AtomicBool::new(true));
    state
        .set_iot_client(IotClient {
            client: client.clone(),
            connected: connected.clone(),
            #[cfg(test)]
            published: None,
        })
        .await;

    Ok(IotSession {
        client,
        subscriptions,
        acct,
        connected,
    })
}

/// Runs the IoT event loop for `session`, and whenever that session ends,
/// for whatever reason, builds a replacement client so that the IoT path
/// recovers without needing the whole process to be restarted.
async fn run_iot_supervisor(args: UndocApiArguments, state: StateHandle, session: IotSession) {
    let mut session = session;
    let mut delay = IOT_RESTART_MIN_DELAY;
    loop {
        let started = tokio::time::Instant::now();
        let IotSession {
            client,
            subscriptions,
            acct,
            connected,
        } = session;
        match run_iot_subscriber(subscriptions, state.clone(), client, acct, &connected).await {
            Ok(()) => log::warn!("IoT loop terminated"),
            Err(err) => log::error!("IoT loop failed: {err:#}"),
        }
        // This client is finished, whether or not it saw a disconnect
        connected.store(false, Ordering::Relaxed);

        // A session that stayed up for a while earns a quick restart; one
        // that died young backs off so that we can't spin against the
        // Govee API.
        if started.elapsed() >= IOT_RESTART_MAX_DELAY {
            delay = IOT_RESTART_MIN_DELAY;
        }

        session = loop {
            log::info!("Starting a new IoT client in {delay:?}");
            tokio::time::sleep(delay).await;
            delay = next_restart_delay(delay);
            match connect_iot_client(&args, &state, None).await {
                Ok(session) => break session,
                Err(err) => log::error!("Failed to start a new IoT client: {err:#}"),
            }
        };
    }
}

fn next_restart_delay(delay: Duration) -> Duration {
    (delay * 2).min(IOT_RESTART_MAX_DELAY)
}

/// The outcome of waiting for the next IoT event
#[derive(Debug)]
pub(crate) enum WatchedEvent {
    Event(Event),
    /// The client closed its event stream; it will not produce more events
    Closed,
    /// The connection was lost and has not come back within the grace period
    Stalled(Duration),
}

/// Tracks whether the IoT connection is up, so that a disconnect that
/// libmosquitto never recovers from is noticed instead of waited on forever.
pub(crate) struct ConnectionWatch {
    grace: Duration,
    disconnected_since: Option<tokio::time::Instant>,
}

impl ConnectionWatch {
    pub(crate) fn new(grace: Duration) -> Self {
        Self {
            grace,
            disconnected_since: None,
        }
    }

    pub(crate) async fn recv(&mut self, subscriptions: &Receiver<Event>) -> WatchedEvent {
        let event = match self.disconnected_since {
            None => subscriptions.recv().await,
            Some(since) => {
                match tokio::time::timeout_at(since + self.grace, subscriptions.recv()).await {
                    Ok(event) => event,
                    Err(_) => return WatchedEvent::Stalled(since.elapsed()),
                }
            }
        };
        let Ok(event) = event else {
            return WatchedEvent::Closed;
        };
        match &event {
            Event::Disconnected(_) => {
                if self.disconnected_since.is_none() {
                    self.disconnected_since = Some(tokio::time::Instant::now());
                }
            }
            Event::Connected(_) => {
                self.disconnected_since = None;
            }
            Event::Message(_) => {}
        }
        WatchedEvent::Event(event)
    }
}

#[derive(Deserialize, Debug)]
#[allow(dead_code)]
struct Packet {
    sku: Option<String>,
    device: Option<String>,
    /// may actually be found in msg.cmd
    cmd: Option<String>,
    /// This is an embedded json string
    msg: Option<String>,
    /// Of the command that this answers, if it does. Any other report has one
    /// of its own.
    #[serde(default, deserialize_with = "text_or_nothing")]
    transaction: Option<String>,
    #[serde(deserialize_with = "state_with_repeated_keys")]
    state: StateUpdate,
    op: Option<OpData>,
}

/// Anything but text is left out, so that it cannot cost the whole packet
fn text_or_nothing<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match JsonValue::deserialize(deserializer)? {
        JsonValue::String(text) => Some(text),
        _ => None,
    })
}

/// Reads the `state` object even when it repeats a key. The H7171 kettle sends
/// `"sta"` twice (`{"stc":..}` and `{"setTem":..}`), and the derived reader
/// refuses a repeated field, which lost the whole packet. Repeated objects are
/// merged, and for anything else the later value wins.
fn state_with_repeated_keys<'de, D>(deserializer: D) -> Result<StateUpdate, D::Error>
where
    D: Deserializer<'de>,
{
    struct Merged;

    impl<'de> serde::de::Visitor<'de> for Merged {
        type Value = serde_json::Map<String, serde_json::Value>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut map = serde_json::Map::new();
            while let Some((key, value)) = access.next_entry::<String, serde_json::Value>()? {
                match (map.get_mut(&key), value) {
                    (Some(serde_json::Value::Object(have)), serde_json::Value::Object(more)) => {
                        have.extend(more);
                    }
                    (_, value) => {
                        map.insert(key, value);
                    }
                }
            }
            Ok(map)
        }
    }

    let map = deserializer.deserialize_map(Merged)?;
    serde_json::from_value(serde_json::Value::Object(map)).map_err(serde::de::Error::custom)
}

#[derive(Deserialize, Debug)]
struct StateUpdate {
    #[serde(rename = "onOff")]
    pub on_off: Option<u8>,
    pub brightness: Option<u8>,
    pub color: Option<DeviceColor>,
    #[serde(rename = "colorTemInKelvin")]
    pub color_temperature_kelvin: Option<u32>,
    /// Active work mode number, present in `cmd:"status"` messages
    /// from (at least) light devices. SKU-specific meaning.
    #[serde(default)]
    pub mode: Option<i64>,
    pub sku: Option<String>,
    pub device: Option<String>,
    /// Kept as a plain value, so that devices sending something else
    /// here can't break the parsing of the whole packet
    pub sta: Option<serde_json::Value>,
}

impl StateUpdate {
    /// sta.stc holds underscore separated numbers, eg: "19_0_77_40_1".
    /// Seen with the H5086
    fn stc_numbers(&self) -> Option<std::str::Split<'_, char>> {
        Some(self.sta.as_ref()?.get("stc")?.as_str()?.split('_'))
    }

    /// The fourth number in sta.stc is the uptime in seconds:
    /// it restarts when the plug reboots
    fn uptime_seconds(&self) -> Option<u64> {
        self.stc_numbers()?
            .nth(3)?
            .parse::<u32>()
            .ok()
            .map(u64::from)
    }

    /// The first number in sta.stc is 19 in replies to our status
    /// requests, but 0 in replies to the Govee app's, and 0 or 1 right
    /// after a reboot. Once a day, a reply to the app carries a small
    /// energy counter that isn't today's, which looked like a reset
    fn answers_other_client(&self) -> bool {
        self.stc_numbers()
            .and_then(|mut numbers| numbers.next())
            .is_some_and(|first| first != "19")
    }
}

#[derive(Deserialize, Debug)]
#[allow(unused)]
struct OpData {
    #[serde(default, deserialize_with = "readable_frames")]
    command: Vec<Base64HexBytes>,

    // The next 4 fields are sourced from H6199
    // <https://github.com/wez/govee2mqtt/issues/36>
    #[serde(rename = "modeValue", default, deserialize_with = "readable_frames")]
    mode_value: Vec<Base64HexBytes>,
    #[serde(rename = "sleepValue", default, deserialize_with = "readable_frames")]
    sleep_value: Vec<Base64HexBytes>,
    #[serde(rename = "wakeupValue", default, deserialize_with = "readable_frames")]
    wakeup_value: Vec<Base64HexBytes>,
    #[serde(rename = "timerValue", default, deserialize_with = "readable_frames")]
    timer_value: Vec<Base64HexBytes>,
}

/// Keep the frames that can be read and skip the rest. An H7020 was seen to
/// send an entry that is not base64, and failing on it lost the whole status.
fn readable_frames<'de, D>(deserializer: D) -> Result<Vec<Base64HexBytes>, D::Error>
where
    D: Deserializer<'de>,
{
    let entries = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| match Base64HexBytes::deserialize(entry) {
            Ok(frame) => Some(frame),
            Err(err) => {
                log::debug!("Skipping an IoT frame that cannot be read: {err}");
                None
            }
        })
        .collect())
}

impl Packet {
    /// The sku can be in a couple of different places(!)
    fn sku(&self) -> Option<&str> {
        if let Some(sku) = self.sku.as_deref() {
            return Some(sku);
        }
        self.state.sku.as_deref()
    }
    fn device(&self) -> Option<&str> {
        if let Some(device) = self.device.as_deref() {
            return Some(device);
        }
        self.state.device.as_deref()
    }

    fn sku_and_device(&self) -> Option<(&str, &str)> {
        let sku = self.sku()?;
        let device = self.device()?;
        Some((sku, device))
    }

    /// Whether a light is saying that its mode was changed: it pushes the
    /// `33 05` command it was given, with the contents zeroed. Seen on an
    /// H2800 after a scene was picked in the Govee app, and after one was set
    /// through the Platform API. The new mode is only in a status report.
    ///
    /// A colour or colour temperature picked in the Govee app arrives as a
    /// `colorwc` packet instead, which carries the colour but not the mode
    /// either.
    fn announces_mode_change(&self) -> bool {
        self.cmd.as_deref() == Some("colorwc")
            || self
                .op
                .as_ref()
                .is_some_and(|op| op.command.iter().any(Base64HexBytes::is_mode_command))
    }

    /// Whether other bars of the lamp were lit, which it does not name either
    fn announces_bar_change(&self, sku: &str) -> bool {
        crate::light_bars::has_light_bars(sku)
            && self
                .op
                .as_ref()
                .is_some_and(|op| op.command.iter().any(Base64HexBytes::is_light_bar_command))
    }
}

/// The segment commands that a status report, once merged, shows the lamp
/// missed. None while the lamp plays a scene or follows music: its segments
/// then have colours of their own, and a segment command would end it.
fn missed_segments(
    device: &mut Device,
    sku: &str,
    packet: &Packet,
    now: Instant,
) -> Option<MissedSegments> {
    if !device.reports_segment_colors_as_state() {
        return None;
    }
    let frames = &packet.op.as_ref()?.command;
    if !frames
        .iter()
        .any(|frame| frame.light_mode_report() == Some(LightModeReport::Other(SOLID_COLOUR_MODE)))
    {
        return None;
    }
    let mut reported = vec![];
    for frame in frames {
        if let GoveeBlePacket::NotifySegmentColors(page) = frame.decode_for_sku(sku) {
            reported.extend(page.positions());
        }
    }
    device.take_missed_segments(&reported, now)
}

/// Merge one IoT packet into the device's cached IoT status.
///
/// Extracted from the subscriber loop so tests can drive it with real
/// payloads. One subtlety lives here rather than in `set_iot_device_status`:
/// that setter re-stamps `last_iot_device_status_update` for every
/// light-state-bearing packet, including mode-less ones whose merge merely
/// carries the cached `mode` forward. The mode observation time is therefore
/// stamped at this merge, and only when the packet explicitly carries
/// `state.mode`.
fn merge_iot_packet(device: &mut Device, sku: &str, packet: &Packet) {
    // What the packet leaves out comes from the newest reading of any source:
    // it is stamped as new below, and the cached IoT one may be older
    let mut state = match device.device_state() {
        Some(state) => DeviceStatus {
            on: state.on,
            brightness: state.brightness,
            color: state.color,
            color_temperature_kelvin: state.kelvin,
            mode: state.mode,
        },
        None => device.iot_device_status.clone().unwrap_or_default(),
    };

    let mut state_updated = false;
    if let Some(v) = packet.state.brightness {
        // Converted here, as the cache can also be seeded from a state that
        // is already a percentage
        device.note_reported_brightness(v.into(), BrightnessSource::Iot);
        state.brightness = device.reported_brightness_percent(v.into(), BrightnessSource::Iot);
        state.on = v != 0;
        state_updated = true;
    }
    if let Some(v) = packet.state.color {
        state.color = v;
        state.on = true;
        state_updated = true;
    }
    if let Some(v) = packet.state.color_temperature_kelvin {
        state.color_temperature_kelvin = v;
        state.on = true;
        state_updated = true;
    }
    if let Some(v) = packet.state.mode {
        state.mode = Some(v);
        device.last_iot_mode_update = Some(Utc::now());
    }

    if device.is_h7129() {
        if let Some(pm25) = packet
            .state
            .sta
            .as_ref()
            .and_then(|sta| sta.get("rawPm25")?.as_u64())
        {
            device.pm25 = u32::try_from(pm25).ok();
        }
    }

    // An H1310/H1370 goes on answering onOff=1 after it is switched off, so
    // its light report decides instead
    let mut lights_on = None;
    // What it last said of its lights, for a packet that has no light report
    let lights_were_on = device
        .element_state
        .filter(|_| device.is_ceiling_fan())
        .map(|lights| lights.main || lights.background);

    if let Some(op) = &packet.op {
        let is_light = matches!(device.device_type(), DeviceType::Light);
        for cmd in &op.command {
            if is_light {
                if let Some(report) = cmd.light_mode_report() {
                    device.set_reported_light_mode(report);
                }
            }
            let decoded = cmd.decode_for_sku(sku);
            log::debug!("Decoded: {decoded:?} for {sku}");
            match decoded {
                GoveeBlePacket::NotifyEnergyMonitoring(_)
                    if packet.state.answers_other_client() =>
                {
                    // Our next request gets the real readings
                }
                GoveeBlePacket::NotifyEnergyMonitoring(report) => {
                    device.set_energy_monitoring(report);
                    // Without uptime we couldn't tell a reboot from a reset,
                    // so such a reading isn't tracked
                    if let Some(uptime) = packet.state.uptime_seconds() {
                        device.update_energy_counter(&report, uptime);
                    }
                }
                GoveeBlePacket::NotifyElementState(params) => {
                    if device.is_ceiling_fan() {
                        lights_on = Some(params.main || params.background);
                    }
                    device.set_element_state(params);
                }
                GoveeBlePacket::NotifyFanState(fan) => {
                    device.set_fan_state(fan);
                }
                GoveeBlePacket::NotifyPurifierWorkMode(report) => {
                    device.set_purifier_work_mode(report.mode, report.param);
                }
                // The purifier owns `state.on`; only the brightness and the
                // colour are the nightlight's
                GoveeBlePacket::NotifyPurifierNightlight(report) => {
                    let mut params = device.nightlight_state.unwrap_or_default();
                    params.on = report.on != 0;
                    params.brightness = report.brightness;
                    device.set_nightlight_state(params);
                    state.brightness = report.brightness;
                    state_updated = true;
                }
                GoveeBlePacket::NotifyPurifierNightlightEffect(effect) => match effect {
                    NotifyPurifierNightlightEffect::Color { r, g, b } => {
                        state.color = DeviceColor { r, g, b };
                        state_updated = true;
                        device.set_active_scene(None);
                    }
                    NotifyPurifierNightlightEffect::Scene(number) => {
                        let name = device.nightlight_scene_name(number);
                        device.set_active_scene(name.as_deref());
                    }
                    NotifyPurifierNightlightEffect::Default => device.set_active_scene(None),
                },
                GoveeBlePacket::NotifyTankWater(tank) => {
                    device.set_tank_water(tank);
                }
                GoveeBlePacket::NotifyFloorLampLights(lights) => {
                    device.set_floor_lamp_lights(lights);
                }
                GoveeBlePacket::NotifyZoneState(zones) => {
                    device.set_zone_state(zones);
                }
                GoveeBlePacket::NotifyGradientState(grad) => {
                    device.set_gradient_state_from_iot(grad.on);
                }
                GoveeBlePacket::NotifyPowerMemory(mem) => {
                    device.set_power_memory_from_iot(mem.mode);
                }
                GoveeBlePacket::NotifyBrightnessPref(pref) => {
                    device.set_brightness_pref_from_iot(pref.pref);
                }
                GoveeBlePacket::NotifyButtonIndicator(ind) => {
                    device.set_button_indicator_from_iot(ind.0);
                }
                GoveeBlePacket::NotifyH2800RadarConfig(cfg) => {
                    device.set_radar_config_from_iot(cfg.0);
                }
                GoveeBlePacket::NotifySegmentColors(report) => {
                    device.set_segment_colors(&report);
                }
                GoveeBlePacket::NotifyLitBars(bars) => {
                    device.set_lit_bars(bars);
                }
                GoveeBlePacket::NotifyOscillation(report) => {
                    device.set_oscillation(report);
                }
                GoveeBlePacket::NotifyKettleBaseStatus(status) => {
                    device.set_kettle_base_status(status);
                }
                GoveeBlePacket::NotifyKettleHeatingState(heating) => {
                    device.set_kettle_heating_state(heating);
                }
                GoveeBlePacket::NotifyKettleKeepWarm(keep_warm) => {
                    device.set_kettle_keep_warm(keep_warm);
                }
                GoveeBlePacket::NotifyHumidifierNightlight(nl) => {
                    state.brightness = nl.brightness;
                    state.color = DeviceColor {
                        r: nl.r,
                        g: nl.g,
                        b: nl.b,
                    };
                    state_updated = true;
                    device.set_nightlight_state(nl);
                }
                GoveeBlePacket::NotifyHumidifierAutoMode(HumidifierAutoMode {
                    target_humidity,
                }) => {
                    device.set_target_humidity(target_humidity.as_percent());
                }
                GoveeBlePacket::NotifyHumidifierMode(NotifyHumidifierMode { mode, param }) => {
                    device.set_humidifier_work_mode_and_param(mode, param);
                }
                GoveeBlePacket::NotifyRiceCookerActiveProgram(rc) => {
                    device.set_rice_cooker_program(rc.program);
                }
                GoveeBlePacket::NotifyRiceCookerProgramPhase(rc) => {
                    device.set_rice_cooker_program_phase(rc.program, rc.phase);
                }
                GoveeBlePacket::NotifyRiceCookerProgramParams(rc) => {
                    device.set_rice_cooker_params(rc);
                }
                GoveeBlePacket::Generic(_) => {
                    // Ignore packets that we can't decode
                }
                GoveeBlePacket::SetHumidifierMode(_)
                | GoveeBlePacket::SetElementToggle(_)
                | GoveeBlePacket::SetGradientToggle(_)
                | GoveeBlePacket::SetPowerMemory(_)
                | GoveeBlePacket::SetBrightnessPref(_)
                | GoveeBlePacket::TriggerOneTapAdjust(_)
                | GoveeBlePacket::SetButtonIndicator(_)
                | GoveeBlePacket::SetH2800RadarConfig(_)
                | GoveeBlePacket::SetHumidifierNightlight(_) => {
                    // Ignore packets that are essentially echoing
                    // commands sent to the device
                }
                _ => {
                    // But warn about the ones we could decode and
                    // aren't handling here
                    log::warn!("Taking no action for {decoded:?} for {sku}");
                }
            }
        }
    }

    // Check on/off last, as we can synthesize "on"
    // if the other fields are present. Skip re-stamping `iot_device_status`
    // when the packet carried no power, brightness or colour (e.g. `ptReal`
    // settings replies with `"state": {}`, or only a mode) so stale IoT light
    // state cannot beat fresh LAN status or clear an active scene.
    let reported_on = packet
        .state
        .on_off
        .map(|on_off| on_off != 0 && lights_were_on.unwrap_or(true));
    let on = lights_on.or(reported_on);
    if let Some(on) = on {
        state.on = on;
        state_updated = true;
    }
    device.note_account_report(packet.transaction.as_deref(), state_updated);
    device.check_commands(on, packet.state.brightness.map(|_| state.brightness));
    if state_updated {
        device.note_power_report(state.on, Route::Iot);
        device.set_iot_device_status(state);
    } else if let Some(mode) = packet.state.mode {
        // Kept without a new time: the mode says nothing about the rest
        device.iot_device_status.get_or_insert(state).mode = Some(mode);
    }
}

fn settings_change_ack_readbacks(device: &Device, packet: &Packet) -> Vec<String> {
    // Readbacks are reads, so devices listed in `GOVEE_NO_IOT_CONTROL` keep them.
    if !device.supports_hardware_settings() {
        return vec![];
    }
    let Some(op) = &packet.op else {
        return vec![];
    };
    let mut queries = Vec::new();
    for bytes in &op.command {
        if let Some(query) = crate::ble::settings_change_ack_readback_query(bytes.as_bytes()) {
            for encoded in query.base64() {
                if !queries.contains(&encoded) {
                    queries.push(encoded);
                }
            }
        }
    }
    queries
}

#[cfg(test)]
pub(crate) fn settings_change_ack_readbacks_from_json(
    device: &Device,
    packet_json: &str,
) -> anyhow::Result<Vec<String>> {
    let packet: Packet = from_json(packet_json)?;
    Ok(settings_change_ack_readbacks(device, &packet))
}

/// Suppress duplicate change-ACK readback queries arriving back-to-back from
/// the Govee IoT broker (which often delivers each change notification twice
/// within milliseconds) without swallowing a distinct subsequent user edit.
const CHANGE_ACK_READBACK_DEDUP_WINDOW: Duration = Duration::from_millis(500);

#[derive(Default)]
struct ReadbackDeduplicator {
    recent: std::collections::HashMap<(String, String), tokio::time::Instant>,
}

impl ReadbackDeduplicator {
    fn filter(
        &mut self,
        device_id: &str,
        queries: Vec<String>,
        now: tokio::time::Instant,
    ) -> Vec<String> {
        self.recent.retain(|_, sent_at| {
            now.saturating_duration_since(*sent_at) < CHANGE_ACK_READBACK_DEDUP_WINDOW
        });
        let mut allowed = Vec::with_capacity(queries.len());
        for query in queries {
            let key = (device_id.to_string(), query.clone());
            if self.recent.contains_key(&key) {
                continue;
            }
            self.recent.insert(key, now);
            allowed.push(query);
        }
        allowed
    }
}

async fn run_iot_subscriber(
    subscriptions: Receiver<Event>,
    state: StateHandle,
    client: mosquitto_rs::Client,
    acct: LoginAccountResponse,
    connected: &AtomicBool,
) -> anyhow::Result<()> {
    let mut watch = ConnectionWatch::new(IOT_RECONNECT_GRACE);
    let mut readback_dedup = ReadbackDeduplicator::default();
    loop {
        let event = match watch.recv(&subscriptions).await {
            WatchedEvent::Event(event) => event,
            WatchedEvent::Closed => break,
            WatchedEvent::Stalled(elapsed) => {
                anyhow::bail!("IoT connection was lost and has not reconnected after {elapsed:?}");
            }
        };
        match event {
            Event::Message(msg) => {
                let payload = String::from_utf8_lossy(&msg.payload);
                log::trace!("{} -> {payload}", msg.topic);

                match from_json::<Packet, _>(&msg.payload) {
                    Ok(packet) => {
                        log::debug!("{packet:?}");
                        if let Some((sku, device_id)) = packet.sku_and_device() {
                            let (mode_change, missed, readback_queries, entry) = {
                                let mut device = state.device_mut(sku, device_id).await;
                                merge_iot_packet(&mut device, sku, &packet);
                                let missed =
                                    missed_segments(&mut device, sku, &packet, Instant::now());
                                let mode_change = ((packet.announces_mode_change()
                                    || packet.announces_bar_change(sku))
                                    && matches!(device.device_type(), DeviceType::Light))
                                .then(|| device.note_mode_change());
                                let queries = readback_dedup.filter(
                                    device_id,
                                    settings_change_ack_readbacks(&device, &packet),
                                    tokio::time::Instant::now(),
                                );
                                let entry = if queries.is_empty() {
                                    None
                                } else {
                                    device
                                        .undoc_device_info
                                        .as_ref()
                                        .map(|info| info.entry.clone())
                                };
                                (mode_change, missed, queries, entry)
                            };
                            if let Some(count) = mode_change {
                                state.request_status_after_mode_change(device_id, count);
                            }
                            if let Some(missed) = missed {
                                state.resend_missed_segments(device_id, missed);
                            }
                            if let (Some(entry), Some(iot)) = (entry, state.get_iot_client().await)
                            {
                                if iot.is_device_compatible(&entry) {
                                    log::debug!(
                                        "Requesting H2800 settings readback for {device_id} after change ACK"
                                    );
                                    if let Err(err) = iot.send_real(&entry, readback_queries).await
                                    {
                                        log::debug!(
                                            "Failed to request H2800 readback for {device_id}: {err:#}"
                                        );
                                    }
                                }
                            }
                            // Home Assistant's broker being away for a moment is
                            // no reason to end the Govee session
                            if let Err(err) = state.notify_of_state_change(device_id).await {
                                log::warn!("Telling Home Assistant about {device_id}: {err:#}");
                            }
                        }
                    }
                    Err(err) => {
                        log::error!("Decoding IoT Packet: {err:#} {payload}");
                    }
                }
            }
            Event::Disconnected(reason) => {
                connected.store(false, Ordering::Relaxed);
                log::warn!("IoT disconnected with reason {reason}");
                state.note_iot_disconnect().await;
            }
            Event::Connected(status) => {
                connected.store(true, Ordering::Relaxed);
                log::info!("IoT (re)connected with status {status}");

                client
                    .subscribe(&acct.topic, mosquitto_rs::QoS::AtMostOnce)
                    .await
                    .context("subscribe to account topic")?;
                // This logic tries to subscribe to the same data that is
                // being sent to the individual devices, but the server
                // will close the connection on us when we try this.
                if false {
                    let devices = state.devices().await;
                    for d in devices {
                        if let Some(undoc) = &d.undoc_device_info {
                            if let Ok(topic) = undoc.entry.device_topic() {
                                client
                                    .subscribe(topic, mosquitto_rs::QoS::AtMostOnce)
                                    .await
                                    .with_context(|| {
                                        format!("subscribe to device topic {topic}")
                                    })?;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn new_transaction() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        // A clock set before 1970 gives 0, and the counter below still
        // keeps every value unique
        .unwrap_or_default()
        .as_micros() as u64;
    let prev = LAST.fetch_max(now, Ordering::Relaxed);
    let value = if prev >= now {
        LAST.fetch_add(1, Ordering::Relaxed) + 1
    } else {
        now
    };
    format!("v_{value}")
}

fn refresh_transactions(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "transaction" && v.is_string() {
                    *v = serde_json::Value::String(new_transaction());
                } else {
                    refresh_transactions(v);
                }
            }
        }
        serde_json::Value::Array(arr) => arr.iter_mut().for_each(refresh_transactions),
        _ => {}
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::service::command_check::Setting;

    /// Trimmed from a live H607C `cmd:"status"` push (2026-08-04 capture,
    /// proof/pr38-runtime-iot-trace.log): `mode` rides at the top level of
    /// `state`, next to onOff/brightness/color. 5 = manual colour on this SKU.
    const STATUS_WITH_MODE: &str = r#"{
        "proType": 2,
        "sku": "H607C",
        "device": "30:F2:AA:BB:CC:DD:EE:FF",
        "cmd": "status",
        "type": 0,
        "transaction": "o_1785886845822",
        "pactType": 2,
        "pactCode": 1,
        "state": {
            "onOff": 0,
            "brightness": 100,
            "color": {"r": 255, "g": 0, "b": 0},
            "colorTemInKelvin": 0,
            "mode": 5,
            "sta": {"stc": "0_0_49_703425_-703_0_0_400004_38"},
            "result": 1
        },
        "op": {"command": ["qgUVAAAAAAAAAAAAAAAAAAAAALo="]}
    }"#;

    /// The first entry is what an H7020 sent, as recorded by phischl
    #[test]
    fn an_unreadable_frame_does_not_lose_the_status() {
        let packet: Packet = serde_json::from_str(
            r#"{
                "sku": "H7020",
                "device": "AA:BB:CC:DD:EE:FF:00:11",
                "state": {"onOff": 1, "brightness": 50},
                "op": {"command": [
                    "dfdebb7e6883b26be49d8dfa109",
                    "qgUVAAAAAAAAAAAAAAAAAAAAALo=",
                    17
                ]}
            }"#,
        )
        .unwrap();

        assert_eq!(packet.state.brightness, Some(50));
        assert_eq!(packet.op.map(|op| op.command.len()), Some(1));
    }

    #[test]
    fn parses_top_level_mode_from_status_push() {
        let packet: Packet = serde_json::from_str(STATUS_WITH_MODE).unwrap();
        assert_eq!(packet.state.mode, Some(5));
        assert_eq!(packet.state.on_off, Some(0));
        assert_eq!(packet.state.brightness, Some(100));
    }

    /// fleshinachair/govee2mqtt-revived#88
    #[test]
    fn a_light_that_comes_on_by_itself_is_counted() {
        let mut light = Device::new("H6062", "AA:BB:CC:DD:EE:FF:60:62");
        let mut switched_on_after = |state: JsonValue| {
            let packet: Packet = serde_json::from_value(json!({
                "sku": "H6062",
                "device": "AA:BB:CC:DD:EE:FF:60:62",
                "cmd": "status",
                "state": state,
            }))
            .unwrap();
            merge_iot_packet(&mut light, "H6062", &packet);
            light.outside_changes.counts().switched_on
        };
        let on = json!({"onOff": 1, "brightness": 75, "mode": 21});
        assert_eq!(switched_on_after(on.clone()), 0, "nothing known before");
        assert_eq!(switched_on_after(json!({"onOff": 0, "brightness": 75})), 0);
        assert_eq!(switched_on_after(json!({"mode": 4})), 0);
        assert_eq!(switched_on_after(on.clone()), 1);
        assert_eq!(switched_on_after(on), 1, "it was on");

        // One that the bridge has just sent something to
        let mut light = Device::new("H6062", "AA:BB:CC:DD:EE:FF:60:63");
        for state in [json!({"onOff": 0}), json!({"onOff": 1})] {
            light.note_command(Route::Iot, Setting::Power(true));
            let packet = json!({"sku": "H6062", "device": "x", "state": state});
            let packet: Packet = serde_json::from_value(packet).unwrap();
            merge_iot_packet(&mut light, "H6062", &packet);
        }
        assert_eq!(light.outside_changes.counts().switched_on, 0);
    }

    #[test]
    fn a_report_with_the_transaction_of_a_command_answers_it() {
        use crate::service::account_commands::Due;
        const ID: &str = "AA:BB:CC:DD:EE:FF:60:75";
        let mut light = Device::new("H6072", ID);
        let command = LampCommand::Power(false);
        let mut settled_by = |transaction: JsonValue| {
            light
                .account_commands
                .sent(ID, command, "v_1".to_string(), false);
            let packet: Packet = serde_json::from_value(json!({
                "sku": "H6072",
                "device": ID,
                "cmd": "status",
                "transaction": transaction,
                "state": {"onOff": 0}
            }))
            .unwrap();
            merge_iot_packet(&mut light, "H6072", &packet);
            light.account_commands.answer_is_due("v_1", true) == Due::Settled
        };
        assert!(settled_by(json!("v_1")));
        assert!(!settled_by(json!("o_2")));
        assert!(!settled_by(json!(3)), "and the report is still read");
    }

    /// Payloads without the field (e.g. relayed devStatus shapes) must not
    /// invent one: `mode` stays `None` rather than defaulting to a number.
    #[test]
    fn missing_mode_parses_as_none() {
        let packet: Packet = serde_json::from_str(
            r#"{"sku":"H6000","device":"AA","cmd":"status",
                "state":{"onOff":1,"brightness":50}}"#,
        )
        .unwrap();
        assert_eq!(packet.state.mode, None);
    }

    /// The arc is one from homebridge-plugins/homebridge-govee#1334
    #[test]
    fn a_tower_fan_reports_its_oscillation() {
        let mut fan = Device::new("H7107", "AA:BB:CC:DD:EE:FF:71:07");
        let frame = Base64HexBytes::with_bytes(vec![0xaa, 0x1d, 1, 0x03, 0x32, 0x03, 0xe8])
            .base64()
            .remove(0);
        let packet: Packet = serde_json::from_value(serde_json::json!({
            "sku": "H7107",
            "device": "AA:BB:CC:DD:EE:FF:71:07",
            "cmd": "multiSync",
            "state": {},
            "op": {"command": [frame]}
        }))
        .unwrap();
        merge_iot_packet(&mut fan, "H7107", &packet);
        assert_eq!(fan.oscillation(), Some(true));
        assert_eq!(fan.oscillation_arc(), Some([0x03, 0x32, 0x03, 0xe8]));
    }

    /// fleshinachair/govee2mqtt-revived#13: AWS IoT reported 159 for a strip
    /// that was at 60%
    #[test]
    fn h6104_iot_brightness_is_converted_to_the_percentage_sent() {
        let mut device = Device::new("H6104", "AA:BB:CC:DD:EE:FF:61:04");
        let mut merge = |state: &str| {
            let packet: Packet = serde_json::from_str(&format!(
                r#"{{"sku":"H6104","device":"AA:BB:CC:DD:EE:FF:61:04","cmd":"status",
                    "state":{state}}}"#
            ))
            .unwrap();
            merge_iot_packet(&mut device, "H6104", &packet);
            device.compute_iot_device_state().unwrap().brightness
        };

        assert_eq!(merge(r#"{"onOff":1,"brightness":159}"#), 60);
        // A packet without brightness must not convert the cached value again
        assert_eq!(merge(r#"{"onOff":1}"#), 60);
        assert_eq!(merge(r#"{"onOff":0,"brightness":0}"#), 0);
    }

    /// A mode-bearing packet followed by a mode-less one: the merge carries
    /// the cached mode forward and re-stamps the status time, but the mode
    /// observation time must stay pinned to the packet that actually
    /// carried `state.mode` — otherwise every projection would present an
    /// hours-old mode as freshly observed.
    #[test]
    fn mode_less_packet_keeps_mode_observation_time_pinned() {
        let mut device = Device::new("H607C", "30:F2:AA:BB:CC:DD:EE:FF");

        let with_mode: Packet = serde_json::from_str(STATUS_WITH_MODE).unwrap();
        merge_iot_packet(&mut device, "H607C", &with_mode);
        let observed = device
            .last_iot_mode_update
            .expect("mode observation stamped");

        let mode_less: Packet = serde_json::from_str(
            r#"{"sku":"H607C","device":"30:F2:AA:BB:CC:DD:EE:FF","cmd":"status",
                "state":{"onOff":1,"brightness":42}}"#,
        )
        .unwrap();
        merge_iot_packet(&mut device, "H607C", &mode_less);

        let status = device.iot_device_status.as_ref().expect("cached status");
        assert_eq!(status.mode, Some(5), "cached mode carries forward");
        assert_eq!(device.last_iot_mode_update, Some(observed), "stamp pinned");
        assert!(
            device
                .last_iot_device_status_update
                .expect("status stamped")
                >= observed,
            "the mode-less packet still refreshes the status time"
        );

        let state = device.device_state().expect("device state");
        assert_eq!(state.mode, Some(5));
        assert_eq!(state.mode_updated, Some(observed));
    }

    fn h2800_status(on_off: u8, mode_frame: &str) -> Packet {
        serde_json::from_value(serde_json::json!({
            "proType": 2,
            "sku": "H2800",
            "device": "AA:BB:CC:DD:EE:FF:00:11",
            "cmd": "status",
            "type": 0,
            "state": {
                "onOff": on_off,
                "brightness": 99,
                "color": {"r": 255, "g": 0, "b": 0},
                "colorTemInKelvin": 0,
                "mode": 7,
                "result": 1
            },
            "op": {"command": [mode_frame, "qhEAHg8PAP8yAAAAAAAAAAAAAGg="]}
        }))
        .unwrap()
    }

    /// The light report frames are `aa 36 <main> <ring>`, captured from an
    /// H1310, which goes on answering onOff=1 once it is switched off
    #[test]
    fn a_ceiling_fan_is_off_when_both_its_lights_are() {
        let status = |frame: &[u8]| -> Packet {
            let mut bytes = frame.to_vec();
            bytes.resize(19, 0);
            bytes.push(bytes.iter().fold(0, |sum, b| sum ^ b));
            let frame = data_encoding::BASE64.encode(&bytes);
            serde_json::from_value(serde_json::json!({
                "sku": "H1310",
                "device": "AA:BB:CC:DD:EE:FF:00:12",
                "cmd": "status",
                "state": {"onOff": 1, "brightness": 99},
                "op": {"command": [frame]}
            }))
            .unwrap()
        };
        let mut device = Device::new("H1310", "AA:BB:CC:DD:EE:FF:00:12");

        merge_iot_packet(&mut device, "H1310", &status(&[0xaa, 0x36, 0, 0]));
        assert!(!device.device_state().unwrap().on);

        // A report about the fan alone says nothing about the lights
        merge_iot_packet(&mut device, "H1310", &status(&[0xaa, 0x31, 1, 6, 0]));
        assert!(!device.device_state().unwrap().on);

        merge_iot_packet(&mut device, "H1310", &status(&[0xaa, 0x36, 0, 1]));
        assert!(device.device_state().unwrap().on);

        merge_iot_packet(&mut device, "H1310", &status(&[0xaa, 0x31, 1, 3, 1]));
        let fan = device.fan_state.unwrap();
        assert_eq!((fan.on, fan.speed, fan.reverse), (true, 3, true));
        assert!(device.device_state().unwrap().on);
    }

    /// Frames captured from an H7129
    #[test]
    fn a_purifier_reports_its_nightlight_and_pm25() {
        let packet: Packet = serde_json::from_value(serde_json::json!({
            "sku": "H7129",
            "device": "AA:BB:CC:DD:EE:FF:00:13",
            "cmd": "status",
            "state": {"onOff": 1, "sta": {"rawPm25": 7}},
            "op": {"command": [
                data_encoding::BASE64.encode(&[
                    0xaa, 0x1b, 0x01, 0x01, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xa5,
                ]),
            ]}
        }))
        .unwrap();
        let mut device = Device::new("H7129", "AA:BB:CC:DD:EE:FF:00:13");
        merge_iot_packet(&mut device, "H7129", &packet);

        assert_eq!(device.pm25, Some(7));
        let state = device.device_state().unwrap();
        assert!(state.on);
        assert_eq!(state.light_on, Some(true));
        assert_eq!(state.brightness, 20);
    }

    /// The frames are an H2800's: `aa 05 04 19 82` after "Neon City" was
    /// picked in the Govee app, and `aa 05 15` while it showed a solid colour.
    #[test]
    fn status_names_the_scene_picked_in_the_govee_app() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:00:11");
        device.set_scene_names_by_code([(33305, "Neon City".to_string())].into_iter().collect());

        let scene: Packet =
            from_json(include_str!("../../test-data/h2800-iot-scene-status.json")).unwrap();
        merge_iot_packet(&mut device, "H2800", &scene);
        assert_eq!(device.active_scene_name(), Some("Neon City"));

        let solid_colour = h2800_status(1, "qgUVAAAAAAAAAAAAAAAAAAAAALo=");
        merge_iot_packet(&mut device, "H2800", &solid_colour);
        assert_eq!(device.active_scene_name(), None);

        // The light keeps reporting its last scene while it is off
        let off = h2800_status(0, "qgUEGYIAAAAAAAAAAAAAAAAAADA=");
        merge_iot_packet(&mut device, "H2800", &off);
        assert_eq!(device.active_scene_name(), None);
    }

    /// fleshinachair/govee2mqtt-revived#70: the report of an H6079 whose 14
    /// segments were switched off one after another, each with a "success" from
    /// Govee
    #[test]
    fn an_h6079_shows_which_segments_missed_a_command() {
        use crate::service::segment_batch::{SegmentRequest, SegmentSetting};

        let color = |shade| crate::ble::SegmentColor {
            brightness: 100,
            r: shade,
            g: shade,
            b: shade,
        };
        let (off, white) = (0, 255);
        let status = |mode: u8, is_on: u8, lights: u8, shades: &[u8; 14]| -> Packet {
            let mut frames = vec![vec![0xaa, 0x05, mode], vec![0xaa, 0x41, lights, 0x64, 0x64]];
            for (page, shades) in (1..).zip(shades.chunks(4)) {
                let mut frame = vec![0xaa, 0xa5, page];
                for shade in shades {
                    frame.extend_from_slice(&[0x64, *shade, *shade, *shade]);
                }
                frames.push(frame);
            }
            let frames: Vec<String> = frames
                .into_iter()
                .flat_map(|frame| Base64HexBytes::with_bytes(frame).base64())
                .collect();
            serde_json::from_value(serde_json::json!({
                "sku": "H6079",
                "device": "AA:BB:CC:DD:EE:FF:60:79",
                "cmd": "status",
                "state": {"onOff": is_on, "brightness": is_on, "mode": 5},
                "op": {"command": frames}
            }))
            .unwrap()
        };
        const COLOURS: u8 = 0x15;
        const SCENE: u8 = 0x04;
        const BOTH: u8 = 0xfd;
        const BASE_ONLY: u8 = 0xbd;

        let start = Instant::now();
        let later = start + Duration::from_secs(10);
        let mut lamp = Device::new("H6079", "AA:BB:CC:DD:EE:FF:60:79");
        merge_iot_packet(&mut lamp, "H6079", &status(COLOURS, 1, BOTH, &[white; 14]));
        for (segment, generation) in (0..14).zip(1..) {
            let request = SegmentRequest::Colour {
                segments: vec![segment],
                rgb: (off, off, off),
            };
            lamp.note_sent_segments(&request, generation, true, start);
        }

        let mut shown = [off; 14];
        shown[6] = white;
        shown[12] = white;
        shown[13] = white;
        let read = |mut lamp: Device, packet: Packet| {
            merge_iot_packet(&mut lamp, "H6079", &packet);
            let missed = missed_segments(&mut lamp, "H6079", &packet, later);
            (lamp, missed)
        };

        let (after, missed) = read(lamp.clone(), status(COLOURS, 1, BOTH, &shown));
        let black = SegmentSetting::Colour((off, off, off));
        assert_eq!(
            missed,
            Some(MissedSegments {
                generation: 14,
                settings: vec![(6, black), (12, black), (13, black)]
            })
        );
        // Shown as asked for while they are sent again, and not a third time
        assert_eq!(after.segment_color(6), Some(color(off)));
        let (after, missed) = read(after, status(COLOURS, 1, BOTH, &shown));
        assert_eq!(missed, None);
        assert_eq!(after.segment_color(6), Some(color(white)));

        // All carried out
        let (_, missed) = read(lamp.clone(), status(COLOURS, 1, BOTH, &[off; 14]));
        assert_eq!(missed, None);
        // The pillar was switched off since: only the base counts
        let (_, missed) = read(lamp.clone(), status(COLOURS, 1, BASE_ONLY, &shown));
        assert_eq!(
            missed.map(|missed| missed.settings),
            Some(vec![(12, black), (13, black)])
        );
        // The lamp was switched off, or given a scene, in the Govee app
        let (_, missed) = read(lamp.clone(), status(COLOURS, 0, BOTH, &shown));
        assert_eq!(missed, None);
        let (_, missed) = read(lamp, status(SCENE, 1, BOTH, &shown));
        assert_eq!(missed, None);
    }

    #[test]
    fn a_status_report_fills_the_segment_colours() {
        // Captured from an H2800; the frames hold colours only
        let packet: Packet = serde_json::from_str(
            r#"{"sku":"H2800","device":"AA","state":{"onOff":1},
                "op":{"command":[
                  "qgUVAAAAAAAAAAAAAAAAAAAAALo=",
                  "qqUBHv8AAGT/AABk/wAAZP8AAHQ=",
                  "qqUCZP8AAGT/AABk/wAAZP8AAA0=",
                  "qqUDZP8AAGT/AABk/wAAZP8AAAw=",
                  "qqUEZP8AAGT/AABk/wAAZAAA/ws=",
                  "qqUFZP8AAAAAAAAAAAAAAAAAAJE=",
                  "qjYBAQEAAAAAAAAAAAAAAAAAAJ0="]}}"#,
        )
        .unwrap();
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:00:11");
        merge_iot_packet(&mut device, "H2800", &packet);
        let c = |brightness, r, g, b| crate::ble::SegmentColor {
            brightness,
            r,
            g,
            b,
        };
        assert_eq!(device.segment_color(0), Some(c(30, 255, 0, 0)));
        assert_eq!(device.segment_color(15), Some(c(100, 0, 0, 255)));
        assert_eq!(device.segment_color(16), Some(c(100, 255, 0, 0)));
        assert_eq!(device.segment_color(17), None);
        assert_eq!(device.zone_state.wall_wash, Some(true));
    }

    /// One bad page costs only itself
    #[test]
    fn bad_segment_pages_do_not_spoil_the_good_ones() {
        // page 1 with a wrong checksum, a page numbered 6, then the real page 4
        let packet: Packet = serde_json::from_str(
            r#"{"sku":"H2800","device":"AA","state":{"onOff":1},
                "op":{"command":[
                  "qqUBHv8AAGT/AABk/wAAZP8AAHU=",
                  "qqUGAAAAAAAAAAAAAAAAAAAAAAk=",
                  "qqUEZP8AAGT/AABk/wAAZAAA/ws="]}}"#,
        )
        .unwrap();
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:00:11");
        merge_iot_packet(&mut device, "H2800", &packet);
        assert_eq!(device.segment_color(0), None);
        assert_eq!(
            device.segment_color(15),
            Some(crate::ble::SegmentColor {
                brightness: 100,
                r: 0,
                g: 0,
                b: 255
            })
        );
    }

    /// A humidifier uses `aa 05` for its own modes
    #[test]
    fn mode_frame_of_another_kind_of_device_is_not_a_scene() {
        let mut device = Device::new("H7160", "AA:BB:CC:DD:EE:FF:00:11");
        device.set_scene_names_by_code([(1, "Sleep".to_string())].into_iter().collect());
        let packet: Packet = serde_json::from_value(serde_json::json!({
            "sku": "H7160",
            "device": "AA:BB:CC:DD:EE:FF:00:11",
            "state": {"onOff": 1},
            "op": {"command": ["qgUEAQAAAAAAAAAAAAAAAAAAAKo="]}
        }))
        .unwrap();
        merge_iot_packet(&mut device, "H7160", &packet);
        assert_eq!(device.active_scene_name(), None);
    }

    /// What an H2800 pushed when a scene was picked in the Govee app: the
    /// scene command it was sent, with the contents zeroed.
    #[test]
    fn zeroed_mode_command_announces_a_mode_change() {
        let push: Packet =
            from_json(include_str!("../../test-data/h2800-iot-scene-push.json")).unwrap();
        assert!(push.announces_mode_change());

        // What it pushed when a colour was picked in the Govee app
        let colour: Packet =
            from_json(include_str!("../../test-data/h2800-iot-colour-push.json")).unwrap();
        assert!(colour.announces_mode_change());

        let status = h2800_status(1, "qgUEGYIAAAAAAAAAAAAAAAAAADA=");
        assert!(!status.announces_mode_change());
        let no_frames: Packet =
            serde_json::from_str(r#"{"sku":"H2800","device":"AA","state":{"onOff":1}}"#).unwrap();
        assert!(!no_frames.announces_mode_change());
    }
}

#[cfg(test)]
/// A TLS listener that speaks just enough MQTT to accept a CONNECT.
/// It drops the first connection at the TCP level, without a TLS
/// close_notify, which is what the AWS IoT endpoint was observed to do.
pub(crate) mod test_broker {
    use openssl::asn1::Asn1Time;
    use openssl::hash::MessageDigest;
    use openssl::pkey::PKey;
    use openssl::rsa::Rsa;
    use openssl::ssl::{SslAcceptor, SslMethod};
    use openssl::x509::extension::SubjectAlternativeName;
    use openssl::x509::{X509NameBuilder, X509};
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    pub struct Broker {
        pub port: u16,
        pub ca_file: PathBuf,
        pub connections: Arc<AtomicUsize>,
    }

    fn read_packet(stream: &mut impl Read) -> std::io::Result<u8> {
        let mut header = [0u8; 1];
        stream.read_exact(&mut header)?;
        let mut remaining = 0usize;
        let mut shift = 0;
        loop {
            let mut b = [0u8; 1];
            stream.read_exact(&mut b)?;
            remaining |= ((b[0] & 0x7f) as usize) << shift;
            shift += 7;
            if b[0] & 0x80 == 0 {
                break;
            }
        }
        let mut body = vec![0u8; remaining];
        stream.read_exact(&mut body)?;
        Ok(header[0] & 0xf0)
    }

    pub fn start() -> Broker {
        let rsa = Rsa::generate(2048).unwrap();
        let key = PKey::from_rsa(rsa).unwrap();
        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", "localhost").unwrap();
        let name = name.build();
        let mut cert = X509::builder().unwrap();
        cert.set_version(2).unwrap();
        cert.set_subject_name(&name).unwrap();
        cert.set_issuer_name(&name).unwrap();
        cert.set_pubkey(&key).unwrap();
        cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        cert.set_not_after(&Asn1Time::days_from_now(1).unwrap())
            .unwrap();
        let san = SubjectAlternativeName::new()
            .dns("localhost")
            .ip("127.0.0.1")
            .build(&cert.x509v3_context(None, None))
            .unwrap();
        cert.append_extension(san).unwrap();
        cert.sign(&key, MessageDigest::sha256()).unwrap();
        let cert = cert.build();

        let dir = std::env::temp_dir().join(format!(
            "govee2mqtt-iot-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ca_file = dir.join("ca.pem");
        std::fs::write(&ca_file, cert.to_pem().unwrap()).unwrap();

        let mut acceptor = SslAcceptor::mozilla_intermediate(SslMethod::tls()).unwrap();
        acceptor.set_private_key(&key).unwrap();
        acceptor.set_certificate(&cert).unwrap();
        let acceptor = acceptor.build();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = connections.clone();

        std::thread::spawn(move || {
            let mut keep = vec![];
            for tcp in listener.incoming() {
                let Ok(tcp) = tcp else { continue };
                let Ok(mut tls) = acceptor.accept(tcp) else {
                    continue;
                };
                // 0x10 is CONNECT
                if read_packet(&mut tls).ok() != Some(0x10) {
                    continue;
                }
                // CONNACK, session not present, accepted
                if tls.write_all(&[0x20, 0x02, 0x00, 0x00]).is_err() {
                    continue;
                }
                let n = counter.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    // Close the TCP connection under the TLS session,
                    // with no close_notify.
                    let _ = tls.get_ref().shutdown(Shutdown::Both);
                } else {
                    keep.push(tls);
                }
            }
        });

        Broker {
            port,
            ca_file,
            connections,
        }
    }
}

#[cfg(test)]
mod reconnect_test {
    use super::test_broker;
    use super::*;
    use mosquitto_rs::{ConnectionStatus, ReasonCode};

    fn connected() -> Event {
        Event::Connected(ConnectionStatus(0))
    }

    /// MOSQ_ERR_CONN_LOST, which is what the TLS EOF case reports
    fn conn_lost() -> Event {
        Event::Disconnected(ReasonCode(7))
    }

    #[tokio::test]
    async fn watch_passes_events_through_while_connected() {
        let (tx, rx) = async_channel::unbounded();
        let mut watch = ConnectionWatch::new(Duration::from_millis(50));
        tx.send(connected()).await.unwrap();
        assert!(matches!(
            watch.recv(&rx).await,
            WatchedEvent::Event(Event::Connected(_))
        ));
        // While connected, an idle stream is not a stall: it just waits.
        assert!(timeout(Duration::from_millis(200), watch.recv(&rx))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn watch_reports_a_disconnect_that_never_recovers() {
        let (tx, rx) = async_channel::unbounded();
        let mut watch = ConnectionWatch::new(Duration::from_millis(50));
        tx.send(connected()).await.unwrap();
        tx.send(conn_lost()).await.unwrap();
        assert!(matches!(watch.recv(&rx).await, WatchedEvent::Event(_)));
        assert!(matches!(
            watch.recv(&rx).await,
            WatchedEvent::Event(Event::Disconnected(_))
        ));
        match watch.recv(&rx).await {
            WatchedEvent::Stalled(elapsed) => assert!(elapsed >= Duration::from_millis(50)),
            other => panic!("expected Stalled, got {other:?}"),
        }
        drop(tx);
    }

    #[tokio::test]
    async fn watch_accepts_a_reconnect_within_the_grace_period() {
        let (tx, rx) = async_channel::unbounded();
        let mut watch = ConnectionWatch::new(Duration::from_millis(200));
        tx.send(conn_lost()).await.unwrap();
        assert!(matches!(watch.recv(&rx).await, WatchedEvent::Event(_)));
        tx.send(connected()).await.unwrap();
        assert!(matches!(
            watch.recv(&rx).await,
            WatchedEvent::Event(Event::Connected(_))
        ));
        // Back to connected: waiting past the old deadline is not a stall.
        assert!(timeout(Duration::from_millis(400), watch.recv(&rx))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn watch_does_not_extend_the_deadline_on_repeated_disconnects() {
        let (tx, rx) = async_channel::unbounded();
        let mut watch = ConnectionWatch::new(Duration::from_millis(150));
        tx.send(conn_lost()).await.unwrap();
        assert!(matches!(watch.recv(&rx).await, WatchedEvent::Event(_)));
        let tx2 = tx.clone();
        tokio::spawn(async move {
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = tx2.send(conn_lost()).await;
            }
        });
        let started = tokio::time::Instant::now();
        loop {
            match watch.recv(&rx).await {
                WatchedEvent::Event(_) => continue,
                WatchedEvent::Stalled(_) => break,
                WatchedEvent::Closed => panic!("unexpected close"),
            }
        }
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[tokio::test]
    async fn watch_reports_a_closed_stream() {
        let (tx, rx) = async_channel::unbounded::<Event>();
        let mut watch = ConnectionWatch::new(Duration::from_millis(50));
        drop(tx);
        assert!(matches!(watch.recv(&rx).await, WatchedEvent::Closed));
    }

    #[test]
    fn restart_delay_backs_off_and_is_capped() {
        let mut delay = IOT_RESTART_MIN_DELAY;
        let mut seen = vec![];
        for _ in 0..10 {
            seen.push(delay.as_secs());
            delay = next_restart_delay(delay);
        }
        assert_eq!(seen, vec![5, 10, 20, 40, 80, 160, 300, 300, 300, 300]);
    }

    async fn connect_test_client(
        broker: &test_broker::Broker,
        id: &str,
    ) -> std::mem::ManuallyDrop<mosquitto_rs::Client> {
        // Never dropped: destroying a mosquitto client hangs on Windows GNU
        // builds.
        let client = std::mem::ManuallyDrop::new(mosquitto_rs::Client::with_id(id, true).unwrap());
        client
            .configure_tls(
                Some(&broker.ca_file),
                None::<&std::path::Path>,
                None::<&std::path::Path>,
                None::<&std::path::Path>,
                None,
            )
            .unwrap();
        timeout(
            Duration::from_secs(10),
            client.connect(
                "localhost",
                broker.port.into(),
                Duration::from_secs(60),
                None,
            ),
        )
        .await
        .expect("connect timed out")
        .expect("connect failed");
        client
    }

    /// Regression test for the IoT path silently dying.
    ///
    /// When the TLS connection is dropped without a close_notify, OpenSSL 3
    /// reports "unexpected eof while reading", libmosquitto treats the
    /// resulting EPROTO as fatal, and its loop thread exits without ever
    /// reconnecting. The ConnectionWatch must turn that into a Stalled
    /// result so that run_iot_supervisor builds a fresh client.
    #[tokio::test]
    async fn tls_eof_without_close_notify_is_detected_as_a_stall() {
        let broker = test_broker::start();
        let grace = Duration::from_secs(4);

        let client = connect_test_client(&broker, "govee2mqtt-test").await;
        let subscriptions = client.subscriber().unwrap();

        let mut watch = ConnectionWatch::new(grace);
        let mut saw_disconnect = false;
        let outcome = timeout(grace + Duration::from_secs(5), async {
            loop {
                match watch.recv(&subscriptions).await {
                    WatchedEvent::Event(Event::Disconnected(_)) => saw_disconnect = true,
                    WatchedEvent::Event(Event::Connected(_)) if saw_disconnect => {
                        break "reconnected"
                    }
                    WatchedEvent::Event(_) => {}
                    WatchedEvent::Stalled(_) => break "stalled",
                    WatchedEvent::Closed => break "closed",
                }
            }
        })
        .await
        .expect("neither reconnected nor reported a stall");

        assert!(saw_disconnect, "the broker's TCP drop was not observed");
        assert_eq!(
            outcome, "stalled",
            "libmosquitto is expected to give up after a TLS EOF; \
             if it now reconnects on its own this test needs revisiting"
        );
        assert_eq!(
            broker.connections.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "libmosquitto made no reconnect attempt"
        );

        // A freshly built client, which is what run_iot_supervisor does
        // next, connects fine to the same endpoint.
        connect_test_client(&broker, "govee2mqtt-test-2").await;

        let _ = std::fs::remove_dir_all(broker.ca_file.parent().unwrap());
    }
}

#[cfg(test)]
mod energy_test {
    use super::*;

    #[test]
    fn uptime_from_sta() {
        // Captured from an H5086, trimmed
        let packet: Packet = from_json(
            r#"{"sku":"H5086","device":"08:E3:98:17:3C:95:2F:EE","cmd":"status",
               "state":{"onOff":1,"sta":{"stc":"19_0_77_40_1"},"result":1}}"#,
        )
        .unwrap();
        assert_eq!(packet.state.uptime_seconds(), Some(40));
        assert!(!packet.state.answers_other_client());
        assert_eq!(packet.state.on_off, Some(1));

        // Other shapes don't break parsing the rest of the packet
        let packet: Packet =
            from_json(r#"{"sku":"H6008","device":"x","state":{"onOff":0,"sta":5}}"#).unwrap();
        assert_eq!(packet.state.uptime_seconds(), None);
        assert!(!packet.state.answers_other_client());
        assert_eq!(packet.state.on_off, Some(0));
    }

    #[test]
    fn a_state_that_repeats_a_key_is_still_read() {
        // The H7171 kettle (firmware 1.00.11) sends "sta" twice. Reported by
        // a tester on the Home Assistant forum.
        let packet: Packet = from_json(
            r#"{"sku":"H7171","device":"x","cmd":"status",
               "state":{"onOff":1,"sta":{"stc":"19_0_41_235980"},"result":1,
                        "sta":{"setTem":20200}}}"#,
        )
        .unwrap();
        assert_eq!(packet.state.on_off, Some(1));
        // Both halves are kept
        assert_eq!(packet.state.uptime_seconds(), Some(235980));
        let sta = packet.state.sta.as_ref().unwrap();
        assert_eq!(sta.get("setTem").and_then(|v| v.as_i64()), Some(20200));
    }

    #[test]
    fn a_state_that_is_not_an_object_is_an_error_not_a_panic() {
        assert!(from_json::<Packet, _>(r#"{"sku":"H7171","state":5}"#).is_err());
    }

    #[test]
    fn reply_to_the_govee_app() {
        // Captured from an H5086 at 22:25:55, trimmed: on-time 354s and
        // 7.2 Wh, while it had been on for 80749s and used 772.1 Wh today
        let packet: Packet = from_json(
            r#"{"sku":"H5086","device":"06:20:98:17:3C:95:F7:9E","cmd":"status",
               "transaction":"a_1791944755350",
               "state":{"onOff":1,"sta":{"stc":"0_0_70_325070_1"},"result":1}}"#,
        )
        .unwrap();
        assert!(packet.state.answers_other_client());
        assert_eq!(packet.state.uptime_seconds(), Some(325070));
    }

    /// Trimmed from an H6046 (Wi-Fi 1.02.00): the report after a "turn on" with
    /// only its right bar lit, then how it acknowledges a bar command
    #[test]
    fn a_light_bar_report_says_which_bars_are_lit() {
        let mut device = Device::new("H6046", "AA:BB:CC:DD:EE:FF:60:46");
        let packet = |command: &str, body: &[u8]| -> Packet {
            let frames = Base64HexBytes::with_bytes(body.to_vec()).base64();
            let json = serde_json::json!({
                "sku": "H6046", "device": "AA:BB:CC:DD:EE:FF:60:46", "cmd": command,
                "state": {}, "op": {"command": frames},
            });
            from_json(json.to_string()).unwrap()
        };
        device.note_toggle_request("rightBar", false);
        device.note_toggle_request("leftBar", false);
        let report = packet("status", &[0xaa, 0x33, 0x10]);
        merge_iot_packet(&mut device, "H6046", &report);
        let bars = device.lit_bars.unwrap();
        assert_eq!((bars.left, bars.right), (false, true));
        assert_eq!(device.requested_toggle("leftBar"), None, "confirmed");
        assert_eq!(device.requested_toggle("rightBar"), Some(false));
        assert!(!report.announces_bar_change("H6046"));

        // It does not name the bars, so the lamp is asked for its status
        let ack = packet("ptReal", &[0x33, 0x33, 0x00]);
        merge_iot_packet(&mut device, "H6046", &ack);
        assert_eq!(device.lit_bars, Some(bars));
        assert!(ack.announces_bar_change("H6046"));
        assert!(!ack.announces_bar_change("H6061"));

        // Elsewhere the same bytes may mean something else
        let mut other = Device::new("H6061", "AA:BB:CC:DD:EE:FF:60:61");
        merge_iot_packet(&mut other, "H6061", &report);
        assert_eq!(other.lit_bars, None);
    }

    #[test]
    fn h2800_iot_decodes_zones_and_gradient() {
        use crate::service::device::ZoneState;

        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");

        // Captured H2800 status push: on, brightness 60, 3000K, gradient ON,
        // ambient ON, wall_wash OFF, desk ON.
        let status_pkt: Packet =
            from_json(include_str!("../../test-data/h2800-iot-status.json")).unwrap();
        merge_iot_packet(&mut device, "H2800", &status_pkt);

        let status = device
            .iot_device_status
            .as_ref()
            .expect("iot status must be set");
        assert!(status.on);
        assert_eq!(status.brightness, 60);
        assert_eq!(status.color_temperature_kelvin, 3000);
        assert_eq!(
            device.zone_state,
            ZoneState {
                ambient: Some(true),
                wall_wash: Some(false),
                desk: Some(true),
            }
        );
        assert_eq!(device.gradient_state, Some(true));

        // Echoed ptReal ACK packets (33 36 / 33 a3) must not clobber cached state.
        let echo_pkt: Packet = from_json(
            r#"{
                "sku": "H2800",
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "cmd": "ptReal",
                "state": {},
                "op": {
                    "command": [
                        "MzYAAAAAAAAAAAAAAAAAAAAAAAU=",
                        "M6MBAAAAAAAAAAAAAAAAAAAAAJM="
                    ]
                }
            }"#,
        )
        .unwrap();
        merge_iot_packet(&mut device, "H2800", &echo_pkt);
        assert_eq!(
            device.zone_state,
            ZoneState {
                ambient: Some(true),
                wall_wash: Some(false),
                desk: Some(true),
            }
        );
        assert_eq!(device.gradient_state, Some(true));

        // Subsequent status push flipping gradient OFF and all zones OFF.
        let off_pkt: Packet = from_json(
            r#"{
                "sku": "H2800",
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "cmd": "status",
                "state": {"onOff": 0, "brightness": 60, "colorTemInKelvin": 0},
                "op": {
                    "command": [
                        "qgUVAAAAAAAAAAAAAAAAAAAAALo=",
                        "qjYAAAAAAAAAAAAAAAAAAAAAAJw="
                    ]
                }
            }"#,
        )
        .unwrap();
        merge_iot_packet(&mut device, "H2800", &off_pkt);
        assert!(!device.iot_device_status.unwrap().on);
        assert_eq!(
            device.zone_state,
            ZoneState {
                ambient: Some(false),
                wall_wash: Some(false),
                desk: Some(false),
            }
        );
        assert_eq!(device.gradient_state, Some(false));
    }

    /// An IoT status of on and red, ten minutes old, then a newer LAN one of
    /// off and blue
    fn device_with_newer_lan_status() -> Device {
        let mut device = Device::new("H607C", "30:F2:AA:BB:CC:DD:EE:FF");
        device.iot_device_status = Some(DeviceStatus {
            on: true,
            brightness: 10,
            color: DeviceColor { r: 255, g: 0, b: 0 },
            color_temperature_kelvin: 0,
            mode: Some(5),
        });
        device.last_iot_device_status_update = Some(Utc::now() - chrono::Duration::minutes(10));
        device.set_lan_device_status(DeviceStatus {
            on: false,
            brightness: 80,
            color: DeviceColor { r: 0, g: 0, b: 255 },
            ..DeviceStatus::default()
        });
        device
    }

    fn merge_state(device: &mut Device, state: &str) {
        let packet: Packet = serde_json::from_str(&format!(
            r#"{{"sku":"H607C","device":"30:F2:AA:BB:CC:DD:EE:FF","cmd":"status","state":{state}}}"#
        ))
        .unwrap();
        merge_iot_packet(device, "H607C", &packet);
    }

    #[test]
    fn a_mode_alone_does_not_make_an_old_iot_status_current() {
        let mut device = device_with_newer_lan_status();
        merge_state(&mut device, r#"{"mode":7}"#);

        let state = device.device_state().expect("device state");
        assert!(!state.on, "the newer LAN status stands");
        assert_eq!(state.color, DeviceColor { r: 0, g: 0, b: 255 });
        assert_eq!(state.mode, Some(7), "the mode is still taken");
    }

    #[test]
    fn a_mode_alone_does_not_report_a_light_as_off() {
        let mut device = Device::new("H607C", "30:F2:AA:BB:CC:DD:EE:FF");
        merge_state(&mut device, r#"{"mode":7}"#);
        assert!(device.device_state().is_none());

        device.set_lan_device_status(DeviceStatus {
            on: true,
            ..DeviceStatus::default()
        });
        let state = device.device_state().expect("device state");
        assert!(state.on);
        assert_eq!(state.mode, Some(7));
    }

    #[test]
    fn what_a_packet_leaves_out_comes_from_the_newest_status() {
        let mut device = device_with_newer_lan_status();
        merge_state(&mut device, r#"{"onOff":1}"#);

        let state = device.device_state().expect("device state");
        assert!(state.on);
        assert_eq!(state.brightness, 80);
        assert_eq!(state.color, DeviceColor { r: 0, g: 0, b: 255 });
    }

    #[test]
    fn empty_state_iot_packet_does_not_restamp_iot_device_status() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");
        let old_stamp = Utc::now() - chrono::Duration::minutes(10);
        device.iot_device_status = Some(DeviceStatus {
            on: false,
            brightness: 10,
            ..DeviceStatus::default()
        });
        device.last_iot_device_status_update = Some(old_stamp);

        // Fresh LAN status says the light is ON; an IoT settings readback with
        // `"state": {}` must not refresh `last_iot_device_status_update` and
        // let the old IoT "off" status override LAN.
        device.set_lan_device_status(DeviceStatus {
            on: true,
            brightness: 80,
            ..DeviceStatus::default()
        });

        let settings_pkt: Packet =
            from_json(include_str!("../../test-data/h2800-iot-settings.json")).unwrap();
        merge_iot_packet(&mut device, "H2800", &settings_pkt);

        assert_eq!(device.last_iot_device_status_update, Some(old_stamp));
        let effective = device.device_state().expect("device state");
        assert!(effective.on, "stale IoT off status must not override LAN");
        assert_eq!(effective.brightness, 80);
    }

    #[test]
    fn h2800_empty_state_settings_reply_keeps_light_state_and_scene_report_applies() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");
        device.set_scene_names_by_code([(33305u16, "Neon City".to_string())].into_iter().collect());
        let old_stamp = Utc::now() - chrono::Duration::minutes(10);
        let cached = DeviceStatus {
            on: true,
            brightness: 42,
            color: DeviceColor { r: 1, g: 2, b: 3 },
            color_temperature_kelvin: 0,
            mode: Some(7),
        };
        device.iot_device_status = Some(cached.clone());
        device.last_iot_device_status_update = Some(old_stamp);

        // A settings reply with `"state": {}` is decoded, but leaves the
        // cached light state, its stamp, and the scene alone.
        let settings_pkt: Packet =
            from_json(include_str!("../../test-data/h2800-iot-settings.json")).unwrap();
        merge_iot_packet(&mut device, "H2800", &settings_pkt);
        assert_eq!(device.iot_device_status, Some(cached.clone()));
        assert_eq!(device.last_iot_device_status_update, Some(old_stamp));
        assert_eq!(device.hardware_settings.power_memory, Some(2));
        assert!(device.hardware_settings.button_indicator.is_some());
        assert_eq!(device.active_scene_name(), None);
        assert_eq!(device.last_iot_mode_update, None);

        // A scene report (`aa 05 04`, "Neon City") in the same kind of packet
        // still names the scene, and still leaves the light state alone.
        let scene_pkt: Packet = from_json(
            r#"{
                "sku": "H2800",
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "cmd": "ptReal",
                "state": {},
                "op": { "command": ["qgUEGYIAAAAAAAAAAAAAAAAAADA="] }
            }"#,
        )
        .unwrap();
        merge_iot_packet(&mut device, "H2800", &scene_pkt);
        assert_eq!(device.active_scene_name(), Some("Neon City"));
        assert_eq!(device.iot_device_status, Some(cached));
        assert_eq!(device.last_iot_device_status_update, Some(old_stamp));
    }

    #[test]
    fn h2800_iot_decodes_hardware_settings_and_ignores_non_settings_subpages() {
        let mut device = Device::new("H2800", "AA:BB:CC:DD:EE:FF:11:22");

        let settings_pkt: Packet =
            from_json(include_str!("../../test-data/h2800-iot-settings.json")).unwrap();

        merge_iot_packet(&mut device, "H2800", &settings_pkt);

        assert_eq!(device.hardware_settings.power_memory, Some(2));
        assert_eq!(device.hardware_settings.brightness_pref, Some(1));
        assert_eq!(
            device.hardware_settings.button_indicator,
            Some(crate::ble::ButtonIndicatorConfig {
                on: true,
                tail: [0; 16],
            })
        );
        assert_eq!(
            device.hardware_settings.radar_config,
            Some(crate::ble::H2800RadarConfig {
                enabled: true,
                start_hour: 0,
                start_minute: 0,
                duration_hours: 23,
                duration_minutes: 59,
                days_mask: 0xff,
                distance_code: crate::ble::H2800RadarConfig::DISTANCE_80CM,
                delay_seconds: 30,
                ..crate::ble::H2800RadarConfig::default()
            })
        );
        assert!(device.hardware_settings.radar_config_read_at.is_some());

        // Non-settings sub-registers (`aa 4b 01 01 00 00` and `aa 47 00 ...`)
        // must not overwrite the previously decoded values.
        let noise_pkt: Packet = from_json(
            r#"{
                "sku": "H2800",
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "cmd": "ptReal",
                "state": {},
                "op": {
                    "command": [
                        "qksBAQAAAAAAAAAAAAAAAAAAAOE=",
                        "qkcAAAAAAAAAAAAAAAAAAAAAAO0="
                    ]
                }
            }"#,
        )
        .unwrap();
        merge_iot_packet(&mut device, "H2800", &noise_pkt);

        assert_eq!(device.hardware_settings.brightness_pref, Some(1));
        assert_eq!(
            device.hardware_settings.radar_config.unwrap().delay_seconds,
            30
        );

        // Settings change ACK (`a3 5e 01 ... fc`) triggers an immediate
        // `aa 47 01` readback for H2800, and nothing for unrelated SKUs or
        // `aa ...` readback replies.
        let radar_ack_pkt: Packet = from_json(
            r#"{
                "sku": "H2800",
                "device": "AA:BB:CC:DD:EE:FF:11:22",
                "cmd": "ptReal",
                "state": {},
                "op": {
                    "command": [
                        "o14BAAAAAAAAAAAAAAAAAAAAAPw="
                    ]
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            settings_change_ack_readbacks(&device, &radar_ack_pkt),
            crate::ble::query_h2800_radar_config().base64()
        );
        assert!(settings_change_ack_readbacks(&device, &settings_pkt).is_empty());
        let other_device = Device::new("H60A1", "AA:BB:CC:DD:EE:FF:11:33");
        assert!(settings_change_ack_readbacks(&other_device, &radar_ack_pkt).is_empty());

        // Back-to-back duplicate change ACKs within the dedup window only
        // trigger one readback; after the window elapses, a new change fires.
        let mut dedup = ReadbackDeduplicator::default();
        let t0 = tokio::time::Instant::now();
        let q = crate::ble::query_h2800_radar_config().base64();
        assert_eq!(dedup.filter("DEV1", q.clone(), t0), q);
        assert!(dedup
            .filter("DEV1", q.clone(), t0 + Duration::from_millis(100))
            .is_empty());
        assert_eq!(
            dedup.filter("DEV1", q.clone(), t0 + CHANGE_ACK_READBACK_DEDUP_WINDOW),
            q
        );
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod rice_cooker_test {
    use super::*;

    /// Verbatim H7180 `multiSync` push from the 2026-09-01 capture,
    /// 07:10:32: program 3 was started from the
    /// Govee app with a 113.00°F (45°C) set temperature. Only the
    /// device id and transaction are anonymized; the frames are real.
    const H7180_PROGRAM_3_MULTISYNC: &str = r#"{
        "proType": 2,
        "sku": "H7180",
        "device": "16:03:AA:BB:CC:DD:EE:FF",
        "softVersion": "1.00.23",
        "wifiSoftVersion": "1.00.23",
        "cmd": "multiSync",
        "type": 0,
        "transaction": "u_0",
        "pactType": 2,
        "pactCode": 1,
        "state": {"result": 1},
        "op": {"command": [
            "qgUAAwAAAAAAAAAAAAAAAAAAAKw=",
            "qgUDAEYAAAEsJALQAQAAAAABADE=",
            "qhkDAQAAAAAAAAAAAAAAAAAAALE="
        ]}
    }"#;

    #[test]
    fn rice_cooker_multisync_populates_program_state() {
        let mut device = Device::new("H7180", "16:03:AA:BB:CC:DD:EE:FF");

        let packet: Packet = serde_json::from_str(H7180_PROGRAM_3_MULTISYNC).unwrap();
        merge_iot_packet(&mut device, "H7180", &packet);

        assert_eq!(device.rice_cooker_program, Some(3));
        assert_eq!(device.rice_cooker_phase, Some(1));
        let params = device.rice_cooker_params.expect("program params decoded");
        assert_eq!(params.program, 3);
        assert_eq!(params.set_temperature_centi_fahrenheit(), Some(11300));
    }

    /// Verbatim idle `cmd:"status"` reply from the same capture
    /// (07:09:35): nine report frames, most of which are still
    /// undecoded families — they must merge without effect while the
    /// program/phase frames land, and `onOff:0` must flow through.
    #[test]
    fn rice_cooker_idle_status_reports_standby() {
        let payload = r#"{
            "proType": 2,
            "sku": "H7180",
            "device": "16:03:AA:BB:CC:DD:EE:FF",
            "softVersion": "1.00.23",
            "wifiSoftVersion": "1.00.23",
            "cmd": "status",
            "type": 0,
            "transaction": "x_0",
            "pactType": 2,
            "pactCode": 1,
            "state": {"onOff": 0, "sta": {"stc": "19_0_55_669620"}, "result": 1},
            "op": {"command": [
                "qhcAAAAAAAAAAAAAAAAAAAAAAL0=",
                "qgUAAAAAAAAAAAAAAAAAAAAAAK8=",
                "qgUAAAAAAAAAAAAAAAAAAAAAAK8=",
                "qhkAAAAAAAAAAAAAAAAAAAAAALM=",
                "qhYA/////wEAAAAAAAAAAAAAAL0=",
                "qiIAMywC0AAAAAAAAAAAAAAAAEU=",
                "qiMAAAABAAAAAAAAAAAAAAAAAIg=",
                "qiQAAAAAAAAAAAAAAAAAAAAAAI4=",
                "qiUAAAAAAAAAAAAAAAAAAAAAAI8="
            ]}
        }"#;
        let mut device = Device::new("H7180", "16:03:AA:BB:CC:DD:EE:FF");

        let packet: Packet = serde_json::from_str(payload).unwrap();
        merge_iot_packet(&mut device, "H7180", &packet);

        assert_eq!(device.rice_cooker_program, Some(0));
        assert_eq!(device.rice_cooker_phase, Some(0));
        assert!(device.rice_cooker_params.is_none());
        let status = device.iot_device_status.as_ref().expect("status cached");
        assert!(!status.on);
    }

    /// Stop sequence (07:09:39 burst): after a program was active, a
    /// standby push must reset both program and phase.
    #[test]
    fn rice_cooker_standby_push_clears_active_program() {
        let mut device = Device::new("H7180", "16:03:AA:BB:CC:DD:EE:FF");

        let running: Packet = serde_json::from_str(H7180_PROGRAM_3_MULTISYNC).unwrap();
        merge_iot_packet(&mut device, "H7180", &running);

        let standby = r#"{
            "proType": 2,
            "sku": "H7180",
            "device": "16:03:AA:BB:CC:DD:EE:FF",
            "softVersion": "1.00.23",
            "wifiSoftVersion": "1.00.23",
            "cmd": "multiSync",
            "type": 0,
            "transaction": "u_1",
            "pactType": 2,
            "pactCode": 1,
            "state": {"result": 1},
            "op": {"command": [
                "qhkAAAAAAAAAAAAAAAAAAAAAALM=",
                "qgUAAAAAAAAAAAAAAAAAAAAAAK8="
            ]}
        }"#;
        let packet: Packet = serde_json::from_str(standby).unwrap();
        merge_iot_packet(&mut device, "H7180", &packet);

        assert_eq!(device.rice_cooker_program, Some(0));
        assert_eq!(device.rice_cooker_phase, Some(0));
        // The last program's parameter block remains as a residual
        // report, exactly as the device itself keeps sending it.
        assert!(device.rice_cooker_params.is_some());
    }
}
