use crate::lan_api::Client as LanClient;
use crate::opt_env_var;
use crate::platform_api::{DeviceType, GoveeApiClient};
use crate::service::account_login::{AccountLogin, LoginAction};
use crate::service::device::Device;
use crate::service::hass::{lan_offline_unavailable_enabled, spawn_hass_integration};
use crate::service::http::{bind_http_server, run_ingress_server, serve_http};
use crate::service::iot::start_iot_client;
use crate::service::platform_mqtt::{resolve_ca_location, start_platform_mqtt_client};
use crate::service::state::StateHandle;
use crate::undoc_api::{two_factor_prompt, AccountDevices, GoveeUndocumentedApi, TwoFactorPrompt};
use crate::version_info::govee_version;
use crate::UndocApiArguments;
use anyhow::Context;
use chrono::Utc;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use tokio::time::{sleep, Duration};

pub static POLL_INTERVAL: Lazy<chrono::Duration> = Lazy::new(|| chrono::Duration::seconds(900));

// Not a doc comment: clap would show it as the help of the command
#[derive(clap::Args, Debug)]
pub struct ListenArgs {
    /// The port on which the HTTP API will listen
    #[arg(long, default_value_t = 8056, env = "HTTP_PORT")]
    http_port: u16,

    /// The address on which the HTTP API will listen
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::new(0,0,0,0)), env = "HTTP_ADDR")]
    http_addr: IpAddr,
}

impl ListenArgs {
    /// Where another program on this machine reaches the HTTP API
    pub fn local_addr(&self) -> SocketAddr {
        let addr = match self.http_addr {
            IpAddr::V4(addr) if addr.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(addr) if addr.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            addr => addr,
        };
        SocketAddr::new(addr, self.http_port)
    }
}

#[derive(clap::Parser, Debug)]
pub struct ServeCommand {
    #[command(flatten)]
    listen: ListenArgs,
}

pub(crate) async fn poll_single_device(state: &StateHandle, device: &Device) -> anyhow::Result<()> {
    let now = Utc::now();

    // Reading an ignored device would only use up Govee's request limit
    if device.is_ignored() {
        return Ok(());
    }

    if device.is_ble_only_device() == Some(true) {
        // We can't poll this device, we have no ble support
        return Ok(());
    }

    // A device that has gone silent changes nothing, so nothing else would
    // tell Home Assistant when its Status reaches Missing
    state.report_if_missing(device).await;

    // Collect the device status via the LAN API, if possible.
    // This is partially redundant with the LAN discovery task,
    // but the timing of that is not as regular and predictable
    // because it employs exponential backoff.
    // Some Govee devices have bad firmware that will cause the
    // lights to flicker about a minute after polling, so it
    // is desirable to keep polling on a regular basis.
    // <https://github.com/wez/govee2mqtt/issues/250>
    if let Some(lan_device) = &device.lan_device {
        if let Some(client) = state.get_lan_client().await {
            match client.query_status_respecting_breaker(lan_device).await {
                Ok(status) => {
                    state
                        .device_mut(&lan_device.sku, &lan_device.device)
                        .await
                        .set_lan_device_status(status);
                    state.notify_of_state_change(&lan_device.device).await.ok();
                }
                // Nothing else would tell Home Assistant that it has gone
                Err(_) if lan_offline_unavailable_enabled() => {
                    let gone = state
                        .device_by_id(&lan_device.device)
                        .await
                        .is_some_and(|d| d.lan_stopped_answering(Utc::now()));
                    if gone {
                        state.notify_of_state_change(&lan_device.device).await.ok();
                    }
                }
                Err(_) => {}
            }
        }
    }

    if device.supports_energy_monitoring() {
        if let Err(err) = state.poll_energy_monitoring(device).await {
            log::error!("while polling energy monitoring for {device}: {err:#}");
        }
    }

    if device.reports_tank_water() {
        if let Err(err) = state.poll_tank_water(device).await {
            log::error!("while polling the tank of {device}: {err:#}");
        }
    }

    if device.reports_scene_when_asked() {
        if let Err(err) = state.poll_scene(device).await {
            log::error!("while polling the scene of {device}: {err:#}");
        }
    }

    if device.is_ceiling_fan() {
        if let Err(err) = state.poll_ceiling_fan(device).await {
            log::error!("while polling the fan of {device}: {err:#}");
        }
    }

    if device.supports_zone_toggles() || device.supports_hardware_settings() {
        if let Err(err) = state.poll_pt_real_status(device).await {
            log::error!("while polling ptReal status for {device}: {err:#}");
        }
    }

    let poll_interval = device.preferred_poll_interval();

    let can_update = match &device.last_polled {
        None => true,
        Some(last) => now - last > poll_interval,
    };

    if !can_update {
        return Ok(());
    }

    let needs_update = match device.regular_poll_updated() {
        None => true,
        Some(updated) => now - updated > poll_interval,
    };

    if !needs_update {
        return Ok(());
    }

    let needs_platform = device.needs_platform_poll();

    // Don't interrogate via HTTP if we can use the LAN.
    // If we have LAN and the device is stale, it is likely
    // offline and there is little sense in burning up request
    // quota to the platform API for it
    if device.lan_device.is_some() && !needs_platform {
        log::trace!("LAN-available device {device} needs a status update; it's likely offline.");
        return Ok(());
    }

    if !needs_platform && state.poll_iot_api(device).await? {
        return Ok(());
    }

    state.poll_platform_api(device).await?;

    // The platform API doesn't report a kettle's heating state or its
    // keep-warm countdown, and the kettle only pushes those when
    // something changes. While it is on, also ask for an IoT status
    // report, which doesn't count against the platform API quota.
    if device.device_type() == DeviceType::Kettle
        && device.device_state().map(|s| s.on).unwrap_or(false)
    {
        state.poll_iot_api(device).await?;
    }

    Ok(())
}

async fn periodic_state_poll(state: StateHandle) -> anyhow::Result<()> {
    sleep(Duration::from_secs(20)).await;
    loop {
        for d in state.devices().await {
            if let Err(err) = poll_single_device(&state, &d).await {
                log::error!("while polling {d}: {err:#}");
            }
        }

        sleep(Duration::from_secs(30)).await;
    }
}

async fn enumerate_devices_via_platform_api(
    state: StateHandle,
    client: Option<GoveeApiClient>,
) -> anyhow::Result<()> {
    let client = match client {
        Some(client) => client,
        None => match state.get_platform_client().await {
            Some(client) => client,
            None => return Ok(()),
        },
    };

    log::info!("Querying platform API for device list");
    for info in client.get_devices().await? {
        let mut device = state.device_mut(&info.sku, &info.device).await;
        device.set_http_device_info(info);
    }
    Ok(())
}

/// Reads the account's devices and rooms. Returns whether Govee was reached;
/// when it was not, its last known device list was used. `needs_start` is for
/// the first call, which has the AWS IoT client still to start.
async fn enumerate_devices_via_undo_api(
    state: StateHandle,
    client: &GoveeUndocumentedApi,
    needs_start: bool,
    args: &UndocApiArguments,
) -> anyhow::Result<bool> {
    log::info!("Querying undocumented API for device + room list");
    let AccountDevices {
        account,
        devices: info,
    } = client.get_device_list_resilient().await?;
    let mut group_by_id = HashMap::new();
    for group in info.groups {
        group_by_id.insert(group.group_id, group.group_name);
    }
    for entry in info.devices {
        let id = entry.device.clone();
        let room_name = group_by_id.get(&entry.group_id).map(|name| name.as_str());
        let battery_changed = {
            let mut device = state.device_mut(&entry.sku, &entry.device).await;
            let before = device.battery_percent();
            device.set_undoc_device_info(entry, room_name);
            before.is_some() && device.battery_percent() != before
        };
        // Nothing else tells Home Assistant about a new battery level
        if battery_changed {
            if let Err(err) = state.notify_of_state_change(&id).await {
                log::warn!("while reporting a battery level: {err:#}");
            }
        }
    }

    let reached = account.is_some();
    match account {
        // Not yet started, because Govee could not be reached at startup
        Some(acct) if needs_start || state.get_iot_client().await.is_none() => {
            start_iot_client(args, state.clone(), Some(acct)).await?;
        }
        Some(_) => {}
        None => log::warn!(
            "Govee could not be reached, so its last known device list is used. \
             Live updates from Govee start once it can be reached again."
        ),
    }
    Ok(reached)
}

/// Signs in to the Govee account with `attempt`, which returns whether Govee
/// was reached. When Govee wants a verification code, this waits for the web
/// page to supply one, or to ask for another email with `resend`, instead of
/// failing. It does not try again by itself meanwhile: each try without a code
/// can have Govee send a new email, and a new code makes the previous one
/// useless.
///
/// Any other outcome is returned at once, whether or not a code was asked for
/// before it: a failure that is not about the code would not be mended by
/// another one. The periodic discovery then tries again soon.
async fn sign_in_with_page<A, AFut, R, RFut>(
    login: &AccountLogin,
    mut client: GoveeUndocumentedApi,
    mut attempt: A,
    mut resend: R,
) -> anyhow::Result<()>
where
    A: FnMut(GoveeUndocumentedApi) -> AFut,
    AFut: Future<Output = anyhow::Result<bool>>,
    R: FnMut(GoveeUndocumentedApi) -> RFut,
    RFut: Future<Output = anyhow::Result<()>>,
{
    // A code from GOVEE_2FA_CODE may be left over from an earlier sign-in
    let mut code_is_from_configuration = client.has_code();
    let mut code_was_entered = false;

    loop {
        let prompt = match attempt(client.clone()).await {
            Ok(true) => {
                login.signed_in();
                return Ok(());
            }
            Ok(false) => {
                // The saved device list was used. The next discovery tries
                // again, and asks for a code again if Govee still wants one.
                login.retrying(code_was_entered);
                return Ok(());
            }
            Err(err) => match two_factor_prompt(&err) {
                Some(TwoFactorPrompt::CodeRejected) if code_is_from_configuration => {
                    log::warn!(
                        "Govee rejected the verification code from GOVEE_2FA_CODE, \
                         so the sign-in is tried again without it. Remove it from \
                         the configuration."
                    );
                    code_is_from_configuration = false;
                    client = client.with_code(None);
                    continue;
                }
                Some(prompt) => {
                    log::warn!("{err:#}");
                    prompt
                }
                None => {
                    login.retrying(code_was_entered);
                    return Err(err);
                }
            },
        };
        code_is_from_configuration = false;
        login.code_required(prompt);

        loop {
            match login.wait_for_action().await {
                LoginAction::Code(code) => {
                    code_was_entered = true;
                    client = client.with_code(Some(code));
                    break;
                }
                LoginAction::Resend => match resend(client.clone()).await {
                    Ok(()) => login.resend_finished(true),
                    Err(err) => {
                        log::warn!("Could not request a Govee 2FA verification code: {err:#}");
                        login.resend_finished(false);
                    }
                },
            }
        }
    }
}

/// [`sign_in_with_page`] for the real account
async fn sign_in_and_enumerate(
    state: &StateHandle,
    client: GoveeUndocumentedApi,
    at_startup: bool,
    args: &UndocApiArguments,
) -> anyhow::Result<()> {
    sign_in_with_page(
        state.account_login(),
        client,
        |client| {
            let state = state.clone();
            async move { enumerate_devices_via_undo_api(state, &client, at_startup, args).await }
        },
        |client| async move { client.resend_2fa_code().await },
    )
    .await
}

const ISSUE_76_EXPLANATION: &str = "\
    Startup paused: Govee's API did not return your device list, and there is\n\
    no saved copy from an earlier start to fall back on.\n\
    Continuing without it would cause devices to get new, less descriptive\n\
    entity IDs in Home Assistant, which can break automations and dashboards.\n\
    \n\
    Workaround: remove your Govee API credentials from the configuration.\n\
    This limits govee2mqtt to LAN-only control (no cloud-only devices,\n\
    less descriptive entity names).\n\
    \n\
    Details: https://github.com/wez/govee2mqtt/issues/76";

impl ServeCommand {
    pub async fn run(&self, args: &crate::Args) -> anyhow::Result<()> {
        log::info!("Starting service. version {}", govee_version());
        let state = Arc::new(crate::service::state::State::new());

        // The web page comes first: it is where a verification code for the
        // Govee account is entered, which the sign-in below may wait for.
        let ListenArgs {
            http_addr,
            http_port,
        } = self.listen;
        let http_listener = bind_http_server(http_addr, http_port)
            .await
            .with_context(|| format!("Starting HTTP service on {http_addr}:{http_port}"))?;
        let http_server = tokio::spawn(serve_http(state.clone(), http_listener));

        // Set by the add-on; the web page still works without it
        match opt_env_var::<u16>("GOVEE_INGRESS_PORT") {
            Ok(Some(port)) if port != 0 => {
                let state = state.clone();
                tokio::spawn(async move {
                    if let Err(err) = run_ingress_server(state, port).await {
                        log::error!("{err:#}");
                    }
                });
            }
            Ok(_) => {}
            Err(err) => log::warn!("ignoring GOVEE_INGRESS_PORT: {err:#}"),
        }

        // First, use the HTTP APIs to determine the list of devices and
        // their names.

        // Said before the Platform API is asked, so that a web page opened
        // meanwhile knows a sign-in is coming
        if args.undoc_args.api_client().is_ok() {
            state.account_login().signing_in();
        }

        if let Ok(client) = args.api_args.api_client() {
            if let Err(err) =
                enumerate_devices_via_platform_api(state.clone(), Some(client.clone())).await
            {
                anyhow::bail!(
                    "Error during initial platform API discovery: {err:#}\n{ISSUE_76_EXPLANATION}"
                );
            }

            // only record the client after we've completed the
            // initial platform disco attempt
            state.set_platform_client(client).await;

            // spawn periodic discovery task
            let state = state.clone();
            tokio::spawn(async move {
                loop {
                    sleep(Duration::from_secs(600)).await;
                    if let Err(err) = enumerate_devices_via_platform_api(state.clone(), None).await
                    {
                        log::error!("Error during periodic platform API discovery: {err:#}");
                    }
                }
            });
        }
        if let Ok(client) = args.undoc_args.api_client() {
            // Home Assistant is told about the devices only after this, so
            // that they are named from the account's list
            if let Err(err) =
                sign_in_and_enumerate(&state, client.clone(), true, &args.undoc_args).await
            {
                anyhow::bail!(
                    "Error during initial undoc API discovery: {err:#}\n{ISSUE_76_EXPLANATION}"
                );
            }

            // only record the client after we've completed the
            // initial undoc disco attempt
            state.set_undoc_client(client.not_for_sign_in()).await;

            // spawn periodic discovery task
            let state = state.clone();
            let args = args.undoc_args.clone();
            tokio::spawn(async move {
                loop {
                    // Sooner after a sign-in that could not be completed,
                    // as someone may be waiting at the web page for it
                    let wait = if state.account_login().take_retry_soon() {
                        120
                    } else {
                        600
                    };
                    sleep(Duration::from_secs(wait)).await;
                    let Some(client) = state.get_undoc_client().await else {
                        continue;
                    };
                    if let Err(err) =
                        sign_in_and_enumerate(&state, client.for_sign_in(), false, &args).await
                    {
                        log::error!("Error during periodic undoc API discovery: {err:#}");
                    }
                }
            });
        }

        // Now start LAN discovery

        let options = args.lan_disco_args.to_disco_options()?;
        if !options.is_empty() {
            log::info!("Starting LAN discovery");
            let state = state.clone();
            let (client, mut scan) = LanClient::new(options).await?;

            state.set_lan_client(client.clone()).await;

            tokio::spawn(async move {
                while let Some(lan_device) = scan.recv().await {
                    log::trace!("LAN disco: {lan_device:?}");
                    state
                        .device_mut(&lan_device.sku, &lan_device.device)
                        .await
                        .set_lan_device(lan_device.clone());

                    let state = state.clone();
                    let client = client.clone();
                    tokio::spawn(async move {
                        if let Ok(status) =
                            client.query_status_respecting_breaker(&lan_device).await
                        {
                            state
                                .device_mut(&lan_device.sku, &lan_device.device)
                                .await
                                .set_lan_device_status(status);

                            log::trace!("LAN disco: update and notify {}", lan_device.device);
                            state.notify_of_state_change(&lan_device.device).await.ok();
                        }
                    });
                }
            });

            // A query_status retry cycle is ~2.45s with default policy;
            // we show a warning for devices that didn't respond in the
            // section below, so in the interest of reducing false
            // positives we wait a few cycles' worth to provide
            // high-signal warnings.
            log::info!("Waiting 10 seconds for LAN API discovery");
            sleep(Duration::from_secs(10)).await;
        }

        log::info!("Devices returned from Govee's APIs");
        for device in state.devices().await {
            log::info!("{device}");
            if let Some(lan) = &device.lan_device {
                log::info!("  LAN API: ip={:?}", lan.ip);
            }
            if let Some(http_info) = &device.http_device_info {
                let kind = &http_info.device_type;
                let rgb = http_info.supports_rgb();
                let bright = http_info.supports_brightness();
                let color_temp = http_info.get_color_temperature_range();
                let segment_rgb = http_info.supports_segmented_rgb();
                log::info!(
                    "  Platform API: {kind}. supports_rgb={rgb} supports_brightness={bright}"
                );
                log::info!("                color_temp={color_temp:?} segment_rgb={segment_rgb:?}");
                log::trace!("{http_info:#?}");
            }
            if let Some(undoc) = &device.undoc_device_info {
                let room = &undoc.room_name;
                let supports_iot = undoc.entry.device_ext.device_settings.topic.is_some();
                let ble_only = undoc.entry.device_ext.device_settings.wifi_name.is_none();
                log::info!(
                    "  Undoc: room={room:?} supports_iot={supports_iot} ble_only={ble_only}"
                );
                log::trace!("{undoc:#?}");
            }
            if let Some(quirk) = device.resolve_quirk() {
                log::info!("  {quirk:?}");

                // Sanity check for LAN devices: if we don't see an API for it,
                // it may indicate a networking issue
                if quirk.lan_api_capable && device.lan_device.is_none() {
                    log::warn!(
                        "  This device should be available via the LAN API, \
                        but didn't respond to probing yet. Possible causes:"
                    );
                    log::warn!("  1) LAN API needs to be enabled in the Govee Home App.");
                    log::warn!("  2) The device is offline.");
                    log::warn!("  3) A network configuration issue is preventing communication.");
                    log::warn!(
                        "  4) The device needs a firmware update before it can enable LAN API."
                    );
                    log::warn!(
                        "  5) The hardware version of the device is too old to enable the LAN API."
                    );
                }
            } else if device.is_ble_only_device() == Some(true) {
                log::info!(
                    "  Bluetooth only: this bridge cannot read or control it, \
                    so it gets no entities in Home Assistant."
                );
            } else if device.http_device_info.is_none() {
                log::warn!("  Unknown device type. Cannot map to Home Assistant.");
                if state.get_platform_client().await.is_none() {
                    log::warn!(
                        "  Recommendation: configure your Govee API Key so that \
                                  metadata can be fetched from Govee"
                    );
                }
            }

            log::info!("");
        }

        // Start periodic status polling
        {
            let state = state.clone();
            tokio::spawn(async move {
                if let Err(err) = periodic_state_poll(state).await {
                    log::error!("periodic_state_poll: {err:#}");
                }
            });
        }

        // start advertising on local mqtt
        spawn_hass_integration(state.clone(), &args.hass_args).await?;

        // Subscribe to Govee's cloud MQTT broker for device events (eg:
        // ice-maker-full, water-empty, presence). This needs the platform API
        // key and is what surfaces those events to Home Assistant without
        // requiring a separate Mosquitto bridge.
        // <https://github.com/wez/govee2mqtt/issues/343>
        if state.get_platform_client().await.is_some() && args.api_args.platform_mqtt_enabled() {
            match args.api_args.api_key() {
                Ok(api_key) => match resolve_ca_location(args.api_args.platform_mqtt_ca.clone()) {
                    Ok(ca) => start_platform_mqtt_client(api_key, state.clone(), ca),
                    Err(err) => {
                        log::error!("platform MQTT: not subscribing to device events: {err:#}")
                    }
                },
                Err(err) => {
                    log::warn!("platform MQTT: no API key available; not subscribing: {err:#}")
                }
            }
        }

        http_server.await.context("the HTTP server task ended")
    }
}

#[cfg(test)]
mod listen_test {
    use super::*;

    #[test]
    fn the_http_api_is_reached_where_it_listens() {
        let reached = |addr: &str| {
            ListenArgs {
                http_port: 8057,
                http_addr: addr.parse().unwrap(),
            }
            .local_addr()
            .to_string()
        };
        assert_eq!(reached("0.0.0.0"), "127.0.0.1:8057");
        assert_eq!(reached("::"), "[::1]:8057");
        assert_eq!(reached("192.168.1.2"), "192.168.1.2:8057");
    }
}

#[cfg(test)]
mod sign_in_test {
    use super::*;
    use crate::service::account_login::LoginPhase;
    use crate::undoc_api::two_factor_error_for_test;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn client() -> GoveeUndocumentedApi {
        GoveeUndocumentedApi::new("a@b.com", "pw")
    }

    async fn never_resend(_: GoveeUndocumentedApi) -> anyhow::Result<()> {
        panic!("no email should be asked for")
    }

    /// Waits until the sign-in asks the web page for a code
    async fn until_asked(login: &AccountLogin) -> Option<TwoFactorPrompt> {
        until(|| login.status().state == LoginPhase::CodeRequired).await;
        login.status().prompt
    }

    /// Lets the sign-in run until `done`. Fails rather than hangs if that
    /// never comes, as when the sign-in returned early.
    async fn until(done: impl Fn() -> bool) {
        for _ in 0..100_000 {
            if done() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the sign-in did not get there");
    }

    /// One answer per attempt, in order; records whether each had a code
    struct Script {
        answers: Mutex<Vec<anyhow::Result<bool>>>,
        had_code: Mutex<Vec<bool>>,
    }

    impl Script {
        fn new(mut answers: Vec<anyhow::Result<bool>>) -> Self {
            answers.reverse();
            Self {
                answers: Mutex::new(answers),
                had_code: Mutex::new(vec![]),
            }
        }

        async fn attempt(&self, client: GoveeUndocumentedApi) -> anyhow::Result<bool> {
            self.had_code.lock().unwrap().push(client.has_code());
            self.answers
                .lock()
                .unwrap()
                .pop()
                .expect("more attempts than the test expects")
        }

        fn had_code(&self) -> Vec<bool> {
            self.had_code.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn a_code_from_the_page_finishes_the_sign_in() {
        let login = AccountLogin::default();
        let script = Script::new(vec![
            Err(two_factor_error_for_test(TwoFactorPrompt::CodeSent)),
            Ok(true),
        ]);

        let (result, _) = tokio::join!(
            sign_in_with_page(&login, client(), |c| script.attempt(c), never_resend),
            async {
                assert_eq!(until_asked(&login).await, Some(TwoFactorPrompt::CodeSent));
                login.submit_code("123456").unwrap();
            }
        );

        result.unwrap();
        assert_eq!(login.status().state, LoginPhase::SignedIn);
        assert_eq!(script.had_code(), [false, true]);
    }

    #[tokio::test]
    async fn a_rejected_code_asks_again() {
        let login = AccountLogin::default();
        let script = Script::new(vec![
            Err(two_factor_error_for_test(TwoFactorPrompt::CodeSent)),
            Err(two_factor_error_for_test(TwoFactorPrompt::CodeRejected)),
            Ok(true),
        ]);

        let (result, _) = tokio::join!(
            sign_in_with_page(&login, client(), |c| script.attempt(c), never_resend),
            async {
                until_asked(&login).await;
                login.submit_code("111111").unwrap();
                until_asked(&login).await;
                assert_eq!(login.status().prompt, Some(TwoFactorPrompt::CodeRejected));
                assert!(
                    login.submit_code("222222").is_err(),
                    "too soon after the last"
                );
                login.age_last_code_for_test(Duration::from_secs(5));
                login.submit_code("222222").unwrap();
            }
        );

        result.unwrap();
        assert_eq!(login.status().state, LoginPhase::SignedIn);
        assert_eq!(script.had_code(), [false, true, true]);
    }

    #[tokio::test]
    async fn a_stale_configured_code_is_dropped_once() {
        let login = AccountLogin::default();
        let script = Script::new(vec![
            Err(two_factor_error_for_test(TwoFactorPrompt::CodeRejected)),
            Err(two_factor_error_for_test(TwoFactorPrompt::CodeSent)),
            Ok(true),
        ]);
        let configured = client().with_code(Some("old".to_string()));

        let (result, _) = tokio::join!(
            sign_in_with_page(&login, configured, |c| script.attempt(c), never_resend),
            async {
                assert_eq!(
                    until_asked(&login).await,
                    Some(TwoFactorPrompt::CodeSent),
                    "the stale code must lead to a new email, not to a rejection"
                );
                login.submit_code("123456").unwrap();
            }
        );

        result.unwrap();
        assert_eq!(script.had_code(), [true, false, true]);
    }

    #[tokio::test]
    async fn resend_asks_govee_and_reports_failure() {
        let login = AccountLogin::default();
        let script = Script::new(vec![
            // No email is recent, so asking for one is allowed at once
            Err(two_factor_error_for_test(TwoFactorPrompt::CodeRejected)),
            Ok(true),
        ]);
        let resends = AtomicUsize::new(0);
        let resend = |_: GoveeUndocumentedApi| async {
            match resends.fetch_add(1, Ordering::SeqCst) {
                0 => anyhow::bail!("no connection"),
                _ => Ok(()),
            }
        };

        let (result, _) = tokio::join!(
            sign_in_with_page(&login, client(), |c| script.attempt(c), resend),
            async {
                assert_eq!(
                    until_asked(&login).await,
                    Some(TwoFactorPrompt::CodeRejected)
                );
                login.request_resend().unwrap();
                until(|| login.status().prompt == Some(TwoFactorPrompt::CodeNotSent)).await;
                // Nothing was sent, so there is nothing to wait for
                assert_eq!(login.status().resend_in, 0);

                login.request_resend().unwrap();
                until(|| login.status().prompt == Some(TwoFactorPrompt::CodeSent)).await;
                assert!(login.request_resend().is_err(), "an email just went out");

                login.submit_code("123456").unwrap();
            }
        );

        result.unwrap();
        assert_eq!(resends.load(Ordering::SeqCst), 2);
        assert_eq!(login.status().state, LoginPhase::SignedIn);
    }

    /// A failure that is not about the code would not be mended by another
    /// code, so the page must not go on asking for one
    #[tokio::test]
    async fn a_failure_after_the_code_does_not_ask_again() {
        for failure in [Ok(false), Err(anyhow::anyhow!("device list unreadable"))] {
            let expect_err = failure.is_err();
            let login = AccountLogin::default();
            let script = Script::new(vec![
                Err(two_factor_error_for_test(TwoFactorPrompt::CodeSent)),
                failure,
            ]);

            let (result, _) = tokio::join!(
                sign_in_with_page(&login, client(), |c| script.attempt(c), never_resend),
                async {
                    until_asked(&login).await;
                    login.submit_code("111111").unwrap();
                }
            );

            assert_eq!(result.is_err(), expect_err);
            assert_eq!(login.status().state, LoginPhase::Retrying);
            // Someone may be waiting at the page, so once, and only once
            assert!(login.take_retry_soon());
            assert!(!login.take_retry_soon());
            assert_eq!(script.had_code(), [false, true]);
        }
    }

    #[tokio::test]
    async fn another_failure_is_returned_without_waiting() {
        let login = AccountLogin::default();
        login.signing_in();
        let script = Script::new(vec![Err(anyhow::anyhow!("wrong password"))]);

        let err = sign_in_with_page(&login, client(), |c| script.attempt(c), never_resend)
            .await
            .unwrap_err();

        assert_eq!(format!("{err:#}"), "wrong password");
        assert_eq!(login.status().state, LoginPhase::Retrying);
        // Each try is a login at Govee, so this keeps the usual pace
        assert!(!login.take_retry_soon());
    }

    #[tokio::test]
    async fn a_saved_list_does_not_wait() {
        let login = AccountLogin::default();
        login.signing_in();
        let script = Script::new(vec![Ok(false)]);

        sign_in_with_page(&login, client(), |c| script.attempt(c), never_resend)
            .await
            .unwrap();

        assert_eq!(login.status().state, LoginPhase::Retrying);
    }
}

#[cfg(test)]
mod poll_test {
    use super::*;
    use crate::lan_api::DeviceStatus;
    use crate::service::state::State;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Stands in for the Platform API: answers every state request with a
    /// device that is on, and counts them
    async fn state_server() -> (GoveeApiClient, Arc<AtomicUsize>) {
        use axum::routing::post;
        use axum::{Json, Router};

        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let app = Router::new().route(
            "/router/api/v1/device/state",
            post(move |Json(request): Json<serde_json::Value>| async move {
                count.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "requestId": "test", "code": 200, "msg": "success",
                    "payload": {
                        "sku": request["payload"]["sku"],
                        "device": request["payload"]["device"],
                        "capabilities": [{
                            "type": "devices.capabilities.on_off",
                            "instance": "powerSwitch",
                            "state": {"value": 1},
                        }],
                    },
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (GoveeApiClient::new_for_test("test-key", url), asked)
    }

    /// The Platform API poll brings what only that API reports. The answers of
    /// a device that the bridge asks every minute must not keep it away.
    #[tokio::test]
    async fn a_device_asked_every_minute_keeps_its_platform_api_poll() {
        let id = "AA:BB:CC:DD:EE:FF:00:01";
        for (sku, kind, expected) in [
            ("H6602", "devices.types.light", 1),
            ("H7145", "devices.types.humidifier", 1),
            // Any other goes by its newest state, whatever that came from
            ("H9999", "devices.types.light", 0),
        ] {
            let (client, asked) = state_server().await;
            let state = Arc::new(State::new());
            state.set_platform_client(client).await;
            let long_ago = Utc::now() - *POLL_INTERVAL - chrono::Duration::minutes(1);
            {
                let mut device = state.device_mut(sku, id).await;
                device.set_http_device_info(
                    serde_json::from_value(json!({
                        "sku": sku, "device": id, "deviceName": "test", "type": kind,
                        "capabilities": [],
                    }))
                    .unwrap(),
                );
                device.set_http_device_state(
                    serde_json::from_value(json!({"sku": sku, "device": id, "capabilities": []}))
                        .unwrap(),
                );
                device.last_http_device_state_update = Some(long_ago);
                device.last_polled = Some(long_ago);
                // What the device itself has just answered
                device.set_iot_device_status(DeviceStatus::default());
            }

            for _ in 0..2 {
                let device = state.device_by_id(id).await.unwrap();
                poll_single_device(&state, &device).await.unwrap();
            }

            // The second time its state is new, so once is enough
            assert_eq!(asked.load(Ordering::SeqCst), expected, "{sku}");
        }
    }
}
