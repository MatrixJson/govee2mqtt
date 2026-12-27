//! Switches that a device takes only as a frame of the Govee app, sent through
//! the Govee account (AWS IoT).
//!
//! Govee's Platform API either does not list such a switch, or lists it and
//! answers "success" while the device does nothing. Each entry names the models
//! it was seen to work on, and by whom.

use crate::ble::Base64HexBytes;

pub const OSCILLATION_INSTANCE: &str = "oscillationToggle";

/// Tower fans whose `oscillationToggle` does nothing through the Platform API
/// (wez/govee2mqtt#709, wez/govee2mqtt#438). They report it as
/// `aa 1d <on> <4 bytes: the arc>`.
///
/// The frames are from homebridge-govee and lasswellt/govee-homeassistant#176,
/// tried on an H7107. homebridge-govee found the H7105 to work the same way. The
/// H7106 does not, and nobody has tried the H7108.
pub const OSCILLATING_FANS: &[&str] = &["H7105", "H7107"];

/// A command, and what goes with it
const COMMAND: u8 = 0x33;
/// The same command in a `multiSync` message
const SYNC_COMMAND: u8 = 0x3a;

#[derive(Debug, PartialEq, Eq)]
pub struct FrameSwitch {
    skus: &'static [&'static str],
    pub instance: &'static str,
    opcode: u8,
    /// The Platform API lists it, so it needs no entity of its own, and there is
    /// something to fall back on without the account
    pub is_advertised: bool,
    /// The command goes out a second time as `multiSync`: the fans report their
    /// oscillation that way, and off with the first frame alone worked only
    /// some of the time
    is_sent_twice: bool,
}

static FRAME_SWITCHES: &[FrameSwitch] = &[
    FrameSwitch {
        skus: OSCILLATING_FANS,
        instance: OSCILLATION_INSTANCE,
        opcode: 0x1d,
        is_advertised: true,
        is_sent_twice: true,
    },
    // The lights of the panel. Kosztyk/govee_native#4, tried on two H7124. The
    // purifier does not report it.
    FrameSwitch {
        skus: &["H7124"],
        instance: "displayToggle",
        opcode: 0x16,
        is_advertised: false,
        is_sent_twice: false,
    },
];

/// What to publish for a switch
#[derive(Debug, PartialEq, Eq)]
pub struct SwitchFrames {
    pub pt_real: Vec<String>,
    pub multi_sync: Option<Vec<String>>,
}

impl FrameSwitch {
    /// `arc` is how far a fan sweeps, as it last reported it. It goes with "on"
    /// only: a fan did not stop when "off" carried one.
    pub fn frames(&self, on: bool, arc: Option<[u8; 4]>) -> SwitchFrames {
        let frame = |command: u8| {
            let mut bytes = vec![command, self.opcode, u8::from(on)];
            if let Some(arc) = arc.filter(|_| on) {
                bytes.extend_from_slice(&arc);
            }
            Base64HexBytes::with_bytes(bytes).base64()
        };
        SwitchFrames {
            pt_real: frame(COMMAND),
            multi_sync: self.is_sent_twice.then(|| frame(SYNC_COMMAND)),
        }
    }
}

pub fn frame_switch(sku: &str, instance: &str) -> Option<&'static FrameSwitch> {
    frame_switches(sku).find(|switch| switch.instance == instance)
}

pub fn frame_switches(sku: &str) -> impl Iterator<Item = &'static FrameSwitch> + '_ {
    FRAME_SWITCHES
        .iter()
        .filter(move |switch| switch.skus.contains(&sku))
}

#[cfg(test)]
mod test {
    use super::*;

    fn bytes(frames: &[String]) -> Vec<u8> {
        assert_eq!(frames.len(), 1);
        data_encoding::BASE64.decode(frames[0].as_bytes()).unwrap()
    }

    /// Off is byte for byte what homebridge-govee sends
    #[test]
    fn a_tower_fan_is_told_twice_and_keeps_its_arc() {
        let switch = frame_switch("H7107", OSCILLATION_INSTANCE).unwrap();
        let arc = Some([0x03, 0x32, 0x03, 0xe8]);

        let off = switch.frames(false, arc);
        assert_eq!(off.pt_real, ["Mx0AAAAAAAAAAAAAAAAAAAAAAC4="]);
        assert_eq!(
            bytes(&off.multi_sync.unwrap())[..8],
            [0x3a, 0x1d, 0, 0, 0, 0, 0, 0]
        );

        let on = switch.frames(true, arc);
        assert_eq!(
            bytes(&on.pt_real)[..8],
            [0x33, 0x1d, 1, 0x03, 0x32, 0x03, 0xe8, 0]
        );
        assert_eq!(
            bytes(&on.multi_sync.unwrap())[..8],
            [0x3a, 0x1d, 1, 0x03, 0x32, 0x03, 0xe8, 0]
        );
        // Before the fan has reported its arc
        assert_eq!(
            bytes(&switch.frames(true, None).pt_real)[..8],
            [0x33, 0x1d, 1, 0, 0, 0, 0, 0]
        );
    }

    /// The two frames of Kosztyk/govee_native#4
    #[test]
    fn the_h7124_display_frames() {
        let switch = frame_switch("H7124", "displayToggle").unwrap();
        let on = switch.frames(true, None);
        assert_eq!(on.pt_real, ["MxYBAAAAAAAAAAAAAAAAAAAAACQ="]);
        assert_eq!(on.multi_sync, None);
        assert_eq!(
            switch.frames(false, None).pt_real,
            ["MxYAAAAAAAAAAAAAAAAAAAAAACU="]
        );
    }

    #[test]
    fn other_models_have_none() {
        for sku in ["H7106", "H7108", "H7111", "H7123", "H7126"] {
            assert_eq!(frame_switches(sku).count(), 0, "{sku}");
        }
        assert_eq!(frame_switch("H7107", "displayToggle"), None);
    }
}
