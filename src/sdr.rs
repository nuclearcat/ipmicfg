//! CLI view of an SDR. Keep the wire fields that ipmi-rs 0.5 cannot expose
//! losslessly alongside its typed record (see BUGREPORT.md).
use ipmi_rs::storage::sdr::record::{
    InstancedSensor, Record, RecordContents, SensorId, SensorKey, SensorNumber,
};

pub struct Sdr {
    pub id: u16,
    pub contents: RecordContents,
    pub name: String,
    wire: Vec<u8>,
}

impl Sdr {
    pub fn parse(wire: Vec<u8>) -> Result<Self, String> {
        let [_, _, _, kind, _, body @ ..] = wire.as_slice() else {
            return Err("short SDR header".into());
        };
        // Zero-based offsets from the start of the body (IPMI tables 43-1
        // through 43-3 and 43-6 through 43-8). The ID type/length byte is
        // mandatory even if there are no characters.
        let id_offset = match kind {
            1 => Some(42),
            2 => Some(26),
            3 => Some(11),
            0x10..=0x12 => Some(10),
            _ => None,
        };
        let chars = match id_offset {
            Some(offset) => usize::from(body.get(offset).ok_or("short SDR body")? & 0x1f),
            None => 0,
        };
        if matches!(kind, 2 | 3) {
            let flags = body[if *kind == 2 { 18 } else { 7 }];
            if flags & 0x20 != 0 {
                return Err("reserved SDR instance modifier".into());
            }
            if u16::from(body[2]) + u16::from(flags & 0xf) > 255 {
                return Err("shared sensor numbers exceed 0xFE".into());
            }
        }
        let record = Record::parse(&wire).map_err(|e| format!("{e:?}"))?;
        // SDR lengths count characters, whereas FRU lengths count bytes.
        let name = match record.id() {
            Some(SensorId::Ascii6BPacked(bytes)) => crate::fru::decode_6bit_ascii(bytes)
                .chars()
                .take(chars)
                .collect(),
            Some(SensorId::BCDPlus(bytes)) => bytes
                .iter()
                .flat_map(|b| [b >> 4, b & 0xf])
                .take(chars)
                .map(|n| char::from(b"0123456789 -.:,_"[usize::from(n)]))
                .collect(),
            Some(id) => id.to_string(),
            None => String::new(),
        };
        Ok(Self {
            id: record.header.id.value(),
            contents: record.contents,
            name,
            wire,
        })
    }

    /// Record data starting at byte 6 of the SDR.
    pub fn body(&self) -> &[u8] {
        &self.wire[5..]
    }

    pub fn instance_count(&self) -> u8 {
        match &self.contents {
            RecordContents::FullSensor(_) => 1,
            RecordContents::CompactSensor(s) => s.record_sharing.share_count.max(1),
            RecordContents::EventOnlySensor(s) => s.record_sharing.share_count.max(1),
            _ => 0,
        }
    }

    /// Shared records describe sequential sensor numbers. Event-only instances
    /// contribute names to the SEL but are never polled.
    pub fn instances(&self) -> impl Iterator<Item = (SensorKey, String)> + '_ {
        let body = self.body();
        let (key, flags, offset) = match &self.contents {
            RecordContents::FullSensor(s) => (Some(*s.key_data()), 0, 0),
            RecordContents::CompactSensor(s) => (Some(*s.key_data()), body[18], body[19]),
            RecordContents::EventOnlySensor(s) => (Some(s.key), body[7], body[8]),
            _ => (None, 0, 0),
        };
        let count = self.instance_count();
        (0..count).filter_map(move |i| {
            let mut key = key?;
            key.sensor_number =
                SensorNumber::new(key.sensor_number.get().checked_add(i)?.try_into().ok()?);
            let mut name = self.name.clone();
            if count > 1 {
                let n = (offset & 0x7f) + i;
                if flags & 0x10 == 0 {
                    name.push_str(&n.to_string());
                } else {
                    // 0..25 = A..Z, 26 = AA. The maximum offset plus index is 141.
                    if n >= 26 {
                        name.push(char::from(b'A' + n / 26 - 1));
                    }
                    name.push(char::from(b'A' + n % 26));
                }
            }
            Some((key, name))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(number: u8, flags: u8, offset: u8, id: &[u8]) -> Result<Sdr, String> {
        let mut bytes = vec![
            1,
            0,
            0x51,
            3,
            11 + id.len() as u8,
            0x22,
            0x32,
            number,
            10,
            1,
            8,
            0x6f,
            flags,
            offset,
            0,
            0,
        ];
        bytes.extend_from_slice(id);
        Sdr::parse(bytes)
    }

    #[test]
    fn shares_numeric_and_alphabetic_names_preserving_address() {
        let rec = event(10, 3, 0xc0, &[0xc3, b'P', b'S', b'U']).unwrap();
        let values = rec
            .instances()
            .map(|(key, name)| {
                assert_eq!(u8::from(key.owner_id), 0x22);
                assert_eq!(key.owner_channel.value(), 3);
                assert_eq!(key.owner_lun.value(), 2);
                (key.sensor_number.get(), name)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [
                (10, "PSU64".into()),
                (11, "PSU65".into()),
                (12, "PSU66".into())
            ]
        );
        let rec = event(10, 0x13, 25, &[0xc2, b'P', b' ']).unwrap();
        assert_eq!(
            rec.instances().map(|(_, s)| s).collect::<Vec<_>>(),
            ["P Z", "P AA", "P AB"]
        );
        assert!(event(254, 2, 0, &[0]).is_err());
    }

    #[test]
    fn packed_ids_are_bounded_by_character_count() {
        assert_eq!(
            event(1, 0, 0, &[0x84, 0x29, 0xdc, 0xa6]).unwrap().name,
            "IPMI"
        );
        assert_eq!(
            event(1, 0, 0, &[0x83, 0x29, 0xdc, 0xa6]).unwrap().name,
            "IPM"
        );
        assert_eq!(event(1, 0, 0, &[0x43, 0xde, 0xf0]).unwrap().name, ":,_");
    }
}
