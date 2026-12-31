//! Segment commands, gathered into fewer requests.
//!
//! Home Assistant sends one command for each segment, so switching a whole
//! ceiling light on arrives as a dozen commands a moment apart. Govee's cloud
//! takes a list of segments in one request, but only one colour (or one
//! brightness) for the whole list. So commands that arrive together are
//! grouped by what they ask for, and each group goes in one request. A lamp
//! that takes them over the LAN works the same way.

use crate::ble::SegmentColor;
use std::collections::HashMap;

/// A colour as red, green and blue
pub type Rgb = (u8, u8, u8);

/// What one command asked of one segment
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentWish {
    pub segment: u32,
    pub rgb: Option<Rgb>,
    pub brightness: Option<u8>,
}

/// One thing that a request can set on a segment
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentSetting {
    Brightness(u8),
    Colour(Rgb),
}

impl SegmentSetting {
    pub fn is_same_kind(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    /// What the lamp reports for the thing that this sets
    pub fn reported_as(self, color: SegmentColor) -> Self {
        match self {
            Self::Brightness(_) => Self::Brightness(color.brightness),
            Self::Colour(_) => Self::Colour((color.r, color.g, color.b)),
        }
    }
}

/// One request, to Govee's cloud or over the LAN
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegmentRequest {
    Brightness { segments: Vec<u32>, percent: u8 },
    Colour { segments: Vec<u32>, rgb: Rgb },
}

impl SegmentRequest {
    pub fn segments(&self) -> &[u32] {
        match self {
            Self::Brightness { segments, .. } | Self::Colour { segments, .. } => segments,
        }
    }

    pub fn setting(&self) -> SegmentSetting {
        match self {
            Self::Brightness { percent, .. } => SegmentSetting::Brightness(*percent),
            Self::Colour { rgb, .. } => SegmentSetting::Colour(*rgb),
        }
    }
}

fn add_to_group<K: PartialEq>(groups: &mut Vec<(K, Vec<u32>)>, key: K, segment: u32) {
    match groups.iter_mut().find(|(existing, _)| *existing == key) {
        Some((_, segments)) => segments.push(segment),
        None => groups.push((key, vec![segment])),
    }
}

/// The requests that carry out `wishes`, in the order they arrived.
///
/// A later command for a segment replaces an earlier one, except that it keeps
/// an earlier colour or brightness if it names none.
pub fn plan_requests(
    wishes: &[SegmentWish],
    colour_limit: usize,
    brightness_limit: usize,
) -> Vec<SegmentRequest> {
    let mut order: Vec<u32> = vec![];
    let mut latest: HashMap<u32, (Option<Rgb>, Option<u8>)> = HashMap::new();
    for wish in wishes {
        match latest.get_mut(&wish.segment) {
            Some(entry) => {
                entry.0 = wish.rgb.or(entry.0);
                entry.1 = wish.brightness.or(entry.1);
            }
            None => {
                order.push(wish.segment);
                latest.insert(wish.segment, (wish.rgb, wish.brightness));
            }
        }
    }

    let mut settings: Vec<(u32, SegmentSetting)> = vec![];
    for segment in order {
        let Some(&(rgb, brightness)) = latest.get(&segment) else {
            continue;
        };
        settings.extend(brightness.map(|percent| (segment, SegmentSetting::Brightness(percent))));
        settings.extend(rgb.map(|rgb| (segment, SegmentSetting::Colour(rgb))));
    }
    requests_for(&settings, colour_limit, brightness_limit)
}

/// `wishes` as colours alone, for segments whose brightness cannot be set: the
/// colour is dimmed instead. `known` is the colour of a segment before that, and
/// its brightness. Also returns the segments of which only a brightness was asked
/// while their colour is not known.
pub fn as_dimmed_colours(
    wishes: &[SegmentWish],
    known: impl Fn(u32) -> Option<SegmentColor>,
) -> (Vec<(u32, SegmentColor)>, Vec<u32>) {
    let mut order: Vec<u32> = vec![];
    let mut wanted: HashMap<u32, Option<SegmentColor>> = HashMap::new();
    for wish in wishes {
        let before = *wanted.entry(wish.segment).or_insert_with(|| {
            order.push(wish.segment);
            known(wish.segment)
        });
        let after = match (wish.rgb, before) {
            (Some((r, g, b)), _) => Some(SegmentColor {
                brightness: before
                    .map(|color| color.brightness)
                    .filter(|percent| *percent > 0)
                    .unwrap_or(100),
                r,
                g,
                b,
            }),
            // There is nothing to brighten in a black one, so it comes back
            // as white
            (
                None,
                Some(SegmentColor {
                    r: 0, g: 0, b: 0, ..
                }),
            ) => Some(SegmentColor {
                brightness: 100,
                r: 255,
                g: 255,
                b: 255,
            }),
            (None, before) => before,
        }
        .map(|color| SegmentColor {
            brightness: wish.brightness.unwrap_or(color.brightness),
            ..color
        });
        wanted.insert(wish.segment, after);
    }
    let mut colours = vec![];
    let mut unknown = vec![];
    for segment in order {
        match wanted.get(&segment).copied().flatten() {
            Some(color) => colours.push((segment, color)),
            None => unknown.push(segment),
        }
    }
    (colours, unknown)
}

/// The requests that carry out `settings`. Brightness goes first, as it does
/// for a single command. A request names at most `limit` segments, and Govee's
/// own limit for brightness may differ from the one for colour.
pub fn requests_for(
    settings: &[(u32, SegmentSetting)],
    colour_limit: usize,
    brightness_limit: usize,
) -> Vec<SegmentRequest> {
    let mut brightness_groups: Vec<(u8, Vec<u32>)> = vec![];
    let mut colour_groups: Vec<(Rgb, Vec<u32>)> = vec![];
    for (segment, setting) in settings {
        match setting {
            SegmentSetting::Brightness(percent) => {
                add_to_group(&mut brightness_groups, *percent, *segment)
            }
            SegmentSetting::Colour(rgb) => add_to_group(&mut colour_groups, *rgb, *segment),
        }
    }

    let mut requests = vec![];
    for (percent, segments) in brightness_groups {
        for chunk in segments.chunks(brightness_limit.max(1)) {
            requests.push(SegmentRequest::Brightness {
                segments: chunk.to_vec(),
                percent,
            });
        }
    }
    for (rgb, segments) in colour_groups {
        for chunk in segments.chunks(colour_limit.max(1)) {
            requests.push(SegmentRequest::Colour {
                segments: chunk.to_vec(),
                rgb,
            });
        }
    }
    requests
}

#[cfg(test)]
mod test {
    use super::*;

    const RED: Rgb = (255, 0, 0);
    const BLUE: Rgb = (0, 0, 255);

    fn wish(segment: u32, rgb: Rgb) -> SegmentWish {
        SegmentWish {
            segment,
            rgb: Some(rgb),
            brightness: None,
        }
    }

    fn colour(segments: &[u32], rgb: Rgb) -> SegmentRequest {
        SegmentRequest::Colour {
            segments: segments.to_vec(),
            rgb,
        }
    }

    #[test]
    fn one_colour_for_every_segment_is_one_request() {
        let wishes: Vec<_> = (0..13).map(|segment| wish(segment, RED)).collect();
        let all: Vec<u32> = (0..13).collect();
        assert_eq!(plan_requests(&wishes, 13, 13), vec![colour(&all, RED)]);
    }

    #[test]
    fn a_brightness_dims_the_colour_of_a_segment_that_takes_no_other() {
        let color = |brightness, (r, g, b): Rgb| SegmentColor {
            brightness,
            r,
            g,
            b,
        };
        let bright = |segment, percent| SegmentWish {
            segment,
            rgb: None,
            brightness: Some(percent),
        };
        let known = |segment| match segment {
            16 => Some(color(40, RED)),
            17 => Some(color(100, (0, 0, 0))),
            18 => Some(color(0, RED)),
            _ => None,
        };
        let wishes = [
            // A new colour keeps the brightness it had
            wish(16, BLUE),
            // A black one has no colour to brighten
            bright(17, 50),
            // One that was dimmed to nothing is lit by a colour
            wish(18, BLUE),
            // A colour and a brightness apart, in either order
            wish(20, RED),
            bright(20, 20),
            bright(21, 20),
            wish(21, RED),
            // Nothing to go by
            bright(29, 10),
        ];
        let (colours, unknown) = as_dimmed_colours(&wishes, known);
        assert_eq!(
            colours,
            [
                (16, color(40, BLUE)),
                (17, color(50, (255, 255, 255))),
                (18, color(100, BLUE)),
                (20, color(20, RED)),
                (21, color(100, RED)),
            ]
        );
        assert_eq!(unknown, [29]);

        assert_eq!(color(20, (255, 100, 0)).dimmed(), (51, 20, 0));
        assert_eq!(color(1, (20, 0, 0)).dimmed(), (1, 0, 0));
        assert_eq!(color(0, RED).dimmed(), (0, 0, 0));
        assert_eq!(color(100, BLUE).dimmed(), BLUE);
    }

    #[test]
    fn a_request_names_no_more_segments_than_govee_allows() {
        let wishes: Vec<_> = (0..13).map(|segment| wish(segment, RED)).collect();
        assert_eq!(
            plan_requests(&wishes, 5, 5),
            vec![
                colour(&[0, 1, 2, 3, 4], RED),
                colour(&[5, 6, 7, 8, 9], RED),
                colour(&[10, 11, 12], RED),
            ]
        );
    }

    #[test]
    fn a_limit_of_one_or_none_sends_each_segment_alone() {
        let wishes = [wish(0, RED), wish(1, RED)];
        let alone = vec![colour(&[0], RED), colour(&[1], RED)];
        assert_eq!(plan_requests(&wishes, 1, 1), alone);
        assert_eq!(plan_requests(&wishes, 0, 0), alone);
    }

    #[test]
    fn different_colours_take_a_request_each_in_the_order_they_came() {
        let wishes = [wish(0, RED), wish(1, BLUE), wish(2, RED), wish(3, BLUE)];
        assert_eq!(
            plan_requests(&wishes, 13, 13),
            vec![colour(&[0, 2], RED), colour(&[1, 3], BLUE)]
        );
    }

    #[test]
    fn brightness_goes_before_colour_and_is_grouped_too() {
        let wishes = [
            SegmentWish {
                segment: 0,
                rgb: Some(RED),
                brightness: Some(50),
            },
            SegmentWish {
                segment: 1,
                rgb: Some(RED),
                brightness: Some(50),
            },
            SegmentWish {
                segment: 2,
                rgb: Some(RED),
                brightness: None,
            },
            SegmentWish {
                segment: 3,
                rgb: Some(RED),
                brightness: Some(80),
            },
        ];
        assert_eq!(
            plan_requests(&wishes, 13, 13),
            vec![
                SegmentRequest::Brightness {
                    segments: vec![0, 1],
                    percent: 50
                },
                SegmentRequest::Brightness {
                    segments: vec![3],
                    percent: 80
                },
                colour(&[0, 1, 2, 3], RED),
            ]
        );
    }

    #[test]
    fn a_later_command_for_a_segment_replaces_the_earlier_one() {
        let wishes = [
            SegmentWish {
                segment: 4,
                rgb: Some(RED),
                brightness: Some(30),
            },
            wish(5, RED),
            // Names no brightness, so the earlier 30 stays
            wish(4, BLUE),
        ];
        assert_eq!(
            plan_requests(&wishes, 13, 13),
            vec![
                SegmentRequest::Brightness {
                    segments: vec![4],
                    percent: 30
                },
                // In the order the segments first came
                colour(&[4], BLUE),
                colour(&[5], RED),
            ]
        );
    }

    #[test]
    fn brightness_alone_sends_no_colour() {
        let dim = |segment, percent| SegmentWish {
            segment,
            rgb: None,
            brightness: Some(percent),
        };
        let brightness = |segments: &[u32], percent| SegmentRequest::Brightness {
            segments: segments.to_vec(),
            percent,
        };
        assert_eq!(
            plan_requests(&[dim(0, 40), dim(1, 40)], 13, 13),
            vec![brightness(&[0, 1], 40)]
        );
        // It keeps the colour that an earlier command named
        assert_eq!(
            plan_requests(&[wish(0, RED), dim(0, 40)], 13, 13),
            vec![brightness(&[0], 40), colour(&[0], RED)]
        );
    }

    #[test]
    fn no_commands_make_no_requests() {
        assert_eq!(plan_requests(&[], 13, 13), vec![]);
    }

    #[test]
    fn every_segment_is_in_a_request_exactly_once() {
        let wishes: Vec<_> = (0..13)
            .map(|segment| wish(segment, if segment % 3 == 0 { RED } else { BLUE }))
            .collect();
        let mut seen: Vec<u32> = plan_requests(&wishes, 4, 4)
            .iter()
            .flat_map(|request| request.segments().to_vec())
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..13).collect::<Vec<_>>());
    }
}
