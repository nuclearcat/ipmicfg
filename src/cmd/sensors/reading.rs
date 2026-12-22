//! IPMI §§35.5 and 36. The same six factor bytes occur in the full SDR
//! and in Get Sensor Reading Factors replies. Use one conversion for measured
//! values and thresholds, including the original linearization code.
use ipmi_rs::storage::sdr::record::{
    DataFormat, ModifierUnit, RateUnit, SensorUnits, WithSensorRecordCommon,
};

use crate::conn::Conn;
use crate::sdr::Sdr;

const GET_READING_FACTORS: u8 = 0x23;

pub(super) fn display(conn: &mut Conn, record: &Sdr, raw: u8) -> String {
    let fallback = || format!("raw 0x{raw:02X}");
    let Some(full) = record.contents.full_sensor() else {
        return fallback();
    };
    let Some(format) = full.analog_data_format else {
        return fallback();
    };
    let body = record.body();
    let function = body[18] & 0x7f;
    let value = if function == 0x70 {
        // Per-reading factors are valid only for this input. Never reuse
        // the nominal factors after an unsupported or failed request.
        let Ok(reply) =
            super::send_sensor_raw(conn, &full.common().key, GET_READING_FACTORS, &[raw])
        else {
            return fallback();
        };
        if reply.cc() != 0 {
            return fallback();
        }
        reply
            .data()
            .get(1..)
            .and_then(|f| convert(raw, format, 0, f))
    } else {
        convert(raw, format, function, &body[19..25])
    };
    value.map_or_else(fallback, |v| with_units(v, full.common().sensor_units))
}

fn signed_10(low: u8, high: u8) -> i16 {
    // The upper two bits are in bits 7:6, so a signed right shift also
    // extends the sign of the 10-bit coefficient.
    i16::from_le_bytes([low, ((high as i8) >> 6) as u8])
}

fn convert(raw: u8, format: DataFormat, function: u8, factors: &[u8]) -> Option<f64> {
    let &[ml, mh, bl, bh, _, exponents, ..] = factors else {
        return None;
    };
    let x = match format {
        DataFormat::Unsigned => f64::from(raw),
        DataFormat::OnesComplement if raw & 0x80 != 0 => -f64::from(!raw),
        DataFormat::OnesComplement => f64::from(raw),
        DataFormat::TwosComplement => f64::from(raw as i8),
    };
    let m = f64::from(signed_10(ml, mh));
    let b = f64::from(signed_10(bl, bh));
    let k1 = i32::from(((exponents << 4) as i8) >> 4);
    let k2 = i32::from((exponents as i8) >> 4);
    let v = (m * x + b * 10f64.powi(k1)) * 10f64.powi(k2);
    let result = match function {
        0 => v,
        1 => v.ln(),
        2 => v.log10(),
        3 => v.log2(),
        4 => v.exp(),
        5 => 10f64.powf(v),
        6 => v.exp2(),
        7 => v.recip(),
        8 => v * v,
        9 => v * v * v,
        10 => v.sqrt(),
        11 => v.cbrt(),
        _ => return None,
    };
    result.is_finite().then_some(result)
}

fn with_units(value: f64, units: SensorUnits) -> String {
    let mut text = if units.is_percentage {
        format!("{value:.2} %")
    } else {
        units.base_unit.display(true, value)
    };
    if let Some(modifier) = units.modifier {
        let (op, unit) = match modifier {
            ModifierUnit::BasUnitDivByModifier(unit) => ('/', unit),
            ModifierUnit::BaseUnitMulByModifier(unit) => ('·', unit),
        };
        // Unit exposes display(value) but no public symbol accessor.
        let label = unit.display(true, 1.0);
        text.push(op);
        text.push_str(label.strip_prefix("1.00 ").unwrap_or(&label));
    }
    if let Some(rate) = units.rate {
        text.push_str(match rate {
            RateUnit::Microsecond => "/µs",
            RateUnit::Millisecond => "/ms",
            RateUnit::Second => "/s",
            RateUnit::Minute => "/min",
            RateUnit::Hour => "/h",
            RateUnit::Day => "/d",
        });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conn::mock;

    #[test]
    fn all_signed_coefficients_keep_both_high_bits() {
        for n in -512i16..512 {
            let [lo, hi] = n.to_le_bytes();
            assert_eq!(signed_10(lo, (hi << 6) | 0x3f), n);
        }
    }

    #[test]
    fn signed_formats_exponents_and_functions() {
        use DataFormat::*;
        let identity = [1, 0, 0, 0, 0, 0];
        assert_eq!(convert(3, Unsigned, 0, &[255, 192, 0, 0, 0, 0]), Some(-3.0));
        for x in 0..=255 {
            let expected = if x < 128 {
                f64::from(x)
            } else {
                f64::from(x) - 255.0
            };
            assert_eq!(convert(x, OnesComplement, 0, &identity), Some(expected));
            assert_eq!(
                convert(x, TwosComplement, 0, &identity),
                Some(f64::from(x as i8))
            );
        }
        assert_eq!(
            convert(10, Unsigned, 0, &[2, 0, 255, 192, 0, 0xf1]),
            Some(1.0)
        );
        assert_eq!(convert(2, Unsigned, 8, &[1, 0, 10, 0, 0, 0x0f]), Some(9.0));
        assert_eq!(convert(3, Unsigned, 9, &identity), Some(27.0));
        assert_eq!(convert(9, Unsigned, 10, &identity), Some(3.0));
        assert_eq!(convert(0xf8, TwosComplement, 11, &identity), Some(-2.0));
        for code in [1, 2, 3, 7, 0x71] {
            assert_eq!(convert(0, Unsigned, code, &identity), None);
        }
    }

    #[test]
    fn renders_compound_units() {
        assert_eq!(
            with_units(3.0, SensorUnits::from(0x20, 1, 0)),
            "3.00 °C/min"
        );
        assert_eq!(with_units(3.0, SensorUnits::from(0x02, 6, 37)), "3.00 W/l");
        assert_eq!(with_units(3.0, SensorUnits::from(0x04, 6, 24)), "3.00 W·h");
        assert_eq!(with_units(3.0, SensorUnits::from(1, 0, 0)), "3.00 %");
    }

    #[test]
    fn uses_factors_for_the_specific_raw_value_or_shows_raw() {
        let mut bytes = vec![1, 0, 0x51, 1, 43, 0x20, 0, 10, 7, 1, 0x67, 0x68, 1, 1];
        bytes.resize(48, 0);
        bytes[21] = 1;
        bytes[23] = 0x70;
        bytes[24] = 1;
        let rec = Sdr::parse(bytes).unwrap();
        mock::run(
            &[
                (&[4, 0x23, 10, 3], &[0, 4, 2, 0, 0, 0, 0, 0]),
                (&[4, 0x23, 10, 4], &[0, 5, 2, 0]),
                (&[4, 0x23, 10, 5], &[0xc1]),
            ],
            |conn| {
                assert_eq!(display(conn, &rec, 3), "6.00 °C");
                assert_eq!(display(conn, &rec, 4), "raw 0x04");
                assert_eq!(display(conn, &rec, 5), "raw 0x05");
            },
        );
    }
}
