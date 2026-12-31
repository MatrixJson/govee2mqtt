//! Connecting to the MQTT broker at start-up.
//!
//! Each attempt gets a client of its own. After a failed `Client::connect` the
//! library's own thread keeps trying. When it gets through between two of our
//! attempts, nobody is waiting for the answer any more, so the client logs out
//! and ends its thread. A later `connect` on that client then waits for an
//! answer that never comes. A broker that starts after the bridge runs into
//! this.

use crate::service::platform_mqtt::CaLocation;
use anyhow::Context;
use async_channel::{Receiver, TryRecvError};
use mosquitto_rs::{Client, Event, QoS};
use std::future::Future;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long the library waits before it restores a lost session by itself.
/// This is its own default.
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// The same until a session is up. The next attempt has a client of its own,
/// so a failed one has to stay quiet until it is dropped.
const PARKED_DELAY: Duration = Duration::from_secs(60 * 60);

/// How much longer than the keep-alive to wait for the library to close a
/// connection.
const RELEASE_MARGIN: Duration = Duration::from_secs(30);

/// How long the library's thread gets to go to sleep after `Disconnected`. It
/// sends that event from inside a callback, which is still running then.
const RELEASE_SETTLE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
pub struct ConnectTiming {
    /// How many failed attempts to accept before giving up
    pub attempts: usize,
    /// How long the broker may take to answer once the connection is open
    pub answer_timeout: Duration,
    /// Pause between two attempts
    pub retry_delay: Duration,
    /// MQTT keep-alive interval of the session
    pub keep_alive: Duration,
}

impl Default for ConnectTiming {
    fn default() -> Self {
        Self {
            attempts: 30,
            answer_timeout: Duration::from_secs(30),
            retry_delay: Duration::from_secs(2),
            keep_alive: Duration::from_secs(120),
        }
    }
}

pub struct BrokerConnect<'a> {
    pub host: &'a str,
    pub port: u16,
    pub username: Option<&'a str>,
    pub password: Option<&'a str>,
    pub tls_ca: Option<&'a CaLocation>,
    pub bind_address: Option<&'a str>,
    pub client_id: &'a str,
    /// The topic that gets "offline" when the session ends without a goodbye
    pub will_topic: &'a str,
    pub timing: ConnectTiming,
}

/// A client with the session settings, not connected yet, and its events.
/// Fails on settings the library does not accept.
fn new_client(cfg: &BrokerConnect<'_>) -> anyhow::Result<(Client, Receiver<Event>)> {
    let client = Client::with_id(cfg.client_id, true)?;
    client.set_last_will(cfg.will_topic, "offline", QoS::AtMostOnce, false)?;
    client.set_username_and_password(cfg.username, cfg.password)?;
    if let Some(ca) = cfg.tls_ca {
        ca.configure(&client)?;
    }
    client.set_reconnect_delay(PARKED_DELAY, PARKED_DELAY, false)?;
    let events = client
        .subscriber()
        .context("the mqtt subscriber was already taken")?;
    Ok((client, events))
}

/// Waits up to `limit` for `connect`, not counting its first poll. That one
/// looks up the name and opens the connection, and blocks until both are done.
async fn answer_within<T>(limit: Duration, connect: impl Future<Output = T>) -> Option<T> {
    let mut connect = std::pin::pin!(connect);
    tokio::select! {
        biased;
        answer = &mut connect => Some(answer),
        () = std::future::ready(()) => tokio::time::timeout(limit, connect).await.ok(),
    }
}

/// One attempt
async fn connect_once(
    client: &Client,
    events: &Receiver<Event>,
    cfg: &BrokerConnect<'_>,
) -> anyhow::Result<()> {
    let limit = cfg.timing.answer_timeout;
    let connect = client.connect(
        cfg.host,
        cfg.port.into(),
        cfg.timing.keep_alive,
        cfg.bind_address,
    );
    let status = answer_within(limit, connect)
        .await
        .with_context(|| format!("the broker did not answer within {limit:?}"))??;
    hand_over(client, events, limit).await?;
    log::info!(
        "Connected to mqtt broker {}:{}, status={status}",
        cfg.host,
        cfg.port
    );
    Ok(())
}

/// Leaves the session to the library, which restores a lost connection by
/// itself from here on.
///
/// When the connection has ended already, the library may have picked the long
/// delay before the short one was set. Nothing more comes from it then, and the
/// attempt has failed.
async fn hand_over(
    client: &Client,
    events: &Receiver<Event>,
    limit: Duration,
) -> anyhow::Result<()> {
    client.set_reconnect_delay(RECONNECT_DELAY, RECONNECT_DELAY, false)?;
    // The first event is `Connected`, which stays for the caller when nothing
    // follows it
    if events.len() < 2 {
        return Ok(());
    }
    let session = async {
        let mut up = false;
        while !up || !events.is_empty() {
            match events.recv().await {
                Ok(Event::Connected(status)) => up = status.is_successful(),
                Ok(Event::Disconnected(_)) => up = false,
                Ok(Event::Message(_)) => {}
                Err(_) => return false,
            }
        }
        true
    };
    if !tokio::time::timeout(limit, session).await.unwrap_or(false) {
        client.set_reconnect_delay(PARKED_DELAY, PARKED_DELAY, false)?;
        anyhow::bail!("the broker closed the connection right after accepting it");
    }
    Ok(())
}

/// Whether the attempt ended before there was a connection: nothing listens
/// there, or the name is unknown
fn never_connected(err: &anyhow::Error) -> bool {
    match err.downcast_ref() {
        Some(mosquitto_rs::Error::RejectedConnection(_)) | None => false,
        Some(_) => true,
    }
}

/// Drops the client of a failed attempt once the library has closed its
/// connection, or after `limit`.
///
/// Dropping a client cancels the library's thread. When that happens while the
/// thread closes the socket, the drop closes the same descriptor again, and by
/// then it can belong to another connection. After `Disconnected` the socket is
/// closed and the thread sleeps for `PARKED_DELAY`.
fn release(client: Client, events: Receiver<Event>, limit: Duration) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            match events.try_recv() {
                Ok(Event::Disconnected(_)) | Err(TryRecvError::Closed) => break,
                Ok(_) => {}
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        std::thread::sleep(RELEASE_SETTLE);
        drop(client);
    })
}

/// Connects to the broker and returns the client and its events. Gives up after
/// `timing.attempts` failed attempts, and at once on settings that the library
/// does not accept.
pub async fn connect_to_broker(
    cfg: &BrokerConnect<'_>,
) -> anyhow::Result<(Client, Receiver<Event>)> {
    let mut failed = 0;
    loop {
        let (client, events) = new_client(cfg)?;
        log::info!(
            "Attempting connection to mqtt broker {}:{}...",
            cfg.host,
            cfg.port
        );
        let Err(err) = connect_once(&client, &events, cfg).await else {
            return Ok((client, events));
        };
        log::error!(
            "Failed to connect to mqtt broker {}:{}: {err:#}",
            cfg.host,
            cfg.port
        );
        let limit = if never_connected(&err) {
            Duration::ZERO
        } else {
            // The library itself closes a connection that nobody answers on
            // when the keep-alive runs out
            cfg.timing.keep_alive + RELEASE_MARGIN
        };
        release(client, events, limit);

        failed += 1;
        if failed >= cfg.timing.attempts {
            return Err(err.context(format!(
                "Failed to connect to mqtt broker after {failed} attempts"
            )));
        }
        tokio::time::sleep(cfg.timing.retry_delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::mqtt_test_broker::{FakeBroker, Reply, Will};
    use std::mem::ManuallyDrop;

    /// Long enough for any machine. Only a hang reaches it.
    const HANG: Duration = Duration::from_secs(90);

    /// For attempts that are meant to time out
    fn fast_timing(attempts: usize) -> ConnectTiming {
        ConnectTiming {
            attempts,
            answer_timeout: Duration::from_secs(1),
            retry_delay: Duration::from_millis(20),
            keep_alive: Duration::from_secs(120),
        }
    }

    /// For attempts that are meant to be answered, however slow the machine is
    fn patient_timing(attempts: usize) -> ConnectTiming {
        ConnectTiming {
            answer_timeout: HANG,
            ..fast_timing(attempts)
        }
    }

    fn config(port: u16, timing: ConnectTiming) -> BrokerConnect<'static> {
        BrokerConnect {
            host: "127.0.0.1",
            port,
            username: None,
            password: None,
            tls_ca: None,
            bind_address: None,
            client_id: "govee2mqtt-test",
            will_topic: "gv2mqtt/availability",
            timing,
        }
    }

    /// Fails the test, instead of hanging it, when `future` does not finish
    async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
        tokio::time::timeout(HANG, future)
            .await
            .unwrap_or_else(|_| panic!("{what} did not finish within {HANG:?}"))
    }

    async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
        within(what, async {
            while !holds() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
    }

    type Session = ManuallyDrop<(Client, Receiver<Event>)>;

    async fn connect(cfg: &BrokerConnect<'_>) -> anyhow::Result<Session> {
        within("connect_to_broker", connect_to_broker(cfg))
            .await
            .map(ManuallyDrop::new)
    }

    async fn assert_usable(session: &Session) {
        within(
            "subscribe",
            session.0.subscribe("gv2mqtt/test/#", QoS::AtMostOnce),
        )
        .await
        .expect("the session is usable");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_silent_broker_costs_an_attempt_and_no_more() {
        let broker = FakeBroker::start(Reply::Connack(0));
        broker.script([Reply::Silent, Reply::Close, Reply::Silent]);
        let session = connect(&config(broker.port(), fast_timing(20)))
            .await
            .expect("an attempt after the silent ones is answered");
        assert!(broker.accepted() >= 4, "{}", broker.accepted());
        assert_usable(&session).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finds_a_broker_that_starts_between_two_attempts() {
        // Below the range that the other tests are given ports from
        let first = 20_000 + (std::process::id() % 10_000) as u16;
        let port = (first..32_000)
            .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
            .expect("a free port");
        let starter = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            FakeBroker::listen(port, Reply::Connack(0))
        });
        let timing = ConnectTiming {
            retry_delay: Duration::from_secs(2),
            ..patient_timing(1000)
        };
        let session = connect(&config(port, timing))
            .await
            .expect("the broker is found once it is up");
        let broker = starter.await.unwrap();
        assert_usable(&session).await;
        // The failed client did not try again by itself
        assert_eq!(broker.accepted(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_late_answer_does_not_spoil_the_next_attempt() {
        // Answered 500 ms after the limit, between two attempts
        let timing = ConnectTiming {
            retry_delay: Duration::from_secs(1),
            ..fast_timing(20)
        };
        let broker = FakeBroker::start(Reply::Connack(0));
        broker.script([Reply::ConnackAfter(Duration::from_millis(1500), 0)]);
        let session = connect(&config(broker.port(), timing))
            .await
            .expect("a later attempt connects");
        assert_usable(&session).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gives_up_after_the_attempt_limit() {
        let broker = FakeBroker::start(Reply::Connack(5));
        let err = connect(&config(broker.port(), patient_timing(3)))
            .await
            .err()
            .expect("every login is refused");
        assert!(format!("{err:#}").contains("after 3 attempts"), "{err:#}");
        assert_eq!(broker.accepted(), 3);

        // Nothing listens on this port
        let err = connect(&config(1, fast_timing(3)))
            .await
            .err()
            .expect("there is no broker");
        assert!(format!("{err:#}").contains("after 3 attempts"), "{err:#}");
        assert!(never_connected(&err), "{err:#}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_attempt_brings_the_login_and_the_last_will() {
        let broker = FakeBroker::start(Reply::Connack(0));
        broker.script([Reply::Connack(5)]);
        let cfg = BrokerConnect {
            username: Some("bridge"),
            password: Some("fixture-password"),
            ..config(broker.port(), patient_timing(5))
        };
        let _session = connect(&cfg).await.expect("the second attempt is accepted");
        let connects = broker.connects();
        assert_eq!(connects.len(), 2);
        for connect in connects {
            assert!(connect.clean_session);
            assert_eq!(connect.keep_alive, 120);
            // One id for all attempts: the broker then ends an abandoned
            // session, and sends its last will, when the next one starts
            assert_eq!(connect.client_id, "govee2mqtt-test");
            assert_eq!(connect.username.as_deref(), Some("bridge"));
            assert_eq!(connect.password.as_deref(), Some("fixture-password"));
            assert_eq!(
                connect.will,
                Some(Will {
                    topic: "gv2mqtt/availability".to_string(),
                    payload: "offline".to_string(),
                    qos: 0,
                    retain: false,
                })
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_closed_right_after_the_login_does_not_stay_dead() {
        let broker = FakeBroker::start(Reply::Connack(0));
        broker.script([Reply::AcceptThenClose]);
        let session = connect(&config(broker.port(), fast_timing(20)))
            .await
            .expect("the broker accepts the login");
        // Either the attempt noticed the end, or the library reconnects
        within("a usable session", async {
            while session
                .0
                .subscribe("gv2mqtt/test/#", QoS::AtMostOnce)
                .await
                .is_err()
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_library_restores_a_session_that_is_lost_later() {
        let broker = FakeBroker::start(Reply::Connack(0));
        let session = connect(&config(broker.port(), patient_timing(1)))
            .await
            .unwrap();
        broker.drop_connections();
        eventually("the reconnect", || broker.accepted() == 2).await;
        within("the events", async {
            let mut logins = 0;
            while logins < 2 {
                if let Event::Connected(_) = session.1.recv().await.unwrap() {
                    logins += 1;
                }
            }
        })
        .await;
        assert_usable(&session).await;
    }

    #[tokio::test]
    async fn the_time_limit_starts_once_the_connection_is_open() {
        // Blocks for longer than the limit, as a slow name lookup does
        let connect = async {
            std::thread::sleep(Duration::from_millis(300));
            tokio::time::sleep(Duration::from_millis(50)).await;
            "answer"
        };
        let answer = answer_within(Duration::from_millis(200), connect).await;
        assert_eq!(answer, Some("answer"));

        let never = answer_within(Duration::from_millis(100), std::future::pending::<()>());
        assert_eq!(within("the time limit", never).await, None);
    }

    /// Dropping a client hangs on Windows
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_client_goes_once_its_connection_is_closed() {
        let broker = FakeBroker::start(Reply::Silent);
        let cfg = config(broker.port(), fast_timing(1));
        let (client, events) = new_client(&cfg).unwrap();
        let err = within("the attempt", connect_once(&client, &events, &cfg))
            .await
            .expect_err("the broker does not answer");
        assert!(format!("{err:#}").contains("did not answer"), "{err:#}");
        assert!(!never_connected(&err));

        let released = release(client, events, HANG);
        tokio::time::sleep(2 * RELEASE_SETTLE).await;
        assert_eq!(broker.open(), 1, "the client was dropped too early");
        broker.drop_connections();
        eventually("the release", || released.is_finished()).await;
    }
}
