//! What a lamp on the LAN says after it was told to go off. "Off" is sent
//! again to a lamp that still says it is on, and a second one might wake a lamp
//! that was only slow to say so (fleshinachair/govee2mqtt-revived#87). This
//! only times it, for the log and the problem report.

use crate::service::command_check::SETTLED_AFTER;
use chrono::{DateTime, TimeDelta, Utc};

#[derive(Clone, Debug)]
struct Watch {
    first_sent: DateTime<Utc>,
    last_sent: DateTime<Utc>,
    sends: u32,
    /// Since when the lamp says it is off
    off_since: Option<DateTime<Utc>>,
}

/// What a report of the lamp adds to what was known
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    WentOff {
        sends: u32,
        after_first: TimeDelta,
        after_last: TimeDelta,
    },
    CameBackOn {
        sends: u32,
        was_off_for: TimeDelta,
        after_last: TimeDelta,
    },
}

#[derive(Clone, Default, Debug)]
pub struct OffWatch {
    watch: Option<Watch>,
    came_back_on: u32,
}

impl OffWatch {
    /// "Off" goes out, for the first time or again
    pub fn sent(&mut self, now: DateTime<Utc>) {
        let watch = self.watch.get_or_insert(Watch {
            first_sent: now,
            last_sent: now,
            sends: 0,
            off_since: None,
        });
        watch.last_sent = now;
        watch.sends = watch.sends.saturating_add(1);
    }

    /// The lamp is told something else
    pub fn stop(&mut self) {
        self.watch = None;
    }

    /// How often "off" was sent, while the lamp is watched
    pub fn sends(&self) -> Option<u32> {
        self.watch.as_ref().map(|watch| watch.sends)
    }

    /// The lamp says over the LAN whether it is on
    pub fn reported(&mut self, on: bool, now: DateTime<Utc>) -> Option<Seen> {
        let watch = self.watch.as_mut()?;
        let sends = watch.sends;
        let after_last = now - watch.last_sent;
        match (on, watch.off_since) {
            (false, None) => {
                watch.off_since = Some(now);
                Some(Seen::WentOff {
                    sends,
                    after_first: now - watch.first_sent,
                    after_last,
                })
            }
            (true, Some(off_since)) => {
                self.watch = None;
                // After that, `OutsideChanges` puts it down to something else
                let settling = TimeDelta::from_std(SETTLED_AFTER).unwrap_or(TimeDelta::MAX);
                if after_last >= settling {
                    return None;
                }
                self.came_back_on = self.came_back_on.saturating_add(1);
                Some(Seen::CameBackOn {
                    sends,
                    was_off_for: now - off_since,
                    after_last,
                })
            }
            _ => None,
        }
    }

    /// Whether the lamp says it is off, and has done so since it first did
    pub fn is_off(&self) -> bool {
        self.watch
            .as_ref()
            .is_some_and(|watch| watch.off_since.is_some())
    }

    pub fn came_back_on(&self) -> u32 {
        self.came_back_on
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_lamp_that_comes_back_on_is_timed_against_every_off() {
        let start = Utc::now();
        let at = |ms| start + TimeDelta::milliseconds(ms);
        let ms = TimeDelta::milliseconds;
        let mut watch = OffWatch::default();
        assert_eq!(watch.reported(true, at(0)), None, "nothing was sent");

        watch.sent(at(0));
        assert_eq!(watch.reported(true, at(100)), None);
        watch.sent(at(1500));
        assert_eq!(watch.sends(), Some(2));
        assert_eq!(
            watch.reported(false, at(1700)),
            Some(Seen::WentOff {
                sends: 2,
                after_first: ms(1700),
                after_last: ms(200),
            })
        );
        assert_eq!(watch.reported(false, at(1800)), None, "only once");
        assert!(watch.is_off());
        assert_eq!(
            watch.reported(true, at(2700)),
            Some(Seen::CameBackOn {
                sends: 2,
                was_off_for: ms(1000),
                after_last: ms(1200),
            })
        );
        assert_eq!(watch.reported(false, at(2800)), None, "it is over");
        assert_eq!(watch.came_back_on(), 1);
    }

    #[test]
    fn a_lamp_that_is_switched_on_again_did_not_come_back_by_itself() {
        let start = Utc::now();
        let at = |seconds| start + TimeDelta::seconds(seconds);
        let mut watch = OffWatch::default();

        watch.sent(at(0));
        watch.reported(false, at(1));
        watch.stop();
        assert_eq!(watch.reported(true, at(2)), None);

        // Long after, somebody else did it
        watch.sent(at(10));
        watch.reported(false, at(11));
        assert_eq!(watch.reported(true, at(35)), None);
        assert_eq!(watch.sends(), None);
        assert_eq!(watch.came_back_on(), 0);
    }
}
