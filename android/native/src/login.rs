use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::json;
use tokio::sync::watch;
use wechat_protocol::{
    AccountState, DeviceProfile, LoginStatus, NativeClient, NativeOptions, ServiceRejected,
    login_lan_error_reason,
    transport::{CertificateNameMismatch, ProtocolTransport, TransportError},
};

use crate::runtime::{Android, status};
use crate::safeguards::poll_delay;

pub const NAME: &str = "Maimai QR Android (experimental)";
const BUDGET: Duration = Duration::from_secs(300);

pub fn profile() -> Result<DeviceProfile> {
    // Actual platform label, newly generated installation ID, and the library's
    // only accepted client version. This does not claim mobile protocol support.
    DeviceProfile::generate("Android arm64-v8a".into())
}

#[derive(Debug)]
enum Phase {
    Issue,
    Poll,
    Exchange,
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QR login phase")
    }
}

impl std::error::Error for Phase {}

pub fn failure_status(error: &anyhow::Error) -> (&'static str, bool) {
    if error.is::<Denied>() {
        return ("login_rejected", true);
    }
    if login_lan_error_reason(error).is_some() {
        return ("login_lan_failed", true);
    }
    if ServiceRejected::find(error).is_some() {
        return ("login_service_rejected", true);
    }
    if error.downcast_ref::<CertificateNameMismatch>().is_some() {
        return ("login_certificate_error", false);
    }
    if error.downcast_ref::<TransportError>() == Some(&TransportError::Timeout) {
        return match error.downcast_ref::<Phase>() {
            Some(Phase::Exchange) => ("login_exchange_unknown", false),
            _ => ("login_network_timeout", false),
        };
    }
    match error.downcast_ref::<Phase>() {
        Some(Phase::Issue) => ("login_issue_failed", false),
        Some(Phase::Poll) => ("login_poll_failed", false),
        Some(Phase::Exchange) => ("login_exchange_failed", false),
        None => ("login_failed", false),
    }
}

#[derive(Debug)]
struct Denied;

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QR approval declined")
    }
}

impl std::error::Error for Denied {}

async fn wait_foreground(
    screen: &mut watch::Receiver<u64>,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> bool {
    loop {
        if cancelled() || Instant::now() >= deadline {
            return false;
        }
        if *screen.borrow_and_update() % 2 == 1 {
            return true;
        }
        if !matches!(
            tokio::time::timeout_at(deadline.into(), screen.changed()).await,
            Ok(Ok(()))
        ) {
            return false;
        }
    }
}

pub async fn once(
    host: &dyn Android,
    transport: &ProtocolTransport,
    stop: Arc<AtomicBool>,
    device: DeviceProfile,
    mut screen: watch::Receiver<u64>,
) -> Result<Option<AccountState>> {
    let client = NativeClient::with_transport(NativeOptions::default(), transport.clone())?;
    let cancelled = move || stop.load(Ordering::Acquire);
    let deadline = Instant::now() + BUDGET;
    let mut scanned = false;
    if !wait_foreground(&mut screen, deadline, &cancelled).await {
        status(host, "login_cancelled");
        return Ok(None);
    }
    status(host, "login_starting");
    let mut attempt = client
        .start_qr_login_async(device, NAME)
        .await
        .context(Phase::Issue)?;
    if cancelled() {
        status(host, "login_cancelled");
        return Ok(None);
    }
    host.event(
        "login_qr",
        json!({"expiresAt":attempt.expires_at}),
        Some(&attempt.qr_png),
    );
    let mut lan_waiting = false;
    while !cancelled() && Instant::now() < deadline {
        let visible_deadline = if scanned {
            deadline
        } else {
            let seconds_left = attempt
                .expires_at
                .saturating_sub(transport.clock.unix_time_secs()?);
            (Instant::now() + Duration::from_secs(u64::from(seconds_left))).min(deadline)
        };
        if !wait_foreground(&mut screen, visible_deadline, &cancelled).await {
            break;
        }
        let state = tokio::time::timeout_at(
            deadline.into(),
            client.poll_login_guarded_async(&mut attempt, deadline, cancelled.clone()),
        )
        .await;
        let state = match state {
            Ok(result) => Some(result.context(Phase::Poll)?),
            Err(_) => None,
        };
        if cancelled() {
            break;
        }
        match state {
            Some(LoginStatus::Approved) => {
                // Exchange only one approved challenge. Do not reissue on error.
                status(host, "login_approved");
                if !wait_foreground(&mut screen, deadline, &cancelled).await {
                    break;
                }
                let reply = client
                    .complete_login_async(&mut attempt)
                    .await
                    .context(Phase::Exchange)?;
                return Ok(Some(reply));
            }
            Some(LoginStatus::Pending) => {}
            Some(LoginStatus::Scanned) => {
                if !scanned {
                    scanned = true;
                    status(host, "login_scanned");
                }
                if !lan_waiting && attempt.lan_login_state().is_some() {
                    lan_waiting = true;
                    status(host, "login_lan_waiting");
                }
            }
            Some(LoginStatus::Expired) | None => break,
            Some(_) => return Err(Denied.into()),
        }
        tokio::time::sleep_until((Instant::now() + poll_delay(2_000)).min(deadline).into()).await;
    }
    status(
        host,
        if cancelled() {
            "login_cancelled"
        } else {
            "login_expired"
        },
    );
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_label_uses_supported_validation_and_a_fresh_id() {
        let device = profile().unwrap();
        device.validate().unwrap();
        assert_eq!(device.device_type, "Android arm64-v8a");
        assert_eq!(
            device.client_version,
            DeviceProfile::generate("fixture".into())
                .unwrap()
                .client_version
        );
        assert_ne!(device.device_id, profile().unwrap().device_id);
    }
}
