//! The two bars of a pair of light bars, switched one by one.
//!
//! Govee's app does this with a frame that names the bars to light,
//! `33 33 <bars>`: `01` the left one, `10` the right one. It replaces what was
//! lit before, so a command for one bar has to carry the other. The lamp
//! reports the same byte in its status, as `aa 33 <bars>`.
//!
//! Found by AmbushReality19 (Galorhallen/govee-local-api#456). Tried on an H6046
//! (Wi-Fi firmware 1.02.00, BLE 3.02.01), over LAN:
//!
//! * A bar that is off stays off through colour changes and another "turn on".
//! * Switching the lamp off and on lights both again, unless a frame sent
//!   while it was off named one: then only that one comes on.
//! * With neither bar named the lamp goes dark, but still says that it is on.
//!   The bridge never asks for that, and switches the lamp off instead.
//! * The frame is acknowledged without its contents (`33 33 00`), so the lamp has
//!   to be asked for its status to learn what changed.

use crate::ble::Base64HexBytes;

/// Models that this was tried on
pub const LIGHT_BAR_SKUS: &[&str] = &["H6046"];

const LEFT_BIT: u8 = 0x01;
const RIGHT_BIT: u8 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightBar {
    Left,
    Right,
}

impl LightBar {
    pub const ALL: [Self; 2] = [Self::Left, Self::Right];

    pub const fn instance(self) -> &'static str {
        match self {
            Self::Left => "leftBar",
            Self::Right => "rightBar",
        }
    }

    /// The bar that a switch of this model stands for
    pub fn of_switch(sku: &str, instance: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|bar| has_light_bars(sku) && bar.instance() == instance)
    }
}

pub fn has_light_bars(sku: &str) -> bool {
    LIGHT_BAR_SKUS.contains(&sku)
}

/// Which bars are lit
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct LitBars {
    pub left: bool,
    pub right: bool,
}

impl LitBars {
    pub const BOTH: Self = Self {
        left: true,
        right: true,
    };

    pub const fn from_bits(bits: u8) -> Self {
        Self {
            left: bits & LEFT_BIT != 0,
            right: bits & RIGHT_BIT != 0,
        }
    }

    pub const fn get(self, bar: LightBar) -> bool {
        match bar {
            LightBar::Left => self.left,
            LightBar::Right => self.right,
        }
    }

    #[must_use]
    pub const fn with(mut self, bar: LightBar, on: bool) -> Self {
        match bar {
            LightBar::Left => self.left = on,
            LightBar::Right => self.right = on,
        }
        self
    }

    pub const fn is_dark(self) -> bool {
        !self.left && !self.right
    }

    /// The command that lights these bars and no other
    pub fn command(self) -> Base64HexBytes {
        let mut bits = 0;
        if self.left {
            bits |= LEFT_BIT;
        }
        if self.right {
            bits |= RIGHT_BIT;
        }
        Base64HexBytes::with_bytes(vec![0x33, 0x33, bits])
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn each_bar_has_its_bit() {
        for (left, right, bits) in [
            (true, false, 0x01),
            (false, true, 0x10),
            (true, true, 0x11),
            (false, false, 0x00),
        ] {
            let bars = LitBars { left, right };
            assert_eq!(LitBars::from_bits(bits), bars);
            let mut frame = vec![0x33, 0x33, bits];
            frame.resize(19, 0);
            frame.push(bits);
            assert_eq!(bars.command().as_bytes(), frame);
        }
    }

    #[test]
    fn only_a_model_that_was_tried_has_bar_switches() {
        assert_eq!(
            LightBar::of_switch("H6046", "leftBar"),
            Some(LightBar::Left)
        );
        assert_eq!(
            LightBar::of_switch("H6046", "rightBar"),
            Some(LightBar::Right)
        );
        assert_eq!(LightBar::of_switch("H6046", "powerSwitch"), None);
        assert_eq!(LightBar::of_switch("H6047", "leftBar"), None);
    }
}
