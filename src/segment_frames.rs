//! The `33 05 15` frames that address several segments, or groups, of a light
//! at once, and the Govee white table.
//!
//! The same frames are used by the H706 permanent lights (groups), the H2800
//! (zones), and the parts of the H16B0 and H7025 lamps. The caller says which
//! segments with a little-endian bit mask (bit `n` is segment or group `n`);
//! the frames are passed through `ble::finish`, which pads and adds the
//! checksum.

/// The colour the Govee app sends with a white, for every 100 K from 2700 K
/// to 6500 K (green and blue from
/// <https://github.com/teh-hippo/ha-govee-led-ble>; red is always full).
/// It is also what an H2800 reports for its desk at each step (measured over
/// LAN, BLE 1.00.21, Wi-Fi 1.01.14), except 6300 K, where the lamp reports
/// `ff f7 f5`; reading a kelvin back allows for that difference.
pub const GOVEE_WHITES: [(u32, [u8; 3]); 39] = [
    (2700, [0xff, 0xae, 0x54]),
    (2800, [0xff, 0xb2, 0x5b]),
    (2900, [0xff, 0xb6, 0x62]),
    (3000, [0xff, 0xb9, 0x69]),
    (3100, [0xff, 0xbd, 0x6f]),
    (3200, [0xff, 0xc0, 0x76]),
    (3300, [0xff, 0xc3, 0x7c]),
    (3400, [0xff, 0xc6, 0x82]),
    (3500, [0xff, 0xc9, 0x87]),
    (3600, [0xff, 0xcb, 0x8d]),
    (3700, [0xff, 0xce, 0x92]),
    (3800, [0xff, 0xd0, 0x97]),
    (3900, [0xff, 0xd3, 0x9c]),
    (4000, [0xff, 0xd5, 0xa1]),
    (4100, [0xff, 0xd7, 0xa6]),
    (4200, [0xff, 0xd9, 0xab]),
    (4300, [0xff, 0xdb, 0xaf]),
    (4400, [0xff, 0xdd, 0xb4]),
    (4500, [0xff, 0xdf, 0xb8]),
    (4600, [0xff, 0xe1, 0xbc]),
    (4700, [0xff, 0xe2, 0xc0]),
    (4800, [0xff, 0xe4, 0xc4]),
    (4900, [0xff, 0xe5, 0xc8]),
    (5000, [0xff, 0xe7, 0xcc]),
    (5100, [0xff, 0xe8, 0xd0]),
    (5200, [0xff, 0xea, 0xd3]),
    (5300, [0xff, 0xeb, 0xd7]),
    (5400, [0xff, 0xed, 0xda]),
    (5500, [0xff, 0xee, 0xde]),
    (5600, [0xff, 0xef, 0xe1]),
    (5700, [0xff, 0xf0, 0xe4]),
    (5800, [0xff, 0xf1, 0xe7]),
    (5900, [0xff, 0xf3, 0xea]),
    (6000, [0xff, 0xf4, 0xed]),
    (6100, [0xff, 0xf5, 0xf0]),
    (6200, [0xff, 0xf6, 0xf3]),
    (6300, [0xff, 0xf7, 0xf7]),
    (6400, [0xff, 0xf8, 0xf8]),
    (6500, [0xff, 0xf9, 0xfb]),
];

/// The white of an exact 100 K step from 2700 K to 6500 K
pub fn govee_white(kelvin: u32) -> Option<[u8; 3]> {
    GOVEE_WHITES
        .iter()
        .find(|(step, _)| *step == kelvin)
        .map(|(_, rgb)| *rgb)
}

/// `33 05 15 01 r g b 00 00 00 00 00 m0 m1 m2`: the segments take a colour
pub fn colour_frame(mask: u32, rgb: [u8; 3]) -> Vec<u8> {
    let [r, g, b] = rgb;
    let [m0, m1, m2, _] = mask.to_le_bytes();
    vec![0x33, 0x05, 0x15, 0x01, r, g, b, 0, 0, 0, 0, 0, m0, m1, m2]
}

/// The colour frame with a fourth mask byte, for 32 segments instead of 24. On
/// an H7026 it reached bulb 30 (lasswellt/govee-homeassistant#208).
pub fn wide_colour_frame(mask: u32, rgb: [u8; 3]) -> Vec<u8> {
    let [.., m3] = mask.to_le_bytes();
    let mut frame = colour_frame(mask, rgb);
    frame.push(m3);
    frame
}

/// `33 05 15 02 p m0 m1 m2`: the segments take a brightness, at most 100
pub fn brightness_frame(mask: u32, percent: u8) -> Vec<u8> {
    let [m0, m1, m2, _] = mask.to_le_bytes();
    vec![0x33, 0x05, 0x15, 0x02, percent.min(100), m0, m1, m2]
}

/// `33 05 15 01 r g b kh kl wr wg wb m0 m1 m2`: the segments take a colour
/// temperature. `rgb` is `00 00 00` for the lights that mix in the colour
/// (the H706 family, the H2800 desk) and `ff ff ff` for the lamp parts;
/// `white_point` is what the app pairs with the temperature.
pub fn white_frame(mask: u32, kelvin: u16, rgb: [u8; 3], white_point: [u8; 3]) -> Vec<u8> {
    let [r, g, b] = rgb;
    let [kh, kl] = kelvin.to_be_bytes();
    let [wr, wg, wb] = white_point;
    let [m0, m1, m2, _] = mask.to_le_bytes();
    vec![
        0x33, 0x05, 0x15, 0x01, r, g, b, kh, kl, wr, wg, wb, m0, m1, m2,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_white_table_rises_in_100_k_steps() {
        assert_eq!(GOVEE_WHITES.len(), 39);
        for (index, (kelvin, rgb)) in GOVEE_WHITES.iter().enumerate() {
            assert_eq!(*kelvin, 2700 + 100 * index as u32);
            assert_eq!(rgb[0], 0xff);
        }
        for pair in GOVEE_WHITES.windows(2) {
            assert!(pair[0].1[1] <= pair[1].1[1] && pair[0].1[2] <= pair[1].1[2]);
        }
    }

    #[test]
    fn whites_by_exact_step() {
        assert_eq!(govee_white(2700), Some([0xff, 0xae, 0x54]));
        assert_eq!(govee_white(4000), Some([0xff, 0xd5, 0xa1]));
        assert_eq!(govee_white(6500), Some([0xff, 0xf9, 0xfb]));
        assert_eq!(govee_white(2750), None);
        assert_eq!(govee_white(7000), None);
        assert_eq!(govee_white(2600), None);
    }

    #[test]
    fn the_frames() {
        assert_eq!(
            colour_frame(0x0002_0001, [1, 2, 3]),
            [0x33, 0x05, 0x15, 0x01, 1, 2, 3, 0, 0, 0, 0, 0, 0x01, 0x00, 0x02]
        );
        // Bulbs 2, 15, 17 and 30 of an H7026 in red, as its owner sent it
        // (lasswellt/govee-homeassistant#208)
        assert_eq!(
            wide_colour_frame(1 << 1 | 1 << 14 | 1 << 16 | 1 << 29, [0xff, 0, 0]),
            [0x33, 0x05, 0x15, 0x01, 0xff, 0, 0, 0, 0, 0, 0, 0, 0x02, 0x40, 0x01, 0x20]
        );
        assert_eq!(
            brightness_frame(0x8002, 37),
            [0x33, 0x05, 0x15, 0x02, 37, 0x02, 0x80, 0x00]
        );
        assert_eq!(brightness_frame(1, 250)[4], 100);
        assert_eq!(
            white_frame(0x01_0000, 2700, [0; 3], [0xff, 0xa3, 0x41]),
            [0x33, 0x05, 0x15, 0x01, 0, 0, 0, 0x0a, 0x8c, 0xff, 0xa3, 0x41, 0x00, 0x00, 0x01]
        );
        assert_eq!(
            white_frame(0x0000_f000, 6500, [0xff; 3], [0xff, 0xf9, 0xfb]),
            [
                0x33, 0x05, 0x15, 0x01, 0xff, 0xff, 0xff, 0x19, 0x64, 0xff, 0xf9, 0xfb, 0x00, 0xf0,
                0x00
            ]
        );
    }
}
