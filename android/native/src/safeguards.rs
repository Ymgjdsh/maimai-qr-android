use std::time::Duration;

use serde::{Deserialize, Serialize};
use wechat_protocol::{Service, ServiceRejected, is_session_rejected};

const CLICK_COOLDOWN_MS: u64 = 5 * 60 * 1000;
const LOGIN_COOLDOWN_MS: u64 = 5 * 60 * 1000;
const SUBMISSION_ALLOWANCE_MS: u64 = 15 * 1000;
const OBSERVATION_MS: u64 = 24 * 60 * 60 * 1000;
const RESTRICTION_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    first_activation: Option<u64>,
    click_until: u64,
    restricted_until: u64,
    #[serde(default)]
    login_until: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    Restricted,
    Observing,
    Cooling,
}

impl Limits {
    pub fn reserve_login(&mut self, now: u64) -> Result<(), Block> {
        if self.restricted_ms(now) > 0 {
            return Err(Block::Restricted);
        }
        if self.login_cooldown_ms(now) > 0 {
            return Err(Block::Cooling);
        }
        self.login_until = now.saturating_add(LOGIN_COOLDOWN_MS);
        Ok(())
    }

    pub fn login_cooldown_ms(self, now: u64) -> u64 {
        self.login_until.saturating_sub(now)
    }

    pub fn begin_new_account_observation(&mut self, now: u64) {
        self.first_activation = Some(now);
    }

    pub fn start_observation(&mut self, now: u64) -> bool {
        if self.first_activation.is_some() {
            return false;
        }
        self.first_activation = Some(now);
        true
    }

    pub fn reserve_click(&mut self, now: u64) -> Result<(), Block> {
        if self.restricted_ms(now) > 0 {
            return Err(Block::Restricted);
        }
        if self.needs_revalidation() || self.observation_ms(now) > 0 {
            return Err(Block::Observing);
        }
        if self.cooldown_ms(now) > 0 {
            return Err(Block::Cooling);
        }
        // Persist before submitting. Rejection, timeout and process death do not refund it.
        self.click_until = now.saturating_add(CLICK_COOLDOWN_MS + SUBMISSION_ALLOWANCE_MS);
        Ok(())
    }

    pub fn refresh_restriction(&mut self, now: u64) {
        self.restricted_until = self
            .restricted_until
            .max(now.saturating_add(RESTRICTION_MS));
    }

    pub fn needs_revalidation(self) -> bool {
        self.restricted_until != 0
    }

    pub fn revalidated(&mut self, now: u64) {
        if self.restricted_ms(now) == 0 {
            self.restricted_until = 0;
        }
    }

    pub fn restricted_ms(self, now: u64) -> u64 {
        self.restricted_until.saturating_sub(now)
    }

    pub fn observation_ms(self, now: u64) -> u64 {
        self.first_activation.map_or(OBSERVATION_MS, |first| {
            first.saturating_add(OBSERVATION_MS).saturating_sub(now)
        })
    }

    pub fn cooldown_ms(self, now: u64) -> u64 {
        self.click_until.saturating_sub(now)
    }
}

/// Upstream identifies authenticated -13 as a rejected session, not proof of a ban.
/// Apply a conservative local hold. An unrelated CDN/media -13 is not this signal.
pub fn restriction_signal(error: &anyhow::Error) -> bool {
    is_session_rejected(error)
        || ServiceRejected::find(error).is_some_and(|rejection| {
            rejection.code == ServiceRejected::SESSION_REJECTED
                && matches!(rejection.service, Service::QrLogin | Service::LoginPoll)
        })
}

/// Space read-only polls on an existing challenge/request. No mutation is retried.
pub fn poll_delay(min_ms: u64) -> Duration {
    Duration::from_millis(min_ms + fastrand::u64(0..=3000))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reload(limits: Limits) -> Limits {
        serde_json::from_slice(&serde_json::to_vec(&limits).unwrap()).unwrap()
    }

    #[test]
    fn manual_qr_can_be_reissued_after_cooldown_but_never_during_a_hold() {
        let mut limits = Limits::default();
        assert!(limits.reserve_login(10).is_ok());
        let mut limits = reload(limits);
        assert_eq!(
            limits.reserve_login(10 + LOGIN_COOLDOWN_MS - 1),
            Err(Block::Cooling)
        );
        assert!(limits.reserve_login(10 + LOGIN_COOLDOWN_MS).is_ok());
        limits.refresh_restriction(20 + LOGIN_COOLDOWN_MS);
        assert_eq!(
            reload(limits).reserve_login(20 + 2 * LOGIN_COOLDOWN_MS),
            Err(Block::Restricted)
        );
        let old: Limits = serde_json::from_str(
            r#"{"first_activation":null,"click_until":0,"restricted_until":0}"#,
        )
        .unwrap();
        assert_eq!(old.login_cooldown_ms(10), 0);
    }

    #[test]
    fn observation_survives_restart_and_is_not_restarted_on_restore() {
        let mut limits = Limits::default();
        assert_eq!(limits.reserve_click(100), Err(Block::Observing));
        assert!(limits.start_observation(100));
        let mut limits = reload(limits);
        assert!(!limits.start_observation(500));
        assert_eq!(
            limits.reserve_click(99 + OBSERVATION_MS),
            Err(Block::Observing)
        );
        assert!(limits.reserve_click(100 + OBSERVATION_MS).is_ok());
    }

    #[test]
    fn click_reservation_survives_restart_and_blocks_the_full_cooldown() {
        let mut limits = Limits::default();
        limits.start_observation(100);
        let clicked = 100 + OBSERVATION_MS;
        assert!(limits.reserve_click(clicked).is_ok());
        let mut limits = reload(limits);
        assert_eq!(limits.reserve_click(clicked), Err(Block::Cooling));
        assert_eq!(
            limits.reserve_click(clicked + CLICK_COOLDOWN_MS - 1),
            Err(Block::Cooling)
        );
        assert_eq!(
            limits.reserve_click(clicked + CLICK_COOLDOWN_MS),
            Err(Block::Cooling)
        );
        assert!(
            limits
                .reserve_click(clicked + CLICK_COOLDOWN_MS + SUBMISSION_ALLOWANCE_MS)
                .is_ok()
        );
    }

    #[test]
    fn restriction_survives_restart_and_requires_manual_revalidation() {
        let mut limits = Limits::default();
        limits.start_observation(100);
        let restricted = 100 + OBSERVATION_MS;
        limits.refresh_restriction(restricted);
        let mut limits = reload(limits);
        limits.revalidated(restricted + 1);
        assert_eq!(
            limits.reserve_click(restricted + RESTRICTION_MS - 1),
            Err(Block::Restricted)
        );
        assert!(limits.needs_revalidation());
        assert!(limits.reserve_click(restricted + RESTRICTION_MS).is_err());
        limits.revalidated(restricted + RESTRICTION_MS);
        assert!(limits.reserve_click(restricted + RESTRICTION_MS).is_ok());
    }

    #[test]
    fn only_typed_rejections_on_relevant_boundaries_trigger_a_hold() {
        for service in [
            Service::QrLogin,
            Service::LoginPoll,
            Service::Biz,
            Service::AutomaticAuthentication,
        ] {
            assert!(restriction_signal(
                &ServiceRejected::new(service, -13).into()
            ));
        }
        assert!(!restriction_signal(
            &ServiceRejected::new(Service::CdnDownload, -13).into()
        ));
        assert!(!restriction_signal(&anyhow::anyhow!("unverified -13")));
    }
}
