use crate::commands::serve::ListenArgs;
use crate::service::health::Health;
use anyhow::Context;
use std::net::SocketAddr;
use std::time::Duration;

/// Longer than the bridge itself takes to find that it is stuck
const GIVE_UP_AFTER: Duration = Duration::from_secs(8);

/// Ask the bridge that runs on this machine whether it works. The exit code is 0
/// if it does, and 1 if it does not or gives no answer.
#[derive(clap::Parser, Debug)]
pub struct HealthCommand {
    #[command(flatten)]
    listen: ListenArgs,
}

impl HealthCommand {
    pub async fn run(&self) -> anyhow::Result<()> {
        match check(self.listen.local_addr()).await {
            Ok(health) => {
                println!("{health}");
                Ok(())
            }
            // Not returned: that would add a backtrace to what Docker shows
            Err(err) => {
                eprintln!("{err:#}");
                std::process::exit(1);
            }
        }
    }
}

/// Fails unless the bridge says that it is healthy
async fn check(addr: SocketAddr) -> anyhow::Result<String> {
    let health: Health = reqwest::Client::builder()
        // The bridge is on this machine
        .no_proxy()
        .timeout(GIVE_UP_AFTER)
        .build()?
        .get(format!("http://{addr}/api/health"))
        .send()
        .await
        .with_context(|| format!("no answer from the bridge on {addr}"))?
        .json()
        .await
        .with_context(|| format!("what answers on {addr} is not this bridge"))?;
    let shown = serde_json::to_string(&health)?;
    anyhow::ensure!(health.healthy, "{shown}");
    Ok(shown)
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::service::http::serve_http;
    use crate::service::state::State;
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    /// From the state of the bridge to what the command makes of it
    #[tokio::test]
    async fn the_check_follows_the_bridge() -> anyhow::Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(State::new());
        tokio::spawn(serve_http(state.clone(), listener));

        let err = check(addr).await.expect_err("the broker is not connected");
        assert!(format!("{err:#}").contains("not connected to the MQTT broker"));
        let status = reqwest::get(format!("http://{addr}/api/health"))
            .await?
            .status();
        assert_eq!(status, reqwest::StatusCode::SERVICE_UNAVAILABLE);

        state.set_mqtt_connected(true);
        assert!(check(addr).await?.contains(r#""healthy":true"#));
        Ok(())
    }

    #[tokio::test]
    async fn nothing_running_is_not_healthy() -> anyhow::Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        drop(listener);
        assert!(check(addr).await.is_err());
        Ok(())
    }
}
