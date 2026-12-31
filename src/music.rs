//! Per-SKU music-mode style profiles for the LAN palette path.
//!
//! The Platform API can activate a music style, but its `musicMode.rgb`
//! field is a single packed integer: it cannot express a palette. Multiple
//! reactive colours are only reachable through the device's internal
//! protocol (`ptReal`), and the byte that selects the style there — the
//! "profile id" — is NOT the Platform enum value and is NOT portable
//! between SKUs. This table maps `(sku, style name)` to that byte, to the
//! frame dialect the SKU speaks, and to the parameter bytes each style
//! expects after its colours.
//!
//! It is deliberately a standalone table rather than a `Quirk` field:
//! `Quirk` is a flat per-SKU struct, whereas this data is two-dimensional
//! (SKU × style → profile id and shape).
//!
//! Every entry below was learned and verified on real hardware. The
//! procedure for mapping a new SKU is documented in `docs/MUSIC_MODE.md`;
//! contributions must state the SKU, firmware version and how the profile
//! id was captured.

/// How a SKU frames a palette on the wire. The frames themselves are built
/// in `ble.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicDialect {
    /// Two `a3` fragments: 12 palette bytes in the first, the rest in the
    /// `a3 ff` tail (H607C and its relatives). [`crate::ble::SetMusicPalette`].
    Classic,
    /// One `41 <profile> <n> <RGB>*n <tail>` flow cut into `a3` fragments:
    /// 15 bytes in the first, 17 in each intermediate one, and at most
    /// `tail_max` in the final `a3 ff`. The H7025 app keeps the final
    /// fragment to 8 bytes; the H61E5 and H8057 take the full 17.
    /// [`crate::ble::SetMusicPaletteFragmented`].
    Fragmented { tail_max: usize },
}

/// The bytes a style expects after its colours, or where its colour goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleShape {
    /// Palette, then these fixed parameter bytes (possibly none).
    Palette(&'static [u8]),
    /// Palette, then a background colour (RGB), its relative brightness,
    /// and these fixed bytes. The background colour comes from the caller;
    /// `01 01 01` (off) is the app's default when none is chosen.
    Background {
        brightness: u8,
        suffix: &'static [u8],
    },
    /// No `a3` palette at all: one colour rides inside the activation
    /// frame. [`crate::ble::SetMusicInline`].
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MusicStyle {
    pub name: &'static str,
    /// The internal profile id, not the Platform API enum value.
    pub profile: u8,
    pub shape: StyleShape,
    /// The byte after the sensitivity in the `33 05 13` activation frame,
    /// for models that switch styles over LAN with that frame alone. Its
    /// meaning is not known; the value is the one the Govee app leaves.
    pub lan_parameter: u8,
}

/// Which way the activation frame of a music style goes to a light
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleRoute {
    Lan,
    /// Through the Govee account, where it was tried, else over the LAN. The
    /// Platform API is no use for these lights: it accepts a style, and the
    /// light gets an empty one and goes dark.
    AccountFirst,
}

/// A style that can be switched on with the activation frame alone
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectStyle {
    pub route: StyleRoute,
    pub style: &'static MusicStyle,
}

struct SkuMusicProfiles {
    sku: &'static str,
    /// How a style is switched on with the `33 05 13` activation frame alone,
    /// with automatic colours or one fixed colour
    /// ([`crate::ble::SetMusicStyle`]). `None` where that has not been tried:
    /// the Platform API switches it.
    activation: Option<StyleRoute>,
    /// `None` while only the style ids are known, from the light's
    /// `aa 05 13` read-back: the palette frames have not been tried, so
    /// `set-music-palette` refuses the model, but its style can be named.
    dialect: Option<MusicDialect>,
    styles: &'static [MusicStyle],
}

/// A palette style with no parameter bytes after the colours.
const fn plain(name: &'static str, profile: u8) -> MusicStyle {
    MusicStyle {
        name,
        profile,
        shape: StyleShape::Palette(&[]),
        lan_parameter: 0x01,
    }
}

/// A palette style followed by fixed parameter bytes.
const fn with_tail(name: &'static str, profile: u8, tail: &'static [u8]) -> MusicStyle {
    MusicStyle {
        name,
        profile,
        shape: StyleShape::Palette(tail),
        lan_parameter: 0x01,
    }
}

/// A palette style followed by a background colour and its brightness.
const fn with_background(
    name: &'static str,
    profile: u8,
    brightness: u8,
    suffix: &'static [u8],
) -> MusicStyle {
    MusicStyle {
        name,
        profile,
        shape: StyleShape::Background { brightness, suffix },
        lan_parameter: 0x01,
    }
}

/// A palette style switched on over LAN with another parameter byte than
/// the usual `01` (see [`MusicStyle::lan_parameter`]).
const fn with_lan_parameter(name: &'static str, profile: u8, lan_parameter: u8) -> MusicStyle {
    MusicStyle {
        name,
        profile,
        shape: StyleShape::Palette(&[]),
        lan_parameter,
    }
}

/// A style whose single colour travels in the activation frame.
const fn inline(name: &'static str, profile: u8) -> MusicStyle {
    MusicStyle {
        name,
        profile,
        shape: StyleShape::Inline,
        lan_parameter: 0x01,
    }
}

/// `style` for a light that gets it with [`StyleRoute::AccountFirst`]: the
/// app leaves the byte after the sensitivity at zero there
const fn with_zero_parameter(style: MusicStyle) -> MusicStyle {
    MusicStyle {
        lan_parameter: 0x00,
        ..style
    }
}

/// Verified 2026-08 on hardware owned by @peas (github.com/peas):
/// captured via app snapshots + `aa 05 13` status read-back, then each
/// style/palette combination confirmed visually. Firmware at capture
/// time: H607C 1.00.09, H6020 and H60B0 current as of 2026-08.
static MUSIC_PROFILES: &[SkuMusicProfiles] = &[
    SkuMusicProfiles {
        sku: "H607C",
        activation: None,
        dialect: Some(MusicDialect::Classic),
        styles: &[
            plain("Touching", 0x73),
            plain("Rhythm", 0x72),
            plain("Splash", 0x84),
            plain("Stippling", 0x83),
            plain("Hopping", 0x33),
            plain("Luminous", 0x51),
            plain("Blend", 0x4f),
            plain("Fantasy", 0x74),
            plain("Spring", 0x85),
        ],
    },
    SkuMusicProfiles {
        sku: "H6020",
        activation: None,
        dialect: Some(MusicDialect::Classic),
        styles: &[
            plain("Rhythm", 0x38),
            plain("Beat A", 0x4e),
            plain("Gridding", 0x44),
            plain("Energic", 0x39),
            plain("Dandelion", 0x4b),
            plain("Drifting", 0x4c),
        ],
    },
    SkuMusicProfiles {
        sku: "H60B0",
        activation: None,
        dialect: Some(MusicDialect::Classic),
        styles: &[
            plain("Stippling", 0x83),
            plain("Hopping", 0x33),
            plain("Luminous", 0x51),
            plain("Rhythm", 0x72),
            plain("Flowing Light", 0x53),
            plain("Sprouting", 0x30),
            plain("Shiny", 0x31),
        ],
    },
    // H60B2, firmware 1.00.07, same owner. Bloom is from an app snapshot;
    // Rhythm and Stippling were calibrated in 2026-08. All three have been
    // driven with palettes over the LAN since then. On 2026-11-27 a
    // two-colour Bloom palette sent as the classic frames alone lit all
    // three sections, the same as with the `33 36 <zone> 01` frames the
    // app adds for this model. Hopping (0x48) is left out: on this lamp it
    // needs a background colour after the palette, which the classic
    // encoder does not send. Colorful, Luminous and Rolling are left out
    // until their palettes have been tried.
    SkuMusicProfiles {
        sku: "H60B2",
        activation: None,
        dialect: Some(MusicDialect::Classic),
        styles: &[
            plain("Bloom", 0x43),
            plain("Rhythm", 0x4b),
            plain("Stippling", 0x83),
        ],
    },
    // H7025 outdoor string light (15 bulbs), same owner, 2026-08. Every
    // style below reproduces an app snapshot byte for byte, and each
    // snapshot was replayed to the light over the LAN. The parameter
    // bytes are per style and the light depends on them: the tail of one
    // style sent with another switches the light off or hangs it until it
    // is power-cycled. Tail meanings, cross-checked with the H617A
    // description in teh-hippo/ha-govee-led-ble: Rolling and Separation
    // carry a direction (`08` = default); Flow carries direction, group
    // count and a constant; Day and Night carries the segment count; Piano
    // Keys carries gradient, key count and two derived values. Hopping and
    // Star take a background colour with relative brightness 3 (the app's
    // default, "off"). Rhythm is the firmware default and takes its one
    // colour inline (snapshots with and without the soft flag).
    SkuMusicProfiles {
        sku: "H7025",
        activation: None,
        dialect: Some(MusicDialect::Fragmented { tail_max: 8 }),
        styles: &[
            inline("Rhythm", 0x03),
            with_background("Hopping", 0x48, 0x03, &[]),
            with_background("Star", 0x98, 0x03, &[]),
            with_tail("Sway", 0x8e, &[0x00, 0x00, 0x00]),
            with_tail("Rolling", 0x5a, &[0x08]),
            with_tail("Piano Keys", 0x34, &[0x00, 0x05, 0x0a, 0x04, 0x04]),
            with_tail("Flow", 0x59, &[0x00, 0x02, 0x05]),
            with_tail("Twinkle", 0x8f, &[0x00, 0x00, 0x00]),
            with_tail("Day and Night", 0x37, &[0x03, 0x0a, 0x00]),
            with_tail("Separation", 0x5d, &[0x08]),
        ],
    },
    // H61E5 COB strip (36 ICs by `aa 40`, 15 Platform segments), firmware
    // 1.00.10, same owner, 2026-11-20. No app capture: the ids come from
    // the cloud echo (`a3 41 <id>`) and the `aa 05 13` read-back, which
    // on this family reflects both Platform API and LAN writes. They
    // match the H6099/H61F5 family in teh-hippo/ha-govee-led-ble byte for
    // byte except Piano Keys. The tails are that family's parameter
    // templates with the geometry derived for 36 ICs; all eleven styles
    // were accepted over the LAN (upload ack, `aa 01 01`, read-back
    // returning the first tail byte) and Hopping was confirmed by eye.
    // The other tails are family hypotheses: accepted and stored, not yet
    // watched with music. Rhythm, Spectrum, Energic and Rolling arrive
    // from the cloud without any `a3` frame: their one colour is inline.
    SkuMusicProfiles {
        sku: "H61E5",
        activation: None,
        dialect: Some(MusicDialect::Fragmented { tail_max: 17 }),
        styles: &[
            inline("Rhythm", 0x03),
            inline("Spectrum", 0x04),
            inline("Energic", 0x05),
            inline("Rolling", 0x06),
            // speed without and with rhythm
            with_tail("Sprouting", 0x30, &[0x0a, 0x50]),
            // brightness min and max, speed
            with_tail("Shiny", 0x31, &[0x05, 0x64, 0x0a]),
            // point 3, no gradient, companion for 30 ICs or more
            with_tail("Separation", 0x32, &[0x03, 0x00, 0x63]),
            // speed 98, piece 1-3, count 5-15 for 36 ICs
            with_background("Hopping", 0x33, 0x19, &[0x62, 0x01, 0x03, 0x05, 0x0f]),
            // no gradient, 5 keys, speed 35, off min 1, off max 2
            with_tail("Piano Keys", 0x34, &[0x00, 0x05, 0x23, 0x01, 0x02]),
            // two-way start, piece 2, 4 pieces, speed 85
            with_tail("Fountain", 0x35, &[0x01, 0x02, 0x04, 0x55]),
            // 6 pieces, speed 20, no gradient
            with_tail("Day and Night", 0x37, &[0x06, 0x14, 0x00]),
        ],
    },
    // H8057 flood lights (four heads, one device; H7057 outside the US),
    // firmware 3.00.05, same owner, 2026-11-24. Ids from the cloud echo
    // and `aa 05 13` read-back; none coincides with the other lights
    // here. Waves with two colours and no tail was accepted over the LAN
    // (upload ack, read-back with the first colour, `aa 01 01`). Shiny
    // and Hopping tails follow the H705A description in
    // teh-hippo/ha-govee-led-ble and are hypotheses. Rolling is left out:
    // the Platform API accepts it and the light does nothing.
    SkuMusicProfiles {
        sku: "H8057",
        activation: None,
        dialect: Some(MusicDialect::Fragmented { tail_max: 17 }),
        styles: &[
            plain("Waves", 0x49),
            with_tail("Shiny", 0x64, &[0x05, 0x64, 0x0a]),
            with_background("Hopping", 0x31, 0x0f, &[]),
            plain("Flow", 0x48),
            plain("Colorful", 0x63),
        ],
    },
    // H2800 (BLE 1.00.21, Wi-Fi 1.01.14), 2026-12-13: ids from the `aa 05 13`
    // read-back, with each style set through the Platform API and again
    // picked in the Govee app; the two agree. Sway was seen only from the
    // app: set through the Platform API, the lamp keeps the style before
    // it. Palette frames not tried yet, hence no dialect. Every style
    // switches on over LAN with the activation frame alone; Rolling and
    // Hopping get the parameter bytes the app leaves (0b, 00).
    SkuMusicProfiles {
        sku: "H2800",
        activation: Some(StyleRoute::Lan),
        dialect: None,
        styles: &[
            plain("Rhythm", 0x31),
            with_lan_parameter("Rolling", 0x32, 0x0b),
            plain("Smudge", 0x38),
            plain("Wave", 0x39),
            plain("MusicSurround", 0x42),
            with_lan_parameter("Hopping", 0x48, 0x00),
            plain("Energic", 0x53),
            plain("Gradient Movement", 0x65),
            plain("Cover", 0xa4),
            plain("Sway", 0xa5),
        ],
    },
    // wez/govee2mqtt#442. From lasswellt/govee-homeassistant#186, where these
    // frames, sent through the account, stopped the lamp from going dark. It
    // sent 04 for Spectrum, and the owner saw another effect than the app's.
    // Govee's own list for this lamp numbers its styles 3 to 6, with 6 for
    // Spectrum and 4 for Rolling, so that is used here. Not confirmed.
    SkuMusicProfiles {
        sku: "H6022",
        activation: Some(StyleRoute::AccountFirst),
        dialect: None,
        styles: &[
            with_zero_parameter(inline("Rhythm", 0x03)),
            with_zero_parameter(inline("Rolling", 0x04)),
            with_zero_parameter(inline("Energic", 0x05)),
            with_zero_parameter(inline("Spectrum", 0x06)),
        ],
    },
    // lasswellt/govee-homeassistant#215: the strip did nothing with a style
    // from the Platform API, and reported `aa 05 13 31 19` for Shiny chosen in
    // the app. The other two ids are those of the H61E5. No owner has said yet
    // whether the frames work.
    SkuMusicProfiles {
        sku: "H612F",
        activation: Some(StyleRoute::AccountFirst),
        dialect: None,
        styles: &[
            with_zero_parameter(inline("Rhythm", 0x03)),
            with_zero_parameter(plain("Sprouting", 0x30)),
            with_zero_parameter(plain("Shiny", 0x31)),
        ],
    },
];

/// Look up a style on a given SKU: the dialect the SKU speaks and the
/// style's profile id and shape. Style names match the Govee app
/// spelling, case-insensitively.
pub fn music_style(sku: &str, style: &str) -> Option<(MusicDialect, &'static MusicStyle)> {
    let entry = MUSIC_PROFILES.iter().find(|entry| entry.sku == sku)?;
    let dialect = entry.dialect?;
    entry
        .styles
        .iter()
        .find(|candidate| candidate.name.eq_ignore_ascii_case(style))
        .map(|style| (dialect, style))
}

/// Style names available for a palette on a SKU, for error messages and
/// documentation. A model known only from read-back has none.
pub fn music_styles(sku: &str) -> Option<Vec<&'static str>> {
    MUSIC_PROFILES
        .iter()
        .find(|entry| entry.sku == sku && entry.dialect.is_some())
        .map(|entry| entry.styles.iter().map(|style| style.name).collect())
}

/// The name of the style a light reports with `aa 05 13 <id>`, in the table's
/// spelling. `None` for an id the table does not know, or one that two
/// styles share, as it names neither for sure.
pub fn music_style_name(sku: &str, id: u8) -> Option<&'static str> {
    let entry = MUSIC_PROFILES.iter().find(|entry| entry.sku == sku)?;
    style_name_by_id(entry.styles, id)
}

/// A style that can be switched on with the activation frame alone
/// (case-insensitive name)
pub fn direct_music_style(sku: &str, name: &str) -> Option<DirectStyle> {
    let entry = MUSIC_PROFILES.iter().find(|entry| entry.sku == sku)?;
    let route = entry.activation?;
    entry
        .styles
        .iter()
        .find(|style| style.name.eq_ignore_ascii_case(name))
        .map(|style| DirectStyle { route, style })
}

/// Whether the sensitivity a SKU reports in `aa 05 13` is the one the bridge
/// writes: true where styles are switched with the activation frame alone,
/// which carries it. The Platform API's sensitivity is a separate slot.
pub fn reports_written_sensitivity(sku: &str) -> bool {
    MUSIC_PROFILES
        .iter()
        .any(|entry| entry.sku == sku && entry.activation.is_some())
}

/// Whether a SKU's style ids are known, from read-back, but no palette
/// frames have been tried on it
pub fn music_styles_read_back_only(sku: &str) -> bool {
    MUSIC_PROFILES
        .iter()
        .any(|entry| entry.sku == sku && entry.dialect.is_none())
}

fn style_name_by_id(styles: &[MusicStyle], id: u8) -> Option<&'static str> {
    let mut found = styles.iter().filter(|style| style.profile == id);
    let style = found.next()?;
    found.next().is_none().then_some(style.name)
}

/// Parse a `#rrggbb` colour string into an RGB triple.
pub fn parse_hex_color(color: &str) -> anyhow::Result<[u8; 3]> {
    let hex = color.strip_prefix('#').unwrap_or(color);
    anyhow::ensure!(
        hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()),
        "expected an rrggbb colour, got {color:?}"
    );
    let channel = |i| u8::from_str_radix(&hex[i..i + 2], 16);
    Ok([channel(0)?, channel(2)?, channel(4)?])
}

#[cfg(test)]
mod test {
    use super::*;

    fn profile(sku: &str, style: &str) -> Option<u8> {
        music_style(sku, style).map(|(_, style)| style.profile)
    }

    #[test]
    fn profile_lookup_is_per_sku_and_case_insensitive() {
        // The same style name maps to different bytes on different SKUs —
        // the whole reason this table exists.
        assert_eq!(profile("H607C", "Rhythm"), Some(0x72));
        assert_eq!(profile("H6020", "rhythm"), Some(0x38));
        assert_eq!(profile("H6020", "Hopping"), None);
        assert_eq!(profile("H60B2", "Rhythm"), Some(0x4b));
        assert_eq!(profile("H60B2", "Hopping"), None);
        assert_eq!(profile("H7025", "hopping"), Some(0x48));
        assert_eq!(profile("H61E5", "Hopping"), Some(0x33));
        assert_eq!(profile("H8057", "Hopping"), Some(0x31));
        assert_eq!(profile("H9999", "Rhythm"), None);
    }

    #[test]
    fn dialect_and_shape_follow_the_sku() {
        let (dialect, style) = music_style("H607C", "Rhythm").unwrap();
        assert_eq!(dialect, MusicDialect::Classic);
        assert_eq!(style.shape, StyleShape::Palette(&[]));

        let (dialect, style) = music_style("H7025", "Rolling").unwrap();
        assert_eq!(dialect, MusicDialect::Fragmented { tail_max: 8 });
        assert_eq!(style.shape, StyleShape::Palette(&[0x08]));

        let (dialect, style) = music_style("H61E5", "Rhythm").unwrap();
        assert_eq!(dialect, MusicDialect::Fragmented { tail_max: 17 });
        assert_eq!(style.shape, StyleShape::Inline);

        let (dialect, style) = music_style("H8057", "Hopping").unwrap();
        assert_eq!(dialect, MusicDialect::Fragmented { tail_max: 17 });
        assert_eq!(
            style.shape,
            StyleShape::Background {
                brightness: 0x0f,
                suffix: &[]
            }
        );
    }

    #[test]
    fn classic_skus_carry_no_tails() {
        // The classic encoder does not send parameter bytes, so a classic
        // entry with a tail or an inline style would be silently wrong.
        for entry in MUSIC_PROFILES
            .iter()
            .filter(|entry| entry.dialect == Some(MusicDialect::Classic))
        {
            for style in entry.styles {
                assert_eq!(
                    style.shape,
                    StyleShape::Palette(&[]),
                    "{} {}",
                    entry.sku,
                    style.name
                );
            }
        }
    }

    #[test]
    fn styles_listing_matches_table() {
        let styles = music_styles("H60B0").expect("H60B0 is mapped");
        assert!(styles.contains(&"Flowing Light"));
        let styles = music_styles("H8057").expect("H8057 is mapped");
        assert_eq!(styles, ["Waves", "Shiny", "Hopping", "Flow", "Colorful"]);
        assert_eq!(music_styles("H9999"), None);
    }

    #[test]
    fn h2800_styles_are_named_from_their_ids() {
        assert_eq!(music_style_name("H2800", 0x53), Some("Energic"));
        assert_eq!(music_style_name("H2800", 0xa4), Some("Cover"));
        assert_eq!(music_style_name("H2800", 0xa5), Some("Sway"));
        assert_eq!(music_style_name("H2800", 0x77), None);
        // Models mapped for palettes are named the same way
        assert_eq!(music_style_name("H607C", 0x72), Some("Rhythm"));
        assert_eq!(music_style_name("H9999", 0x72), None);
    }

    #[test]
    fn a_shared_id_names_no_style() {
        let styles = [plain("One", 0x10), plain("Two", 0x10), plain("Three", 0x11)];
        assert_eq!(style_name_by_id(&styles, 0x10), None);
        assert_eq!(style_name_by_id(&styles, 0x11), Some("Three"));
    }

    /// No palette frames have been tried on the H2800
    #[test]
    fn set_music_palette_refuses_a_model_without_a_dialect() {
        assert!(music_style("H2800", "Energic").is_none());
        assert_eq!(music_styles("H2800"), None);
        assert!(music_styles_read_back_only("H2800"));
        assert!(!music_styles_read_back_only("H607C"));
        assert!(!music_styles_read_back_only("H9999"));
    }

    #[test]
    fn h2800_styles_switch_over_lan() {
        let direct = |sku, name| {
            let found = direct_music_style(sku, name)?;
            Some((found.route, found.style.profile, found.style.lan_parameter))
        };
        assert_eq!(direct("H2800", "sway"), Some((StyleRoute::Lan, 0xa5, 0x01)));
        assert_eq!(
            direct("H2800", "Rolling"),
            Some((StyleRoute::Lan, 0x32, 0x0b))
        );
        assert_eq!(direct("H2800", "Nope"), None);
        // Models mapped for palettes keep their own frames
        assert_eq!(direct("H607C", "Rhythm"), None);

        // Named as the Platform API lists them for the H6022 and the H612F
        let account = StyleRoute::AccountFirst;
        assert_eq!(direct("H6022", "Spectrum"), Some((account, 0x06, 0)));
        assert_eq!(direct("H6022", "Rolling"), Some((account, 0x04, 0)));
        assert_eq!(direct("H612F", "Shiny"), Some((account, 0x31, 0)));
        assert_eq!(music_style_name("H612F", 0x31), Some("Shiny"));
    }

    /// Every id in the table names its style: no two styles of a model share one
    #[test]
    fn no_model_has_two_styles_with_one_id() {
        for entry in MUSIC_PROFILES {
            for style in entry.styles {
                assert_eq!(
                    style_name_by_id(entry.styles, style.profile),
                    Some(style.name),
                    "{} {}",
                    entry.sku,
                    style.name
                );
            }
        }
    }

    #[test]
    fn hex_colors_parse_with_and_without_hash() {
        assert_eq!(parse_hex_color("#ff7a00").unwrap(), [0xff, 0x7a, 0x00]);
        assert_eq!(parse_hex_color("0000FF").unwrap(), [0x00, 0x00, 0xff]);
        assert!(parse_hex_color("#f00").is_err());
        assert!(parse_hex_color("red").is_err());
    }
}
