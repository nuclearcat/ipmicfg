use super::*;
use crate::cli::BiosProfile;
use crate::cmd::dell::{Change, Group};

const ID: &[u8] = &[0x11, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0x20, 0];
const CAPABILITY: &[u8] = &[0, 1, 0, 0, 0, 1];
const READ: Operation = Operation::Get(Group::Thermal);
const WRITE: Operation = Operation::Set(Change::Bios(BiosProfile::Performance));

fn setting() -> Operation {
    Operation::Set(Change::BiosSetting(
        crate::cli::bios::DELL.edit("hyper-threading=off").unwrap(),
    ))
}

#[test]
fn non_dell_unknown_generation_or_disabled_racadm_never_submit_an_operation() {
    for op in [READ, WRITE, setting(), Operation::QueueBios] {
        assert!(execute(0x157, op, &mut |_, _, _| panic!(), || panic!()).is_err());
        let mut wrong_gen = ID.to_vec();
        wrong_gen[10] = 0x10;
        for (id, cap) in [
            (&ID[..10], CAPABILITY),
            (&wrong_gen, CAPABILITY),
            (ID, &[0, 1, 0]),
            (ID, &[0, 1, 1, 0, 0, 1]),
            (ID, &[1, 1, 0, 0, 0, 1]),
        ] {
            let res = execute(
                DELL_IANA,
                op,
                &mut |netfn, cmd, data| match (netfn, cmd, data) {
                    (6, 0x59, [0, 0xdd, 2, 0]) => Ok(id.to_vec()),
                    (0x30, 0xd2, [3, 2]) => Ok(cap.to_vec()),
                    _ => panic!("submitted an operation without a verified controller"),
                },
                || panic!(),
            );
            assert!(res.is_err());
        }
    }
}

// Synthetic OpenIPMI peer. Record requests independently of the production
// decoder so regressions in byte order, offsets or session IDs are visible.
fn replay(
    op: Operation,
    output: &[u8],
    mut alter: impl FnMut(&[u8], &mut Vec<u8>),
) -> Result<Vec<u8>, String> {
    let mut sent = Vec::new();
    let mut next_offset = 0;
    let mut polls = 0;
    let mut pauses = 0;
    let mut finished = false;
    let result = execute(
        DELL_IANA,
        op,
        &mut |netfn, cmd, data| {
            if netfn == 6 {
                assert_eq!((cmd, data), (0x59, &[0, 0xdd, 2, 0][..]));
                return Ok(ID.to_vec());
            }
            assert_eq!((netfn, cmd), (0x30, 0xd2));
            let mut reply = match data {
                [3, 2] => CAPABILITY.to_vec(),
                [0, size, 0, 0, 0, 0] => {
                    assert_eq!(usize::from(*size), op.command().len());
                    vec![0, *size, 0, 0, 0, 17]
                }
                [0, size, 0, offset, 0, 17, payload @ ..] => {
                    assert_eq!(sent.len(), *offset as usize);
                    assert_eq!(payload.len(), *size as usize);
                    assert_eq!(payload.len(), (op.command().len() - sent.len()).min(32));
                    sent.extend_from_slice(payload);
                    data[..6].to_vec()
                }
                [1, 0, 0, 0, 0, 17] => {
                    assert_eq!(sent, op.command().as_bytes());
                    polls += 1;
                    if polls == 1 {
                        vec![0x7e, 0, 0, 0, 0, 17]
                    } else {
                        let [lo, hi] = (output.len() as u16).to_le_bytes();
                        vec![0, lo, hi, 0, 0, 17]
                    }
                }
                [1, size, 0, lo, hi, 17] => {
                    let offset = usize::from(u16::from_le_bytes([*lo, *hi]));
                    assert_eq!(offset, next_offset);
                    assert!((1..=30).contains(size));
                    let end = offset + usize::from(*size);
                    next_offset = if offset == 0 { 29 } else { end };
                    let mut frame = vec![0, *size, 0, *lo, *hi, 17];
                    frame.extend_from_slice(&output[offset..end]);
                    frame
                }
                [5] => {
                    finished = true;
                    vec![0, 0]
                }
                _ => panic!("unexpected frame {data:02x?}"),
            };
            alter(data, &mut reply);
            Ok(reply)
        },
        || pauses += 1,
    );
    if result.is_ok() {
        assert!(finished);
        assert_eq!(pauses, 1);
    }
    result
}

#[test]
fn framed_operations_reassemble_overlapping_chunks_and_multi_byte_offsets() {
    for total in [1, 29, 30, 31, 32, 59, 60, 61, 300, MAX_BYTES] {
        let mut output: Vec<_> = (0..total).map(|n| (n % 251) as u8).collect();
        output[total - 1] = 0;
        for op in [
            READ,
            WRITE,
            setting(),
            Operation::Get(Group::Processor),
            Operation::Get(Group::Power),
            Operation::QueueBios,
        ] {
            let bytes = replay(op, &output, |_, _| {}).unwrap();
            assert_eq!(bytes, output[..if total > 30 { total - 1 } else { total }]);
        }
    }
}

#[test]
fn malformed_acknowledgements_sessions_chunks_and_exit_status_fail_closed() {
    let output = [1; 64];
    for bad in 0..10 {
        let result = replay(READ, &output, |request, reply| match (bad, request) {
            (0, [0, _, 0, 0, 0, 0]) => reply[5] = 0,
            (1, [0, _, 0, _, 0, 17, ..]) => reply[3] ^= 1,
            (2, [1, 0, ..]) => reply[5] ^= 1,
            (3, [1, 0, ..]) => reply.clear(),
            (4, [1, 30, ..]) => reply.truncate(5),
            (5, [1, 30, ..]) => reply[5] ^= 1,
            (6, [1, 30, ..]) => reply[3] ^= 1,
            (7, [1, 30, 0, 29, ..]) => reply[6] ^= 1,
            (8, [5]) => reply[1] = 1,
            (9, [5]) => reply.clear(),
            _ => {}
        });
        assert!(result.is_err(), "case {bad}");
    }
}

#[test]
fn excess_lengths_and_pending_polls_are_bounded() {
    for size in [0, MAX_BYTES + 1] {
        let err = replay(READ, &vec![0; size], |_, _| {}).unwrap_err();
        assert!(err.contains("size"));
    }
    let mut polls = 0;
    let err = replay(READ, &[0], |request, reply| {
        if request == [1, 0, 0, 0, 0, 17] {
            polls += 1;
            *reply = vec![0x7e, 0, 0, 0, 0, 17];
        }
    })
    .unwrap_err();
    assert_eq!(polls, MAX_POLLS);
    assert!(err.contains("timed out"));
}
