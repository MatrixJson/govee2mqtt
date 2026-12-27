//! The four commands for a whole light, whichever way they are sent

use crate::lan_api::{DeviceColor, DeviceStatus as LanDeviceStatus, LanDevice};
use serde_json::{json, Value as JsonValue};
use std::time::Duration;

/// How long to hold out for the exact value before a near one will do
const EXACT_READ_BACK: Duration = Duration::from_secs(1);

/// How long the lamp gets to confirm a LAN command before the next send
const LAN_RESEND_AFTER: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LampCommand {
    Power(bool),
    /// In percent, unless it is about to go to a light that counts otherwise
    Brightness(u8),
    Kelvin(u32),
    Colour(DeviceColor),
}

impl LampCommand {
    pub async fn send_over_lan(self, device: &LanDevice) -> anyhow::Result<()> {
        match self {
            Self::Power(on) => device.send_turn(on).await,
            Self::Brightness(percent) => device.send_brightness(percent).await,
            Self::Kelvin(kelvin) => device.send_color_temperature_kelvin(kelvin).await,
            Self::Colour(color) => device.send_color_rgb(color).await,
        }
    }

    /// The `cmd` and `data` of the message that carries it through AWS IoT
    pub fn iot_message(self, sku: &str) -> (&'static str, JsonValue) {
        match self {
            Self::Power(on) => {
                let val = match sku {
                    "H5080" | "H5083" => 16 + u8::from(on),
                    _ => u8::from(on),
                };
                ("turn", json!({ "val": val }))
            }
            Self::Brightness(value) => ("brightness", json!({ "val": value })),
            Self::Kelvin(kelvin) => (
                "colorwc",
                json!({"color": {"r": 0, "g": 0, "b": 0}, "colorTemInKelvin": kelvin}),
            ),
            Self::Colour(DeviceColor { r, g, b }) => (
                "colorwc",
                json!({"color": {"r": r, "g": g, "b": b}, "colorTemInKelvin": 0}),
            ),
        }
    }

    pub fn is_confirmed_by(self, status: &LanDeviceStatus, waited: Duration) -> bool {
        match self {
            Self::Power(on) => status.on == on,
            Self::Brightness(percent) => {
                reads_back(status.brightness.into(), percent.into(), 1, waited)
            }
            Self::Kelvin(kelvin) => {
                reads_back(status.color_temperature_kelvin, kelvin, 100, waited)
            }
            Self::Colour(color) => status.color == color,
        }
    }

    /// How often it is sent over the LAN in all, while unconfirmed. Some lamps
    /// never report the exact colour or white they were given, so those get one
    /// more try.
    pub fn lan_sends(self) -> u32 {
        match self {
            Self::Power(_) => 3,
            Self::Brightness(_) | Self::Kelvin(_) | Self::Colour(_) => 2,
        }
    }

    /// Whether it should go out over the LAN again. A lamp that is off is not
    /// given a colour or brightness twice: somebody may have just switched it
    /// off, and it could wake up.
    pub fn lan_resend_due(self, waited: Duration, lamp_is_on: bool) -> bool {
        waited >= LAN_RESEND_AFTER && (lamp_is_on || matches!(self, Self::Power(_)))
    }
}

/// Whether a value read back from a device confirms the one that was sent.
/// Some lamps report brightness or color temperature slightly rounded, and
/// insisting on equality holds up the next command until the wait times out.
/// A near value is not taken at once, because it may be the old one.
fn reads_back(actual: u32, wanted: u32, tolerance: u32, waited: Duration) -> bool {
    actual == wanted || (waited >= EXACT_READ_BACK && actual.abs_diff(wanted) <= tolerance)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_rounded_read_back_is_accepted_only_after_waiting() {
        let soon = Duration::from_millis(100);
        let later = EXACT_READ_BACK;
        assert!(reads_back(50, 50, 1, soon));
        assert!(!reads_back(49, 50, 1, soon));
        assert!(reads_back(49, 50, 1, later));
        assert!(!reads_back(48, 50, 1, later));
        assert!(reads_back(4000, 4100, 100, later));
        assert!(!reads_back(4000, 4101, 100, later));
    }

    #[test]
    fn an_unconfirmed_lan_command_is_sent_again() {
        let soon = Duration::from_millis(1400);
        let later = Duration::from_millis(1500);
        let power = LampCommand::Power(true);
        assert_eq!(power.lan_sends(), 3);
        assert!(!power.lan_resend_due(soon, false));
        assert!(power.lan_resend_due(later, false));

        for command in [
            LampCommand::Brightness(40),
            LampCommand::Kelvin(4000),
            LampCommand::Colour(DeviceColor { r: 1, g: 2, b: 3 }),
        ] {
            assert_eq!(command.lan_sends(), 2);
            assert!(!command.lan_resend_due(soon, true));
            assert!(command.lan_resend_due(later, true));
            assert!(
                !command.lan_resend_due(later, false),
                "it may wake the lamp"
            );
        }
    }

    #[test]
    fn the_messages_for_the_account_are_what_govee_expects() {
        let message = |command: LampCommand, sku| {
            let (cmd, data) = command.iot_message(sku);
            (cmd, data.to_string())
        };
        assert_eq!(
            message(LampCommand::Power(true), "H6072"),
            ("turn", r#"{"val":1}"#.to_string())
        );
        // These outlets number their states differently
        assert_eq!(
            message(LampCommand::Power(false), "H5080"),
            ("turn", r#"{"val":16}"#.to_string())
        );
        assert_eq!(
            message(LampCommand::Power(true), "H5083"),
            ("turn", r#"{"val":17}"#.to_string())
        );
        assert_eq!(
            message(LampCommand::Brightness(40), "H6072"),
            ("brightness", r#"{"val":40}"#.to_string())
        );
        let colour = LampCommand::Colour(DeviceColor { r: 1, g: 2, b: 3 });
        assert_eq!(
            colour.iot_message("H6072"),
            (
                "colorwc",
                json!({"color": {"r": 1, "g": 2, "b": 3}, "colorTemInKelvin": 0})
            )
        );
        assert_eq!(
            LampCommand::Kelvin(4000).iot_message("H6072"),
            (
                "colorwc",
                json!({"color": {"r": 0, "g": 0, "b": 0}, "colorTemInKelvin": 4000})
            )
        );
    }
}
