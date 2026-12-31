//! Whether the bridge works, for the health check of a Docker container and
//! for anything else that watches it (fleshinachair/govee2mqtt-revived#84).

use crate::service::account_login::LoginPhase;
use crate::service::state::StateHandle;
use crate::version_info::govee_version;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A bridge that cannot say how it is within this time is stuck
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// What `/api/health` answers. It holds nothing secret.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Health {
    pub healthy: bool,
    /// What is wrong, in words
    pub problem: Option<String>,
    pub version: String,
    pub mqtt_connected: bool,
    /// Whether Govee's cloud can send the state of devices as it changes, which
    /// takes the account sign-in. The bridge also works without.
    pub govee_account_connected: bool,
    pub devices: usize,
}

impl Health {
    pub async fn of(state: &StateHandle) -> Self {
        Self::of_within(state, ANSWER_WITHIN).await
    }

    async fn of_within(state: &StateHandle, limit: Duration) -> Self {
        let mqtt_connected = state.is_mqtt_connected();
        // Everything the bridge does needs these locks
        let answer = tokio::time::timeout(limit, async {
            let iot = state.get_iot_client().await;
            (
                iot.is_some_and(|iot| iot.is_connected()),
                state.get_hass_client().await.is_none(),
                state.devices().await.len(),
            )
        })
        .await;

        let stuck = answer.is_err();
        let (govee_account_connected, starting, devices) = answer.unwrap_or_default();
        let problem = if stuck {
            Some("the bridge is stuck")
        } else if mqtt_connected || (starting && is_waiting_for_code(state)) {
            None
        } else {
            Some("not connected to the MQTT broker")
        };
        Self {
            healthy: problem.is_none(),
            problem: problem.map(str::to_string),
            version: govee_version().to_string(),
            mqtt_connected,
            govee_account_connected,
            devices,
        }
    }
}

/// The start waits for a code that Govee emailed, and connects to the broker
/// after that. A restart would only have Govee send another.
fn is_waiting_for_code(state: &StateHandle) -> bool {
    state.account_login().status().state == LoginPhase::CodeRequired
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::service::state::State;
    use crate::undoc_api::TwoFactorPrompt;
    use std::sync::Arc;

    #[tokio::test]
    async fn healthy_while_the_broker_is_connected() {
        let state = Arc::new(State::new());
        drop(state.device_mut("H6072", "AA:BB:CC:DD:EE:FF:60:72").await);
        let health = Health::of(&state).await;
        assert!(!health.healthy);
        assert_eq!(
            health.problem.as_deref(),
            Some("not connected to the MQTT broker")
        );

        state.set_mqtt_connected(true);
        let health = Health::of(&state).await;
        assert!(health.healthy);
        assert_eq!(health.problem, None);
        assert_eq!(health.devices, 1);
        assert!(!health.govee_account_connected, "that is not a problem");

        state.set_mqtt_connected(false);
        assert!(!Health::of(&state).await.healthy);
    }

    /// Restarting it would throw away the code it waits for
    #[tokio::test]
    async fn healthy_while_the_start_waits_for_a_code() {
        let state = Arc::new(State::new());
        state
            .account_login()
            .code_required(TwoFactorPrompt::CodeSent);
        let health = Health::of(&state).await;
        assert!(health.healthy);
        assert!(!health.mqtt_connected);
    }

    #[tokio::test]
    async fn a_stuck_bridge_is_not_healthy() {
        let state = Arc::new(State::new());
        state.set_mqtt_connected(true);
        let _held = state.device_mut("H6072", "AA:BB:CC:DD:EE:FF:60:72").await;
        let health = Health::of_within(&state, Duration::from_millis(50)).await;
        assert!(!health.healthy);
        assert_eq!(health.problem.as_deref(), Some("the bridge is stuck"));
    }
}
