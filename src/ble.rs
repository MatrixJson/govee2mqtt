use crate::light_bars::LitBars;
use crate::segment_frames;
use anyhow::anyhow;
use anyhow::Context;
use once_cell::sync::Lazy;
use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use serde::{Deserialize, Deserializer};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

static MGR: Lazy<PacketManager> = Lazy::new(PacketManager::new);

#[derive(Clone, PartialEq, Eq)]
pub struct HexBytes(Vec<u8>);

impl std::fmt::Debug for HexBytes {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
        fmt.write_fmt(format_args!("{:02X?}", self.0))
    }
}

#[allow(clippy::type_complexity)]
pub struct PacketCodec {
    encode: Box<dyn Fn(&dyn Any) -> anyhow::Result<Vec<u8>> + Sync + Send>,
    decode: Box<dyn Fn(&[u8]) -> anyhow::Result<GoveeBlePacket> + Sync + Send>,
    supported_skus: &'static [&'static str],
    type_id: TypeId,
}

impl PacketCodec {
    pub fn new<T: 'static>(
        supported_skus: &'static [&'static str],
        encode: impl Fn(&T) -> anyhow::Result<Vec<u8>> + 'static + Sync + Send,
        decode: impl Fn(&[u8]) -> anyhow::Result<GoveeBlePacket> + 'static + Sync + Send,
    ) -> Self {
        Self {
            encode: Box::new(move |any| {
                let type_id = TypeId::of::<T>();
                let value = any.downcast_ref::<T>().ok_or_else(|| {
                    anyhow!("cannot downcast to {type_id:?} in PacketCodec encoder")
                })?;
                (encode)(value)
            }),
            decode: Box::new(decode),
            supported_skus,
            type_id: TypeId::of::<T>(),
        }
    }
}

pub struct PacketManager {
    codec_by_sku: Mutex<HashMap<String, HashMap<TypeId, Arc<PacketCodec>>>>,
    all_codecs: Vec<Arc<PacketCodec>>,
}

impl PacketManager {
    fn map_for_sku(&self, sku: &str) -> MappedMutexGuard<'_, HashMap<TypeId, Arc<PacketCodec>>> {
        MutexGuard::map(self.codec_by_sku.lock(), |codecs| {
            codecs.entry(sku.to_string()).or_insert_with(|| {
                let mut map = HashMap::new();

                for codec in &self.all_codecs {
                    if codec.supported_skus.contains(&sku)
                        && map.insert(codec.type_id, codec.clone()).is_some()
                    {
                        eprintln!("Conflicting PacketCodecs for {sku} {:?}", codec.type_id);
                    }
                }

                map
            })
        })
    }

    fn resolve_by_sku(&self, sku: &str, type_id: &TypeId) -> anyhow::Result<Arc<PacketCodec>> {
        let map = self.map_for_sku(sku);

        map.get(type_id)
            .cloned()
            .ok_or_else(|| anyhow!("sku {sku} has no codec for type {type_id:?}"))
    }

    pub fn decode_for_sku(&self, sku: &str, data: &[u8]) -> GoveeBlePacket {
        let map = self.map_for_sku(sku);

        for codec in map.values() {
            if let Ok(value) = (codec.decode)(data) {
                return value;
            }
        }

        GoveeBlePacket::Generic(HexBytes(data.to_vec()))
    }

    pub fn encode_for_sku<T: 'static>(&self, sku: &str, value: &T) -> anyhow::Result<Vec<u8>> {
        let type_id = TypeId::of::<T>();
        let codec = self.resolve_by_sku(sku, &type_id)?;

        (codec.encode)(value)
    }

    pub fn new() -> Self {
        let mut all_codecs = vec![];

        macro_rules! encode_body {
            // Tail case: nothing to do
            ($target:expr,$input:expr,) => {};

            // Match a constant byte; emit it
            ($target:expr,$input:expr, $expected:literal, $($tail:tt)*) => {
                    $target.push($expected);
                    encode_body!($target, $input, $($tail)*);
            };

            // Match a field; emit it from the struct
            ($target:expr, $input:expr, $field_name:ident, $($tail:tt)*) => {
                    $input.$field_name.encode_param($target);
                    encode_body!($target, $input, $($tail)*);
            };
        }

        macro_rules! decode_body {
            // Tail case; verify that remaining bytes are zero
            ($target:expr, $data:expr,) => {
                while !$data.is_empty() {
                    anyhow::ensure!($data[0] == 0);
                    $data = &$data[1..];
                }
            };

            // Match a constant byte; check that it is what we expect
            ($target:expr, $data:expr, $expected:literal, $($tail:tt)*) => {
                    let maybe_byte = $data.get(0);
                    anyhow::ensure!(maybe_byte == Some(&$expected),"expected {} but got {maybe_byte:?}", $expected);
                    $data = &$data[1..];
                    decode_body!($target, $data, $($tail)*);
            };

            // Match a field; parse it into the struct
            ($target:expr, $data:expr, $field_name:ident, $($tail:tt)*) => {
                    let remain = $target.$field_name.decode_param($data)?;
                    $data = remain;
                    decode_body!($target, $data, $($tail)*);
            };
        }

        /// Helper for defining a PacketCodec.
        /// The first param is the list of SKUs which are known to support
        /// this packet.
        /// The second parameter is the name of the type which will be
        /// encoded into raw bytes when encoding. It must impl Default.
        /// The third parameter is the name of the GoveeBlePacket enum
        /// variant that holds that type.
        /// The subsequent parameters are rules that match the bytes
        /// in the packet when decoding, or form the bytes in the packet
        /// when encoding. They are listed in the same sequence that they
        /// have in the packet.
        macro_rules! packet {
            ($skus:expr, $struct:ident, $variant:ident, $($body:tt)*) => {
                PacketCodec::new(
                    $skus,
                    |input_value: &$struct| {
                        let mut bytes = vec![];
                        encode_body!(&mut bytes, input_value, $($body)*);
                        Ok(finish(bytes))
                    },
                    |data| {
                        let mut data = &data[0..data.len().saturating_sub(1)];
                        let mut value = $struct::default();
                        decode_body!(&mut value, data, $($body)*);
                        Ok(GoveeBlePacket::$variant(value))
                    }
                )
            }
        }

        all_codecs.push(packet!(
            &["H7160"],
            SetHumidifierMode,
            SetHumidifierMode,
            0x33,
            0x05,
            mode,
            param,
        ));
        all_codecs.push(packet!(
            &["H7160"],
            NotifyHumidifierMode,
            NotifyHumidifierMode,
            0xaa,
            0x05,
            0x00,
            mode,
            param,
        ));
        all_codecs.push(packet!(
            &["H7160"],
            HumidifierAutoMode,
            NotifyHumidifierAutoMode,
            0xaa,
            0x05,
            0x03,
            target_humidity,
        ));
        all_codecs.push(packet!(
            &["H7160"],
            NotifyHumidifierNightlightParams,
            NotifyHumidifierNightlight,
            0xaa,
            0x1b,
            on,
            brightness,
            r,
            g,
            b,
        ));
        all_codecs.push(packet!(
            &["H7160"],
            SetHumidifierNightlightParams,
            SetHumidifierNightlight,
            0x33,
            0x1b,
            on,
            brightness,
            r,
            g,
            b,
        ));
        all_codecs.push(packet!(
            &["H7170", "H7171", "H7173"],
            NotifyKettleBaseStatus,
            NotifyKettleBaseStatus,
            0xaa,
            0x17,
            0x00,
            status,
        ));
        all_codecs.push(PacketCodec::new(
            &["H7145"],
            |_: &NotifyTankWater| anyhow::bail!("NotifyTankWater is a device report; no encoder"),
            |data| {
                let Ok(frame): Result<&[u8; 20], _> = data.try_into() else {
                    anyhow::bail!("unexpected frame length for NotifyTankWater");
                };
                let [0xaa, 0x17, 0x00, flag @ (0 | 1), tail @ .., xor] = frame else {
                    anyhow::bail!("unexpected bytes for NotifyTankWater");
                };
                anyhow::ensure!(
                    tail.iter().all(|&b| b == 0),
                    "unexpected trailing data for NotifyTankWater"
                );
                anyhow::ensure!(
                    calculate_checksum(&frame[..19]) == *xor,
                    "xor checksum mismatch for NotifyTankWater"
                );
                Ok(GoveeBlePacket::NotifyTankWater(NotifyTankWater {
                    empty: *flag == 1,
                }))
            },
        ));
        all_codecs.push(packet!(
            &["H7170", "H7171", "H7173"],
            NotifyKettleHeatingState,
            NotifyKettleHeatingState,
            0xaa,
            0x19,
            state,
        ));
        all_codecs.push(packet!(
            &["H7170", "H7171", "H7173"],
            NotifyKettleKeepWarm,
            NotifyKettleKeepWarm,
            0xaa,
            0x22,
            enabled,
            0x00,
            total_minutes,
            remaining_minutes,
        ));
        // H7180 rice cooker report frames. Decode-only: the write
        // direction has never been captured, so no encoder exists and
        // none is fabricated. See the type docs for the evidence trail.
        all_codecs.push(PacketCodec::new(
            &["H7180"],
            NotifyRiceCookerActiveProgram::encode,
            NotifyRiceCookerActiveProgram::decode,
        ));
        all_codecs.push(PacketCodec::new(
            &["H7180"],
            NotifyRiceCookerProgramPhase::encode,
            NotifyRiceCookerProgramPhase::decode,
        ));
        all_codecs.push(PacketCodec::new(
            &["H7180"],
            NotifyRiceCookerProgramParams::encode,
            NotifyRiceCookerProgramParams::decode,
        ));

        all_codecs.push(PacketCodec::new(
            &["Generic:Light"],
            SetSceneCode::encode,
            SetSceneCode::decode,
        ));
        all_codecs.push(packet!(
            &["H5086"],
            NotifyEnergyMonitoring,
            NotifyEnergyMonitoring,
            0xaa,
            0x19,
            on_time_seconds,
            energy_deciwatt_hours,
            voltage_centivolts,
            current_centiamps,
            power_centiwatts,
            power_factor_percent,
        ));

        all_codecs.push(PacketCodec::new(
            &["Generic:Light"],
            SetMusicPalette::encode,
            SetMusicPalette::decode,
        ));
        all_codecs.push(PacketCodec::new(
            &["Generic:Light"],
            SetMusicPaletteFragmented::encode,
            SetMusicPaletteFragmented::decode,
        ));
        all_codecs.push(PacketCodec::new(
            &["Generic:Light"],
            SetMusicInline::encode,
            SetMusicInline::decode,
        ));
        all_codecs.push(PacketCodec::new(
            &["Generic:Light"],
            SetMusicStyle::encode,
            SetMusicStyle::decode,
        ));

        all_codecs.push(packet!(
            &["Generic:Light"],
            SetDevicePower,
            SetDevicePower,
            0x33,
            0x01,
            on,
        ));

        // The H1270 Ceiling Light Ultra has an independently switchable main
        // panel and halo ring. Its mainLightToggle/backgroundLightToggle
        // instances in the Platform API return success but do nothing, so this
        // packet, sent over IoT ptReal, is the only way to control them.
        // The H1250 Ceiling Light Pro behaves the same and reports the same
        // `aa 30` status (fleshinachair/govee2mqtt-revived#16).
        // Not the H60A1: it belongs to the same family in Govee's app, but
        // ignored this packet (fleshinachair/govee2mqtt-revived#51).
        all_codecs.push(packet!(
            &["H1270", "H1250"],
            SetElementToggle,
            SetElementToggle,
            0x33,
            0x30,
            element,
            on,
        ));

        all_codecs.push(packet!(
            &["H1270", "H1250"],
            NotifyElementState,
            NotifyElementState,
            0xaa,
            0x30,
            main,
            background,
        ));

        // The H1310/H1370 report their main light and uplight ring like the
        // H1270 does its two elements, under another opcode
        all_codecs.push(packet!(
            CEILING_FAN_SKUS,
            NotifyElementState,
            NotifyElementState,
            0xaa,
            0x36,
            main,
            background,
        ));

        all_codecs.push(packet!(
            CEILING_FAN_SKUS,
            NotifyFanState,
            NotifyFanState,
            0xaa,
            0x31,
            on,
            speed,
            reverse,
        ));

        // H7129 air purifier. These arrive in every IoT status report (roughly
        // every two minutes) and within a second of any change made from the
        // Govee app or the buttons on the unit.
        all_codecs.push(packet!(
            &["H7129"],
            NotifyPurifierWorkMode,
            NotifyPurifierWorkMode,
            0xaa,
            0x05,
            mode,
            param,
        ));
        all_codecs.push(packet!(
            &["H7129"],
            NotifyPurifierNightlight,
            NotifyPurifierNightlight,
            0xaa,
            0x1b,
            0x01,
            on,
            brightness,
        ));
        all_codecs.push(PacketCodec::new(
            &["H7129"],
            NotifyPurifierNightlightEffect::encode,
            NotifyPurifierNightlightEffect::decode,
        ));

        // The H6079's base and pillar lights are switched through the Platform
        // API, which does not say what state they are in. The lamp reports
        // both in `aa 41 <flags>` (fleshinachair/govee2mqtt-revived#65), and
        // only this model is read this way: other models use `aa 41` for
        // something else.
        all_codecs.push(PacketCodec::new(
            &["H6079"],
            |_: &NotifyFloorLampLights| {
                anyhow::bail!("NotifyFloorLampLights is a device report; no encoder")
            },
            |data| {
                let (Some(&0xaa), Some(&0x41), Some(&flags)) =
                    (data.first(), data.get(1), data.get(2))
                else {
                    anyhow::bail!("not an aa 41 report for NotifyFloorLampLights");
                };
                Ok(GoveeBlePacket::NotifyFloorLampLights(
                    NotifyFloorLampLights {
                        base: flags & FLOOR_LAMP_BASE_BIT != 0,
                        pillar: flags & FLOOR_LAMP_PILLAR_BIT != 0,
                    },
                ))
            },
        ));

        // Which bars of a pair are lit, see `light_bars`
        all_codecs.push(PacketCodec::new(
            crate::light_bars::LIGHT_BAR_SKUS,
            |_: &LitBars| anyhow::bail!("LitBars is a device report; see LitBars::command"),
            |data| {
                let [0xaa, 0x33, bits, ..] = data else {
                    anyhow::bail!("not an aa 33 report for LitBars");
                };
                Ok(GoveeBlePacket::NotifyLitBars(LitBars::from_bits(*bits)))
            },
        ));

        // The tower fans that take their oscillation through the Govee account
        // alone, see `frame_switches`
        all_codecs.push(PacketCodec::new(
            crate::frame_switches::OSCILLATING_FANS,
            |_: &NotifyOscillation| {
                anyhow::bail!("NotifyOscillation is a device report; no encoder")
            },
            |data| {
                let [0xaa, 0x1d, on @ (0 | 1), a, b, c, d, ..] = data else {
                    anyhow::bail!("not an aa 1d report for NotifyOscillation");
                };
                Ok(GoveeBlePacket::NotifyOscillation(NotifyOscillation {
                    on: *on == 1,
                    arc: [*a, *b, *c, *d],
                }))
            },
        ));

        // 3-zone fixtures (hardware-verified on H2800 FW BLE 1.00.21 / Wi-Fi
        // 1.01.14): zones 0=ambient, 1=wall_wash, 2=desk (`33 36 <zone> <on>`),
        // status (`aa 36 <ambient> <wall_wash> <desk>`), and color gradient
        // (`33 a3 <on>`).
        all_codecs.push(packet!(
            &["H2800"],
            SetElementToggle,
            SetElementToggle,
            0x33,
            0x36,
            element,
            on,
        ));

        all_codecs.push(packet!(
            &["H2800"],
            NotifyZoneState,
            NotifyZoneState,
            0xaa,
            0x36,
            ambient,
            wall_wash,
            desk,
        ));

        // The H16B0 takes the same frame (tried by kaisengit over LAN,
        // fleshinachair/govee2mqtt-revived#44)
        all_codecs.push(packet!(
            &["H2800", "H16B0"],
            SetGradientToggle,
            SetGradientToggle,
            0x33,
            0xa3,
            on,
        ));

        // Hardware-verified on H2800 (FW BLE 1.00.21 / Wi-Fi 1.01.14): toggling
        // only Gradient ON -> OFF in the Govee app (`33 a3` ACK) flipped
        // `aa 05 15 <on> <kelvin_hi> <kelvin_lo> 00*13 <xor>` byte 3 from 0x01
        // to 0x00 while every other status register remained byte-identical;
        // subsequent segment RGB/brightness writes, recalibration, and power
        // cycles left byte 3 at 0x00, matching explicit `aa a3` readbacks
        // (`01` when ON, `00` when OFF). Unsolicited IoT `status` pushes only
        // include `aa 05 15` (never `aa a3`), so both forms are decoded here.
        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |value: &NotifyGradientState| Ok(finish(vec![0xaa, 0xa3, btoi(value.on)])),
            |data| {
                let Ok(frame): Result<&[u8; 20], _> = data.try_into() else {
                    anyhow::bail!("unexpected frame length for NotifyGradientState");
                };
                let on = match frame {
                    [0xaa, 0x05, 0x15, on @ (0 | 1), _kelvin_hi, _kelvin_lo, tail @ .., _xor]
                        if tail.iter().all(|&b| b == 0) =>
                    {
                        *on == 1
                    }
                    [0xaa, 0xa3, on @ (0 | 1), tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
                        *on == 1
                    }
                    _ => anyhow::bail!("unexpected bytes for NotifyGradientState"),
                };
                Ok(GoveeBlePacket::NotifyGradientState(NotifyGradientState {
                    on,
                }))
            },
        ));

        all_codecs.push(packet!(
            &["H2800"],
            SetPowerMemory,
            SetPowerMemory,
            0x33,
            0x41,
            0x02,
            mode,
        ));

        all_codecs.push(packet!(
            &["H2800"],
            NotifyPowerMemory,
            NotifyPowerMemory,
            0xaa,
            0x41,
            0x02,
            mode,
        ));

        all_codecs.push(packet!(
            &["H2800"],
            SetBrightnessPref,
            SetBrightnessPref,
            0x33,
            0x4b,
            0x02,
            pref,
        ));

        // Ambient brightness preference arrives in both the auto-pushed status
        // form (`aa 4b 01 01 02 <pref>`) and the sub-register readback
        // (`aa 4b 02 <pref>`). Reject `aa 4b 01 01 00 00` and out-of-range
        // values outside `1..=100` so an unrelated 0x4b reply never corrupts
        // the preference.
        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |value: &NotifyBrightnessPref| Ok(finish(vec![0xaa, 0x4b, 0x02, value.pref])),
            |data| {
                let Ok(frame): Result<&[u8; 20], _> = data.try_into() else {
                    anyhow::bail!("unexpected frame length for NotifyBrightnessPref");
                };
                let pref = match frame {
                    [0xaa, 0x4b, 0x01, 0x01, 0x02, pref, tail @ .., _xor]
                        if tail.iter().all(|&b| b == 0) =>
                    {
                        *pref
                    }
                    [0xaa, 0x4b, 0x02, pref, tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
                        *pref
                    }
                    _ => anyhow::bail!("unsupported 0x4b sub-register"),
                };
                anyhow::ensure!(
                    (1..=100).contains(&pref),
                    "brightness preference {pref} out of range"
                );
                Ok(GoveeBlePacket::NotifyBrightnessPref(NotifyBrightnessPref {
                    pref,
                }))
            },
        ));

        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |_value: &TriggerOneTapAdjust| Ok(finish(vec![0x33, 0x4b, 0x03, 0x01])),
            |data| match <&[u8; 20]>::try_from(data) {
                Ok([0x33, 0x4b, 0x03, 0x01, tail @ .., _xor]) if tail.iter().all(|&b| b == 0) => {
                    Ok(GoveeBlePacket::TriggerOneTapAdjust(TriggerOneTapAdjust {}))
                }
                _ => anyhow::bail!("unexpected bytes for TriggerOneTapAdjust"),
            },
        ));

        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |value: &SetButtonIndicator| Ok(value.0.encode_frame(0x33)),
            |data| {
                // The lamp acknowledges every indicator change, from the
                // bridge or the app, with an all-zero `33 48 00 ...` frame.
                // It says nothing about the new state, so leave it Generic,
                // like the other settings change ACKs, rather than show it
                // as a write that turns the indicator off.
                anyhow::ensure!(
                    !is_zero_payload_ack(data),
                    "button indicator change ACK, not a write"
                );
                let cfg = ButtonIndicatorConfig::decode_frame(data, 0x33)?;
                Ok(GoveeBlePacket::SetButtonIndicator(SetButtonIndicator(cfg)))
            },
        ));

        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |value: &NotifyButtonIndicator| Ok(value.0.encode_frame(0xaa)),
            |data| {
                let cfg = ButtonIndicatorConfig::decode_frame(data, 0xaa)?;
                Ok(GoveeBlePacket::NotifyButtonIndicator(
                    NotifyButtonIndicator(cfg),
                ))
            },
        ));

        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |value: &SetH2800RadarConfig| Ok(value.0.encode_frame(0x33)),
            |data| {
                let cfg = H2800RadarConfig::decode_frame(data, 0x33)?;
                Ok(GoveeBlePacket::SetH2800RadarConfig(SetH2800RadarConfig(
                    cfg,
                )))
            },
        ));

        all_codecs.push(PacketCodec::new(
            &["H2800"],
            |value: &NotifyH2800RadarConfig| Ok(value.0.encode_frame(0xaa)),
            |data| {
                let cfg = H2800RadarConfig::decode_frame(data, 0xaa)?;
                Ok(GoveeBlePacket::NotifyH2800RadarConfig(
                    NotifyH2800RadarConfig(cfg),
                ))
            },
        ));

        // Per-segment colour status (`aa a5 <page> <4 x (brightness r g b)> <xor>`),
        // captured from an H2800. Page 1 holds positions 0-3, page 5 holds 16-19.
        // The H6079 sends the same pages, four of them for its 14 segments, with
        // `64 00 00 00` for a segment that is off
        // (fleshinachair/govee2mqtt-revived#70).
        all_codecs.push(NotifySegmentColors::codec::<5>(&["H2800", "H6079"]));
        // Eight pages for 30 bulbs (lasswellt/govee-homeassistant#208 and #310)
        all_codecs.push(NotifySegmentColors::codec::<8>(&["H7026", "H7038"]));

        Self {
            codec_by_sku: Mutex::new(HashMap::new()),
            all_codecs: all_codecs.into_iter().map(Arc::new).collect(),
        }
    }
}

pub trait DecodePacketParam {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]>;
    fn encode_param(&self, target: &mut Vec<u8>);
}

impl DecodePacketParam for u8 {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]> {
        *self = *data.first().ok_or_else(|| anyhow!("EOF"))?;
        Ok(&data[1..])
    }

    fn encode_param(&self, target: &mut Vec<u8>) {
        target.push(*self);
    }
}

impl DecodePacketParam for u16 {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]> {
        let lo = *data.first().ok_or_else(|| anyhow!("EOF"))?;
        let hi = *data.get(1).ok_or_else(|| anyhow!("EOF"))?;
        *self = ((hi as u16) << 8) | lo as u16;
        Ok(&data[2..])
    }

    fn encode_param(&self, target: &mut Vec<u8>) {
        let hi = (*self >> 8) as u8;
        let lo = (*self & 0xff) as u8;
        target.push(lo);
        target.push(hi);
    }
}

/// A 16-bit value that is encoded big-endian, unlike u16
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BigEndian16(pub u16);

impl DecodePacketParam for BigEndian16 {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]> {
        let bytes = data.get(..2).ok_or_else(|| anyhow!("EOF"))?;
        self.0 = u16::from_be_bytes([bytes[0], bytes[1]]);
        Ok(&data[2..])
    }

    fn encode_param(&self, target: &mut Vec<u8>) {
        target.extend_from_slice(&self.0.to_be_bytes());
    }
}

/// A 24-bit value that is encoded big-endian
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BigEndian24(pub u32);

impl DecodePacketParam for BigEndian24 {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]> {
        let bytes = data.get(..3).ok_or_else(|| anyhow!("EOF"))?;
        self.0 = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        Ok(&data[3..])
    }

    fn encode_param(&self, target: &mut Vec<u8>) {
        target.extend_from_slice(&self.0.to_be_bytes()[1..]);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SetHumidifierNightlightParams {
    pub on: bool,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub brightness: u8,
}

impl From<NotifyHumidifierNightlightParams> for SetHumidifierNightlightParams {
    fn from(val: NotifyHumidifierNightlightParams) -> Self {
        SetHumidifierNightlightParams {
            on: val.on,
            r: val.r,
            g: val.g,
            b: val.b,
            brightness: val.brightness,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct NotifyHumidifierNightlightParams {
    pub on: bool,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub brightness: u8,
}

/// Data is offset by 128 with increments of 1%,
/// so 0% is 128, 100% is 228%
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetHumidity(u8);

impl From<TargetHumidity> for u8 {
    fn from(val: TargetHumidity) -> Self {
        val.0
    }
}

impl DecodePacketParam for TargetHumidity {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]> {
        self.0.decode_param(data)
    }

    fn encode_param(&self, target: &mut Vec<u8>) {
        target.push(self.0);
    }
}

impl TargetHumidity {
    pub fn as_percent(&self) -> u8 {
        self.0 & 0x7f
    }

    pub fn into_inner(self) -> u8 {
        self.0
    }

    pub fn from_percent(percent: u8) -> Self {
        Self(percent + 128)
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetHumidifierMode {
    pub mode: u8,
    pub param: u8,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct NotifyHumidifierMode {
    pub mode: u8,
    pub param: u8,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct HumidifierAutoMode {
    pub target_humidity: TargetHumidity,
}

/// Per-model adjustments that must be applied to the raw `scenceParam`
/// data before it is framed into BLE packets.
///
/// Govee's own app rewrites the leading bytes of the scene parameters on a
/// per-model basis. Sending the generic form to a model that expects a
/// different prefix is accepted by the device but silently ignored, so the
/// scene simply never activates.
///
/// The table is derived from the reference implementation at
/// <https://github.com/AlgoClaw/Govee/blob/main/decoded/v1.2/model_specific_parameters.json>
/// The H607C and H60B0 entries come instead from tests on those lamps
/// (fleshinachair/govee2mqtt-revived#5).
struct ScenePrefixRules {
    skus: &'static [&'static str],
    /// The multi-packet line prefix. Almost every model uses 0xa3.
    line_prefix: u8,
    /// `(library marker, upload marker)`, for models whose parameters are
    /// wrapped as `<marker> <length, 2 bytes> 0a <layers> <second block>`.
    /// They are sent with the upload marker and without the 0x0a, which the
    /// length counts. The prefixes do not apply to them.
    header: Option<(u8, u8)>,
    /// Ordered (prefix_to_remove, prefix_to_add) pairs. The first entry whose
    /// `prefix_to_remove` matches the start of the scene parameters wins.
    prefixes: &'static [(&'static [u8], &'static [u8])],
}

/// Models that ignore a scene with no parameters if anything is uploaded
/// ahead of its code (tested on the H60B0 by kaisengit,
/// fleshinachair/govee2mqtt-revived#44). Others take the generic upload.
const CODE_ALONE_WITHOUT_PARAMS: &[&str] = &["H60B0"];

/// Used for any model without a specific entry below. This matches the
/// behaviour that govee2mqtt had for every model prior to this table existing.
const GENERIC_SCENE_RULES: ScenePrefixRules = ScenePrefixRules {
    skus: &[],
    line_prefix: 0xa3,
    header: None,
    prefixes: &[(&[], &[0x02])],
};

const SCENE_PREFIX_RULES: &[ScenePrefixRules] = &[
    // Every parameterised scene in this model's library is `sceneType` 6 and
    // starts with 0x0a. The lamp wants those bytes as they are: with the
    // generic 0x02 in front it plays a different animation. Scenes with no
    // parameters keep the generic form, which was not tried without it.
    // The H2800 library is the same type. With 0x02 in front its "Siren"
    // showed plain blue; unchanged, it matched the Govee app by eye.
    // On the H16B0 none of the effects did anything with 0x02 in front
    // (tested by kaisengit, fleshinachair/govee2mqtt-revived#44).
    ScenePrefixRules {
        skus: &["H607C", "H2800", "H16B0"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[(&[0x0a], &[0x0a]), (&[], &[0x02])],
    },
    // Same scene data as the H607C, but wrapped: `51 <length, 2 bytes>`, the
    // 0x0a block, then a second length-prefixed block for the ripple light.
    // The lamp ignores the upload with the header on it, and plays a different
    // animation with the generic 0x02 in front. With only the header dropped
    // the colours are right, but a ripple light that is not yet moving stands
    // still. Sent as `5a <length - 1>` and without the 0x0a it moves (Ocean,
    // Nebula and Saturn on an H60B0 with firmware 1.00.15).
    ScenePrefixRules {
        skus: &["H60B0"],
        line_prefix: 0xa3,
        header: Some((0x51, 0x5a)),
        prefixes: &[(&[0x0a], &[0x0a]), (&[], &[0x02])],
    },
    ScenePrefixRules {
        skus: &["H6022"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[(&[0x41], &[0x58, 0x5a]), (&[0x00], &[0x04])],
    },
    ScenePrefixRules {
        skus: &["H6066"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[(&[0x12, 0x00, 0x00, 0x00, 0x00], &[0x04]), (&[0x1d], &[])],
    },
    ScenePrefixRules {
        skus: &["H6065"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[
            (&[0x12, 0x00, 0x0c, 0x00, 0x0f], &[0x04]),
            (&[0x12, 0x00, 0x00, 0x00, 0x00], &[0x04]),
        ],
    },
    ScenePrefixRules {
        skus: &["H6092"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[(&[0x21], &[0x56, 0x0b])],
    },
    ScenePrefixRules {
        skus: &["H6052"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[(&[0x01, 0x11], &[0x07])],
    },
    // These models take the scene parameters unmodified.
    ScenePrefixRules {
        skus: &["H610A", "H6079"],
        line_prefix: 0xa3,
        header: None,
        prefixes: &[],
    },
    ScenePrefixRules {
        skus: &["H70C4"],
        line_prefix: 0xa4,
        header: None,
        prefixes: &[],
    },
];

/// The `sceneType` of a scene library entry whose parameters all start with
/// 0x0a (or with `51 <length, 2 bytes>` and then 0x0a). Seen on the H2800,
/// H607C, H16B0, H610A, H6079 and H60B0 libraries, and the rules above for
/// those models all send 0x0a parameters unchanged (or rewrapped, for the H60B0).
const SCENE_TYPE_6: u32 = 6;

/// Used for a model with no entry above whose scene says it is `sceneType` 6:
/// the form the H607C and H60B0 rules share, so a new model of this kind
/// needs no entry of its own.
const SCENE_TYPE_6_RULES: ScenePrefixRules = ScenePrefixRules {
    skus: &[],
    line_prefix: 0xa3,
    header: Some((0x51, 0x5a)),
    prefixes: &[(&[0x0a], &[0x0a]), (&[], &[0x02])],
};

impl ScenePrefixRules {
    /// The rule of the model if it has one, else the one for the scene's
    /// `sceneType` if it has one, else the generic rule.
    fn for_scene(sku: &str, scene_type: Option<u32>) -> &'static ScenePrefixRules {
        SCENE_PREFIX_RULES
            .iter()
            .find(|rules| rules.skus.contains(&sku))
            .unwrap_or(match scene_type {
                Some(SCENE_TYPE_6) => &SCENE_TYPE_6_RULES,
                _ => &GENERIC_SCENE_RULES,
            })
    }

    #[cfg(test)]
    fn for_sku(sku: &str) -> &'static ScenePrefixRules {
        Self::for_scene(sku, None)
    }

    /// Strip the model's expected prefix and substitute the replacement.
    /// If no rule matches, the parameters are used verbatim.
    fn apply(&self, params: Vec<u8>) -> Vec<u8> {
        if let (Some((library, upload)), [marker, high, low, 0x0a, rest @ ..]) =
            (self.header, params.as_slice())
        {
            let len = u16::from_be_bytes([*high, *low]);
            if let Some(len) = len.checked_sub(1).filter(|_| *marker == library) {
                let mut result = vec![upload];
                result.extend_from_slice(&len.to_be_bytes());
                result.extend_from_slice(rest);
                return result;
            }
        }
        for (remove, add) in self.prefixes {
            if params.starts_with(remove) {
                let mut result = add.to_vec();
                result.extend_from_slice(&params[remove.len()..]);
                return result;
            }
        }
        params
    }
}

/// Reported by the H7145 humidifier in the same `aa 17 00 <flag>` status frame
/// that the kettles use, which Govee's service does not pass on. Seen on an
/// H7145 across an empty and a refilled tank (fleshinachair/govee2mqtt-revived#69):
/// `01` while the tank was empty and `00` once it held water again, also
/// while the humidifier was off. Any other flag, or any other byte set in the
/// frame, is not read, so that it cannot clear a warning by mistake.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyTankWater {
    pub empty: bool,
}

/// Reported by the H717x kettles in the `aa 17 00 <status>` status frame.
///
/// Observed on an H7170 (firmware 1.00.24):
///
/// * `0x00` - sitting on the base
/// * `0x01` - heating was interrupted because the kettle ran out of water
///   (boil-dry protection). Sent together with the Govee Home app's
///   "interrupted as it is running out of water" notification, and held
///   until the kettle was lifted off the base.
/// * `0x02` - lifted off the base
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyKettleBaseStatus {
    pub status: u8,
}

impl NotifyKettleBaseStatus {
    pub const OUT_OF_WATER: u8 = 0x01;
    pub const OFF_BASE: u8 = 0x02;

    pub fn is_out_of_water(&self) -> bool {
        self.status == Self::OUT_OF_WATER
    }

    /// The kettle reports out-of-water while it is still sitting on
    /// the base, so anything other than off-base counts as on the base.
    pub fn is_on_base(&self) -> bool {
        self.status != Self::OFF_BASE
    }
}

/// Reported by the H717x kettles in the `aa 19 <state>` frame of their
/// status report. The kettle also pushes longer `aa 19` frames when the
/// state changes; those are followed by a status report, so only the
/// status form is decoded.
///
/// Observed on an H7170 (firmware 1.00.24):
///
/// * `0x00` - idle (not heating)
/// * `0x01` - heating to the target temperature
/// * `0x02` - target reached, keeping warm. The kettle sends nothing
///   when it briefly reheats during keep-warm.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyKettleHeatingState {
    pub state: u8,
}

impl NotifyKettleHeatingState {
    pub const IDLE: u8 = 0x00;
    pub const HEATING: u8 = 0x01;
    pub const KEEPING_WARM: u8 = 0x02;

    /// A human readable label, or None for values not yet understood.
    pub fn label(&self) -> Option<&'static str> {
        match self.state {
            Self::IDLE => Some("Idle"),
            Self::HEATING => Some("Heating"),
            Self::KEEPING_WARM => Some("Keeping warm"),
            _ => None,
        }
    }

    pub fn is_keeping_warm(&self) -> bool {
        self.state == Self::KEEPING_WARM
    }
}

/// Reported by the H717x kettles in the `aa 22 <enabled> 00 <total>
/// <remaining>` status frame. On an H7170 the total was 120 minutes and
/// the remaining minutes counted down by one per minute during
/// keep-warm, then reset to the total once the kettle started heating
/// again.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyKettleKeepWarm {
    pub enabled: u8,
    pub total_minutes: u8,
    pub remaining_minutes: u8,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetSceneCode {
    code: u16,
    scence_param: String,
    sku: String,
    /// The `sceneType` of the library entry, where the caller has it. It picks
    /// the framing for a model that has no rule of its own.
    scene_type: Option<u32>,
}

impl SetSceneCode {
    pub fn new(code: u16, scence_param: String, sku: String, scene_type: Option<u32>) -> Self {
        Self {
            code,
            scence_param,
            sku,
            scene_type,
        }
    }

    /// For reference, see:
    /// <https://github.com/egold555/Govee-Reverse-Engineering/issues/11#issuecomment-2565692233>
    /// <https://github.com/AlgoClaw/Govee/blob/main/decoded/explanation>
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        let bytes = data_encoding::BASE64.decode(self.scence_param.as_bytes())?;

        // The scene code, which goes out as the final packet "line"
        let hi = (self.code >> 8) as u8;
        let lo = (self.code & 0xff) as u8;
        let select_scene = finish(vec![0x33, 0x05, 0x04, lo, hi]);

        if bytes.is_empty() && CODE_ALONE_WITHOUT_PARAMS.contains(&self.sku.as_str()) {
            return Ok(select_scene);
        }

        let rules = ScenePrefixRules::for_scene(&self.sku, self.scene_type);
        let bytes = rules.apply(bytes);

        let mut data = vec![rules.line_prefix, 0x00, 0x01, 0x00 /* line count */];
        let mut num_lines = 0u8;
        let mut last_line_marker = 1;

        for b in bytes {
            if data.len().is_multiple_of(19) {
                num_lines += 1;

                data.push(rules.line_prefix);
                last_line_marker = data.len();

                data.push(num_lines);
            }

            data.push(b);
        }
        // The last line uses 0xff as the indicator, rather than its line number
        data[last_line_marker] = 0xff;
        // back-patch the number of lines into the packet
        data[3] = num_lines + 1;

        // Now apply padding and checksums
        let mut padded = vec![];
        for chunk in data.chunks(19) {
            let mut padded_chunk = chunk.to_vec();
            padded_chunk = finish(padded_chunk);
            padded.append(&mut padded_chunk);
        }

        padded.extend(select_scene);
        Ok(padded)
    }

    fn decode(_data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        anyhow::bail!("SetSceneCode::decode is not implemented");
    }
}

/// Music mode with a caller-chosen colour palette, over the device's
/// internal protocol. A sibling of [`SetSceneCode`]: same `a3`
/// fragmentation, and the activation opcode is in the same `33 05 XX`
/// "set mode, subtype" family (subtype `0x13` = music, `0x04` = scene).
///
/// Frame sequence (each frame padded to 19 bytes + XOR checksum):
///
/// ```text
/// a3 00 01 02 41 <profile> <ncolors> <first 12 palette bytes>
/// a3 ff <remaining palette bytes>
/// 33 05 13 <profile> <sensitivity>
/// ```
///
/// The palette body is `ncolors` RGB triples; with at most 7 colours the
/// classic dialect always fits in exactly two `a3` fragments. `profile`
/// is the SKU-specific style id from [`crate::music::music_profile`] —
/// it is not the Platform API's `musicMode` enum value.
///
/// Frame layout captured from app traffic. Hardware verification: 2- and
/// 5-colour writes (the latter exercising a non-empty `a3 ff` spill) were
/// accepted by an H607C, confirmed via its IoT ptReal echo and `aa 05 13`
/// read-back (`proof/music-palette-runtime.log`,
/// `proof/music-palette-spill-runtime.log`). Other palette sizes are
/// golden-tested against the Python reference only. Methodology and
/// per-frame semantics in `docs/MUSIC_MODE.md`.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetMusicPalette {
    pub profile: u8,
    pub colors: Vec<[u8; 3]>,
    pub sensitivity: u8,
}

impl SetMusicPalette {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            (1..=7).contains(&self.colors.len()),
            "music palette wants 1..=7 colours, got {}",
            self.colors.len()
        );
        anyhow::ensure!(
            self.sensitivity <= 100,
            "sensitivity is a percentage, got {}",
            self.sensitivity
        );

        let flat: Vec<u8> = self.colors.iter().flatten().copied().collect();
        let (head, rest) = flat.split_at(flat.len().min(12));

        let mut first = vec![
            0xa3,
            0x00,
            0x01,
            0x02,
            0x41,
            self.profile,
            self.colors.len() as u8,
        ];
        first.extend_from_slice(head);

        let mut second = vec![0xa3, 0xff];
        second.extend_from_slice(rest);

        let mut frames = finish(first);
        frames.append(&mut finish(second));
        frames.append(&mut finish(vec![
            0x33,
            0x05,
            0x13,
            self.profile,
            self.sensitivity,
        ]));
        Ok(frames)
    }

    fn decode(_data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        anyhow::bail!("SetMusicPalette::decode is not implemented");
    }
}

/// The most colours the fragmented music dialect takes: what the Govee app
/// offers on the H7025, and the count proven over the LAN.
pub const FRAGMENTED_MUSIC_MAX_COLORS: usize = 8;

/// Music mode with a palette for the SKUs that take one `41` flow cut into
/// `a3` fragments (H7025, H61E5, H8057; [`crate::music::MusicDialect`]).
/// The classic [`SetMusicPalette`] puts 12 palette bytes in the first
/// fragment and everything else in `a3 ff`; this dialect slices a single
/// flow instead, and each style has parameter bytes after the colours
/// that the light depends on.
///
/// Frame sequence (each frame padded to 19 bytes + XOR checksum):
///
/// ```text
/// 33 04 <brightness>
/// a3 00 01 <nfrags> <flow[0..15]>
/// a3 01 <flow[15..32]>               (only when the rest exceeds tail_max)
/// a3 ff <rest>                       (at most tail_max bytes)
/// 33 05 13 <profile> <sensitivity>
///
/// flow = 41 <profile> <ncolors> <RGB>*ncolors <tail>
/// ```
///
/// `nfrags` counts every `a3` frame, the `a3 ff` included. `tail_max` is 8
/// on the H7025, which is how its app slices (a 2-fragment write with 10
/// bytes in `a3 ff` was also accepted by the light, so this is fidelity,
/// not a device limit), and 17 on the H61E5 and H8057. The brightness
/// frame mirrors the app, which always sends the current slider value
/// first.
///
/// Verified byte for byte against eight H7025 app captures (1, 3, 4 and 8
/// colours, with and without a background colour, every style), each
/// replayed to the light over the LAN; on the H61E5 and H8057 against
/// writes the lights acknowledged and read back. Golden tests below carry
/// those bytes.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetMusicPaletteFragmented {
    pub profile: u8,
    pub colors: Vec<[u8; 3]>,
    /// Style parameter bytes after the colours, background colour included.
    pub tail: Vec<u8>,
    /// Most bytes the final `a3 ff` fragment may carry.
    pub tail_max: usize,
    /// Brightness percentage for the leading `33 04` frame.
    pub brightness: u8,
    pub sensitivity: u8,
}

impl SetMusicPaletteFragmented {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            (1..=FRAGMENTED_MUSIC_MAX_COLORS).contains(&self.colors.len()),
            "music palette wants 1..={FRAGMENTED_MUSIC_MAX_COLORS} colours, got {}",
            self.colors.len()
        );
        anyhow::ensure!(
            self.sensitivity <= 100,
            "sensitivity is a percentage, got {}",
            self.sensitivity
        );
        anyhow::ensure!(
            (1..=100).contains(&self.brightness),
            "brightness is a percentage from 1, got {}",
            self.brightness
        );
        anyhow::ensure!(
            (1..=17).contains(&self.tail_max),
            "the final fragment carries 1..=17 bytes, not {}",
            self.tail_max
        );

        let mut flow = vec![0x41, self.profile, self.colors.len() as u8];
        flow.extend(self.colors.iter().flatten());
        flow.extend_from_slice(&self.tail);

        let (head, mut rest) = flow.split_at(flow.len().min(15));
        let mut middle: Vec<Vec<u8>> = vec![];
        while rest.len() > self.tail_max {
            let (chunk, remaining) = rest.split_at(rest.len().min(17));
            let mut fragment = vec![0xa3, (middle.len() + 1) as u8];
            fragment.extend_from_slice(chunk);
            middle.push(fragment);
            rest = remaining;
        }

        let mut first = vec![0xa3, 0x00, 0x01, (2 + middle.len()) as u8];
        first.extend_from_slice(head);

        let mut last = vec![0xa3, 0xff];
        last.extend_from_slice(rest);

        let mut frames = finish(vec![0x33, 0x04, self.brightness]);
        frames.append(&mut finish(first));
        for fragment in middle {
            frames.append(&mut finish(fragment));
        }
        frames.append(&mut finish(last));
        frames.append(&mut finish(vec![
            0x33,
            0x05,
            0x13,
            self.profile,
            self.sensitivity,
        ]));
        Ok(frames)
    }

    fn decode(_data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        anyhow::bail!("SetMusicPaletteFragmented::decode is not implemented");
    }
}

/// Music styles that take no palette: Rhythm on the H7025; Rhythm,
/// Spectrum, Energic and Rolling on the H61E5. Their one colour rides in
/// the activation frame, and no `a3` frame is sent:
///
/// ```text
/// 33 04 <brightness>
/// 33 05 13 <profile> <sensitivity> <calm 0|1> 01 <R G B>
/// ```
///
/// `calm` is the app's Soft (1) versus Dynamic (0) switch; the `01` says a
/// colour follows. From H7025 app captures (replayed over the LAN) and
/// the H61E5 read-back, which also showed that a second colour here is
/// dropped by the light.
/// Switches a light to a music style with the activation frame alone, no
/// `a3` upload: `33 05 13 <style> <sensitivity> <parameter> 00` for automatic
/// colours, `… <parameter> 01 <R G B>` for one fixed colour. Seen on an H2800:
/// the light switches at once and reports the frame back in `aa 05 13`;
/// `01 01 00 ff 00` made it react to sound in green only.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetMusicStyle {
    pub style: u8,
    pub sensitivity: u8,
    /// See [`crate::music::MusicStyle::lan_parameter`]
    pub parameter: u8,
    pub colour: Option<[u8; 3]>,
}

impl SetMusicStyle {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            self.sensitivity <= 100,
            "sensitivity is a percentage, got {}",
            self.sensitivity
        );
        let mut frame = vec![
            0x33,
            0x05,
            0x13,
            self.style,
            self.sensitivity,
            self.parameter,
        ];
        match self.colour {
            Some(colour) => {
                frame.push(0x01);
                frame.extend_from_slice(&colour);
            }
            None => frame.push(0x00),
        }
        Ok(finish(frame))
    }

    fn decode(_data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        anyhow::bail!("SetMusicStyle::decode is not implemented");
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetMusicInline {
    pub profile: u8,
    pub color: [u8; 3],
    pub calm: bool,
    /// Brightness percentage for the leading `33 04` frame.
    pub brightness: u8,
    pub sensitivity: u8,
}

impl SetMusicInline {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            self.sensitivity <= 100,
            "sensitivity is a percentage, got {}",
            self.sensitivity
        );
        anyhow::ensure!(
            (1..=100).contains(&self.brightness),
            "brightness is a percentage from 1, got {}",
            self.brightness
        );

        let mut frames = finish(vec![0x33, 0x04, self.brightness]);
        let mut activation = vec![
            0x33,
            0x05,
            0x13,
            self.profile,
            self.sensitivity,
            self.calm as u8,
            0x01,
        ];
        activation.extend_from_slice(&self.color);
        frames.append(&mut finish(activation));
        Ok(frames)
    }

    fn decode(_data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        anyhow::bail!("SetMusicInline::decode is not implemented");
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SetDevicePower {
    pub on: bool,
}

/// Turns one light element of a multi-element fixture on or off.
/// Element 0 is the main panel, element 1 the background/halo ring.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SetElementToggle {
    pub element: u8,
    pub on: bool,
}

/// The device reports the state of *both* elements in a single packet,
/// whichever element index was queried.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyElementState {
    pub main: bool,
    pub background: bool,
}

/// Ceiling fans with a light, which report the fan in `aa 31` and the two
/// lights in `aa 36`
pub const CEILING_FAN_SKUS: &[&str] = &["H1310", "H1370"];

/// The fan of an H1310/H1370, as its status report `aa 31 <on> <speed>
/// <reverse>` gives it. The speed is 1 to 6, as in `fanSpeedMode`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyFanState {
    pub on: bool,
    pub speed: u8,
    pub reverse: bool,
}

/// Work mode report from the H7129 air purifier (`AA 05 ...`).
///
/// `mode == 0` reports the active work mode, carried in `param`, using the
/// same numbering as the platform `workMode` enum (1 gearMode, 3 Auto,
/// 5 Sleep, 7 Turbo). Any other `mode` reports the parameter for that mode;
/// for gearMode (1) that is the selected speed, 1-3 for Low/Medium/High.
///
/// The gearMode parameter is only meaningful while gearMode is active: in
/// the other modes the unit overwrites it with the speed it is running at
/// (4 in Sleep and quiet Auto, 5 in Turbo).
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct NotifyPurifierWorkMode {
    pub mode: u8,
    pub param: u8,
}

/// Nightlight power and brightness (1-100) from the H7129 (`AA 1B 01 ...`).
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct NotifyPurifierNightlight {
    pub on: u8,
    pub brightness: u8,
}

/// What the H7129 nightlight is showing (`AA 1B 05 ...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifyPurifierNightlightEffect {
    /// A solid color (`AA 1B 05 0D rr gg bb`).
    Color { r: u8, g: u8, b: u8 },
    /// A built-in scene, numbered as in the platform `nightlightScene` enum
    /// (`AA 1B 05 13 00 nn`).
    Scene(u8),
    /// Neither: the default white, which is also what Sleep mode reverts the
    /// nightlight to (`AA 1B 05 FC`).
    Default,
}

impl NotifyPurifierNightlightEffect {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("NotifyPurifierNightlightEffect::encode is not implemented");
    }

    fn decode(data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        anyhow::ensure!(data.len() >= 19, "expected >= 19 bytes, got {}", data.len());
        anyhow::ensure!(
            data[0..3] == [0xaa, 0x1b, 0x05],
            "not an H7129 nightlight effect report"
        );

        let effect = match data[3..19] {
            [0x0d, r, g, b, ref rest @ ..] if rest.iter().all(|&b| b == 0) => {
                Self::Color { r, g, b }
            }
            [0x13, 0x00, n, ref rest @ ..] if rest.iter().all(|&b| b == 0) => Self::Scene(n),
            [0xfc, ref rest @ ..] if rest.iter().all(|&b| b == 0) => Self::Default,
            _ => anyhow::bail!("unknown H7129 nightlight effect {:02x?}", &data[3..19]),
        };

        Ok(GoveeBlePacket::NotifyPurifierNightlightEffect(effect))
    }
}

/// The base and pillar lights of the H6079 Floor Lamp Pro, as its status
/// report `aa 41 <flags> ...` gives them: `0x20` is the base light and `0x40`
/// the pillar light. Both are 0 while the lamp is off. Read from the reports
/// of the lamp's own app (fleshinachair/govee2mqtt-revived#65): both on `fd`,
/// base off `dd`, pillar off `bd`, lamp off `1d`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyFloorLampLights {
    pub base: bool,
    pub pillar: bool,
}

const FLOOR_LAMP_BASE_BIT: u8 = 0x20;
const FLOOR_LAMP_PILLAR_BIT: u8 = 0x40;

/// Platform API instance name for color gradient blending.
pub const GRADIENT_TOGGLE_INSTANCE: &str = "gradientToggle";

/// Independently switchable zones on 3-zone fixtures such as the H2800
/// (`33 36 <element> <on>` / `aa 36 <ambient> <wall_wash> <desk>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneToggle {
    Ambient,
    WallWash,
    Desk,
}

impl ZoneToggle {
    pub const ALL: [Self; 3] = [Self::Ambient, Self::WallWash, Self::Desk];

    pub fn from_instance(instance: &str) -> Option<Self> {
        match instance {
            "ambientLightToggle" => Some(Self::Ambient),
            "wallWashingLightToggle" => Some(Self::WallWash),
            "deskLightToggle" => Some(Self::Desk),
            _ => None,
        }
    }

    pub const fn instance(self) -> &'static str {
        match self {
            Self::Ambient => "ambientLightToggle",
            Self::WallWash => "wallWashingLightToggle",
            Self::Desk => "deskLightToggle",
        }
    }

    pub const fn element_index(self) -> u8 {
        match self {
            Self::Ambient => 0,
            Self::WallWash => 1,
            Self::Desk => 2,
        }
    }
}

/// Reported per-zone power state in `aa 36 <ambient> <wall_wash> <desk>`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyZoneState {
    pub ambient: bool,
    pub wall_wash: bool,
    pub desk: bool,
}

/// Toggles color gradient blending (`33 a3 <on>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SetGradientToggle {
    pub on: bool,
}

/// Reported gradient blending state (`aa 05 15 <on> ...` or `aa a3 <on>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyGradientState {
    pub on: bool,
}

/// Sets Power-Off Memory behavior (`33 41 02 <0|1|2>`):
/// 0 = previous status, 1 = stay on, 2 = stay off.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SetPowerMemory {
    pub mode: u8,
}

/// Reported Power-Off Memory (`aa 41 02 <0|1|2>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyPowerMemory {
    pub mode: u8,
}

/// Sets Ambient Light Brightness Preference (`33 4b 02 <1..=100>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SetBrightnessPref {
    pub pref: u8,
}

/// Reported Ambient Light Brightness Preference (`aa 4b 01 01 02 <pref>`
/// or `aa 4b 02 <pref>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyBrightnessPref {
    pub pref: u8,
}

/// Triggers the One-Tap Adjust ambient calibration fade (`33 4b 03 01`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct TriggerOneTapAdjust {}

/// Physical button indicator LED configuration (`33 48 <0|1> <tail...>` write,
/// `aa 48 <0|1> <tail...>` readback).
///
/// Bytes `3..=18` hold the indicator schedule saved by the Govee app (for
/// example `17 3b` = 23:59 at bytes `7..=8`). A write of `33 48 <on>` with a
/// zeroed tail clears it, so `tail` is read back first and written back
/// verbatim.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ButtonIndicatorConfig {
    pub on: bool,
    /// Opaque trailing bytes `3..=18` preserved verbatim across writes.
    pub tail: [u8; 16],
}

impl ButtonIndicatorConfig {
    fn encode_frame(&self, head: u8) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(20);
        bytes.push(head);
        bytes.push(0x48);
        bytes.push(btoi(self.on));
        bytes.extend_from_slice(&self.tail);
        finish(bytes)
    }

    fn decode_frame(data: &[u8], expected_head: u8) -> anyhow::Result<Self> {
        let Ok(
            &[head, 0x48, on @ (0 | 1), t0, t1, t2, t3, t4, t5, t6, t7, t8, t9, t10, t11, t12, t13, t14, t15, _xor],
        ) = <&[u8; 20]>::try_from(data)
        else {
            anyhow::bail!("unexpected layout for button indicator frame");
        };
        anyhow::ensure!(
            head == expected_head,
            "unexpected head byte for button indicator frame"
        );
        Ok(Self {
            on: on == 1,
            tail: [
                t0, t1, t2, t3, t4, t5, t6, t7, t8, t9, t10, t11, t12, t13, t14, t15,
            ],
        })
    }
}

/// Toggles the physical button indicator LED (`33 48 <0|1> <tail...>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SetButtonIndicator(pub ButtonIndicatorConfig);

/// Reported physical button indicator LED state (`aa 48 <0|1> <tail...>`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyButtonIndicator(pub ButtonIndicatorConfig);

/// Motion Mode / mmWave radar configuration on the H2800 (`33 47 01 ...` write,
/// `aa 47 01 ...` readback).
///
/// Layout (hardware-verified on H2800 FW BLE 1.00.21 / Wi-Fi 1.01.14):
/// - byte 2: `0x01` sub-page (`0x00` always reads back zeros)
/// - bytes 3..=7: opaque header bytes preserved verbatim (e.g. `[0, 0, 0, 0, 0]` or `[0, 0, 0, 1, 0]`)
/// - byte 8: `enabled` (`0` = off, `1` = on)
/// - bytes 9..=10: `start_hour` (`0..=23`), `start_minute` (`0..=59`)
/// - bytes 11..=12: `duration_hours`, `duration_minutes` (`end - start`, not end clock time)
/// - byte 13: weekday repeat bitmask (`0x00` or `0x80 | (Mon<<0 .. Sun<<6)`)
/// - byte 14: weekday of the schedule's next activation (`1` = Mon .. `7` = Sun;
///   `0` also seen), written by the Govee app when the schedule is saved and
///   preserved verbatim
/// - byte 15: `distance_code` (`2` = 80cm, `3` = 1.5m)
/// - bytes 16..=17: `delay_seconds` (u16 LE; firmware accepts `30..=900` s)
/// - byte 18: opaque trailing byte preserved verbatim
///
/// Note on presence sensing: hardware probing confirmed no raw occupied or
/// countdown MCU register exists. For dark local-LAN presence sensing, keeping
/// `ambientLightToggle=ON` with all 16 RGBIC segments at `(0,0,0)` and
/// `wallWashingLightToggle=OFF`, `deskLightToggle=OFF` lets the radar drive
/// `onOff` `ON`/`OFF` while keeping the bar visually dark. Separately, the
/// H2800 broadcasts BLE manufacturer ID `0xef88` strictly on radar wake-up
/// (never on button presses or LAN commands), which can be observed externally
/// via an ESPHome Bluetooth Proxy or HA Passive BLE monitor.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct H2800RadarConfig {
    pub reserved_head: [u8; 5],
    pub enabled: bool,
    pub start_hour: u8,
    pub start_minute: u8,
    pub duration_hours: u8,
    pub duration_minutes: u8,
    pub days_mask: u8,
    pub next_weekday: u8,
    pub distance_code: u8,
    pub delay_seconds: u16,
    pub reserved_tail: u8,
}

impl H2800RadarConfig {
    pub const DISTANCE_80CM: u8 = 2;
    pub const DISTANCE_150CM: u8 = 3;
    pub const MIN_DELAY_SECONDS: u16 = 30;
    pub const MAX_DELAY_SECONDS: u16 = 900;

    fn encode_frame(&self, head: u8) -> Vec<u8> {
        let [r3, r4, r5, r6, r7] = self.reserved_head;
        let [dlo, dhi] = self.delay_seconds.to_le_bytes();
        finish(vec![
            head,
            0x47,
            0x01,
            r3,
            r4,
            r5,
            r6,
            r7,
            btoi(self.enabled),
            self.start_hour,
            self.start_minute,
            self.duration_hours,
            self.duration_minutes,
            self.days_mask,
            self.next_weekday,
            self.distance_code,
            dlo,
            dhi,
            self.reserved_tail,
        ])
    }

    fn decode_frame(data: &[u8], expected_head: u8) -> anyhow::Result<Self> {
        let Ok(
            &[head, 0x47, 0x01, r3, r4, r5, r6, r7, enabled @ (0 | 1), start_hour, start_minute, duration_hours, duration_minutes, days_mask, next_weekday, distance_code, dlo, dhi, reserved_tail, _xor],
        ) = <&[u8; 20]>::try_from(data)
        else {
            anyhow::bail!("unexpected layout for H2800 radar config frame");
        };
        anyhow::ensure!(
            head == expected_head,
            "unexpected head byte for H2800 radar config frame"
        );
        anyhow::ensure!(
            start_hour <= 23
                && start_minute <= 59
                && duration_hours <= 24
                && duration_minutes <= 59,
            "out-of-range schedule time in H2800 radar config frame"
        );
        Ok(Self {
            reserved_head: [r3, r4, r5, r6, r7],
            enabled: enabled == 1,
            start_hour,
            start_minute,
            duration_hours,
            duration_minutes,
            days_mask,
            next_weekday,
            distance_code,
            delay_seconds: u16::from_le_bytes([dlo, dhi]),
            reserved_tail,
        })
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SetH2800RadarConfig(pub H2800RadarConfig);

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyH2800RadarConfig(pub H2800RadarConfig);

/// Query frame for Power-Off Memory mode (`aa 41 02`).
pub fn query_power_memory() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0xaa, 0x41, 0x02])
}

/// Query frame for Ambient Brightness Preference (`aa 4b 02`).
pub fn query_brightness_pref() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0xaa, 0x4b, 0x02])
}

/// Query frame for physical button indicator LED state (`aa 48`).
pub fn query_button_indicator() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0xaa, 0x48])
}

/// Query frame for the gradient state (`aa a3`). An H2800 answers
/// `aa a3 <on>` in any mode, also during a scene.
pub fn query_gradient_state() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0xaa, 0xa3])
}

/// Query frame for H2800 Motion Mode / mmWave radar config (`aa 47 01`).
pub fn query_h2800_radar_config() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0xaa, 0x47, 0x01])
}

/// Returns the readback query frame (`aa ...`) to send over AWS IoT when a
/// hardware settings change notification arrives without the new value.
///
/// When settings are edited in the Govee phone app or written by the bridge,
/// the device pushes a zero-payload frame (`a3 5e 01 ...` for phone-app radar
/// edits, `33 47 00 ...` for the bridge's own radar writes, `33 48 00 ...` for
/// button indicator, `33 41 00 ...` for power-off memory, `33 4b 00 ...` for
/// ambient brightness preference) without an unsolicited `aa ...` status
/// frame. Note that `33 48 00 ...` also matches the IoT echo of a zero-tail
/// "button indicator off" write (`SetButtonIndicator`), which costs one
/// confirming `aa 48` readback and cannot loop because `aa ...` readbacks
/// never emit `a3 5e` or `33 ...`.
/// Whether `data` is a 20-byte frame with nothing after its register bytes:
/// `<head> <register> 00 ... 00 <xor>`, the shape of a settings change ACK.
fn is_zero_payload_ack(data: &[u8]) -> bool {
    matches!(data, [_, _, payload @ .., _xor] if data.len() == 20 && payload.iter().all(|&b| b == 0))
}

pub fn settings_change_ack_readback_query(data: &[u8]) -> Option<Base64HexBytes> {
    let Ok(frame): Result<&[u8; 20], _> = data.try_into() else {
        return None;
    };
    match frame {
        [0xa3, 0x5e, 0x01, tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
            Some(query_h2800_radar_config())
        }
        [0x33, 0x47, 0x00, tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
            Some(query_h2800_radar_config())
        }
        [0x33, 0x48, 0x00, tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
            Some(query_button_indicator())
        }
        [0x33, 0x41, 0x00, tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
            Some(query_power_memory())
        }
        [0x33, 0x4b, 0x00, tail @ .., _xor] if tail.iter().all(|&b| b == 0) => {
            Some(query_brightness_pref())
        }
        _ => None,
    }
}

/// Whether a tower fan oscillates, and how far, as reported by `aa 1d`
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyOscillation {
    pub on: bool,
    /// What the bytes mean is not known. A fan is given its own ones back.
    pub arc: [u8; 4],
}

/// The colour of one segment, as reported by `aa a5`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SegmentColor {
    pub brightness: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl SegmentColor {
    /// The colour made darker by the brightness, for a segment that can be given
    /// a colour alone. Only a brightness of zero makes it black.
    pub fn dimmed(self) -> (u8, u8, u8) {
        let percent = u32::from(self.brightness.min(100));
        let dim = |channel: u8| {
            let dimmed = (u32::from(channel) * percent + 50) / 100;
            let least = u32::from(channel > 0 && percent > 0);
            u8::try_from(dimmed.max(least)).unwrap_or(channel)
        };
        (dim(self.r), dim(self.g), dim(self.b))
    }
}

/// One page of per-segment colours (`aa a5 <page> <4 x (brightness r g b)>`).
/// The H2800 reports 17 positions in five pages of four; unused slots read
/// as zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifySegmentColors {
    pub page: u8,
    pub segments: [SegmentColor; 4],
}

impl NotifySegmentColors {
    /// The codec for models that send up to `PAGES` pages. The bridge never
    /// sends this frame, so there is no encoder.
    fn codec<const PAGES: u8>(skus: &'static [&'static str]) -> PacketCodec {
        PacketCodec::new(
            skus,
            |_: &Self| anyhow::bail!("NotifySegmentColors::encode is not implemented"),
            |data| Self::decode(data, PAGES),
        )
    }

    fn decode(data: &[u8], pages: u8) -> anyhow::Result<GoveeBlePacket> {
        if data.len() != 20 {
            anyhow::bail!("unexpected frame length for NotifySegmentColors");
        }
        let (checksum, body) = data
            .split_last()
            .ok_or_else(|| anyhow!("empty NotifySegmentColors frame"))?;
        if calculate_checksum(body) != *checksum {
            anyhow::bail!("bad checksum for NotifySegmentColors");
        }
        let [0xaa, 0xa5, page, colors @ ..] = body else {
            anyhow::bail!("unexpected bytes for NotifySegmentColors");
        };
        if !(1..=pages).contains(page) {
            anyhow::bail!("unexpected page {page} for NotifySegmentColors");
        }
        let mut segments = [SegmentColor::default(); 4];
        for (slot, [brightness, r, g, b]) in segments.iter_mut().zip(colors.as_chunks::<4>().0) {
            *slot = SegmentColor {
                brightness: *brightness,
                r: *r,
                g: *g,
                b: *b,
            };
        }
        Ok(GoveeBlePacket::NotifySegmentColors(Self {
            page: *page,
            segments,
        }))
    }

    /// 0-based positions: page 1 holds 0..4, page 5 holds 16..20.
    /// Page 0 yields nothing (`checked_sub`, the fields are public).
    pub fn positions(&self) -> impl Iterator<Item = (u32, SegmentColor)> + '_ {
        self.page.checked_sub(1).into_iter().flat_map(move |page| {
            let first = u32::from(page) * 4;
            self.segments
                .iter()
                .zip(first..)
                .map(|(color, position)| (position, *color))
        })
    }
}

/// Electrical readings reported by smart plugs with energy monitoring,
/// such as the H5086, as part of their IoT status.
/// The plug doesn't always fill in the checksum, but the packet
/// decoder doesn't verify it anyway.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyEnergyMonitoring {
    /// Seconds that the plug has been switched on since local midnight.
    /// Like energy, it's reset after a reboot until the plug restores it.
    pub on_time_seconds: BigEndian24,
    /// Energy used since local midnight, in units of 0.1Wh
    pub energy_deciwatt_hours: BigEndian24,
    /// Line voltage in units of 0.01V
    pub voltage_centivolts: BigEndian16,
    /// Load current in units of 0.01A
    pub current_centiamps: BigEndian16,
    /// Active power in units of 0.01W
    pub power_centiwatts: BigEndian24,
    /// Power factor in percent
    pub power_factor_percent: u8,
}

impl NotifyEnergyMonitoring {
    /// The plug sometimes reports a current of zero alongside a power
    /// factor of 255, presumably when it is sampled mid-measurement.
    fn current_is_valid(&self) -> bool {
        self.power_factor_percent <= 100
    }

    pub fn voltage(&self) -> f64 {
        self.voltage_centivolts.0 as f64 / 100.
    }

    pub fn current(&self) -> Option<f64> {
        self.current_is_valid()
            .then(|| self.current_centiamps.0 as f64 / 100.)
    }

    pub fn power(&self) -> f64 {
        self.power_centiwatts.0 as f64 / 100.
    }

    pub fn power_factor(&self) -> Option<u8> {
        self.current_is_valid().then_some(self.power_factor_percent)
    }

    pub fn energy_kwh(&self) -> f64 {
        self.energy_deciwatt_hours.0 as f64 / 10_000.
    }
}

/// Validate a 20-byte `0xaa`-prefixed rice cooker report frame and
/// return its body (everything between the `0xaa` marker and the
/// trailing checksum). The final byte is an XOR of the preceding 19;
/// that held for every one of the 201 `0xaa` frames in the 2026-09-01
/// H7180/H717A/H7102 account-topic capture, so a mismatch here means
/// the frame is not something we understand and it falls through to
/// [`GoveeBlePacket::Generic`].
fn rice_cooker_report_body(data: &[u8]) -> anyhow::Result<&[u8]> {
    anyhow::ensure!(data.len() == 20, "rice cooker reports are 20 bytes");
    anyhow::ensure!(data[0] == 0xaa, "not an 0xaa report frame");
    anyhow::ensure!(
        calculate_checksum(&data[..19]) == data[19],
        "xor checksum mismatch"
    );
    Ok(&data[1..19])
}

/// `AA 05 00 <program>` from the H7180 rice cooker: the currently
/// active program slot, `0` when the cooker is in standby. Observed
/// live on 2026-09-01: the value moved
/// `0 -> 1 -> 0 -> 4 -> 0 -> 3 -> 0` in lockstep with programs being
/// started and stopped from the Govee app, and every `AA 19` frame in
/// the same bursts mirrored the same id. The same `aa 05 00` family
/// carries the active mode/slot on the H7160 humidifier and the
/// H7171/H717A kettles (homebridge-govee `kettle.js` function `0500`).
/// [`rice_cooker_program_name`] maps the ids to the appliance's program
/// names.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyRiceCookerActiveProgram {
    pub program: u8,
}

impl NotifyRiceCookerActiveProgram {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("NotifyRiceCookerActiveProgram is a device report; no encoder");
    }

    fn decode(data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        let body = rice_cooker_report_body(data)?;
        anyhow::ensure!(
            body[0] == 0x05 && body[1] == 0x00,
            "not an active-program frame"
        );
        anyhow::ensure!(
            body[3..].iter().all(|&b| b == 0),
            "unexpected trailing data"
        );
        Ok(GoveeBlePacket::NotifyRiceCookerActiveProgram(Self {
            program: body[2],
        }))
    }
}

/// `AA 19 <program> <phase>` from the H7180 rice cooker. In the
/// 2026-09-01 capture `<program>` always matched the id in the
/// `AA 05 00` frame of the same burst (including `3`, which does not
/// exist in the kettle dialect, where `aa 19` byte 2 is a heating
/// state instead — the cooker evidently repurposed the family).
/// `<phase>` was `2` while program 1 ran and `1` for programs 3/4;
/// its meaning is unconfirmed, so it is surfaced only as a raw
/// diagnostic attribute.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NotifyRiceCookerProgramPhase {
    pub program: u8,
    pub phase: u8,
}

impl NotifyRiceCookerProgramPhase {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("NotifyRiceCookerProgramPhase is a device report; no encoder");
    }

    fn decode(data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        let body = rice_cooker_report_body(data)?;
        anyhow::ensure!(body[0] == 0x19, "not a program-phase frame");
        anyhow::ensure!(
            body[3..].iter().all(|&b| b == 0),
            "unexpected trailing data"
        );
        Ok(GoveeBlePacket::NotifyRiceCookerProgramPhase(Self {
            program: body[1],
            phase: body[2],
        }))
    }
}

/// `AA 05 <program != 0> <params...>` from the H7180 rice cooker: the
/// parameter block of a program. The layout is program-specific, but
/// every program observed on 2026-09-01 carried the block
/// `01 <temp:u16be> 02 D0` at a fixed per-program offset, where
/// `<temp>` is hundredths of a degree Fahrenheit — the same scaling
/// homebridge-govee documents for the kettle family ("two bytes of
/// hundredths of a degree fahrenheit") and the same capture's H717A
/// `aa 10 01 1C 84` = 73.00°F corroborates. The captured cooker values
/// were 13100/14900/11300 centi-°F = 131/149/113°F = exactly 55/65/45°C,
/// moving only when a temperature was changed in the Govee app, so this
/// is read as a set-point, not a probe reading. `0x02D0` (720 minutes =
/// 12h) is the keep-warm duration: it read 720 in every program and
/// halved to 360 when the keep-warm window was changed to 6h.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotifyRiceCookerProgramParams {
    pub program: u8,
    /// Raw parameter bytes (frame bytes 3..=18), preserved so the
    /// undecoded remainder stays visible for protocol work.
    pub params: [u8; 16],
}

impl NotifyRiceCookerProgramParams {
    fn encode(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("NotifyRiceCookerProgramParams is a device report; no encoder");
    }

    fn decode(data: &[u8]) -> anyhow::Result<GoveeBlePacket> {
        let body = rice_cooker_report_body(data)?;
        anyhow::ensure!(body[0] == 0x05, "not a program frame");
        anyhow::ensure!(body[1] != 0x00, "program 0 is the active-program frame");
        let mut params = [0u8; 16];
        params.copy_from_slice(&body[2..]);
        Ok(GoveeBlePacket::NotifyRiceCookerProgramParams(Self {
            program: body[1],
            params,
        }))
    }

    /// The program's set temperature in hundredths of a degree
    /// Fahrenheit, for the program layouts confirmed by the 2026-09-01
    /// capture. Unknown program ids return `None` rather than guessing
    /// an offset. The plausibility window is the one homebridge-govee
    /// applies to kettle temperatures (32.00°F..=230.00°F).
    pub fn set_temperature_centi_fahrenheit(&self) -> Option<u16> {
        let idx = self.temperature_index()?;
        let value = u16::from_be_bytes([self.params[idx], self.params[idx + 1]]);
        (3200..=23000).contains(&value).then_some(value)
    }

    /// Byte offset of this program's set-temperature field. Established
    /// by the 2026-09-01 capture and re-confirmed independently on
    /// 2026-09-02, when the temperature was raised mid-run on the
    /// appliance and only this field moved (13100 -> 14900, i.e.
    /// 131 -> 149 degF). Unknown program ids return `None` rather than
    /// guessing an offset. Every other field below is located relative
    /// to this one, so they inherit the same per-program safety.
    fn temperature_index(&self) -> Option<usize> {
        match self.program {
            1 => Some(4),
            3 => Some(5),
            4 => Some(6),
            _ => None,
        }
    }

    /// The keep-warm duration in minutes, held immediately after the
    /// temperature field. It is how long the cooker keeps the food warm
    /// once the program is done, not how long the program cooks.
    ///
    /// Confirmed 2026-09-02: all three known program layouts carried
    /// 720 at this same relative offset whatever the program, and the
    /// value halved to 360 the instant the keep-warm duration was
    /// changed from 12h to 6h on the appliance -- which also fixes the
    /// unit as minutes.
    pub fn keep_warm_duration_minutes(&self) -> Option<u16> {
        let idx = self.temperature_index()? + 2;
        let value = u16::from_be_bytes([self.params[idx], self.params[idx + 1]]);
        (1..=1440).contains(&value).then_some(value)
    }

    /// Minutes until a delayed program is scheduled to FINISH, or
    /// `None` when no delayed start is set. Held three bytes before
    /// the temperature field.
    ///
    /// Confirmed 2026-09-02 against two independent schedules set
    /// minutes apart: rice read 173 for a 01:00 finish and steam read
    /// 473 for a 06:00 finish, both from 22:07 local -- each landing
    /// exactly on the requested wall-clock time.
    ///
    /// Note this is deliberately NOT sourced from the `AA 16 .. FF FF
    /// FF FF` frame. That frame looks like a timer and was originally
    /// guessed to be one, but it stayed pinned at its unset sentinel
    /// through both schedules above, so it is something else.
    pub fn scheduled_finish_in_minutes(&self) -> Option<u16> {
        let idx = self.temperature_index()?.checked_sub(3)?;
        let value = u16::from_be_bytes([self.params[idx], self.params[idx + 1]]);
        (1..=1440).contains(&value).then_some(value)
    }
}

/// Human-readable name for an H7180 program id.
///
/// Every mapping here was confirmed on 2026-09-02 by starting each
/// program on the appliance and noting which one it was, so these are
/// observations rather than inferences. Unknown ids fall back to the
/// numeric form rather than inventing a name.
///
/// Keep Warm is deliberately absent: it is not a program. It appears as
/// program 0 with phase 8, which is why phase 8 also shows up in the
/// tail of a finished Steam run.
pub fn rice_cooker_program_name(program: u8) -> String {
    match program {
        0 => "Standby".to_string(),
        1 => "Rice".to_string(),
        2 => "Saute".to_string(),
        3 => "Steam".to_string(),
        4 => "Slow Cook".to_string(),
        5 => "DIY".to_string(),
        n => format!("Program {n}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoveeBlePacket {
    Generic(HexBytes),
    #[allow(unused)] // can remove if/when SetSceneCode::decode has an impl
    SetSceneCode(SetSceneCode),
    SetDevicePower(SetDevicePower),
    SetElementToggle(SetElementToggle),
    NotifyElementState(NotifyElementState),
    NotifyFanState(NotifyFanState),
    NotifyPurifierWorkMode(NotifyPurifierWorkMode),
    NotifyPurifierNightlight(NotifyPurifierNightlight),
    NotifyPurifierNightlightEffect(NotifyPurifierNightlightEffect),
    NotifyTankWater(NotifyTankWater),
    NotifyFloorLampLights(NotifyFloorLampLights),
    NotifyZoneState(NotifyZoneState),
    SetGradientToggle(SetGradientToggle),
    NotifyGradientState(NotifyGradientState),
    SetPowerMemory(SetPowerMemory),
    NotifyPowerMemory(NotifyPowerMemory),
    SetBrightnessPref(SetBrightnessPref),
    NotifyBrightnessPref(NotifyBrightnessPref),
    TriggerOneTapAdjust(TriggerOneTapAdjust),
    SetButtonIndicator(SetButtonIndicator),
    NotifyButtonIndicator(NotifyButtonIndicator),
    SetH2800RadarConfig(SetH2800RadarConfig),
    NotifyH2800RadarConfig(NotifyH2800RadarConfig),
    NotifySegmentColors(NotifySegmentColors),
    NotifyOscillation(NotifyOscillation),
    NotifyLitBars(LitBars),
    SetHumidifierNightlight(SetHumidifierNightlightParams),
    NotifyHumidifierMode(NotifyHumidifierMode),
    SetHumidifierMode(SetHumidifierMode),
    NotifyEnergyMonitoring(NotifyEnergyMonitoring),
    NotifyHumidifierAutoMode(HumidifierAutoMode),
    NotifyHumidifierNightlight(NotifyHumidifierNightlightParams),
    NotifyKettleBaseStatus(NotifyKettleBaseStatus),
    NotifyKettleHeatingState(NotifyKettleHeatingState),
    NotifyKettleKeepWarm(NotifyKettleKeepWarm),
    NotifyRiceCookerActiveProgram(NotifyRiceCookerActiveProgram),
    NotifyRiceCookerProgramPhase(NotifyRiceCookerProgramPhase),
    NotifyRiceCookerProgramParams(NotifyRiceCookerProgramParams),
}

#[derive(Debug)]
pub struct Base64HexBytes(HexBytes);

/// What a light says it is showing, from the `aa 05 <mode> …` frame of its
/// status report.
///
/// A scene is `aa 05 04 <code>`, with the code in the byte order
/// [`SetSceneCode`] sends it in. Seen on an H2800: `aa 05 04 19 82` while
/// playing the scene with code 33305 (0x8219), picked in the Govee app. A
/// scene set through the Platform API reads as code 100 there instead,
/// whichever scene it is. A solid colour is `aa 05 15` on the H2800, H607C
/// and H7020.
///
/// Music mode is `aa 05 13 <style> <sensitivity> <style parameters…>`, with
/// the model's own style id (see [`crate::music`]), whether the style was
/// picked in the Govee app or through the Platform API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightModeReport {
    Scene(u16),
    Music { style: u8, sensitivity: u8 },
    Other(u8),
}

impl LightModeReport {
    fn parse(frame: &[u8]) -> Option<Self> {
        if frame.len() != 20 {
            return None;
        }
        let (checksum, body) = frame.split_last()?;
        if calculate_checksum(body) != *checksum {
            return None;
        }
        match body {
            [0xaa, 0x05, 0x04, lo, hi, ..] => Some(Self::Scene(u16::from_le_bytes([*lo, *hi]))),
            [0xaa, 0x05, 0x13, style, sensitivity, ..] => Some(Self::Music {
                style: *style,
                sensitivity: *sensitivity,
            }),
            [0xaa, 0x05, mode, ..] => Some(Self::Other(*mode)),
            _ => None,
        }
    }
}

impl Base64HexBytes {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0 .0
    }

    pub fn decode_for_sku(&self, sku: &str) -> GoveeBlePacket {
        MGR.decode_for_sku(sku, &self.0 .0)
    }

    /// Only meaningful for lights: other devices use `aa 05` for their own
    /// settings.
    pub fn light_mode_report(&self) -> Option<LightModeReport> {
        LightModeReport::parse(&self.0 .0)
    }

    /// Whether this is a `33 05` mode command. A light that was just given a
    /// new mode, by the Govee app for one, pushes that command back with its
    /// contents zeroed, so it says that the mode changed but not to what.
    pub fn is_mode_command(&self) -> bool {
        matches!(self.0 .0.as_slice(), [0x33, 0x05, ..])
    }

    /// Whether this is a `33 33` command, which lights some of the bars of a
    /// lamp. It is pushed back with its contents zeroed too.
    pub fn is_light_bar_command(&self) -> bool {
        matches!(self.0 .0.as_slice(), [0x33, 0x33, ..])
    }

    pub fn encode_for_sku<T: 'static>(sku: &str, value: &T) -> anyhow::Result<Self> {
        MGR.encode_for_sku(sku, value)
            .map(|bytes| Base64HexBytes(HexBytes(bytes)))
    }

    pub fn base64(&self) -> Vec<String> {
        let mut result = vec![];
        for chunk in self.0 .0.chunks(20) {
            result.push(data_encoding::BASE64.encode(chunk));
        }
        result
    }

    pub fn with_bytes(bytes: Vec<u8>) -> Self {
        Self(HexBytes(finish(bytes)))
    }
}

/// Raw frame that switches an Envisual/DreamView TV backlight (e.g. H6098) into
/// camera "video" / screen-sync mode. Govee's Platform API never advertises this
/// as a toggle capability, so it cannot be discovered or sent via the normal
/// capability path; the frame below was captured from the official app and
/// confirmed on hardware. `finish()` pads to 19 bytes and appends the XOR
/// checksum, yielding the exact 20-byte frame the device accepts.
pub fn video_mode_on_frame() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0x33, 0x05, 0x00, 0x00, 0x08, 0x32, 0x00, 0x02, 0x32])
}

/// SKU-specific camera "video" / screen-sync mode frame.
/// H6054 reports `[AA, 05, 00, 00, 01, 32, 00, 02, 00, ...]` in AWS IoT status
/// when Game Video mode is active (byte 4 is `0x01` and byte 8 is `0x00`,
/// rather than H6098's `0x08` and `0x32`).
pub fn video_mode_on_frame_for_sku(sku: &str) -> Base64HexBytes {
    match sku {
        "H6054" => Base64HexBytes::with_bytes(vec![0x33, 0x05, 0x00, 0x00, 0x01, 0x32, 0x00, 0x02]),
        // Whole screen, movie style, full saturation. Tried on an H605C by
        // cchip201 (florianhorner/govee2mqtt-extended#75): it went dark on a
        // black screen, and a colour write lit it again
        "H605C" => Base64HexBytes::with_bytes(vec![0x33, 0x05, 0x00, 0x01, 0x00, 0x64]),
        _ => video_mode_on_frame(),
    }
}

/// Best-effort exit from video mode: there is no captured "video off" frame, so
/// we fall back to setting a solid color (here: the "Experience" mode), which
/// takes the strip out of camera sync. Documented as best-effort in the PR.
pub fn video_mode_off_frame() -> Base64HexBytes {
    Base64HexBytes::with_bytes(vec![0x33, 0x05, 0x15, 0x01, 0x00, 0x00, 0xff, 0x00])
}

/// How a TV backlight such as the H6099 follows the screen: the `Movie` style
/// adjusts slowly and `Game` quickly, and it reads part of the picture (`Part`,
/// so each side follows its own edge) or the whole picture as one colour
/// (`All`). The four frames come from praxis88's list for an H6099
/// (lasswellt/govee-homeassistant#241), `33 05 00 <game> <area> 64 00 02`;
/// they are not confirmed on a lamp here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenSyncMode {
    pub game: bool,
    pub whole_screen: bool,
}

impl ScreenSyncMode {
    pub const ALL: [Self; 4] = [
        Self {
            game: false,
            whole_screen: false,
        },
        Self {
            game: false,
            whole_screen: true,
        },
        Self {
            game: true,
            whole_screen: false,
        },
        Self {
            game: true,
            whole_screen: true,
        },
    ];

    pub fn label(self) -> &'static str {
        match (self.game, self.whole_screen) {
            (false, false) => "Movie, Part",
            (false, true) => "Movie, All",
            (true, false) => "Game, Part",
            (true, true) => "Game, All",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        let label = label.trim();
        Self::ALL
            .into_iter()
            .find(|mode| mode.label().eq_ignore_ascii_case(label))
    }

    pub fn frame(self) -> Base64HexBytes {
        Base64HexBytes::with_bytes(vec![
            0x33,
            0x05,
            0x00,
            u8::from(self.game),
            if self.whole_screen { 0x09 } else { 0x08 },
            0x64,
            0x00,
            0x02,
        ])
    }
}

impl<'de> Deserialize<'de> for Base64HexBytes {
    fn deserialize<D>(deserializer: D) -> Result<Self, <D as Deserializer<'de>>::Error>
    where
        D: Deserializer<'de>,
    {
        use serde::de::Error as _;
        let encoded = String::deserialize(deserializer)?;
        let decoded = data_encoding::BASE64
            .decode(encoded.as_ref())
            .map_err(|e| D::Error::custom(format!("{e:#}")))?;
        Ok(Self(HexBytes(decoded)))
    }
}

fn calculate_checksum(data: &[u8]) -> u8 {
    let mut checksum: u8 = 0;
    for &b in data {
        checksum ^= b;
    }
    checksum
}

fn finish(mut data: Vec<u8>) -> Vec<u8> {
    let checksum = calculate_checksum(&data);
    data.resize(19, 0);
    data.push(checksum);
    data
}

/// Whether a 0-based segment index can be addressed by the 2-byte bitmask.
/// Larger layouts have to use the Platform API.
pub fn segment_fits_local_bitmask(segment: u32) -> bool {
    segment < 16
}

/// Build the 2-byte little-endian bitmask for 0-based segment indices (`0..16`).
pub fn build_segment_bitmask(segments: &[u32]) -> anyhow::Result<[u8; 2]> {
    if segments.is_empty() {
        anyhow::bail!("at least one segment index is required");
    }
    let mut mask: u16 = 0;
    for &seg in segments {
        if !segment_fits_local_bitmask(seg) {
            anyhow::bail!("segment index {seg} out of range 0..16 for 2-byte bitmask");
        }
        mask |= 1u16 << seg;
    }
    Ok(mask.to_le_bytes())
}

/// Byte offset layout for 16-segment `ptReal` RGB frames (`33 05 15 01`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentRgbLayout {
    /// Glide Hexa (H6061/H6066): 2-byte LE segment bitmask at bytes 9..=10.
    Hexa,
    /// Common RGBIC layout (hardware-verified on H2800): 2-byte LE segment
    /// bitmask at bytes 12..=13 (`33 05 15 01 R G B 00*5 mask_lo mask_hi`).
    Rgbic,
}

/// Encode a 20-byte `ptReal` segment RGB frame (`0x33 0x05 0x15 0x01`) using
/// the bitmask offset for `layout`.
pub fn encode_segment_rgb(
    layout: SegmentRgbLayout,
    segments: &[u32],
    r: u8,
    g: u8,
    b: u8,
) -> anyhow::Result<Base64HexBytes> {
    let [mask_lo, mask_hi] = build_segment_bitmask(segments)?;
    let bytes = match layout {
        SegmentRgbLayout::Hexa => {
            vec![
                0x33, 0x05, 0x15, 0x01, r, g, b, 0x00, 0x00, mask_lo, mask_hi,
            ]
        }
        SegmentRgbLayout::Rgbic => {
            segment_frames::colour_frame(u16::from_le_bytes([mask_lo, mask_hi]).into(), [r, g, b])
        }
    };
    Ok(Base64HexBytes::with_bytes(bytes))
}

/// Encode a 20-byte `ptReal` segment brightness frame (`0x33 0x05 0x15 0x02`) for devices using
/// a 2-byte little-endian segment bitmask at bytes 5..=6 (Glide Hexa H6061/H6066 and RGBIC H2800).
pub fn encode_segment_brightness(
    segments: &[u32],
    brightness: u8,
) -> anyhow::Result<Base64HexBytes> {
    let [mask_lo, mask_hi] = build_segment_bitmask(segments)?;
    Ok(Base64HexBytes::with_bytes(
        segment_frames::brightness_frame(u16::from_le_bytes([mask_lo, mask_hi]).into(), brightness),
    ))
}

/// The most segments that the 4-byte mask of [`encode_wide_segment_rgb`] names
pub const WIDE_MASK_SEGMENTS: u32 = 32;

/// A colour for any of the first 32 segments, 0-based. For segments that only
/// this frame can name one by one, see `Quirk::wide_segments_from`.
pub fn encode_wide_segment_rgb(
    segments: &[u32],
    (r, g, b): (u8, u8, u8),
) -> anyhow::Result<Base64HexBytes> {
    anyhow::ensure!(!segments.is_empty(), "at least one segment is required");
    let mut mask = 0u32;
    for &segment in segments {
        anyhow::ensure!(
            segment < WIDE_MASK_SEGMENTS,
            "segment index {segment} out of range 0..{WIDE_MASK_SEGMENTS}"
        );
        mask |= 1 << segment;
    }
    Ok(Base64HexBytes::with_bytes(
        segment_frames::wide_colour_frame(mask, [r, g, b]),
    ))
}

/// Largest group count the 3-byte group mask of the H706 family can address.
pub const GROUP_MASK_MAX_GROUPS: u32 = 24;

/// Build the little-endian group bitmask used by the Govee permanent outdoor
/// lights (H706A/B/C): bit `n` selects group `n` (0-based). Verified on an
/// H706B with 18 groups of 5 lights.
pub fn build_group_mask(groups: &[u32]) -> anyhow::Result<u32> {
    anyhow::ensure!(!groups.is_empty(), "at least one group index is required");
    let mut mask = 0u32;
    for &group in groups {
        anyhow::ensure!(
            group < GROUP_MASK_MAX_GROUPS,
            "group index {group} out of range 0..{GROUP_MASK_MAX_GROUPS}"
        );
        mask |= 1 << group;
    }
    Ok(mask)
}

/// Group colour for the H706 family: `33 05 15 01 R G B 00 00 00 00 00 <mask, 4 bytes LE>`.
pub fn encode_group_rgb(groups: &[u32], r: u8, g: u8, b: u8) -> anyhow::Result<Base64HexBytes> {
    let mask = build_group_mask(groups)?;
    Ok(Base64HexBytes::with_bytes(segment_frames::colour_frame(
        mask,
        [r, g, b],
    )))
}

/// Group brightness for the H706 family: `33 05 15 02 <percent> <mask, 3 bytes LE>`.
pub fn encode_group_brightness(groups: &[u32], percent: u8) -> anyhow::Result<Base64HexBytes> {
    let mask = build_group_mask(groups)?;
    Ok(Base64HexBytes::with_bytes(
        segment_frames::brightness_frame(mask, percent),
    ))
}

/// RGB white point that the Govee app pairs with a colour temperature.
/// The two ends are the values the app stores for 2200 K and 6500 K;
/// values in between are blended linearly.
pub fn white_point_for_kelvin(kelvin: u32) -> [u8; 3] {
    const WARM: [u8; 3] = [0xff, 0x98, 0x29];
    const COOL: [u8; 3] = [0xff, 0xf9, 0xfb];
    let t = (kelvin.clamp(2200, 6500) - 2200) as f32 / 4300.0;
    let mut out = [0u8; 3];
    for i in 0..3 {
        out[i] = (WARM[i] as f32 + (COOL[i] as f32 - WARM[i] as f32) * t).round() as u8;
    }
    out
}

/// Group colour temperature for the H706 family, using the real white LEDs:
/// `33 05 15 01 00 00 00 <K hi> <K lo> <white point RGB> <mask, 3 bytes LE>`.
/// The RGB part must be zero; with `ff ff ff` the strip shows plain RGB white.
pub fn encode_group_white(groups: &[u32], kelvin: u32) -> anyhow::Result<Base64HexBytes> {
    let mask = build_group_mask(groups)?;
    let kelvin = kelvin.clamp(2000, 9000) as u16;
    let white_point = white_point_for_kelvin(kelvin as u32);
    Ok(Base64HexBytes::with_bytes(segment_frames::white_frame(
        mask,
        kelvin,
        [0, 0, 0],
        white_point,
    )))
}

/// A per-light picture ("graffiti" DIY) for strips such as the H706 family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelPicture {
    /// Number of lights on the strip
    pub light_count: u16,
    /// Each colour with the 0-based light indices that show it
    pub colors: Vec<([u8; 3], Vec<u16>)>,
    /// Colour shown by every light that is not listed
    pub background: [u8; 3],
    /// 0 = still; larger values make the picture run along the strip
    pub speed: u8,
    /// Picture brightness, 0-100
    pub brightness: u8,
}

/// Encode a [`PixelPicture`] as the frames the Govee app sends:
/// an `a3` multi-packet of type 3 carrying
/// `09 <speed> <brightness> <bg R G B> <n colours> (<n> R G B <index>...)...`,
/// then the activation frame `33 05 0a 52 00 03`.
///
/// Every light is listed (unlisted ones as black, which shows the background),
/// because the strip ignores a picture that fits in one frame.
pub fn encode_pixel_picture(picture: &PixelPicture) -> anyhow::Result<Base64HexBytes> {
    anyhow::ensure!(
        picture.light_count > 0 && picture.light_count <= 256,
        "light count {} is out of range 1..=256",
        picture.light_count
    );
    let mut used = vec![false; picture.light_count as usize];
    let mut groups: Vec<([u8; 3], Vec<u8>)> = vec![];
    for (color, lights) in &picture.colors {
        let mut indices = vec![];
        for &light in lights {
            anyhow::ensure!(
                light < picture.light_count,
                "light index {light} is out of range 0..{}",
                picture.light_count
            );
            if !used[light as usize] {
                used[light as usize] = true;
                indices.push(light as u8);
            }
        }
        if !indices.is_empty() {
            groups.push((*color, indices));
        }
    }
    let rest: Vec<u8> = (0..picture.light_count)
        .filter(|&i| !used[i as usize])
        .map(|i| i as u8)
        .collect();
    if !rest.is_empty() {
        groups.push(([0, 0, 0], rest));
    }
    anyhow::ensure!(groups.len() <= 255, "too many colours in one picture");

    let [br, bg, bb] = picture.background;
    let mut body = vec![0x09, picture.speed, picture.brightness.min(100), br, bg, bb];
    body.push(groups.len() as u8);
    for (color, indices) in &groups {
        anyhow::ensure!(indices.len() <= 255, "too many lights for one colour");
        body.push(indices.len() as u8);
        body.extend_from_slice(color);
        body.extend_from_slice(indices);
    }

    // a3 framing: header `a3 00 01 <frame count> 03`, then `a3 <n>`, last `a3 ff`.
    let mut stream = vec![0xa3, 0x00, 0x01, 0x00, 0x03];
    let mut frame_index = 0u8;
    let mut last_index_pos = 1;
    for byte in body {
        if stream.len() % 19 == 0 {
            frame_index = frame_index.checked_add(1).context("picture is too long")?;
            stream.push(0xa3);
            last_index_pos = stream.len();
            stream.push(frame_index);
        }
        stream.push(byte);
    }
    stream[last_index_pos] = 0xff;
    stream[3] = frame_index + 1;

    let mut frames = vec![];
    for chunk in stream.chunks(19) {
        frames.extend(finish(chunk.to_vec()));
    }
    frames.extend(finish(vec![0x33, 0x05, 0x0a, 0x52, 0x00, 0x03]));
    Ok(Base64HexBytes(HexBytes(frames)))
}

impl DecodePacketParam for bool {
    fn decode_param<'a>(&mut self, data: &'a [u8]) -> anyhow::Result<&'a [u8]> {
        let mut byte = 0u8;
        let remain = byte.decode_param(data)?;
        *self = itob(&byte);
        Ok(remain)
    }

    fn encode_param(&self, target: &mut Vec<u8>) {
        target.push(btoi(*self));
    }
}

fn btoi(on: bool) -> u8 {
    if on {
        1
    } else {
        0
    }
}

fn itob(i: &u8) -> bool {
    *i != 0
}

impl GoveeBlePacket {}

#[cfg(test)]
mod test {
    fn hex_of(bytes: &Base64HexBytes) -> String {
        bytes.0 .0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Frames verified on an H706B on 2026-11-30 (warm and cool group white).
    #[test]
    fn h706_group_white_matches_hardware_frames() {
        assert_eq!(
            hex_of(&encode_group_white(&[0], 2200).unwrap()),
            "330515010000000898ff982901000000000000fd"
        );
        assert_eq!(
            hex_of(&encode_group_white(&[1], 6500).unwrap()),
            "330515010000001964fff9fb02000000000000a0"
        );
    }

    #[test]
    fn h706_group_rgb_matches_hardware_frame() {
        let groups: Vec<u32> = (0..15).collect();
        assert_eq!(
            hex_of(&encode_group_rgb(&groups, 0, 0xff, 0).unwrap()),
            "3305150100ff000000000000ff7f00000000005d"
        );
    }

    #[test]
    fn h706_group_mask_rejects_out_of_range() {
        assert!(build_group_mask(&[24]).is_err());
        assert!(build_group_mask(&[]).is_err());
        assert_eq!(build_group_mask(&[0, 17]).unwrap(), 0x2_0001);
    }

    #[test]
    fn white_point_ends_match_the_app() {
        assert_eq!(white_point_for_kelvin(2200), [0xff, 0x98, 0x29]);
        assert_eq!(white_point_for_kelvin(6500), [0xff, 0xf9, 0xfb]);
        assert_eq!(white_point_for_kelvin(1000), [0xff, 0x98, 0x29]);
    }

    /// The frames the HA test tool sent on 2026-11-30: lights 0 and 2 purple,
    /// everything else black, still, full brightness, near-black background.
    #[test]
    fn h706_pixel_picture_matches_hardware_frames() {
        let picture = PixelPicture {
            light_count: 90,
            colors: vec![([0xff, 0x00, 0xff], vec![0, 2])],
            background: [1, 1, 1],
            speed: 0,
            brightness: 100,
        };
        assert_eq!(
            hex_of(&encode_pixel_picture(&picture).unwrap()),
            "a3000107030900640101010202ff00ff00025890a30100000001030405060708090a0b0c0d0e0fa0a302101112131415161718191a1b1c1d1e1f2081a3032122232425262728292a2b2c2d2e2f303181a30432333435363738393a3b3c3d3e3f404142e5a305434445464748494a4b4c4d4e4f50515253e5a3ff54555657585900000000000000000000005d33050a520003000000000000000000000000006d"
        );
    }

    #[test]
    fn pixel_picture_rejects_bad_indices() {
        let picture = PixelPicture {
            light_count: 10,
            colors: vec![([1, 2, 3], vec![10])],
            background: [0, 0, 0],
            speed: 0,
            brightness: 100,
        };
        assert!(encode_pixel_picture(&picture).is_err());
    }

    use super::*;

    /// Decode a hex dump of a captured frame, so that the H7129 tests below
    /// can quote the frames exactly as they were logged.
    fn h7129(hex: &str) -> GoveeBlePacket {
        let bytes: Vec<u8> = hex
            .split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect();
        MGR.decode_for_sku("H7129", &bytes)
    }

    /// Every frame in these tests was captured from a real H7129 over AWS
    /// IoT while changing its settings in the Govee app and on the unit.
    #[test]
    fn h7129_work_mode() {
        // Active mode: gearMode, then Auto, Sleep and Turbo.
        for (frame, mode) in [
            (
                "aa 05 00 01 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 ae",
                1,
            ),
            (
                "aa 05 00 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 ac",
                3,
            ),
            (
                "aa 05 00 05 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 aa",
                5,
            ),
            (
                "aa 05 00 07 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 a8",
                7,
            ),
        ] {
            assert_eq!(
                h7129(frame),
                GoveeBlePacket::NotifyPurifierWorkMode(NotifyPurifierWorkMode {
                    mode: 0,
                    param: mode
                })
            );
        }

        // gearMode speed: Medium.
        assert_eq!(
            h7129("aa 05 01 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 ac"),
            GoveeBlePacket::NotifyPurifierWorkMode(NotifyPurifierWorkMode { mode: 1, param: 2 })
        );

        // The Auto mode settings carry more than one parameter; we don't
        // know what they mean, so they must not be mistaken for a mode report.
        assert!(matches!(
            h7129("aa 05 03 00 00 12 00 00 00 00 00 00 00 00 00 00 00 00 00 be"),
            GoveeBlePacket::Generic(_)
        ));
    }

    #[test]
    fn h7129_nightlight() {
        assert_eq!(
            h7129("aa 1b 01 01 14 00 00 00 00 00 00 00 00 00 00 00 00 00 00 a5"),
            GoveeBlePacket::NotifyPurifierNightlight(NotifyPurifierNightlight {
                on: 1,
                brightness: 20
            })
        );
        assert_eq!(
            h7129("aa 1b 01 00 32 00 00 00 00 00 00 00 00 00 00 00 00 00 00 82"),
            GoveeBlePacket::NotifyPurifierNightlight(NotifyPurifierNightlight {
                on: 0,
                brightness: 50
            })
        );
    }

    #[test]
    fn h7129_nightlight_effect() {
        assert_eq!(
            h7129("aa 1b 05 0d ff 00 00 00 00 00 00 00 00 00 00 00 00 00 00 46"),
            GoveeBlePacket::NotifyPurifierNightlightEffect(NotifyPurifierNightlightEffect::Color {
                r: 0xff,
                g: 0,
                b: 0
            })
        );
        assert_eq!(
            h7129("aa 1b 05 0d 00 00 ff 00 00 00 00 00 00 00 00 00 00 00 00 46"),
            GoveeBlePacket::NotifyPurifierNightlightEffect(NotifyPurifierNightlightEffect::Color {
                r: 0,
                g: 0,
                b: 0xff
            })
        );
        // Scene 2 is "Ocean" in the platform nightlightScene enum.
        assert_eq!(
            h7129("aa 1b 05 13 00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 a5"),
            GoveeBlePacket::NotifyPurifierNightlightEffect(NotifyPurifierNightlightEffect::Scene(
                2
            ))
        );
        assert_eq!(
            h7129("aa 1b 05 fc 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 48"),
            GoveeBlePacket::NotifyPurifierNightlightEffect(NotifyPurifierNightlightEffect::Default)
        );
    }

    fn h1310_frame(head: [u8; 5], checksum: u8) -> GoveeBlePacket {
        let mut frame = head.to_vec();
        frame.resize(19, 0);
        frame.push(checksum);
        MGR.decode_for_sku("H1310", &frame)
    }

    /// Frames captured from an H1310 over AWS IoT while each control was
    /// driven through the Platform API
    #[test]
    fn h1310_reports_its_fan_and_lights() {
        assert_eq!(
            h1310_frame([0xaa, 0x31, 0x01, 0x06, 0x00], 0x9c),
            GoveeBlePacket::NotifyFanState(NotifyFanState {
                on: true,
                speed: 6,
                reverse: false,
            })
        );
        assert_eq!(
            h1310_frame([0xaa, 0x31, 0x01, 0x01, 0x01], 0x9a),
            GoveeBlePacket::NotifyFanState(NotifyFanState {
                on: true,
                speed: 1,
                reverse: true,
            })
        );
        assert_eq!(
            h1310_frame([0xaa, 0x36, 0x00, 0x01, 0x00], 0x9d),
            GoveeBlePacket::NotifyElementState(NotifyElementState {
                main: false,
                background: true,
            })
        );
        // The command the app sends shares the opcode, but is not a report
        assert!(matches!(
            h1310_frame([0x33, 0x36, 0x00, 0x00, 0x00], 0x05),
            GoveeBlePacket::Generic(_)
        ));
    }

    #[test]
    fn packet_manager() {
        assert_eq!(
            MGR.decode_for_sku(
                "H7160",
                &[0x33, 0x05, 0x01, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 23]
            ),
            GoveeBlePacket::SetHumidifierMode(SetHumidifierMode {
                mode: 1,
                param: 0x20
            })
        );

        assert_eq!(
            MGR.encode_for_sku(
                "H7160",
                &SetHumidifierMode {
                    mode: 1,
                    param: 0x20
                }
            )
            .unwrap(),
            vec![0x33, 0x05, 0x01, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 23]
        );
    }

    fn round_trip<T: 'static + std::fmt::Debug>(sku: &str, value: &T, expect: GoveeBlePacket) {
        let bytes = Base64HexBytes::encode_for_sku(sku, value).unwrap();
        let decoded = bytes.decode_for_sku(sku);
        assert_eq!(decoded, expect);
    }

    /// The element-toggle bytes were captured from the vendor app's own
    /// Tap-to-Run payloads for an H1270, so pin them exactly rather than
    /// only round-tripping them.
    #[test]
    fn h1270_element_toggle_matches_captured_app_packets() {
        let encode = |element, on| {
            Base64HexBytes::encode_for_sku("H1270", &SetElementToggle { element, on })
                .unwrap()
                .base64()
        };
        assert_eq!(encode(0, true), vec!["MzAAAQAAAAAAAAAAAAAAAAAAAAI="]);
        assert_eq!(encode(1, true), vec!["MzABAQAAAAAAAAAAAAAAAAAAAAM="]);

        // ...and the status reply the device sends back, main on / halo off.
        // with_bytes fills in the padding and checksum for us.
        let decoded =
            Base64HexBytes::with_bytes(vec![0xaa, 0x30, 0x01, 0x00]).decode_for_sku("H1270");
        assert_eq!(
            decoded,
            GoveeBlePacket::NotifyElementState(NotifyElementState {
                main: true,
                background: false,
            })
        );
    }

    /// fleshinachair/govee2mqtt-revived#16: the status frames are the ones an
    /// H1250 reported while its ring was switched in the Govee app
    #[test]
    fn h1250_uses_the_h1270_element_packets() {
        for element in [0, 1] {
            for on in [false, true] {
                let command = SetElementToggle { element, on };
                assert_eq!(
                    Base64HexBytes::encode_for_sku("H1250", &command)
                        .unwrap()
                        .base64(),
                    Base64HexBytes::encode_for_sku("H1270", &command)
                        .unwrap()
                        .base64()
                );
            }
        }

        for background in [false, true] {
            assert_eq!(
                Base64HexBytes::with_bytes(vec![0xaa, 0x30, 0x01, u8::from(background)])
                    .decode_for_sku("H1250"),
                GoveeBlePacket::NotifyElementState(NotifyElementState {
                    main: true,
                    background,
                })
            );
        }
    }

    /// fleshinachair/govee2mqtt-revived#70: pages 1 and 4 of an H6079 with all
    /// segments green, and then with the first one off
    #[test]
    fn h6079_reports_the_colours_of_its_segments() {
        let page = |bytes: &[u8]| {
            let mut frame = vec![0xaa, 0xa5];
            frame.extend_from_slice(bytes);
            Base64HexBytes::with_bytes(frame).decode_for_sku("H6079")
        };
        let green = SegmentColor {
            brightness: 100,
            r: 0,
            g: 255,
            b: 0,
        };
        let off = SegmentColor {
            brightness: 100,
            r: 0,
            g: 0,
            b: 0,
        };
        let GoveeBlePacket::NotifySegmentColors(first) = page(&[
            0x01, 0x64, 0x00, 0x00, 0x00, 0x64, 0x00, 0xff, 0x00, 0x64, 0x00, 0xff, 0x00, 0x64,
            0x00, 0xff, 0x00,
        ]) else {
            panic!("page 1 is not read");
        };
        assert_eq!(first.segments, [off, green, green, green]);
        // The checksum of the log frame, so that the bytes are the ones sent
        assert_eq!(
            Base64HexBytes::with_bytes(vec![
                0xaa, 0xa5, 0x01, 0x64, 0x00, 0x00, 0x00, 0x64, 0x00, 0xff, 0x00, 0x64, 0x00, 0xff,
                0x00, 0x64, 0x00, 0xff, 0x00,
            ])
            .as_bytes()[19],
            0xf1
        );
        // Page 4 has two segments; the rest of the frame is zeroes
        let GoveeBlePacket::NotifySegmentColors(last) =
            page(&[0x04, 0x64, 0x00, 0xff, 0x00, 0x64, 0x00, 0xff, 0x00])
        else {
            panic!("page 4 is not read");
        };
        assert_eq!(
            last.positions()
                .map(|(position, _)| position)
                .collect::<Vec<_>>(),
            [12, 13, 14, 15]
        );
        assert_eq!(last.segments[1], green);
    }

    /// fleshinachair/govee2mqtt-revived#65: the `aa 41` status frames of an
    /// H6079, as its app switched the base and the pillar light
    #[test]
    fn h6079_reports_its_base_and_pillar_lights() {
        let decode = |flags: u8| {
            Base64HexBytes::with_bytes(vec![0xaa, 0x41, flags, 0x64, 0x64]).decode_for_sku("H6079")
        };
        let lights = |base, pillar| {
            GoveeBlePacket::NotifyFloorLampLights(NotifyFloorLampLights { base, pillar })
        };
        assert_eq!(decode(0xfd), lights(true, true));
        assert_eq!(decode(0xdd), lights(false, true));
        assert_eq!(decode(0xbd), lights(true, false));
        assert_eq!(decode(0x1d), lights(false, false));

        // The frame of the log, checksum and all
        let frame = Base64HexBytes::with_bytes(vec![0xaa, 0x41, 0xdd, 0x64, 0x64]);
        assert_eq!(frame.as_bytes().last(), Some(&0x36));

        // Another model's `aa 41` frame is not read this way
        assert!(!matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x41, 0xfd, 0x64, 0x64]).decode_for_sku("H6072"),
            GoveeBlePacket::NotifyFloorLampLights(_)
        ));
    }

    /// fleshinachair/govee2mqtt-revived#69: the `aa 17 00` frames of an H7145
    /// across an empty and a refilled tank
    #[test]
    fn h7145_reports_whether_its_tank_is_empty() {
        let decode =
            |sku: &str, bytes: Vec<u8>| Base64HexBytes::with_bytes(bytes).decode_for_sku(sku);
        let tank = |empty| GoveeBlePacket::NotifyTankWater(NotifyTankWater { empty });

        // The captured frames, checksums and all
        assert_eq!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x17, 0x00, 0x01]).as_bytes()[19],
            0xbc
        );
        assert_eq!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x17, 0x00, 0x00]).as_bytes()[19],
            0xbd
        );
        assert_eq!(decode("H7145", vec![0xaa, 0x17, 0x00, 0x01]), tank(true));
        assert_eq!(decode("H7145", vec![0xaa, 0x17, 0x00, 0x00]), tank(false));

        // A flag that was never seen is not read, and neither is a frame with
        // anything else set or a wrong checksum
        for bytes in [
            vec![0xaa, 0x17, 0x00, 0x02],
            vec![0xaa, 0x17, 0x00, 0x20],
            vec![0xaa, 0x17, 0x00, 0x00, 0x01],
            vec![0xaa, 0x17, 0x01, 0x00],
        ] {
            assert!(!matches!(
                decode("H7145", bytes),
                GoveeBlePacket::NotifyTankWater(_)
            ));
        }
        let mut corrupted = Base64HexBytes::with_bytes(vec![0xaa, 0x17, 0x00, 0x00])
            .as_bytes()
            .to_vec();
        corrupted[19] ^= 1;
        assert!(!matches!(
            MGR.decode_for_sku("H7145", &corrupted),
            GoveeBlePacket::NotifyTankWater(_)
        ));

        // A kettle's frame of the same shape means something else
        assert!(!matches!(
            decode("H7170", vec![0xaa, 0x17, 0x00, 0x01]),
            GoveeBlePacket::NotifyTankWater(_)
        ));
    }

    /// The four H6099 frames of praxis88's list, with their checksums
    #[test]
    fn screen_sync_modes_make_the_listed_frames() {
        let frames: Vec<(&str, Vec<String>)> = ScreenSyncMode::ALL
            .into_iter()
            .map(|mode| (mode.label(), mode.frame().base64()))
            .collect();
        assert_eq!(
            frames,
            vec![
                (
                    "Movie, Part",
                    vec!["MwUAAAhkAAIAAAAAAAAAAAAAAFg=".to_string()]
                ),
                (
                    "Movie, All",
                    vec!["MwUAAAlkAAIAAAAAAAAAAAAAAFk=".to_string()]
                ),
                (
                    "Game, Part",
                    vec!["MwUAAQhkAAIAAAAAAAAAAAAAAFk=".to_string()]
                ),
                (
                    "Game, All",
                    vec!["MwUAAQlkAAIAAAAAAAAAAAAAAFg=".to_string()]
                ),
            ]
        );
    }

    #[test]
    fn a_screen_sync_label_names_its_mode_in_any_case() {
        for mode in ScreenSyncMode::ALL {
            assert_eq!(ScreenSyncMode::from_label(mode.label()), Some(mode));
        }
        assert_eq!(
            ScreenSyncMode::from_label("  game, all "),
            Some(ScreenSyncMode {
                game: true,
                whole_screen: true
            })
        );
        assert_eq!(ScreenSyncMode::from_label("Music, All"), None);
        assert_eq!(ScreenSyncMode::from_label(""), None);
    }

    #[test]
    fn video_mode_on_frame_matches_capture() {
        // The captured 20-byte frame the H6098 accepted (Frida dump from the
        // official app): byte[19]=0x3c is XOR(bytes 0..=18). base64 of that
        // single chunk must match exactly.
        let frame = video_mode_on_frame();
        assert_eq!(
            frame.base64(),
            vec!["MwUAAAgyAAIyAAAAAAAAAAAAADw=".to_string()]
        );

        assert_eq!(
            video_mode_on_frame_for_sku("H605C").base64(),
            vec!["MwUAAQBkAAAAAAAAAAAAAAAAAFM=".to_string()]
        );

        let h6054_frame = video_mode_on_frame_for_sku("H6054");
        assert_eq!(
            h6054_frame.base64(),
            vec!["MwUAAAEyAAIAAAAAAAAAAAAAAAc=".to_string()]
        );
    }

    #[test]
    fn basic_round_trip() {
        round_trip(
            "Generic:Light",
            &SetDevicePower { on: true },
            GoveeBlePacket::SetDevicePower(SetDevicePower { on: true }),
        );
        round_trip(
            "H1270",
            &SetElementToggle {
                element: 1,
                on: false,
            },
            GoveeBlePacket::SetElementToggle(SetElementToggle {
                element: 1,
                on: false,
            }),
        );
        round_trip(
            "H1270",
            &NotifyElementState {
                main: true,
                background: false,
            },
            GoveeBlePacket::NotifyElementState(NotifyElementState {
                main: true,
                background: false,
            }),
        );
        round_trip(
            "H7160",
            &SetHumidifierNightlightParams {
                on: true,
                r: 255,
                g: 69,
                b: 42,
                brightness: 100,
            },
            GoveeBlePacket::SetHumidifierNightlight(SetHumidifierNightlightParams {
                on: true,
                r: 255,
                g: 69,
                b: 42,
                brightness: 100,
            }),
        );
    }

    /// Helper mirroring the hex formatting used by the snapshot tests.
    fn scene_hex(command: &SetSceneCode) -> String {
        let padded = command.encode().unwrap();
        let mut hex = String::new();
        for (idx, b) in padded.iter().enumerate() {
            if idx % 20 == 0 && !hex.is_empty() {
                hex.push('\n');
            } else if !hex.is_empty() {
                hex.push(' ');
            }
            hex.push_str(&format!("{b:02x}"));
        }
        hex
    }

    /// The H6022 (Smart Table Lamp 2) expects the leading 0x41 of the scene
    /// parameters to be replaced by 0x58 0x5a. Sending the generic 0x02 form
    /// is accepted by the device but silently ignored.
    ///
    /// Verified against physical hardware (H6022 firmware reachable over the
    /// LAN API): sending the generic encoding puts the lamp into an off state,
    /// while the encoding below is accepted and applies the scene.
    #[test]
    fn scene_command_h6022() {
        const AURORA_SCENCE_PARAM: &str = "QQD/AGQAAi0AAx8AARoAAP8LFRYgISorLDQ1Nj4/QElKS1VdYGdocnN8fVFkBgAB//8AAAAAIgADFAABD4sA/xchIiwtNjc4Qmhpc3R+f1lkBgAB//8AAAAA";
        const AURORA_SCENE_CODE: u16 = 8481;

        let command = SetSceneCode::new(
            AURORA_SCENE_CODE,
            AURORA_SCENCE_PARAM.to_string(),
            "H6022".to_string(),
            None,
        );

        k9::snapshot!(
            scene_hex(&command),
            "
a3 00 01 06 58 5a 00 ff 00 64 00 02 2d 00 03 1f 00 01 1a 15
a3 01 00 00 ff 0b 15 16 20 21 2a 2b 2c 34 35 36 3e 3f 40 0f
a3 02 49 4a 4b 55 5d 60 67 68 72 73 7c 7d 51 64 06 00 01 bc
a3 03 ff ff 00 00 00 00 22 00 03 14 00 01 0f 8b 00 ff 17 f8
a3 04 21 22 2c 2d 36 37 38 42 68 69 73 74 7e 7f 59 64 06 e2
a3 ff 00 01 ff ff 00 00 00 00 00 00 00 00 00 00 00 00 00 5d
33 05 04 21 21 00 00 00 00 00 00 00 00 00 00 00 00 00 00 32
"
        );
    }

    /// A model with no entry in the table keeps the previous generic encoding.
    #[test]
    fn scene_prefix_rules_default_to_generic() {
        let rules = ScenePrefixRules::for_sku("H6199");
        assert_eq!(rules.line_prefix, 0xa3);
        assert_eq!(rules.apply(vec![0x41, 0x99]), vec![0x02, 0x41, 0x99]);
    }

    #[test]
    fn scene_prefix_rules_h607c_keep_type_6_parameters_verbatim() {
        let rules = ScenePrefixRules::for_sku("H607C");
        // Start of the "Forest" parameters from the H607C scene library
        assert_eq!(
            rules.apply(vec![0x0a, 0x03, 0x2d, 0x00]),
            vec![0x0a, 0x03, 0x2d, 0x00]
        );
        // A scene with no parameters still gets the generic prefix
        assert_eq!(rules.apply(vec![]), vec![0x02]);
    }

    #[test]
    fn scene_prefix_rules_h2800_keep_type_6_parameters_verbatim() {
        let rules = ScenePrefixRules::for_sku("H2800");
        // Start of the "Cherry blossoms" parameters from the H2800 scene library
        assert_eq!(
            rules.apply(vec![0x0a, 0x04, 0x27, 0x00]),
            vec![0x0a, 0x04, 0x27, 0x00]
        );
        // A scene with no parameters still gets the generic prefix
        assert_eq!(rules.apply(vec![]), vec![0x02]);
    }

    #[test]
    fn scene_prefix_rules_h60b0_rewrap_the_parameters() {
        let rules = ScenePrefixRules::for_sku("H60B0");
        // Start of the "Ocean" parameters from the H60B0 scene library
        assert_eq!(
            rules.apply(vec![0x51, 0x00, 0x6d, 0x0a, 0x03, 0x25]),
            vec![0x5a, 0x00, 0x6c, 0x03, 0x25]
        );
        // Too short to be wrapped: left for the prefixes
        assert_eq!(rules.apply(vec![0x51]), vec![0x02, 0x51]);
        assert_eq!(rules.apply(vec![]), vec![0x02]);
    }

    /// The upload that set the ripple light of an H60B0 moving
    #[test]
    fn h60b0_nebula_frames() {
        const NEBULA_PARAM: &str =
            "UQAuCgErAAAAAQIB/00BgBQUA6oUBf86Nxak/g+l//8zSP8AAAAAgAAAygAAAgAB/wAMAQoBAAE7NwEAAAEA";
        let command = SetSceneCode::new(15879, NEBULA_PARAM.to_string(), "H60B0".to_string(), None);
        assert_eq!(
            scene_hex(&command).lines().collect::<Vec<_>>(),
            [
                "a3 00 01 04 5a 00 2d 01 2b 00 00 00 01 02 01 ff 4d 01 80 ca",
                "a3 01 14 14 03 aa 14 05 ff 3a 37 16 a4 fe 0f a5 ff ff 33 3d",
                "a3 02 48 ff 00 00 00 00 80 00 00 ca 00 00 02 00 01 ff 00 a0",
                "a3 ff 0c 01 0a 01 00 01 3b 37 01 00 00 01 00 00 00 00 00 57",
                "33 05 04 07 3e 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0b",
            ]
        );
    }

    #[test]
    fn scene_prefix_rules_h16b0_keep_type_6_parameters_verbatim() {
        let rules = ScenePrefixRules::for_sku("H16B0");
        assert_eq!(rules.apply(vec![0x0a, 0x01, 0x03]), vec![0x0a, 0x01, 0x03]);
    }

    #[test]
    fn an_h60b0_scene_without_parameters_is_selected_by_its_code_alone() {
        let frames = |sku: &str| {
            SetSceneCode::new(10, String::new(), sku.to_string(), None)
                .encode()
                .unwrap()
        };

        let alone = frames("H60B0");
        assert_eq!(alone.len(), 20);
        assert_eq!(&alone[..5], &[0x33, 0x05, 0x04, 0x0a, 0x00]);

        // Other models get the generic upload ahead of the code
        let generic = frames("H607C");
        assert_eq!(generic.len(), 40);
        assert_eq!(&generic[20..], &alone[..]);
    }

    /// H6022 has two rules; the one matching the actual prefix must win.
    #[test]
    fn scene_prefix_rules_h6022() {
        let rules = ScenePrefixRules::for_sku("H6022");
        assert_eq!(rules.apply(vec![0x41, 0x99]), vec![0x58, 0x5a, 0x99]);
        assert_eq!(rules.apply(vec![0x00, 0x99]), vec![0x04, 0x99]);
        // No rule matches: parameters are passed through untouched.
        assert_eq!(rules.apply(vec![0x7f, 0x99]), vec![0x7f, 0x99]);
    }

    /// The whole upload for a scene with parameters `params`, one hex line
    /// per 20-byte frame.
    fn pinned_frames(sku: &str, params: &[u8]) -> Vec<String> {
        let command = SetSceneCode::new(
            10,
            data_encoding::BASE64.encode(params),
            sku.to_string(),
            None,
        );
        scene_hex(&command).lines().map(str::to_string).collect()
    }

    /// The frames each prefix rule produces, pinned so that a change to how a
    /// scene is chosen cannot alter a model that already works. Every scene is
    /// one data frame followed by the frame that selects scene code 10.
    #[test]
    fn pinned_scene_frames_of_every_prefix_rule() {
        let cases: &[(&str, &[u8], &str)] = &[
            (
                "H2800",
                &[0x0a, 0x04, 0x27, 0x00],
                "a3 ff 01 01 0a 04 27 00 00 00 00 00 00 00 00 00 00 00 00 75",
            ),
            (
                "H60B0",
                &[0x51, 0x00, 0x04, 0x0a, 0x04, 0x27, 0x00],
                "a3 ff 01 01 5a 00 03 04 27 00 00 00 00 00 00 00 00 00 00 26",
            ),
            (
                "H6022",
                &[0x41, 0x00, 0xff, 0x00, 0x64],
                "a3 ff 01 01 58 5a 00 ff 00 64 00 00 00 00 00 00 00 00 00 c5",
            ),
            (
                "H6066",
                &[0x12, 0x00, 0x00, 0x00, 0x00, 0xaa, 0xbb],
                "a3 ff 01 01 04 aa bb 00 00 00 00 00 00 00 00 00 00 00 00 49",
            ),
            (
                "H6065",
                &[0x12, 0x00, 0x0c, 0x00, 0x0f, 0x01],
                "a3 ff 01 01 04 01 00 00 00 00 00 00 00 00 00 00 00 00 00 59",
            ),
            (
                "H6092",
                &[0x21, 0x01, 0x02],
                "a3 ff 01 01 56 0b 01 02 00 00 00 00 00 00 00 00 00 00 00 02",
            ),
            (
                "H6052",
                &[0x01, 0x11, 0x05, 0x06],
                "a3 ff 01 01 07 05 06 00 00 00 00 00 00 00 00 00 00 00 00 58",
            ),
            (
                "H610A",
                &[0x0a, 0x01, 0x02],
                "a3 ff 01 01 0a 01 02 00 00 00 00 00 00 00 00 00 00 00 00 55",
            ),
            (
                "H70C4",
                &[0x41, 0x01, 0x02],
                "a4 ff 01 01 41 01 02 00 00 00 00 00 00 00 00 00 00 00 00 19",
            ),
            // A model with no rule: the generic 0x02 goes in front
            (
                "H9999",
                &[0x0a, 0x04, 0x27, 0x00],
                "a3 ff 01 01 02 0a 04 27 00 00 00 00 00 00 00 00 00 00 00 77",
            ),
            (
                "H9999",
                &[0x01, 0x02, 0x03],
                "a3 ff 01 01 02 01 02 03 00 00 00 00 00 00 00 00 00 00 00 5e",
            ),
        ];
        for (sku, params, upload) in cases {
            let frames = pinned_frames(sku, params);
            assert_eq!(frames.len(), 2, "{sku} {params:02x?}");
            assert_eq!(&frames[0], upload, "{sku} {params:02x?}");
            assert_eq!(
                frames[1], "33 05 04 0a 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 38",
                "{sku} {params:02x?}"
            );
        }
    }
    fn typed_frames(sku: &str, params: &[u8], scene_type: Option<u32>) -> Vec<String> {
        let command = SetSceneCode::new(
            10,
            data_encoding::BASE64.encode(params),
            sku.to_string(),
            scene_type,
        );
        scene_hex(&command).lines().map(str::to_string).collect()
    }

    #[test]
    fn an_unlisted_model_with_type_6_scenes_is_framed_like_the_h2800() {
        let params = [0x0a, 0x04, 0x27, 0x00];
        assert_eq!(
            typed_frames("H9999", &params, Some(6)),
            typed_frames("H2800", &params, None)
        );
        // No parameters: the generic form, as for the listed models
        assert_eq!(
            typed_frames("H9999", &[], Some(6)),
            typed_frames("H2800", &[], None)
        );
    }

    #[test]
    fn an_unlisted_model_with_a_wrapped_type_6_scene_is_framed_like_the_h60b0() {
        let params = [0x51, 0x00, 0x06, 0x0a, 0x04, 0x27, 0x00];
        assert_eq!(
            typed_frames("H9999", &params, Some(6)),
            typed_frames("H60B0", &params, None)
        );
    }

    #[test]
    fn an_unlisted_model_keeps_the_generic_frames_for_other_scene_types() {
        for params in [&[0x0a, 0x04, 0x27, 0x00][..], &[0x01, 0x02, 0x03][..]] {
            let generic = typed_frames("H9999", params, None);
            assert_eq!(typed_frames("H9999", params, Some(2)), generic);
            assert_eq!(typed_frames("H9999", params, Some(4)), generic);
        }
    }

    #[test]
    fn a_listed_model_ignores_the_scene_type() {
        let params = [0x41, 0x00, 0xff, 0x00, 0x64];
        assert_eq!(
            typed_frames("H6022", &params, Some(6)),
            typed_frames("H6022", &params, None)
        );
    }

    fn decode_base64(sku: &str, b64: &str) -> GoveeBlePacket {
        let bytes = data_encoding::BASE64.decode(b64.as_bytes()).unwrap();
        MGR.decode_for_sku(sku, &bytes)
    }

    #[test]
    fn kettle_heating_state() {
        // Captured from H7170 IoT status reports
        let state =
            |state| GoveeBlePacket::NotifyKettleHeatingState(NotifyKettleHeatingState { state });
        assert_eq!(
            decode_base64("H7170", "qhkAAAAAAAAAAAAAAAAAAAAAALM="),
            state(0)
        );
        assert_eq!(
            decode_base64("H7170", "qhkBAAAAAAAAAAAAAAAAAAAAALI="),
            state(1)
        );
        let warm = decode_base64("H7170", "qhkCAAAAAAAAAAAAAAAAAAAAALE=");
        assert_eq!(warm, state(2));
        match warm {
            GoveeBlePacket::NotifyKettleHeatingState(s) => {
                assert!(s.is_keeping_warm());
                assert_eq!(s.label(), Some("Keeping warm"));
            }
            _ => unreachable!(),
        }
        // The ptReal pushes carry extra bytes and are left undecoded;
        // a status report always follows them.
        assert!(matches!(
            decode_base64("H7170", "qhkENToyNjoxAAAAWHABEJx6AGg="),
            GoveeBlePacket::Generic(_)
        ));
    }

    fn frame(base64: &str) -> Base64HexBytes {
        serde_json::from_value(serde_json::Value::String(base64.to_string())).unwrap()
    }

    #[test]
    fn music_style_frames() {
        let bytes = |command: SetMusicStyle| {
            Base64HexBytes::encode_for_sku("Generic:Light", &command)
                .unwrap()
                .0
                 .0
        };
        // Cover with automatic colours, as the H2800 took it
        let cover = bytes(SetMusicStyle {
            style: 0xa4,
            sensitivity: 100,
            parameter: 0x01,
            colour: None,
        });
        assert_eq!(cover.len(), 20);
        assert_eq!(cover[..8], [0x33, 0x05, 0x13, 0xa4, 0x64, 0x01, 0x00, 0x00]);
        // Energic in green only
        let green = bytes(SetMusicStyle {
            style: 0x53,
            sensitivity: 100,
            parameter: 0x01,
            colour: Some([0x00, 0xff, 0x00]),
        });
        assert_eq!(
            green[..10],
            [0x33, 0x05, 0x13, 0x53, 0x64, 0x01, 0x01, 0x00, 0xff, 0x00]
        );
        assert!(Base64HexBytes::encode_for_sku(
            "Generic:Light",
            &SetMusicStyle {
                sensitivity: 101,
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn light_mode_report() {
        // Captured from an H2800 playing "Neon City" (code 33305), then
        // "Leisure" (33309), then showing a solid colour
        assert_eq!(
            frame("qgUEGYIAAAAAAAAAAAAAAAAAADA=").light_mode_report(),
            Some(LightModeReport::Scene(33305))
        );
        assert_eq!(
            frame("qgUEHYIAAAAAAAAAAAAAAAAAADQ=").light_mode_report(),
            Some(LightModeReport::Scene(33309))
        );
        assert_eq!(
            frame("qgUVAAAAAAAAAAAAAAAAAAAAALo=").light_mode_report(),
            Some(LightModeReport::Other(0x15))
        );
        // Captured from an H2800 playing the music style "Cover" (0xa4)
        assert_eq!(
            frame("qgUTpGQBAP8AAAAAAAAAAAAAAII=").light_mode_report(),
            Some(LightModeReport::Music {
                style: 0xa4,
                sensitivity: 100
            })
        );
        // Another part of the same status report
        assert_eq!(
            frame("qhEAHg8PAP8yAAAAAAAAAAAAAGg=").light_mode_report(),
            None
        );
        // A wrong checksum, and a frame that is cut short
        assert_eq!(
            frame("qgUEGYIAAAAAAAAAAAAAAAAAADE=").light_mode_report(),
            None
        );
        assert_eq!(frame("qgUEGYI=").light_mode_report(), None);
    }

    #[test]
    fn mode_command_echo() {
        // What an H2800 pushes when the Govee app picks a scene
        assert!(frame("MwUAAAAAAAAAAAAAAAAAAAAAADY=").is_mode_command());
        assert!(!frame("owoAAAAAAAAAAAAAAAAAAAAAAKk=").is_mode_command());
        assert!(!frame("qgUEGYIAAAAAAAAAAAAAAAAAADA=").is_mode_command());
    }

    #[test]
    fn kettle_keep_warm() {
        let decoded = decode_base64("H7170", "qiIBAHhiAAAAAAAAAAAAAAAAAJM=");
        assert_eq!(
            decoded,
            GoveeBlePacket::NotifyKettleKeepWarm(NotifyKettleKeepWarm {
                enabled: 1,
                total_minutes: 120,
                remaining_minutes: 98,
            })
        );
    }

    #[test]
    fn kettle_base_status() {
        // Captured from an H7170 IoT status report
        let kettle =
            |status| GoveeBlePacket::NotifyKettleBaseStatus(NotifyKettleBaseStatus { status });
        // on the base
        assert_eq!(
            decode_base64("H7170", "qhcAAAAAAAAAAAAAAAAAAAAAAL0="),
            kettle(0)
        );
        // boil-dry: heating interrupted, out of water
        let dry = decode_base64("H7170", "qhcAAQAAAAAAAAAAAAAAAAAAALw=");
        assert_eq!(dry, kettle(1));
        match dry {
            GoveeBlePacket::NotifyKettleBaseStatus(s) => {
                assert!(s.is_out_of_water());
                assert!(s.is_on_base());
            }
            _ => unreachable!(),
        }
        // lifted off the base
        assert_eq!(
            decode_base64("H7170", "qhcAAgAAAAAAAAAAAAAAAAAAAL8="),
            kettle(2)
        );
        // Not decoded for unrelated devices
        assert!(matches!(
            decode_base64("H7160", "qhcAAQAAAAAAAAAAAAAAAAAAALw="),
            GoveeBlePacket::Generic(_)
        ));
    }

    #[test]
    fn energy_monitoring() {
        // Captured from an H5086 with a laptop charger attached
        let GoveeBlePacket::NotifyEnergyMonitoring(report) =
            decode_base64("H5086", "qhkAE3gAACgwMAA9ABEOOgAAAAA=")
        else {
            panic!("expected NotifyEnergyMonitoring");
        };
        assert_eq!(
            report,
            NotifyEnergyMonitoring {
                on_time_seconds: BigEndian24(4984),
                energy_deciwatt_hours: BigEndian24(40),
                voltage_centivolts: BigEndian16(12336),
                current_centiamps: BigEndian16(61),
                power_centiwatts: BigEndian24(4366),
                power_factor_percent: 58,
            }
        );
        assert_eq!(report.voltage(), 123.36);
        assert_eq!(report.current(), Some(0.61));
        assert_eq!(report.power(), 43.66);
        assert_eq!(report.power_factor(), Some(58));
        assert_eq!(report.energy_kwh(), 0.004);

        // Captured with nothing attached; this one has a checksum
        assert_eq!(
            decode_base64("H5086", "qhkAD/QAAAAwxwAAAAAAAAAAAL8="),
            GoveeBlePacket::NotifyEnergyMonitoring(NotifyEnergyMonitoring {
                on_time_seconds: BigEndian24(4084),
                voltage_centivolts: BigEndian16(12487),
                ..Default::default()
            })
        );

        // Captured mid-measurement: zero current with a power factor of 255
        let GoveeBlePacket::NotifyEnergyMonitoring(report) =
            decode_base64("H5086", "qhkAGkUAAKgwsgAAAAkL/wAAAAA=")
        else {
            panic!("expected NotifyEnergyMonitoring");
        };
        assert_eq!(report.power(), 23.15);
        assert_eq!(report.current(), None);
        assert_eq!(report.power_factor(), None);

        round_trip(
            "H5086",
            &report,
            GoveeBlePacket::NotifyEnergyMonitoring(report),
        );

        // Other packets from the same status message are left alone
        assert!(matches!(
            decode_base64("H5086", "qhcAAAAAAAAAAAAAAAAAAAAAAL0="),
            GoveeBlePacket::Generic(_)
        ));
        // and other devices don't decode this packet
        assert!(matches!(
            decode_base64("H5080", "qhkAE3gAACgwMAA9ABEOOgAAAAA="),
            GoveeBlePacket::Generic(_)
        ));
    }

    #[test]
    fn scene_command() {
        const FOREST_SCENCE_PARAM: &str = "AyYAAQAKAgH/GQG0CgoCyBQF//8AAP//////AP//lP8AFAGWAAAAACMAAg8FAgH/FAH7AAAB+goEBP8AtP8AR///4/8AAAAAAAAAABoAAAABAgH/BQHIFBQC7hQBAP8AAAAAAAAAAA==";
        const FOREST_SCENE_CODE: u16 = 212;

        let command = SetSceneCode::new(
            FOREST_SCENE_CODE,
            FOREST_SCENCE_PARAM.to_string(),
            "H6199".to_string(),
            None,
        );

        let padded = command.encode().unwrap();

        println!("data is:");
        let mut hex = String::new();
        for (idx, b) in padded.iter().enumerate() {
            if idx % 20 == 0 && !hex.is_empty() {
                hex.push('\n');
            } else if !hex.is_empty() {
                hex.push(' ');
            }
            hex.push_str(&format!("{b:02x}"));
        }
        println!("{hex}");

        k9::snapshot!(
            hex,
            "
a3 00 01 07 02 03 26 00 01 00 0a 02 01 ff 19 01 b4 0a 0a d9
a3 01 02 c8 14 05 ff ff 00 00 ff ff ff ff ff 00 ff ff 94 12
a3 02 ff 00 14 01 96 00 00 00 00 23 00 02 0f 05 02 01 ff 0a
a3 03 14 01 fb 00 00 01 fa 0a 04 04 ff 00 b4 ff 00 47 ff b3
a3 04 ff e3 ff 00 00 00 00 00 00 00 00 1a 00 00 00 01 02 5d
a3 05 01 ff 05 01 c8 14 14 02 ee 14 01 00 ff 00 00 00 00 92
a3 ff 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5c
33 05 04 d4 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 e6
"
        );
    }

    fn hex_lines(bytes: &[u8]) -> String {
        let mut hex = String::new();
        for (idx, b) in bytes.iter().enumerate() {
            if idx % 20 == 0 && !hex.is_empty() {
                hex.push('\n');
            } else if !hex.is_empty() {
                hex.push(' ');
            }
            hex.push_str(&format!("{b:02x}"));
        }
        hex
    }

    /// Golden frames generated by the Python reference implementation the
    /// protocol was reverse-engineered with (verified live on H607C):
    /// profile 0x72 (H607C "Rhythm"), a four-colour palette, sensitivity 99.
    #[test]
    fn music_palette_four_colours() {
        let command = SetMusicPalette {
            profile: 0x72,
            colors: vec![
                [0xff, 0x7a, 0x00],
                [0x14, 0x00, 0xc8],
                [0x4a, 0x00, 0xe0],
                [0xff, 0xc2, 0x4a],
            ],
            sensitivity: 99,
        };

        k9::snapshot!(
            hex_lines(&command.encode().unwrap()),
            "
a3 00 01 02 41 72 04 ff 7a 00 14 00 c8 4a 00 e0 ff c2 4a 13
a3 ff 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5c
33 05 13 72 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 34
"
        );
    }

    /// Seven colours is the classic-dialect maximum: 21 palette bytes,
    /// split 12 into the first fragment and 9 into the `a3 ff` tail.
    #[test]
    fn music_palette_seven_colours_spills_into_tail() {
        let command = SetMusicPalette {
            profile: 0x33,
            colors: (1..=7u8).map(|i| [i, 2 * i, 3 * i]).collect(),
            sensitivity: 100,
        };

        k9::snapshot!(
            hex_lines(&command.encode().unwrap()),
            "
a3 00 01 02 41 33 07 01 02 03 02 04 06 03 06 09 04 08 0c d9
a3 ff 05 0a 0f 06 0c 12 07 0e 15 00 00 00 00 00 00 00 00 58
33 05 13 33 64 00 00 00 00 00 00 00 00 00 00 00 00 00 00 72
"
        );
    }

    #[test]
    fn music_palette_rejects_bad_input() {
        let base = SetMusicPalette {
            profile: 0x72,
            colors: vec![[255, 0, 0]],
            sensitivity: 99,
        };

        let empty = SetMusicPalette {
            colors: vec![],
            ..base.clone()
        };
        assert!(empty.encode().is_err());

        let too_many = SetMusicPalette {
            colors: vec![[0, 0, 0]; 8],
            ..base.clone()
        };
        assert!(too_many.encode().is_err());

        let over_range = SetMusicPalette {
            sensitivity: 101,
            ..base
        };
        assert!(over_range.encode().is_err());
    }

    /// Golden frames for the fragmented dialect. Every expected line below
    /// is copied from the Python reference implementation's test-suite,
    /// where it reproduces either an app capture replayed to the light or
    /// a write the light acknowledged and read back; none was derived from
    /// this encoder.
    mod fragmented {
        use super::*;

        const RED: [u8; 3] = [0xff, 0x00, 0x00];
        const GREEN: [u8; 3] = [0x00, 0xff, 0x00];
        const BLUE: [u8; 3] = [0x00, 0x00, 0xff];
        const ORANGE: [u8; 3] = [0xff, 0x7f, 0x00];
        const YELLOW: [u8; 3] = [0xff, 0xff, 0x00];
        const WHITE: [u8; 3] = [0xff, 0xff, 0xff];
        const CYAN: [u8; 3] = [0x00, 0xff, 0xff];
        const PURPLE: [u8; 3] = [0x83, 0x38, 0xec];

        fn h7025(profile: u8, colors: &[[u8; 3]], tail: &[u8], brightness: u8) -> String {
            let command = SetMusicPaletteFragmented {
                profile,
                colors: colors.to_vec(),
                tail: tail.to_vec(),
                tail_max: 8,
                brightness,
                sensitivity: 0x63,
            };
            hex_lines(&command.encode().unwrap())
        }

        fn seventeen(profile: u8, colors: &[[u8; 3]], tail: &[u8], brightness: u8) -> String {
            let command = SetMusicPaletteFragmented {
                profile,
                colors: colors.to_vec(),
                tail: tail.to_vec(),
                tail_max: 17,
                brightness,
                sensitivity: 0x63,
            };
            hex_lines(&command.encode().unwrap())
        }

        /// H7025 app capture: Hopping, one purple colour, background off
        /// (`01 01 01` with relative brightness 3), brightness 70.
        #[test]
        fn h7025_hopping_one_colour_matches_the_app_capture() {
            k9::snapshot!(
                h7025(0x48, &[PURPLE], &[0x01, 0x01, 0x01, 0x03], 0x46),
                "
33 04 46 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 71
a3 00 01 02 41 48 01 83 38 ec 01 01 01 03 00 00 00 00 00 fd
a3 ff 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5c
33 05 13 48 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0e
"
            );
        }

        /// H7025 app capture: Hopping with eight colours and an orange
        /// background does not fit two fragments. The app announces three
        /// (`01 03`) and opens an `a3 01`; the light accepted the replay.
        #[test]
        fn h7025_eight_colours_open_an_intermediate_fragment() {
            k9::snapshot!(
                h7025(
                    0x48,
                    &[PURPLE, RED, ORANGE, YELLOW, WHITE, CYAN, BLUE, GREEN],
                    &[0xf1, 0x73, 0x00, 0x03],
                    0x37
                ),
                "
33 04 37 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
a3 00 01 03 41 48 08 83 38 ec ff 00 00 ff 7f 00 ff ff 00 88
a3 01 ff ff ff 00 ff ff 00 00 ff 00 ff 00 f1 73 00 03 00 dc
a3 ff 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5c
33 05 13 48 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0e
"
            );
        }

        /// H7025 app capture: Piano Keys with five colours. The fifth
        /// colour plus the five-byte tail fill the `a3 ff` to exactly
        /// the app's eight-byte quota, so no intermediate fragment opens.
        #[test]
        fn h7025_piano_keys_fills_the_final_fragment() {
            k9::snapshot!(
                h7025(
                    0x34,
                    &[RED, ORANGE, YELLOW, GREEN, BLUE],
                    &[0x00, 0x05, 0x0a, 0x04, 0x04],
                    0x3c
                ),
                "
33 04 3c 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0b
a3 00 01 02 41 34 05 ff 00 00 ff 7f 00 ff ff 00 00 ff 00 50
a3 ff 00 00 ff 00 05 0a 04 04 00 00 00 00 00 00 00 00 00 ac
33 05 13 34 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 72
"
            );
        }

        /// H7025 app capture: Star with three colours and a blue
        /// background. The background's brightness byte spills into
        /// `a3 ff` on its own.
        #[test]
        fn h7025_star_with_background_spills_one_byte() {
            let command = SetMusicPaletteFragmented {
                profile: 0x98,
                colors: vec![RED, ORANGE, [0xff, 0x00, 0x6e]],
                tail: vec![0x00, 0x00, 0xff, 0x03],
                tail_max: 8,
                brightness: 0x3c,
                sensitivity: 0x5f,
            };
            k9::snapshot!(
                hex_lines(&command.encode().unwrap()),
                "
33 04 3c 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0b
a3 00 01 02 41 98 03 ff 00 00 ff 7f 00 ff 00 6e 00 00 ff 6b
a3 ff 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5f
33 05 13 98 5f 00 00 00 00 00 00 00 00 00 00 00 00 00 00 e2
"
            );
        }

        /// H61E5 write the strip acknowledged, read back and the owner
        /// confirmed by eye: Hopping in red, green and blue over a yellow
        /// background. The nine-byte tail spills into `a3 ff` without
        /// opening an `a3 01`, because this family takes 17 bytes there.
        #[test]
        fn h61e5_hopping_spills_nine_bytes_without_a_middle_fragment() {
            k9::snapshot!(
                seventeen(
                    0x33,
                    &[RED, GREEN, BLUE],
                    &[0xff, 0xff, 0x00, 0x19, 0x62, 0x01, 0x03, 0x05, 0x0f],
                    0x3c
                ),
                "
33 04 3c 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0b
a3 00 01 02 41 33 03 ff 00 00 00 ff 00 00 00 ff ff ff 00 2e
a3 ff 19 62 01 03 05 0f 00 00 00 00 00 00 00 00 00 00 00 2f
33 05 13 33 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 75
"
            );
        }

        /// H61E5 write the strip acknowledged and read back: Piano Keys.
        #[test]
        fn h61e5_piano_keys_matches_the_accepted_write() {
            k9::snapshot!(
                seventeen(
                    0x34,
                    &[RED, GREEN, BLUE],
                    &[0x00, 0x05, 0x23, 0x01, 0x02],
                    0x3c
                ),
                "
33 04 3c 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0b
a3 00 01 02 41 34 03 ff 00 00 00 ff 00 00 00 ff 00 05 23 0f
a3 ff 01 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5f
33 05 13 34 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 72
"
            );
        }

        /// H8057 write the flood lights acknowledged and read back: Waves
        /// in blue and cyan, no tail, brightness 100.
        #[test]
        fn h8057_waves_matches_the_accepted_write() {
            k9::snapshot!(
                seventeen(0x49, &[BLUE, CYAN], &[], 100),
                "
33 04 64 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 53
a3 00 01 02 41 49 02 00 00 ff 00 ff ff 00 00 00 00 00 00 55
a3 ff 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 5c
33 05 13 49 63 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0f
"
            );
        }

        /// Nine bytes left after the first fragment open an `a3 01` under
        /// the H7025's quota of 8 and go straight into `a3 ff` under 17.
        #[test]
        fn tail_max_decides_whether_a_middle_fragment_opens() {
            let frames = |tail_max| {
                SetMusicPaletteFragmented {
                    profile: 0x33,
                    colors: vec![[1, 1, 1]; 4],
                    tail: vec![0; 9],
                    tail_max,
                    brightness: 100,
                    sensitivity: 99,
                }
                .encode()
                .unwrap()
                .len()
                    / 20
            };
            assert_eq!(frames(8), 5);
            assert_eq!(frames(17), 4);
        }

        #[test]
        fn fragmented_rejects_bad_input() {
            let base = SetMusicPaletteFragmented {
                profile: 0x48,
                colors: vec![RED],
                tail: vec![],
                tail_max: 8,
                brightness: 100,
                sensitivity: 99,
            };
            assert!(base.encode().is_ok());

            let empty = SetMusicPaletteFragmented {
                colors: vec![],
                ..base.clone()
            };
            assert!(empty.encode().is_err());

            let too_many = SetMusicPaletteFragmented {
                colors: vec![RED; 9],
                ..base.clone()
            };
            assert!(too_many.encode().is_err());

            let over_range = SetMusicPaletteFragmented {
                sensitivity: 101,
                ..base.clone()
            };
            assert!(over_range.encode().is_err());

            let dark = SetMusicPaletteFragmented {
                brightness: 0,
                ..base.clone()
            };
            assert!(dark.encode().is_err());

            let no_tail_room = SetMusicPaletteFragmented {
                tail_max: 0,
                ..base
            };
            assert!(no_tail_room.encode().is_err());
        }

        /// H7025 app capture: Rhythm in red with the Soft switch on.
        #[test]
        fn h7025_rhythm_inline_matches_the_app_capture() {
            let command = SetMusicInline {
                profile: 0x03,
                color: RED,
                calm: true,
                brightness: 100,
                sensitivity: 0x63,
            };
            k9::snapshot!(
                hex_lines(&command.encode().unwrap()),
                "
33 04 64 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 53
33 05 13 03 63 01 01 ff 00 00 00 00 00 00 00 00 00 00 00 ba
"
            );
        }

        /// H61E5 write the strip read back: Spectrum in green, Dynamic.
        #[test]
        fn h61e5_spectrum_inline_matches_the_accepted_write() {
            let command = SetMusicInline {
                profile: 0x04,
                color: GREEN,
                calm: false,
                brightness: 0x3c,
                sensitivity: 0x63,
            };
            k9::snapshot!(
                hex_lines(&command.encode().unwrap()),
                "
33 04 3c 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0b
33 05 13 04 63 00 01 00 ff 00 00 00 00 00 00 00 00 00 00 bc
"
            );
        }

        #[test]
        fn fragmented_and_inline_are_registered_for_generic_lights() {
            let palette = SetMusicPaletteFragmented {
                profile: 0x49,
                colors: vec![BLUE, CYAN],
                tail: vec![],
                tail_max: 17,
                brightness: 100,
                sensitivity: 99,
            };
            let encoded = Base64HexBytes::encode_for_sku("Generic:Light", &palette).unwrap();
            assert_eq!(encoded.base64().len(), 4);

            let inline = SetMusicInline {
                profile: 0x03,
                color: RED,
                calm: false,
                brightness: 100,
                sensitivity: 99,
            };
            let encoded = Base64HexBytes::encode_for_sku("Generic:Light", &inline).unwrap();
            assert_eq!(encoded.base64().len(), 2);
        }
    }

    #[test]
    fn music_palette_is_registered_for_generic_lights() {
        let command = SetMusicPalette {
            profile: 0x72,
            colors: vec![[255, 0, 0]],
            sensitivity: 99,
        };
        let encoded = Base64HexBytes::encode_for_sku("Generic:Light", &command).unwrap();
        // Three 20-byte frames, base64() splits them per frame for ptReal
        assert_eq!(encoded.base64().len(), 3);
    }

    #[test]
    fn hexa_segment_rgb_vectors() {
        // H6061 ptReal vectors (0-based segment indices)
        // Panel 1 (seg 0) Red
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[0], 255, 0, 0)
                .unwrap()
                .base64(),
            vec!["MwUVAf8AAAAAAQAAAAAAAAAAANw="]
        );
        // Panel 4 (seg 3) Yellow
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[3], 255, 255, 0)
                .unwrap()
                .base64(),
            vec!["MwUVAf//AAAACAAAAAAAAAAAACo="]
        );
        // Panel 5 (seg 4) Cyan
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[4], 0, 255, 255)
                .unwrap()
                .base64(),
            vec!["MwUVAQD//wAAEAAAAAAAAAAAADI="]
        );
        // Panel 6 (seg 5) Magenta
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[5], 255, 0, 255)
                .unwrap()
                .base64(),
            vec!["MwUVAf8A/wAAIAAAAAAAAAAAAAI="]
        );
        // Panel 6 (seg 5) Off rgb=(0,0,0)
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[5], 0, 0, 0)
                .unwrap()
                .base64(),
            vec!["MwUVAQAAAAAAIAAAAAAAAAAAAAI="]
        );
        // Panel 9 (seg 8) Red (high bitmask byte 10 = 0x01)
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[8], 255, 0, 0)
                .unwrap()
                .base64(),
            vec!["MwUVAf8AAAAAAAEAAAAAAAAAANw="]
        );
        // Panel 10 (seg 9) Blue (high bitmask byte 10 = 0x02)
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Hexa, &[9], 0, 0, 255)
                .unwrap()
                .base64(),
            vec!["MwUVAQAA/wAAAAIAAAAAAAAAAN8="]
        );
    }

    #[test]
    fn rgbic_segment_rgb_vectors() {
        // Hardware-verified on H2800 (2-byte LE segment bitmask at bytes 12..=13)
        // Seg 0 (bit 0 -> 01 00) #123456: checksum = 33^05^15^01^12^34^56^01 = 53
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Rgbic, &[0], 0x12, 0x34, 0x56)
                .unwrap()
                .0
                 .0,
            vec![
                0x33, 0x05, 0x15, 0x01, 0x12, 0x34, 0x56, 0, 0, 0, 0, 0, 0x01, 0x00, 0, 0, 0, 0, 0,
                0x53
            ]
        );
        // Seg 15 (bit 15 -> 00 80) Red (ff 00 00): checksum = 33^05^15^01^ff^80 = 5d
        assert_eq!(
            encode_segment_rgb(SegmentRgbLayout::Rgbic, &[15], 0xff, 0x00, 0x00)
                .unwrap()
                .0
                 .0,
            vec![
                0x33, 0x05, 0x15, 0x01, 0xff, 0x00, 0x00, 0, 0, 0, 0, 0, 0x00, 0x80, 0, 0, 0, 0, 0,
                0x5d
            ]
        );
        assert!(encode_segment_rgb(SegmentRgbLayout::Rgbic, &[], 255, 0, 0).is_err());
        assert!(encode_segment_rgb(SegmentRgbLayout::Rgbic, &[16], 255, 0, 0).is_err());
    }

    #[test]
    fn segment_brightness_vectors() {
        // Panel 1 (seg 0) 100%
        assert_eq!(
            encode_segment_brightness(&[0], 100).unwrap().base64(),
            vec!["MwUVAmQBAAAAAAAAAAAAAAAAAEQ="]
        );
        // Panels 4,5,6 (segs 3,4,5) 100%
        assert_eq!(
            encode_segment_brightness(&[3, 4, 5], 100).unwrap().base64(),
            vec!["MwUVAmQ4AAAAAAAAAAAAAAAAAH0="]
        );
        // Panels 9,10 (segs 8,9) 100%
        assert_eq!(
            encode_segment_brightness(&[8, 9], 100).unwrap().base64(),
            vec!["MwUVAmQAAwAAAAAAAAAAAAAAAEY="]
        );
        // Panel 4 (seg 3) 10%
        assert_eq!(
            encode_segment_brightness(&[3], 10).unwrap().base64(),
            vec!["MwUVAgoIAAAAAAAAAAAAAAAAACM="]
        );
        // Panel 5 (seg 4) 0%
        assert_eq!(
            encode_segment_brightness(&[4], 0).unwrap().base64(),
            vec!["MwUVAgAQAAAAAAAAAAAAAAAAADE="]
        );
        // Clamping > 100 to 100
        assert_eq!(
            encode_segment_brightness(&[0], 250).unwrap().base64(),
            vec!["MwUVAmQBAAAAAAAAAAAAAAAAAEQ="]
        );
    }

    #[test]
    fn hexa_segment_validation() {
        assert!(encode_segment_rgb(SegmentRgbLayout::Hexa, &[], 255, 0, 0).is_err());
        assert!(encode_segment_rgb(SegmentRgbLayout::Hexa, &[16], 255, 0, 0).is_err());
        assert!(encode_segment_brightness(&[], 100).is_err());
        assert!(encode_segment_brightness(&[16], 100).is_err());
    }

    #[test]
    fn h2800_zone_and_gradient_packets_match_captures() {
        let encode_zone = |zone: ZoneToggle, on| {
            Base64HexBytes::encode_for_sku(
                "H2800",
                &SetElementToggle {
                    element: zone.element_index(),
                    on,
                },
            )
            .unwrap()
            .0
             .0
        };
        assert_eq!(
            encode_zone(ZoneToggle::Ambient, true),
            vec![0x33, 0x36, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x04]
        );
        assert_eq!(
            encode_zone(ZoneToggle::WallWash, true),
            vec![0x33, 0x36, 0x01, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x05]
        );
        assert_eq!(
            encode_zone(ZoneToggle::Desk, false),
            vec![0x33, 0x36, 0x02, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x07]
        );

        // Captured H2800 `aa 36` zone status frames
        assert_eq!(
            decode_base64("H2800", "qjYBAQEAAAAAAAAAAAAAAAAAAJ0="),
            GoveeBlePacket::NotifyZoneState(NotifyZoneState {
                ambient: true,
                wall_wash: true,
                desk: true,
            })
        );
        assert_eq!(
            decode_base64("H2800", "qjYBAAEAAAAAAAAAAAAAAAAAAJw="),
            GoveeBlePacket::NotifyZoneState(NotifyZoneState {
                ambient: true,
                wall_wash: false,
                desk: true,
            })
        );
        assert_eq!(
            decode_base64("H2800", "qjYBAAAAAAAAAAAAAAAAAAAAAJ0="),
            GoveeBlePacket::NotifyZoneState(NotifyZoneState {
                ambient: true,
                wall_wash: false,
                desk: false,
            })
        );

        // The H16B0 takes the gradient write of the H2800
        for on in [true, false] {
            assert_eq!(
                Base64HexBytes::encode_for_sku("H16B0", &SetGradientToggle { on })
                    .unwrap()
                    .base64(),
                Base64HexBytes::encode_for_sku("H2800", &SetGradientToggle { on })
                    .unwrap()
                    .base64(),
            );
        }

        // Gradient write (`33 a3 <on>`) and status (`aa 05 15 <on> <kelvin>` / `aa a3 <on>`)
        let grad_on = Base64HexBytes::encode_for_sku("H2800", &SetGradientToggle { on: true })
            .unwrap()
            .0
             .0;
        assert_eq!(
            grad_on,
            vec![0x33, 0xa3, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x91]
        );
        // Captured H2800 gradient status with non-zero Kelvin bytes (0x0bb8 = 3000K)
        assert_eq!(
            decode_base64("H2800", "qgUVAQu4AAAAAAAAAAAAAAAAAAg="),
            GoveeBlePacket::NotifyGradientState(NotifyGradientState { on: true })
        );
        assert_eq!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x05, 0x15, 0x00]).decode_for_sku("H2800"),
            GoveeBlePacket::NotifyGradientState(NotifyGradientState { on: false })
        );
        assert_eq!(
            Base64HexBytes::with_bytes(vec![0xaa, 0xa3, 0x01]).decode_for_sku("H2800"),
            GoveeBlePacket::NotifyGradientState(NotifyGradientState { on: true })
        );
        assert_eq!(
            Base64HexBytes::with_bytes(vec![0xaa, 0xa3, 0x00]).decode_for_sku("H2800"),
            GoveeBlePacket::NotifyGradientState(NotifyGradientState { on: false })
        );
        // Reject invalid gradient flags, non-zero tail bytes, or truncated slices.
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x05, 0x15, 0x02]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x05, 0x15, 0x01, 0, 0, 1])
                .decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes(HexBytes(vec![0xaa, 0x05, 0x15, 0x01])).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));

        // H1270 must still resolve its 0x30 codec rather than H2800's 0x36 codec.
        assert_eq!(
            Base64HexBytes::encode_for_sku(
                "H1270",
                &SetElementToggle {
                    element: 0,
                    on: true,
                }
            )
            .unwrap()
            .base64(),
            vec!["MzAAAQAAAAAAAAAAAAAAAAAAAAI="]
        );
    }

    #[test]
    fn h2800_power_memory_and_ambient_calibration_packets_match_captures() {
        // Power-Off Memory write & captured status decode (mode 2 = stay off)
        let mem_write = Base64HexBytes::encode_for_sku("H2800", &SetPowerMemory { mode: 2 })
            .unwrap()
            .0
             .0;
        assert_eq!(
            mem_write,
            vec![0x33, 0x41, 0x02, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x72]
        );
        assert_eq!(
            decode_base64("H2800", "qkECAgAAAAAAAAAAAAAAAAAAAOs="),
            GoveeBlePacket::NotifyPowerMemory(NotifyPowerMemory { mode: 2 })
        );

        // Ambient Brightness Preference write & both captured status forms
        let pref_write = Base64HexBytes::encode_for_sku("H2800", &SetBrightnessPref { pref: 50 })
            .unwrap()
            .0
             .0;
        assert_eq!(
            pref_write,
            vec![0x33, 0x4b, 0x02, 0x32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x48]
        );
        assert_eq!(
            decode_base64("H2800", "qksBAQIBAAAAAAAAAAAAAAAAAOI="),
            GoveeBlePacket::NotifyBrightnessPref(NotifyBrightnessPref { pref: 1 })
        );
        assert_eq!(
            decode_base64("H2800", "qksCAQAAAAAAAAAAAAAAAAAAAOI="),
            GoveeBlePacket::NotifyBrightnessPref(NotifyBrightnessPref { pref: 1 })
        );
        // Reject wrong byte 3, out-of-range preference (0 or >100), non-zero tail, or truncated slice.
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x4b, 0x01, 0x00, 0x02, 50])
                .decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x4b, 0x02, 0]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x4b, 0x02, 101]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes(HexBytes(vec![0xaa, 0x4b, 0x02, 50])).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        // Unrelated `aa 4b 01 01 00 00` must remain Generic
        assert!(matches!(
            decode_base64("H2800", "qksBAQAAAAAAAAAAAAAAAAAAAOE="),
            GoveeBlePacket::Generic(_)
        ));

        // One-Tap Adjust trigger: 33 4b 03 01 ... 7a
        let onetap = Base64HexBytes::encode_for_sku("H2800", &TriggerOneTapAdjust {})
            .unwrap()
            .0
             .0;
        assert_eq!(
            onetap,
            vec![0x33, 0x4b, 0x03, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x7a]
        );
        assert_eq!(
            Base64HexBytes(HexBytes(onetap)).decode_for_sku("H2800"),
            GoveeBlePacket::TriggerOneTapAdjust(TriggerOneTapAdjust {})
        );
    }

    #[test]
    fn h2800_button_indicator_and_radar_packets_match_captures() {
        // Button Indicator write & captured IoT status (zero tail and scheduled tail)
        let led_on = Base64HexBytes::encode_for_sku(
            "H2800",
            &SetButtonIndicator(ButtonIndicatorConfig {
                on: true,
                tail: [0; 16],
            }),
        )
        .unwrap()
        .0
         .0;
        assert_eq!(
            led_on,
            vec![0x33, 0x48, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x7a]
        );
        assert_eq!(
            decode_base64("H2800", "qkgBAAAAAAAAAAAAAAAAAAAAAOM="),
            GoveeBlePacket::NotifyButtonIndicator(NotifyButtonIndicator(ButtonIndicatorConfig {
                on: true,
                tail: [0; 16],
            }))
        );
        // Second H2800 unit reports schedule bytes (`17 3b` = 23:59 at bytes 7..=8):
        // decoder must accept them and writes must preserve `tail` verbatim.
        let scheduled_tail = [0, 0, 0, 0, 0x17, 0x3b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let scheduled_on =
            Base64HexBytes::with_bytes(vec![0xaa, 0x48, 0x01, 0, 0, 0, 0, 0x17, 0x3b]);
        assert_eq!(
            scheduled_on.decode_for_sku("H2800"),
            GoveeBlePacket::NotifyButtonIndicator(NotifyButtonIndicator(ButtonIndicatorConfig {
                on: true,
                tail: scheduled_tail,
            }))
        );
        let scheduled_off =
            Base64HexBytes::with_bytes(vec![0xaa, 0x48, 0x00, 0, 0, 0, 0, 0x17, 0x3b]);
        assert_eq!(
            scheduled_off.decode_for_sku("H2800"),
            GoveeBlePacket::NotifyButtonIndicator(NotifyButtonIndicator(ButtonIndicatorConfig {
                on: false,
                tail: scheduled_tail,
            }))
        );
        let scheduled_write = Base64HexBytes::encode_for_sku(
            "H2800",
            &SetButtonIndicator(ButtonIndicatorConfig {
                on: false,
                tail: scheduled_tail,
            }),
        )
        .unwrap();
        assert_eq!(scheduled_write.0 .0[7..9], [0x17, 0x3b]);
        assert_eq!(
            scheduled_write.decode_for_sku("H2800"),
            GoveeBlePacket::SetButtonIndicator(SetButtonIndicator(ButtonIndicatorConfig {
                on: false,
                tail: scheduled_tail,
            }))
        );
        // The all-zero change ACK the lamp sends after every indicator change
        // is not a write that turns it off.
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0x33, 0x48, 0x00]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        // Invalid `on` flag (neither 0 nor 1) must remain Generic.
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x48, 0x02]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));

        // Captured H2800 radar config readbacks (enabled=1 and enabled=0, 30s delay, 80cm)
        let expected_on = H2800RadarConfig {
            enabled: true,
            start_hour: 0,
            start_minute: 0,
            duration_hours: 23,
            duration_minutes: 59,
            days_mask: 0xff,
            distance_code: H2800RadarConfig::DISTANCE_80CM,
            delay_seconds: 30,
            ..H2800RadarConfig::default()
        };
        assert_eq!(
            decode_base64("H2800", "qkcBAAAAAAABAAAXO/8AAh4AACI="),
            GoveeBlePacket::NotifyH2800RadarConfig(NotifyH2800RadarConfig(expected_on))
        );

        let expected_off = H2800RadarConfig {
            enabled: false,
            ..expected_on
        };
        assert_eq!(
            decode_base64("H2800", "qkcBAAAAAAAAAAAXO/8AAh4AACM="),
            GoveeBlePacket::NotifyH2800RadarConfig(NotifyH2800RadarConfig(expected_off))
        );

        // Live hardware frame from another H2800 unit with a non-zero opaque
        // byte 6 = 0x01, next-activation weekday byte 14 = 0x05 (Friday) and
        // days_mask = 0x00 must decode and preserve those bytes unchanged
        // across mutations.
        let unit2_bytes = vec![
            0xaa, 0x47, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x17, 0x3b, 0x00,
            0x05, 0x02, 0x78, 0x00, 0x00, 0xbf,
        ];
        let unit2_expected = H2800RadarConfig {
            reserved_head: [0x00, 0x00, 0x00, 0x01, 0x00],
            enabled: true,
            start_hour: 0,
            start_minute: 0,
            duration_hours: 23,
            duration_minutes: 59,
            days_mask: 0x00,
            next_weekday: 0x05,
            distance_code: H2800RadarConfig::DISTANCE_80CM,
            delay_seconds: 120,
            reserved_tail: 0x00,
        };
        assert_eq!(
            Base64HexBytes(HexBytes(unit2_bytes)).decode_for_sku("H2800"),
            GoveeBlePacket::NotifyH2800RadarConfig(NotifyH2800RadarConfig(unit2_expected))
        );
        let unit2_mutated = H2800RadarConfig {
            distance_code: H2800RadarConfig::DISTANCE_150CM,
            ..unit2_expected
        };
        let unit2_write =
            Base64HexBytes::encode_for_sku("H2800", &SetH2800RadarConfig(unit2_mutated)).unwrap();
        assert_eq!(unit2_write.0 .0[3..8], [0x00, 0x00, 0x00, 0x01, 0x00]);
        assert_eq!(unit2_write.0 .0[13..16], [0x00, 0x05, 0x03]);
        assert_eq!(
            unit2_write.decode_for_sku("H2800"),
            GoveeBlePacket::SetH2800RadarConfig(SetH2800RadarConfig(unit2_mutated))
        );

        // Encode 900s (0x0384 -> LE 0x84, 0x03) and 1.5m (code 3), then round-trip
        let custom = H2800RadarConfig {
            enabled: true,
            start_hour: 8,
            start_minute: 30,
            duration_hours: 10,
            duration_minutes: 15,
            days_mask: 0x9f,
            distance_code: H2800RadarConfig::DISTANCE_150CM,
            delay_seconds: 900,
            ..H2800RadarConfig::default()
        };
        let encoded =
            Base64HexBytes::encode_for_sku("H2800", &SetH2800RadarConfig(custom)).unwrap();
        assert_eq!(encoded.0 .0[0..3], [0x33, 0x47, 0x01]);
        assert_eq!(encoded.0 .0[15..18], [0x03, 0x84, 0x03]);
        assert_eq!(
            encoded.decode_for_sku("H2800"),
            GoveeBlePacket::SetH2800RadarConfig(SetH2800RadarConfig(custom))
        );

        // Sub-page 0 (`aa 47 00`), echoed ACK (`33 47 00`), invalid enabled flag,
        // and out-of-range schedule hours must remain Generic.
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x47, 0x00]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0x33, 0x47, 0x00]).decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x47, 0x01, 0, 0, 0, 0, 0, 2])
                .decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        assert!(matches!(
            Base64HexBytes::with_bytes(vec![0xaa, 0x47, 0x01, 0, 0, 0, 0, 0, 1, 25])
                .decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));

        // Settings change notifications map to their readback queries, while
        // `aa ...` readback replies never trigger another query (no loop).
        let radar_ack = [
            0xa3, 0x5e, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xfc,
        ];
        assert_eq!(
            settings_change_ack_readback_query(&radar_ack).map(|q| q.base64()),
            Some(query_h2800_radar_config().base64())
        );
        assert_eq!(
            settings_change_ack_readback_query(
                Base64HexBytes::with_bytes(vec![0x33, 0x47, 0x00]).as_bytes()
            )
            .map(|q| q.base64()),
            Some(query_h2800_radar_config().base64())
        );
        assert_eq!(
            settings_change_ack_readback_query(
                Base64HexBytes::with_bytes(vec![0x33, 0x48, 0x00]).as_bytes()
            )
            .map(|q| q.base64()),
            Some(query_button_indicator().base64())
        );
        assert_eq!(
            settings_change_ack_readback_query(
                Base64HexBytes::with_bytes(vec![0x33, 0x41, 0x00]).as_bytes()
            )
            .map(|q| q.base64()),
            Some(query_power_memory().base64())
        );
        assert_eq!(
            settings_change_ack_readback_query(
                Base64HexBytes::with_bytes(vec![0x33, 0x4b, 0x00]).as_bytes()
            )
            .map(|q| q.base64()),
            Some(query_brightness_pref().base64())
        );
        // Non-zero payloads, `aa ...` readbacks, and short frames must return None.
        assert!(settings_change_ack_readback_query(
            Base64HexBytes::with_bytes(vec![0x33, 0x48, 0x01]).as_bytes()
        )
        .is_none());
        assert!(
            settings_change_ack_readback_query(query_h2800_radar_config().as_bytes()).is_none()
        );
        assert!(settings_change_ack_readback_query(&[0xa3, 0x5e, 0x01]).is_none());
    }

    #[test]
    fn h2800_segment_colour_pages_decode() {
        let c = |brightness, r, g, b| SegmentColor {
            brightness,
            r,
            g,
            b,
        };
        // Captured from an H2800: position 0 at 30 %, the rest red at 100 %
        assert_eq!(
            decode_base64("H2800", "qqUBHv8AAGT/AABk/wAAZP8AAHQ="),
            GoveeBlePacket::NotifySegmentColors(NotifySegmentColors {
                page: 1,
                segments: [
                    c(30, 255, 0, 0),
                    c(100, 255, 0, 0),
                    c(100, 255, 0, 0),
                    c(100, 255, 0, 0)
                ],
            })
        );
        // Page 4: position 15 is blue
        let page4 = NotifySegmentColors {
            page: 4,
            segments: [
                c(100, 255, 0, 0),
                c(100, 255, 0, 0),
                c(100, 255, 0, 0),
                c(100, 0, 0, 255),
            ],
        };
        assert_eq!(
            decode_base64("H2800", "qqUEZP8AAGT/AABk/wAAZAAA/ws="),
            GoveeBlePacket::NotifySegmentColors(page4.clone())
        );
        assert_eq!(
            page4.positions().map(|(n, _)| n).collect::<Vec<_>>(),
            [12, 13, 14, 15]
        );
        // Page 5: position 16 and three unused slots
        let GoveeBlePacket::NotifySegmentColors(page5) =
            decode_base64("H2800", "qqUFZP8AAAAAAAAAAAAAAAAAAJE=")
        else {
            panic!("page 5 must decode");
        };
        assert_eq!(page5.positions().next(), Some((16, c(100, 255, 0, 0))));
    }

    #[test]
    fn bad_segment_colour_pages_stay_generic() {
        // Full frames with a valid checksum: only the page byte differs
        let page_frame = |page: u8| {
            let mut frame = vec![0xaa, 0xa5, page, 100, 255, 0, 0];
            frame.resize(19, 0);
            frame.push(calculate_checksum(&frame));
            Base64HexBytes(HexBytes(frame))
        };
        for page in [1u8, 5] {
            assert!(matches!(
                page_frame(page).decode_for_sku("H2800"),
                GoveeBlePacket::NotifySegmentColors(_)
            ));
        }
        for page in [0u8, 6, 0xff] {
            assert!(matches!(
                page_frame(page).decode_for_sku("H2800"),
                GoveeBlePacket::Generic(_)
            ));
        }
        // An H7026 has bulbs for eight pages
        assert!(matches!(
            page_frame(8).decode_for_sku("H7026"),
            GoveeBlePacket::NotifySegmentColors(_)
        ));
        assert!(matches!(
            page_frame(9).decode_for_sku("H7026"),
            GoveeBlePacket::Generic(_)
        ));
        // 19 bytes: no checksum byte
        assert!(matches!(
            Base64HexBytes(HexBytes(vec![
                0xaa, 0xa5, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
            ]))
            .decode_for_sku("H2800"),
            GoveeBlePacket::Generic(_)
        ));
        // Only the H2800 is known to use this layout
        assert!(matches!(
            decode_base64("H6061", "qqUBHv8AAGT/AABk/wAAZP8AAHQ="),
            GoveeBlePacket::Generic(_)
        ));
        // The captured page 1 with its checksum byte changed from 74 to 75
        assert!(matches!(
            decode_base64("H2800", "qqUBHv8AAGT/AABk/wAAZP8AAHU="),
            GoveeBlePacket::Generic(_)
        ));
        let page0 = NotifySegmentColors {
            page: 0,
            segments: [SegmentColor::default(); 4],
        };
        assert_eq!(page0.positions().count(), 0);
    }

    /// The H2800 frames checked on a real lamp are what the H706 group
    /// encoders build: positions 0-7 front, 8-15 wall, 16 desk.
    #[test]
    fn group_encoders_build_the_h2800_zone_frames() {
        let wall: Vec<u32> = (8..16).collect();
        let bytes = |frame: Base64HexBytes| frame.0 .0;
        assert_eq!(
            bytes(encode_group_rgb(&wall, 0x10, 0x20, 0x30).unwrap())[..16],
            [0x33, 0x05, 0x15, 0x01, 0x10, 0x20, 0x30, 0, 0, 0, 0, 0, 0x00, 0xff, 0x00, 0x00]
        );
        assert_eq!(
            bytes(encode_group_rgb(&wall, 0x10, 0x20, 0x30).unwrap()),
            bytes(encode_segment_rgb(SegmentRgbLayout::Rgbic, &wall, 0x10, 0x20, 0x30).unwrap())
        );
        assert_eq!(
            bytes(encode_group_brightness(&wall, 50).unwrap())[..8],
            [0x33, 0x05, 0x15, 0x02, 50, 0x00, 0xff, 0x00]
        );
        assert_eq!(
            bytes(encode_group_brightness(&[16], 20).unwrap())[..8],
            [0x33, 0x05, 0x15, 0x02, 20, 0x00, 0x00, 0x01]
        );
        assert_eq!(
            bytes(encode_group_white(&[16], 2700).unwrap())[..15],
            [0x33, 0x05, 0x15, 0x01, 0, 0, 0, 0x0a, 0x8c, 0xff, 0xa3, 0x41, 0x00, 0x00, 0x01]
        );
        assert_eq!(
            bytes(encode_group_white(&[16], 6500).unwrap())[7..15],
            [0x19, 0x64, 0xff, 0xf9, 0xfb, 0x00, 0x00, 0x01]
        );
    }

    /// The full 20 bytes of the `33 05 15` frames, pinned before the encoders
    /// were shared: the prefix, zero padding, then the XOR of the first 19.
    #[test]
    fn segment_and_group_frames_are_pinned() {
        fn full(prefix: &[u8]) -> Vec<u8> {
            let mut frame = prefix.to_vec();
            frame.resize(19, 0);
            let checksum = frame.iter().fold(0u8, |acc, b| acc ^ b);
            frame.push(checksum);
            frame
        }
        let bytes = |frame: anyhow::Result<Base64HexBytes>| frame.unwrap().0 .0;

        assert_eq!(
            bytes(encode_segment_rgb(
                SegmentRgbLayout::Rgbic,
                &[0, 9],
                0x12,
                0x34,
                0x56
            )),
            full(&[0x33, 0x05, 0x15, 0x01, 0x12, 0x34, 0x56, 0, 0, 0, 0, 0, 0x01, 0x02])
        );
        assert_eq!(
            bytes(encode_segment_brightness(&[1, 15], 37)),
            full(&[0x33, 0x05, 0x15, 0x02, 37, 0x02, 0x80])
        );
        assert_eq!(
            bytes(encode_segment_brightness(&[0], 250)),
            full(&[0x33, 0x05, 0x15, 0x02, 100, 0x01, 0x00])
        );
        assert_eq!(
            bytes(encode_group_rgb(&[0, 17], 1, 2, 3)),
            full(&[0x33, 0x05, 0x15, 0x01, 1, 2, 3, 0, 0, 0, 0, 0, 0x01, 0x00, 0x02, 0x00])
        );
        assert_eq!(
            bytes(encode_group_brightness(&[16], 20)),
            full(&[0x33, 0x05, 0x15, 0x02, 20, 0x00, 0x00, 0x01])
        );
        assert_eq!(
            bytes(encode_group_brightness(&[16], 150)),
            full(&[0x33, 0x05, 0x15, 0x02, 100, 0x00, 0x00, 0x01])
        );
        assert_eq!(
            bytes(encode_group_white(&[16], 2700)),
            full(&[
                0x33, 0x05, 0x15, 0x01, 0, 0, 0, 0x0a, 0x8c, 0xff, 0xa3, 0x41, 0x00, 0x00, 0x01
            ])
        );
        assert_eq!(
            bytes(encode_group_white(&[0, 5], 6500)),
            full(&[
                0x33, 0x05, 0x15, 0x01, 0, 0, 0, 0x19, 0x64, 0xff, 0xf9, 0xfb, 0x21, 0x00, 0x00
            ])
        );
    }

    /// Every fixture below is a verbatim frame from the 2026-09-01
    /// H7180 account-topic capture; nothing is
    /// synthesized. Comments give the burst context.
    mod rice_cooker {
        use super::*;

        fn decode(frame: &[u8; 20]) -> GoveeBlePacket {
            MGR.decode_for_sku("H7180", frame)
        }

        fn active(program: u8) -> GoveeBlePacket {
            GoveeBlePacket::NotifyRiceCookerActiveProgram(NotifyRiceCookerActiveProgram { program })
        }

        // 07:09:35 status burst: cooker idle.
        const IDLE: [u8; 20] = [
            0xAA, 0x05, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xAF,
        ];
        // 07:09:46 / 07:10:32 / 07:10:15: programs started from the app.
        const PROGRAM_1: [u8; 20] = [
            0xAA, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xAE,
        ];
        const PROGRAM_3: [u8; 20] = [
            0xAA, 0x05, 0x00, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xAC,
        ];
        const PROGRAM_4: [u8; 20] = [
            0xAA, 0x05, 0x00, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xAB,
        ];

        #[test]
        fn active_program_frames() {
            assert_eq!(decode(&IDLE), active(0));
            assert_eq!(decode(&PROGRAM_1), active(1));
            assert_eq!(decode(&PROGRAM_3), active(3));
            assert_eq!(decode(&PROGRAM_4), active(4));
        }

        #[test]
        fn program_phase_frames() {
            for (frame, program, phase) in [
                // idle, program 1 running, program 4, program 3
                (
                    [
                        0xAA, 0x19, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xB3,
                    ],
                    0,
                    0,
                ),
                (
                    [
                        0xAA, 0x19, 0x01, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xB0,
                    ],
                    1,
                    2,
                ),
                (
                    [
                        0xAA, 0x19, 0x04, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xB6,
                    ],
                    4,
                    1,
                ),
                (
                    [
                        0xAA, 0x19, 0x03, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xB1,
                    ],
                    3,
                    1,
                ),
            ] {
                assert_eq!(
                    decode(&frame),
                    GoveeBlePacket::NotifyRiceCookerProgramPhase(NotifyRiceCookerProgramPhase {
                        program,
                        phase
                    })
                );
            }
        }

        /// The set temperature moved 131.00°F -> 149.00°F -> 113.00°F
        /// (= 55/65/45°C) as it was changed in the Govee app.
        #[test]
        fn program_1_set_temperature_follows_the_app() {
            // 07:09:46: program 1 running, set temperature 131.00°F
            let f1: [u8; 20] = [
                0xAA, 0x05, 0x01, 0x00, 0x00, 0x00, 0x01, 0x33, 0x2C, 0x02, 0xD0, 0x01, 0x00, 0x2D,
                0x00, 0x00, 0x2D, 0x02, 0x00, 0x61,
            ];
            // 07:09:55: still 149.00°F, but the byte before the
            // temperature blipped 01 -> 00 (meaning unknown); the
            // temperature must still decode.
            let f2: [u8; 20] = [
                0xAA, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3A, 0x34, 0x02, 0xD0, 0x01, 0x00, 0x2D,
                0x00, 0x00, 0x2D, 0x02, 0x00, 0x71,
            ];
            // 07:10:06: program stopped; residual report with the
            // trailing fields zeroed keeps the last set temperature.
            let f3: [u8; 20] = [
                0xAA, 0x05, 0x01, 0x00, 0x00, 0x00, 0x01, 0x2C, 0x24, 0x02, 0xD0, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x75,
            ];
            for (frame, centi_f) in [(f1, 13100), (f2, 14900), (f3, 11300)] {
                match decode(&frame) {
                    GoveeBlePacket::NotifyRiceCookerProgramParams(p) => {
                        assert_eq!(p.program, 1);
                        assert_eq!(p.set_temperature_centi_fahrenheit(), Some(centi_f));
                    }
                    other => panic!("expected program params, got {other:?}"),
                }
            }
        }

        /// Programs 3 and 4 carry the same `01 <temp> 02 D0` block at
        /// their own offsets, preceded by program-specific bytes whose
        /// meaning is still unknown (0x46=70 for program 3, 0x03/0x78=120
        /// for program 4).
        #[test]
        fn program_3_and_4_set_temperatures() {
            // 07:10:32: program 3, set temperature 113.00°F (45°C)
            let p3: [u8; 20] = [
                0xAA, 0x05, 0x03, 0x00, 0x46, 0x00, 0x00, 0x01, 0x2C, 0x24, 0x02, 0xD0, 0x01, 0x00,
                0x00, 0x00, 0x00, 0x01, 0x00, 0x31,
            ];
            // 07:10:15: program 4, set temperature 131.00°F (55°C)
            let p4: [u8; 20] = [
                0xAA, 0x05, 0x04, 0x03, 0x00, 0x78, 0x00, 0x00, 0x01, 0x33, 0x2C, 0x02, 0xD0, 0x01,
                0x00, 0x00, 0x00, 0x00, 0x01, 0x1C,
            ];
            match decode(&p3) {
                GoveeBlePacket::NotifyRiceCookerProgramParams(p) => {
                    assert_eq!(p.program, 3);
                    assert_eq!(p.set_temperature_centi_fahrenheit(), Some(11300));
                }
                other => panic!("expected program params, got {other:?}"),
            }
            match decode(&p4) {
                GoveeBlePacket::NotifyRiceCookerProgramParams(p) => {
                    assert_eq!(p.program, 4);
                    assert_eq!(p.set_temperature_centi_fahrenheit(), Some(13100));
                }
                other => panic!("expected program params, got {other:?}"),
            }
        }

        /// Frames the capture did not explain stay Generic: the other
        /// status families, a corrupted frame, and the one `AB`-prefixed
        /// ptReal event (which also fails the XOR checksum by 0x02 —
        /// the AB dialect's checksum is an open question).
        #[test]
        fn unexplained_frames_stay_generic() {
            // status families 0x22/0x17 (07:09:35 burst)
            let keep_warm_store: [u8; 20] = [
                0xAA, 0x22, 0x00, 0x33, 0x2C, 0x02, 0xD0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x45,
            ];
            let family_17: [u8; 20] = [
                0xAA, 0x17, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xBD,
            ];
            // PROGRAM_3 with one bit flipped -> checksum no longer matches
            let mut corrupted = PROGRAM_3;
            corrupted[3] = 0x02;
            // 07:09:39 ptReal event frame
            let pt_real: [u8; 20] = [
                0xAB, 0x00, 0x01, 0x00, 0x03, 0x02, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0xAA,
            ];
            for frame in [keep_warm_store, family_17, corrupted, pt_real] {
                assert!(
                    matches!(decode(&frame), GoveeBlePacket::Generic(_)),
                    "{frame:02X?} must not decode"
                );
            }
        }

        /// Unknown program layouts must not fabricate a temperature, keep-warm
        /// duration or schedule.
        #[test]
        fn unknown_program_yields_no_temperature() {
            let p = NotifyRiceCookerProgramParams {
                program: 2,
                params: [0xFF; 16],
            };
            assert_eq!(p.set_temperature_centi_fahrenheit(), None);
            assert_eq!(p.keep_warm_duration_minutes(), None);
            assert_eq!(p.scheduled_finish_in_minutes(), None);
        }

        fn params_of(frame: &[u8; 20]) -> NotifyRiceCookerProgramParams {
            match decode(frame) {
                GoveeBlePacket::NotifyRiceCookerProgramParams(p) => p,
                other => panic!("expected program params, got {other:?}"),
            }
        }

        /// 720 minutes (12 h) sits right after the set temperature in every
        /// captured program block, at each program's own offset, and none of
        /// those runs had a delayed finish set.
        #[test]
        fn keep_warm_duration_follows_the_temperature_field() {
            // The 07:09:46 program 1, 07:10:32 program 3 and 07:10:15
            // program 4 blocks from the tests above.
            let p1 = params_of(&[
                0xAA, 0x05, 0x01, 0x00, 0x00, 0x00, 0x01, 0x33, 0x2C, 0x02, 0xD0, 0x01, 0x00, 0x2D,
                0x00, 0x00, 0x2D, 0x02, 0x00, 0x61,
            ]);
            let p3 = params_of(&[
                0xAA, 0x05, 0x03, 0x00, 0x46, 0x00, 0x00, 0x01, 0x2C, 0x24, 0x02, 0xD0, 0x01, 0x00,
                0x00, 0x00, 0x00, 0x01, 0x00, 0x31,
            ]);
            let p4 = params_of(&[
                0xAA, 0x05, 0x04, 0x03, 0x00, 0x78, 0x00, 0x00, 0x01, 0x33, 0x2C, 0x02, 0xD0, 0x01,
                0x00, 0x00, 0x00, 0x00, 0x01, 0x1C,
            ]);
            for p in [p1, p3, p4] {
                assert_eq!(p.keep_warm_duration_minutes(), Some(720));
                assert_eq!(p.scheduled_finish_in_minutes(), None);
            }
        }

        /// The delayed finish is the u16 three bytes before the set
        /// temperature. Built from the program 3 layout rather than a
        /// captured frame, so the offset and the 1..=1440 window are pinned.
        #[test]
        fn scheduled_finish_is_read_before_the_temperature_field() {
            let mut p = params_of(&[
                0xAA, 0x05, 0x03, 0x00, 0x46, 0x00, 0x00, 0x01, 0x2C, 0x24, 0x02, 0xD0, 0x01, 0x00,
                0x00, 0x00, 0x00, 0x01, 0x00, 0x31,
            ]);
            p.params[2] = 0x00;
            p.params[3] = 0xAD;
            assert_eq!(p.scheduled_finish_in_minutes(), Some(173));
            assert_eq!(p.set_temperature_centi_fahrenheit(), Some(11300));

            p.params[2] = 0x05;
            p.params[3] = 0xA1;
            assert_eq!(p.scheduled_finish_in_minutes(), None, "1441 is past a day");
        }

        #[test]
        fn program_names() {
            let names: Vec<String> = (0..=5u8).map(rice_cooker_program_name).collect();
            assert_eq!(
                names,
                ["Standby", "Rice", "Saute", "Steam", "Slow Cook", "DIY"]
            );
            assert_eq!(rice_cooker_program_name(9), "Program 9");
        }
    }
}
