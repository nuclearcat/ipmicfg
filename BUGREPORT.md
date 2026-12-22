# ipmi-rs record decoding and IPMB destination handling

Tested with **ipmi-rs and ipmi-rs-core 0.5.0** at [`f98e5f0b01306be1159fd792fbc2c96ca3a059e7`](https://github.com/datdenkikniet/ipmi-rs/commit/f98e5f0b01306be1159fd792fbc2c96ca3a059e7), the revision in the ipmicfg lockfile. Rust 1.100.1, x86_64 Linux, default features including `ipmi-rs-core/time`.

Inline byte sequences use hexadecimal. Numeric results and raw values without a code span use decimal.

The [standalone example](#standalone-reproduction) reproduces the record decoding results below using the public API. It needs no BMC or ipmicfg code. The [transport observations](#transport-observations) come from source review only. All IPMI references use the second-generation IPMI 2.0 specification, revision 1.1 with errata 7.

## Full sensor records can report incorrect measurements

[FullSensorRecord::parse](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/full_sensor_record.rs#L72-L103) and [convert](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/full_sensor_record.rs#L220-L238) affect readings and thresholds. The example sets B and both exponents to zero. Unless specified, M is 1 and the raw input is unsigned.

| Input | Expected | Observed |
| --- | --- | --- |
| M bytes `FF C0`, raw 3 | M = −1, −3 °C | M = −513, −1539 °C |
| One’s complement, raw `03` | 3 °C | −4 °C |
| One’s complement, raw `FC` | −3 °C | 3 °C |
| Linearization `08`, raw 3 | Square, 9 °C | `Sqr`, 3 °C |
| Linearization `09`, raw 3 | Cube, 27 °C | `Sqrt`, 3 °C |
| Linearization `0A`, raw 9 | Square root, 3 °C | `Cube`, 9 °C |
| Linearization `0B`, raw 8 | Cube root, 2 °C | `Sqrt`, 8 °C |
| Linearization `70`, raw 3 with no valid nominal reading | Needs reading-specific factors | `Unknown(112)`, 3 °C |
| Unit bytes `20 01 00`, raw 3 | 3 °C/min | 3 °C |
| Unit bytes `02 06 25`, raw 3 | 3 W/L | 3 W |
| Accuracy bytes `01 10` in SDR bytes 28–29 | 65 | 257 |

Suggested regression checks follow [table 43-1](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=556) and [§§36.1–36.3](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=512).

- Keep both high bits before sign-extending M. The current `& 0x1` discards bit 9. All 1,024 signed 10-bit coefficients can be tested with raw 3. Combine the six low accuracy bits with the upper nibble of the next byte shifted into bits 9–6.
- For one’s complement, keep nonnegative values unchanged and negate the magnitude of the complemented byte for negative inputs. Both zero encodings should evaluate to zero.
- Correct the [linearization mapping](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/mod.rs#L548-L566) and apply the function after scaling. For `70h`, expose the need for [Get Sensor Reading Factors](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=484) when nominal factors do not apply. A conversion API that accepts the returned factors would let callers handle I/O separately.
- Include the rate and modifier in [Value::display](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/mod.rs#L36-L45). A caller distinguishing watts from watt-hours needs both units.

## FRU device locator chooses the device type from the ID

For a type `11h` SDR, [table 43-7](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=571) places the logical flag in **byte 8, bit 7**. The [parser](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/fru_device_locator.rs#L59-L73) uses byte 7 bit 7, then selects physical when that bit is set. This can send inventory clients to a different device.

| SDR bytes 7–8 | Expected | Observed |
| --- | --- | --- |
| `81 80` | Logical ID 129 | Physical address 64 |
| `50 00` | Physical 7-bit address 40 | Logical ID 80 |

Use `record_data[2] & 0x80 != 0` for logical. Keep all eight bits of `record_data[1]` for a logical ID and shift it right by one for a physical address. Re-exporting `FruDevice` or adding typed accessors would let clients distinguish these cases without inspecting the wire bytes.

## Shared SDR fields and packed names

The type `03h` example has sharing bytes `43 40` and ID bytes `84 29 DC A6`. Expected direction **Input**, share count **3**, modifier offset **64**, ID **IPMI**. The example prints `UnspecifiedNotApplicable offset=0 id=[29, DC, A6]`. The share count itself is correct.

The type `02h` example uses sharing bytes `83 45` and a four-character BCD Plus name. It should give **Output**, offset **69** and ID **1122**. It gives `UnspecifiedNotApplicable offset=5 id=[11, 22]`.

- Both [compact](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/compact_sensor_record.rs#L47-L65) and [event-only](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/event_only_sensor_record.rs#L70-L88) parsers mask direction with `0x0C` before shifting by six and retain only six offset bits. Use bits 7–6 for direction and bits 6–0 for offset, per [table 43-2](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=562) and [table 43-3](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=565).
- [SensorId](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/record/mod.rs#L611-L654) displays byte arrays for packed 6-bit ASCII and BCD Plus. Preserve the character count from [§43.15](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=582) when decoding these encodings. For instance, a count of three instead of four for the same three packed bytes should produce `IPM`.

## SEL event data selectors are reversed

[EventData::parse](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/sdr/event_data.rs#L112-L125) reads the selector for byte 2 from bits 5–4 and the selector for byte 3 from bits 7–6. [Table 29-6](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=434) assigns bits 7–6 to byte 2 and 5–4 to byte 3.

For `C2 13 FF` the offset is 2, byte 2 is sensor-specific `13h` and byte 3 is unspecified. Both data fields currently decode as `Unspecified`. Test different selectors in each position. A test with equal selectors will pass in both orders.

## SEL timestamps can become misleading calendar dates

With the default `time` feature, [Timestamp::fmt](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs-core/src/storage/mod.rs#L8-L28) formats nonzero values as UTC. [§37.1](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=518) defines two special ranges and a controller-local clock.

| Input | Expected | Observed |
| --- | --- | --- |
| `00000000` | Relative 0 s | `Unknown` |
| `00000011` | Relative 17 s | `1970-01-01T00:00:17Z` |
| `20000000` | Relative 536870912 s | `1987-01-05T18:48:32Z` |
| `FFFFFFFF` | Invalid or unspecified | `2106-02-07T06:28:15Z` |

Please expose the original seconds or a classification with relative, local and unspecified variants. UTC rendering of local values needs a known [SEL UTC offset](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=457). Clients also need to exclude undated records from calendar filters.

## Transport observations

These paths were inspected at the pinned revision. Neither a LAN session nor a kernel device was used for this report.

- **Explicit IPMB destinations.** [IPMI 1.5 over RMCP](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/rmcp/v1_5/mod.rs#L187) and [IPMI 2.0 over RMCP+](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/rmcp/v2_0/mod.rs#L420-L434) both use [next_ipmb_message](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/rmcp/internal.rs#L258-L295). It reads the request LUN and gets the responder from [IpmbState](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/rmcp/internal.rs#L21-L35), which defaults to `20h`. I found no handling of the requested address and channel there. For a sensor read at `22h` on channel 1, please support [bridging](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=91) or return an explicit unsupported-destination error before sending. A primary BMC with the same sensor number can otherwise supply a plausible reading. [File::send](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/file.rs#L258-L268) also maps a matching local address to the system interface regardless of channel. A regression test should distinguish identical addresses on different channels.
- **Session API clarification.** [Activation](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/rmcp/internal.rs#L166-L196) and [RAKP](https://github.com/datdenkikniet/ipmi-rs/blob/f98e5f0b01306be1159fd792fbc2c96ca3a059e7/ipmi-rs/src/rmcp/v2_0/mod.rs#L310-L321) request an Administrator maximum. [§22.18](https://www.intel.com/content/dam/www/public/us/en/documents/specification-updates/ipmi-intelligent-platform-mgt-interface-spec-2nd-gen-v2-0-spec-update.pdf#page=323) distinguishes this maximum from the initial active privilege. Please document who selects the active level and consider exposing a configurable maximum and typed Set Session Privilege Level command. This is an API request. The client can already select and verify a permitted level after authentication.

## Standalone reproduction

Create a temporary Rust project with the following two files. Run `cargo run --quiet` in its root. With the dependencies cached, `cargo run --offline --quiet` produces the same results.

**Cargo.toml**

```toml
[package]
name = "ipmi-records-repro"
version = "0.1.0"
edition = "2021"

[dependencies]
ipmi-rs = { git = "https://github.com/datdenkikniet/ipmi-rs.git", rev = "f98e5f0b01306be1159fd792fbc2c96ca3a059e7" }
```

**src/main.rs**

```rust
use ipmi_rs::storage::{
    sdr::{
        record::{Record, RecordContents},
        EventData,
    },
    Timestamp,
};

fn record(kind: u8, body: &[u8]) -> Record {
    let mut bytes = vec![1, 0, 0x51, kind, body.len() as u8];
    bytes.extend_from_slice(body);
    Record::parse(&bytes).unwrap()
}

fn main() {
    // (units, linearization, multiplier bytes, raw reading)
    for (units, func, m, raw) in [
        ([0, 1, 0], 0, [0xff, 0xc0], 3),
        ([0x40, 1, 0], 0, [1, 0], 3),
        ([0x40, 1, 0], 0, [1, 0], 0xfc),
        ([0, 1, 0], 8, [1, 0], 3),
        ([0, 1, 0], 9, [1, 0], 3),
        ([0, 1, 0], 10, [1, 0], 9),
        ([0, 1, 0], 11, [1, 0], 8),
        ([0, 1, 0], 0x70, [1, 0], 3),
        ([0x20, 1, 0], 0, [1, 0], 3),
        ([2, 6, 37], 0, [1, 0], 3),
    ] {
        let mut b = [0; 43];
        b[..9].copy_from_slice(&[0x20, 0, 10, 7, 1, 0x67, 0x68, 1, 1]);
        b[15..18].copy_from_slice(&units);
        b[18] = func;
        b[19..21].copy_from_slice(&m);
        b[22] = 1; // accuracy bits 5:0
        b[23] = 0x10; // accuracy bits 9:6
        let r = record(1, &b);
        let f = r.contents.full_sensor().unwrap();
        println!(
            "M={} accuracy={} {:?} raw={raw} -> {:?}",
            f.m,
            f.accuracy,
            f.linearization,
            f.display_reading(raw)
        );
    }

    for (id, flags, ty) in [(0x81, 0x80, 0x10), (0x50, 0, 0x0a)] {
        let r = record(0x11, &[0x20, id, flags, 0, 0, ty, 0, 10, 1, 0, 0]);
        if let RecordContents::FruDeviceLocator(f) = r.contents {
            println!("{:?}", f.record_key.fru_device);
        }
    }

    let r = record(
        3,
        &[
            0x20, 0, 10, 10, 1, 8, 0x6f, 0x43, 0x40, 0, 0, 0x84, 0x29, 0xdc, 0xa6,
        ],
    );
    let e = r.contents.event_only().unwrap();
    println!(
        "{:?} offset={} id={}",
        e.direction,
        e.record_sharing.modifier_offset,
        r.id().unwrap()
    );
    let mut b = [0; 29];
    b[..9].copy_from_slice(&[0x20, 0, 10, 10, 1, 0x67, 0, 8, 0x6f]);
    b[15] = 0xc0;
    b[18..20].copy_from_slice(&[0x83, 0x45]);
    b[26..].copy_from_slice(&[0x44, 0x11, 0x22]);
    let r = record(2, &b);
    let c = r.contents.compact_sensor().unwrap();
    println!(
        "{:?} offset={} id={}",
        c.direction,
        c.record_sharing.modifier_offset,
        r.id().unwrap()
    );
    println!("{:?}", EventData::parse(&[0xc2, 0x13, 0xff]));
    for seconds in [0, 17, 0x2000_0000, u32::MAX] {
        println!("{seconds:08X} -> {}", Timestamp::from(seconds));
    }
}
```
