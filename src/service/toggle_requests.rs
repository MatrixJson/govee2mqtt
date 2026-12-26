//! What each extra switch of a device, such as its oscillation or its ring
//! light, was last told. A report that was already on its way, or a Govee cloud
//! that lags behind, would otherwise turn the switch back in Home Assistant.
//!
//! One rule for all of them: what was asked for is shown until the device
//! confirms it. A report that says otherwise only counts once [`SETTLED_AFTER`]
//! has passed since the command.
//!
//! The speed of a ceiling fan follows the same rule, as a [`Request`] of its own.
//!
//! The main power switch is not covered. It has rules of its own by route.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Until then a report may still describe the device as it was before the
/// command: the Platform API lags by several seconds (wez/govee2mqtt#695)
const SETTLED_AFTER: Duration = Duration::from_secs(25);

/// When to look whether a report overruled a command: after the last of the
/// polls that follow one
pub const RECHECK_AFTER: Duration = Duration::from_secs(35);

/// What was asked for, and whether a report has said otherwise
#[derive(Clone, Copy, Debug)]
pub struct Request<T> {
    value: T,
    at: Instant,
    /// A report has said otherwise since
    disputed: bool,
}

impl<T: Copy + PartialEq> Request<T> {
    pub fn new(value: T, now: Instant) -> Self {
        Self {
            value,
            at: now,
            disputed: false,
        }
    }

    fn is_settled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) >= SETTLED_AFTER
    }

    /// What is left of the request once the device has reported `value`.
    /// `None`: go by the reports from now on.
    #[must_use]
    pub fn after_report(mut self, value: T, now: Instant) -> Option<Self> {
        if self.value == value || self.is_settled(now) {
            return None;
        }
        self.disputed = true;
        Some(self)
    }

    /// What to show whatever was reported. `None`: go by that.
    pub fn shown(&self, now: Instant) -> Option<T> {
        (!self.disputed || !self.is_settled(now)).then_some(self.value)
    }

    /// Whether a report disputes it, too soon to tell which is right
    pub fn is_unsettled(&self, now: Instant) -> bool {
        self.disputed && !self.is_settled(now)
    }

    /// Whether it turned out not to be followed
    pub fn is_overruled(&self, now: Instant) -> bool {
        self.disputed && self.is_settled(now)
    }
}

/// By the instance name of the switch
#[derive(Clone, Default, Debug)]
pub struct ToggleRequests(BTreeMap<String, Request<bool>>);

impl ToggleRequests {
    /// The device was told to switch `instance`
    pub fn asked(&mut self, instance: &str, on: bool, now: Instant) {
        self.0.insert(instance.to_string(), Request::new(on, now));
    }

    /// Goes back to what the device reports
    pub fn forget(&mut self, instance: &str) {
        self.0.remove(instance);
    }

    /// The device reported `instance`
    pub fn reported(&mut self, instance: &str, on: bool, now: Instant) {
        let Some(request) = self.0.remove(instance) else {
            return;
        };
        if let Some(request) = request.after_report(on, now) {
            self.0.insert(instance.to_string(), request);
        }
    }

    /// What to show for `instance` whatever was reported. `None`: go by that.
    pub fn shown(&self, instance: &str, now: Instant) -> Option<bool> {
        self.0.get(instance)?.shown(now)
    }

    /// Whether a report disputes a command that is too recent to tell
    pub fn is_any_unsettled(&self, now: Instant) -> bool {
        self.0.values().any(|request| request.is_unsettled(now))
    }

    /// Whether the last command for `instance` turned out not to be followed
    pub fn is_overruled(&self, instance: &str, now: Instant) -> bool {
        self.0
            .get(instance)
            .is_some_and(|request| request.is_overruled(now))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    const SWITCH: &str = "oscillationToggle";

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn a_late_report_does_not_turn_a_switch_back() {
        let start = Instant::now();
        let mut requests = ToggleRequests::default();
        assert_eq!(requests.shown(SWITCH, start), None);

        requests.asked(SWITCH, true, start);
        requests.reported(SWITCH, false, at(start, 2));
        assert_eq!(requests.shown(SWITCH, at(start, 2)), Some(true));
        assert!(requests.is_any_unsettled(at(start, 2)));

        // Once confirmed, a change made on the device shows at once
        requests.reported(SWITCH, true, at(start, 4));
        assert_eq!(requests.shown(SWITCH, at(start, 4)), None);
        requests.reported(SWITCH, false, at(start, 5));
        assert_eq!(requests.shown(SWITCH, at(start, 5)), None);
        assert!(!requests.is_any_unsettled(at(start, 5)));
    }

    #[test]
    fn a_device_that_did_not_follow_wins_in_the_end() {
        let start = Instant::now();
        let mut requests = ToggleRequests::default();
        requests.asked(SWITCH, true, start);
        requests.reported(SWITCH, false, at(start, 5));
        assert!(!requests.is_overruled(SWITCH, at(start, 5)));

        // Also when nothing more is reported
        assert!(requests.is_overruled(SWITCH, at(start, 25)));
        assert_eq!(requests.shown(SWITCH, at(start, 25)), None);

        requests.asked(SWITCH, true, at(start, 60));
        requests.reported(SWITCH, false, at(start, 90));
        assert_eq!(requests.shown(SWITCH, at(start, 90)), None);
    }

    /// Some switches are never reported, or only every 15 minutes
    #[test]
    fn a_command_that_nothing_disputes_stays() {
        let start = Instant::now();
        let mut requests = ToggleRequests::default();
        requests.asked(SWITCH, true, start);
        requests.asked("ringToggle", false, start);
        assert_eq!(requests.shown(SWITCH, at(start, 3600)), Some(true));
        assert_eq!(requests.shown("ringToggle", at(start, 3600)), Some(false));
        assert!(!requests.is_overruled(SWITCH, at(start, 3600)));

        requests.forget(SWITCH);
        assert_eq!(requests.shown(SWITCH, at(start, 1)), None);
    }

    #[test]
    fn a_speed_that_is_not_followed_gives_way_to_the_reports() {
        let start = Instant::now();
        let request = Request::new(1u8, start);
        let request = request.after_report(3, at(start, 2)).unwrap();
        assert_eq!(request.shown(at(start, 2)), Some(1));
        assert!(request.is_unsettled(at(start, 2)));

        assert_eq!(request.shown(at(start, 25)), None);
        assert!(request.is_overruled(at(start, 25)));
        assert!(request.after_report(3, at(start, 26)).is_none());
        assert!(request.after_report(1, at(start, 3)).is_none());
    }

    #[test]
    fn the_last_command_counts() {
        let start = Instant::now();
        let mut requests = ToggleRequests::default();
        requests.asked(SWITCH, true, start);
        requests.reported(SWITCH, false, at(start, 1));
        requests.asked(SWITCH, false, at(start, 2));
        assert_eq!(requests.shown(SWITCH, at(start, 40)), Some(false));
    }
}
