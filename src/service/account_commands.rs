//! What a light makes of the commands that go through the Govee account.
//!
//! Such a command can get lost on its way, and nothing says so. Some lights
//! answer one with a report that carries its transaction, so from those a
//! missing answer tells. This counts the answers of every light, for the
//! problem report. Only with `GOVEE_REPEAT_MISSED_COMMANDS` does it change what
//! is sent: a light that is known to answer gets an unanswered command once
//! more, and one that goes on missing commands is given the API key for a day.

use crate::service::command_check::Tally;
use crate::service::lamp_command::LampCommand;
use once_cell::sync::Lazy;
use serde::Serialize;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long a light gets to answer. Those that do take about a second.
pub const ANSWER_DUE: Duration = Duration::from_secs(5);

/// So many commands in a row that the light did not follow, and the API key is
/// used
const MISSES_UNTIL_API_KEY: u32 = 3;

/// How long until the account is tried again
pub const API_KEY_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// A light has to miss so many commands, and so large a part of them, before
/// the log suggests the setting. Someone else changing the light right after a
/// command looks like a miss as well.
const MISSES_UNTIL_ADVICE: u32 = 3;
const ONE_IN: u32 = 10;

/// Enough for a slider that is dragged while the light answers late
const REMEMBERED_TRANSACTIONS: usize = 16;

/// Where the lights that are known to answer are kept for the next run
const ANSWERS_TOPIC: &str = "answers-account-commands";

static REPEAT_MISSED_COMMANDS: Lazy<bool> =
    Lazy::new(|| std::env::var("GOVEE_REPEAT_MISSED_COMMANDS").is_ok_and(|value| value == "true"));

/// What became of the commands that were not replaced by a newer one
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
pub struct Answers {
    /// A report carried the transaction of the command
    pub answered: u32,
    /// There was only another report of the light
    pub other_report: u32,
    /// Nothing was heard
    pub silent: u32,
}

/// What to do about a light that did not follow its commands
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    /// The API key is used from now on, for `API_KEY_FOR`
    UseApiKey,
    /// Tell the user of the setting
    SuggestSetting,
    /// The setting is on, but there is no API key to change to
    SuggestApiKey,
}

#[derive(Clone, Debug)]
struct Waiting {
    command: LampCommand,
    transaction: String,
    is_repeat: bool,
    /// Something else has been in charge of the light since
    is_superseded: bool,
    heard_other: bool,
}

#[derive(Clone, Default, Debug)]
pub struct AccountCommands {
    repeat_missed: bool,
    /// One of a kind at most
    waiting: Vec<Waiting>,
    recent: VecDeque<String>,
    /// None until the first command
    is_known_to_answer: Option<bool>,
    answers: Answers,
    has_advised: bool,
    api_key_until: Option<Instant>,
}

impl AccountCommands {
    pub fn from_settings() -> Self {
        Self::new(*REPEAT_MISSED_COMMANDS)
    }

    pub fn new(repeat_missed: bool) -> Self {
        Self {
            repeat_missed,
            ..Self::default()
        }
    }

    pub fn repeats_missed(&self) -> bool {
        self.repeat_missed
    }

    pub fn answers(&self) -> Answers {
        self.answers
    }

    /// A command is about to go out. It takes the place of one of its kind that
    /// is still waiting, so that a repeat never brings back an old step of a
    /// fade.
    pub fn sent(&mut self, id: &str, command: LampCommand, transaction: String, is_repeat: bool) {
        if self.is_known_to_answer.is_none() {
            self.is_known_to_answer = Some(crate::cache::is_remembered(ANSWERS_TOPIC, id));
        }
        self.waiting.retain(|w| !command.replaces(w.command));
        if self.recent.len() == REMEMBERED_TRANSACTIONS {
            self.recent.pop_front();
        }
        self.recent.push_back(transaction.clone());
        self.waiting.push(Waiting {
            command,
            transaction,
            is_repeat,
            is_superseded: false,
            heard_other: false,
        });
    }

    /// It could not be sent after all
    pub fn forget(&mut self, transaction: &str) {
        self.waiting.retain(|w| w.transaction != transaction);
    }

    /// The light is given something else to do. What is still waiting is
    /// counted, but not sent again.
    pub fn superseded(&mut self) {
        for waiting in &mut self.waiting {
            waiting.is_superseded = true;
        }
    }

    /// The light sent a report
    pub fn reported(&mut self, id: &str, transaction: Option<&str>, says_what_it_shows: bool) {
        let is_ours = transaction.is_some_and(|t| self.recent.iter().any(|sent| sent == t));
        if is_ours {
            let before = self.waiting.len();
            self.waiting
                .retain(|w| Some(w.transaction.as_str()) != transaction);
            if self.waiting.len() < before {
                self.answers.answered = self.answers.answered.saturating_add(1);
            }
            if self.is_known_to_answer != Some(true) {
                self.is_known_to_answer = Some(true);
                crate::cache::remember(ANSWERS_TOPIC, id);
            }
            return;
        }
        for waiting in &mut self.waiting {
            waiting.heard_other = true;
            // It may have been changed with a button or the Govee app
            waiting.is_superseded |= says_what_it_shows;
        }
    }

    /// Whether the command would be sent again if it is not answered
    pub fn may_repeat(&self, transaction: &str, lamp_is_on: bool) -> bool {
        self.repeat_missed
            && self.is_known_to_answer == Some(true)
            && self.waiting.iter().any(|w| {
                w.transaction == transaction
                    && !w.is_repeat
                    && !w.is_superseded
                    && w.command.may_be_repeated(lamp_is_on)
            })
    }

    /// `ANSWER_DUE` has passed since the command. Counts one that is still
    /// waiting, and returns it if it is to be sent again.
    pub fn answer_is_due(&mut self, transaction: &str, lamp_is_on: bool) -> Due {
        let Some(at) = self
            .waiting
            .iter()
            .position(|w| w.transaction == transaction)
        else {
            return Due::Settled;
        };
        let repeat = self.may_repeat(transaction, lamp_is_on);
        let waiting = self.waiting.remove(at);
        let count = if waiting.heard_other {
            &mut self.answers.other_report
        } else {
            &mut self.answers.silent
        };
        *count = count.saturating_add(1);
        if repeat {
            Due::Repeat(waiting.command)
        } else {
            Due::Unanswered
        }
    }

    /// The light has just been seen not to follow a command. `in_a_row` is how
    /// many that makes since the last one it did follow, and `tally` is about
    /// all of them.
    pub fn missed(
        &mut self,
        in_a_row: u32,
        tally: Tally,
        has_api_key: bool,
        now: Instant,
    ) -> Option<Remedy> {
        if self.repeat_missed {
            if in_a_row < MISSES_UNTIL_API_KEY || self.prefers_api_key(now) {
                return None;
            }
            if has_api_key {
                self.api_key_until = Some(now + API_KEY_FOR);
                return Some(Remedy::UseApiKey);
            }
            return (!std::mem::replace(&mut self.has_advised, true))
                .then_some(Remedy::SuggestApiKey);
        }
        let total = tally.followed.saturating_add(tally.not_followed);
        let is_often = tally.not_followed >= MISSES_UNTIL_ADVICE
            && tally.not_followed.saturating_mul(ONE_IN) >= total;
        (is_often && !std::mem::replace(&mut self.has_advised, true))
            .then_some(Remedy::SuggestSetting)
    }

    /// Whether the light's commands go by the API key for now
    pub fn prefers_api_key(&self, now: Instant) -> bool {
        self.api_key_until.is_some_and(|until| now < until)
    }
}

/// How things stand with a command once its answer is due
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// It was answered, or a newer one took its place
    Settled,
    Repeat(LampCommand),
    Unanswered,
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::lan_api::DeviceColor;

    const OFF: LampCommand = LampCommand::Power(false);
    const DIM: LampCommand = LampCommand::Brightness(20);
    const RED: LampCommand = LampCommand::Colour(DeviceColor { r: 255, g: 0, b: 0 });

    /// Of a light that has answered a command before
    fn known_to_answer(id: &str, repeat_missed: bool) -> AccountCommands {
        let mut commands = AccountCommands::new(repeat_missed);
        commands.sent(id, OFF, "v_0".to_string(), false);
        commands.reported(id, Some("v_0"), true);
        assert_eq!(commands.answers().answered, 1);
        commands
    }

    #[test]
    fn an_unanswered_command_is_repeated_once() {
        let id = "AA:BB:CC:DD:EE:FF:AC:01";
        let mut commands = known_to_answer(id, true);
        for (command, first, second) in [(OFF, "v_1", "v_2"), (DIM, "v_3", "v_4")] {
            commands.sent(id, command, first.to_string(), false);
            assert_eq!(commands.answer_is_due(first, true), Due::Repeat(command));
            commands.sent(id, command, second.to_string(), true);
            assert_eq!(commands.answer_is_due(second, true), Due::Unanswered);
        }
        assert_eq!(commands.answers().silent, 4);

        commands.sent(id, RED, "v_5".to_string(), false);
        commands.reported(id, Some("v_5"), true);
        assert_eq!(commands.answer_is_due("v_5", true), Due::Settled);
        assert_eq!(commands.answers().answered, 2);
    }

    /// One that got lost may have been overtaken by a button on the light
    #[test]
    fn nothing_is_repeated_that_could_switch_a_light_on() {
        let id = "AA:BB:CC:DD:EE:FF:AC:02";
        let mut commands = known_to_answer(id, true);
        commands.sent(id, LampCommand::Power(true), "v_1".to_string(), false);
        assert_eq!(commands.answer_is_due("v_1", true), Due::Unanswered);
        for (command, transaction) in [
            (DIM, "v_2"),
            (RED, "v_3"),
            (LampCommand::Kelvin(4000), "v_4"),
        ] {
            commands.sent(id, command, transaction.to_string(), false);
            assert_eq!(commands.answer_is_due(transaction, false), Due::Unanswered);
        }
    }

    #[test]
    fn nothing_is_repeated_with_the_setting_off_or_for_a_light_that_never_answers() {
        let id = "AA:BB:CC:DD:EE:FF:AC:03";
        let mut off = known_to_answer(id, false);
        off.sent(id, OFF, "v_1".to_string(), false);
        assert_eq!(off.answer_is_due("v_1", true), Due::Unanswered);
        assert_eq!(off.answers().silent, 1);

        let id = "AA:BB:CC:DD:EE:FF:AC:04";
        let mut unknown = AccountCommands::new(true);
        unknown.sent(id, OFF, "v_1".to_string(), false);
        // A report of its own is no answer
        unknown.reported(id, Some("o_9"), true);
        assert_eq!(unknown.answer_is_due("v_1", true), Due::Unanswered);
        assert_eq!(unknown.answers().other_report, 1);
    }

    #[test]
    fn an_older_command_is_not_repeated_over_something_newer() {
        let id = "AA:BB:CC:DD:EE:FF:AC:05";
        let mut commands = known_to_answer(id, true);

        // The next step of a fade, whose predecessor is answered late
        commands.sent(id, DIM, "v_1".to_string(), false);
        let next = LampCommand::Brightness(30);
        commands.sent(id, next, "v_2".to_string(), false);
        commands.reported(id, Some("v_1"), true);
        assert_eq!(commands.answer_is_due("v_1", true), Due::Settled);
        assert_eq!(commands.answer_is_due("v_2", true), Due::Repeat(next));

        // Off since
        commands.sent(id, DIM, "v_3".to_string(), false);
        commands.sent(id, RED, "v_4".to_string(), false);
        commands.sent(id, OFF, "v_5".to_string(), false);
        assert_eq!(commands.answer_is_due("v_3", true), Due::Settled);
        assert_eq!(commands.answer_is_due("v_4", true), Due::Settled);

        // A scene since
        commands.superseded();
        assert_eq!(commands.answer_is_due("v_5", true), Due::Unanswered);

        // Changed in the Govee app since
        commands.sent(id, DIM, "v_6".to_string(), false);
        commands.reported(id, Some("u_1"), true);
        assert_eq!(commands.answer_is_due("v_6", true), Due::Unanswered);

        // A message that says nothing of what the light shows changes nothing
        commands.sent(id, DIM, "v_7".to_string(), false);
        commands.reported(id, None, false);
        assert_eq!(commands.answer_is_due("v_7", true), Due::Repeat(DIM));

        commands.sent(id, DIM, "v_8".to_string(), false);
        commands.forget("v_8");
        assert_eq!(commands.answer_is_due("v_8", true), Due::Settled);
    }

    #[test]
    fn a_light_that_answers_is_still_known_after_a_restart() {
        let id = "AA:BB:CC:DD:EE:FF:AC:06";
        known_to_answer(id, false);
        let mut next_run = AccountCommands::new(true);
        next_run.sent(id, OFF, "v_1".to_string(), false);
        assert_eq!(next_run.answer_is_due("v_1", true), Due::Repeat(OFF));
    }

    fn tally(followed: u32, not_followed: u32) -> Tally {
        Tally {
            followed,
            not_followed,
        }
    }

    #[test]
    fn a_light_that_goes_on_missing_commands_is_given_the_api_key_for_a_day() {
        let start = Instant::now();
        let mut commands = AccountCommands::new(true);
        assert_eq!(commands.missed(1, tally(9, 1), true, start), None);
        assert_eq!(commands.missed(2, tally(9, 2), true, start), None);
        assert!(!commands.prefers_api_key(start));
        assert_eq!(
            commands.missed(3, tally(9, 3), true, start),
            Some(Remedy::UseApiKey)
        );
        assert!(commands.prefers_api_key(start));
        // One that was still under way
        assert_eq!(commands.missed(4, tally(9, 4), true, start), None);

        // The next miss after that is enough
        let later = start + API_KEY_FOR;
        assert!(!commands.prefers_api_key(later));
        assert_eq!(
            commands.missed(5, tally(9, 5), true, later),
            Some(Remedy::UseApiKey)
        );
    }

    #[test]
    fn a_light_that_has_no_api_key_stays_with_the_account() {
        let now = Instant::now();
        let mut commands = AccountCommands::new(true);
        assert_eq!(
            commands.missed(3, tally(0, 3), false, now),
            Some(Remedy::SuggestApiKey)
        );
        assert_eq!(commands.missed(4, tally(0, 4), false, now), None);
        assert!(!commands.prefers_api_key(now));
    }

    #[test]
    fn the_setting_is_suggested_once_for_a_light_that_often_misses_commands() {
        let now = Instant::now();
        let mut commands = AccountCommands::new(false);
        assert_eq!(commands.missed(2, tally(0, 2), true, now), None);
        // Three in a hundred may be somebody else at the switch
        assert_eq!(commands.missed(1, tally(97, 3), true, now), None);
        assert_eq!(
            commands.missed(1, tally(27, 3), true, now),
            Some(Remedy::SuggestSetting)
        );
        assert_eq!(commands.missed(5, tally(27, 8), true, now), None);
        // And nothing else changes
        assert!(!commands.prefers_api_key(now));
    }
}
