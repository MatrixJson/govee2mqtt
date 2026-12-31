//! Tells a light that something else switched on or off from one that the
//! bridge did. Home Assistant shows both alike, so without this the log does not
//! say why a light came on "by itself". This only counts and logs.

use crate::service::command_check::SETTLED_AFTER;
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;

/// How often a light was switched by something else than the bridge
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub switched_on: u32,
    pub switched_off: u32,
}

#[derive(Clone, Default, Debug)]
pub struct OutsideChanges {
    /// When the bridge last sent something that may have changed the light
    commanded: Option<DateTime<Utc>>,
    counts: Counts,
}

impl OutsideChanges {
    pub fn commanded(&mut self, now: DateTime<Utc>) {
        self.commanded = Some(now);
    }

    /// The light says whether it is on. `before` is what it was known to be,
    /// and since when. Returns whether something else than the bridge switched
    /// it. In doubt it was the bridge: when nothing was heard from the light
    /// since the last command, or when that was moments ago.
    pub fn reported(
        &mut self,
        on: bool,
        before: (bool, DateTime<Utc>),
        now: DateTime<Utc>,
    ) -> bool {
        let (was_on, known_since) = before;
        let settling = TimeDelta::from_std(SETTLED_AFTER).unwrap_or(TimeDelta::MAX);
        let may_be_ours = self
            .commanded
            .is_some_and(|at| known_since <= at || now - at < settling);
        if on == was_on || may_be_ours {
            return false;
        }
        let count = if on {
            &mut self.counts.switched_on
        } else {
            &mut self.counts.switched_off
        };
        *count = count.saturating_add(1);
        true
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn only_a_change_that_cannot_be_ours_counts() {
        let start = Utc::now();
        let at = |seconds| start + TimeDelta::seconds(seconds);
        let mut light = OutsideChanges::default();

        // The bridge has sent nothing yet
        assert!(light.reported(true, (false, at(0)), at(10)));
        assert!(!light.reported(true, (true, at(10)), at(20)), "no change");

        // Switched off by the bridge. A light that is read through the Platform
        // API may say so only at its next poll, a quarter of an hour later
        light.commanded(at(100));
        assert!(!light.reported(false, (true, at(20)), at(101)));
        assert!(!light.reported(false, (true, at(20)), at(1000)));
        // A late report of the time before the command, and then the right one
        assert!(!light.reported(true, (false, at(101)), at(105)));
        assert!(!light.reported(false, (true, at(105)), at(115)));

        // It has settled at "off", so this is not ours any more
        assert!(!light.reported(true, (false, at(115)), at(124)));
        assert!(light.reported(true, (false, at(115)), at(125)));
        assert!(light.reported(false, (true, at(125)), at(130)));

        let expected = Counts {
            switched_on: 2,
            switched_off: 1,
        };
        assert_eq!(light.counts(), expected);
    }
}
