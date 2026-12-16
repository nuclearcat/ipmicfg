//! Local iDRAC8 RACADM over the IPMI system interface. Framing checked
//! against OpenManage 9.5 idracadm7 and PowerEdge R730xd firmware 2.40.
//! Only typed operations can enter the transport. Never interpolate user
//! arguments, filenames, or text supplied by the controller.
use super::Operation;
use crate::cmd::DELL_IANA;

const NETFN: u8 = 0x30;
const COMMAND: u8 = 0xd2;
const PENDING: u8 = 0x7e;
const MAX_BYTES: usize = 8192;
const MAX_POLLS: usize = 120;
const HEADER: usize = 6;
const REQUEST_CHUNK: usize = 32;
const RESPONSE_CHUNK: usize = 30;

type Exchange<'a> = dyn FnMut(u8, u8, &[u8]) -> Result<Vec<u8>, String> + 'a;

impl Operation {
    pub(super) fn command(self) -> String {
        match self {
            Self::Get(group) => format!("racadm get {}", group.name()),
            Self::Set(profile) => format!(
                "racadm set {}.{} '{}'",
                profile.group().name(),
                profile.key(),
                profile.token()
            ),
            // No -r option. The job runs on the next manual reboot.
            Self::QueueBios => "racadm jobqueue create BIOS.Setup.1-1".into(),
        }
    }
}

pub(super) fn execute(
    vendor: u32,
    operation: Operation,
    send: &mut Exchange<'_>,
    mut pause: impl FnMut(),
) -> Result<Vec<u8>, String> {
    if vendor != DELL_IANA {
        return Err(format!(
            "iDRAC8 settings require a Dell BMC (IANA {DELL_IANA}), found {vendor}"
        ));
    }
    // Dell's Get System Info 0xDD selector 2 identifies 13G controllers.
    let id = send(0x06, 0x59, &[0, 0xdd, 2, 0])?;
    if id.get(1) != Some(&2) || !matches!(id.get(10), Some(0x20..=0x22)) {
        return Err("unrecognized controller, expected a Dell 13G iDRAC8".into());
    }
    let capability = send(NETFN, COMMAND, &[3, 2])?;
    match capability.as_slice() {
        [0, 1, 0, _, _, _, ..] => {}
        [0, _, 1, ..] => return Err("local RACADM access is disabled on this controller".into()),
        _ => return Err("the controller did not confirm local RACADM availability".into()),
    }

    let command = operation.command();
    let query = command.as_bytes();
    let mut exchange = |data: &[u8]| send(NETFN, COMMAND, data);
    let start = header(0, query.len(), 0, 0);
    let reply = exchange(&start)?;
    if reply.len() != HEADER || reply[..5] != start[..5] || reply[5] == 0 {
        return Err("iDRAC8 did not accept the query, the local interface may be busy".into());
    }
    let session = reply[5];
    for (i, chunk) in query.chunks(REQUEST_CHUNK).enumerate() {
        let request = header(0, chunk.len(), i * REQUEST_CHUNK, session);
        let mut frame = request.to_vec();
        frame.extend_from_slice(chunk);
        if exchange(&frame)? != request {
            return Err("iDRAC8 returned a mismatched query acknowledgement".into());
        }
    }
    let poll = header(1, 0, 0, session);
    for _ in 0..MAX_POLLS {
        let reply = exchange(&poll)?;
        if reply == header(PENDING, 0, 0, session) {
            pause();
            continue;
        }
        if reply.len() != HEADER || reply[0] != 0 || reply[3..] != poll[3..] {
            return Err("unexpected iDRAC8 query status or session".into());
        }
        let total = usize::from(u16::from_le_bytes([reply[1], reply[2]]));
        if !(1..=MAX_BYTES).contains(&total) {
            return Err(format!("invalid iDRAC8 result size ({total} bytes)"));
        }
        let mut result = Vec::with_capacity(total);
        // The first two chunks overlap by one byte. Subsequent offsets are
        // one less than the number of bytes transferred, including the overlap.
        for transferred in (0..total).step_by(RESPONSE_CHUNK) {
            let count = (total - transferred).min(RESPONSE_CHUNK);
            let offset = transferred.saturating_sub(1);
            let reply = exchange(&header(1, count, offset, session))?;
            if reply.len() != HEADER + count || reply[..HEADER] != header(0, count, offset, session)
            {
                return Err(format!("invalid iDRAC8 result chunk at offset {offset}"));
            }
            let data = &reply[HEADER..];
            if transferred == RESPONSE_CHUNK && result.pop() != Some(data[0]) {
                return Err("iDRAC8 result changed between chunks".into());
            }
            result.extend_from_slice(data);
        }
        match exchange(&[5])?.as_slice() {
            [0, 0] => return Ok(result),
            [0, status] => return Err(format!("iDRAC8 query exited with status {status}")),
            _ => return Err("invalid iDRAC8 exit status".into()),
        }
    }
    Err("timed out waiting for iDRAC8 settings".into())
}

fn header(operation: u8, count: usize, offset: usize, session: u8) -> [u8; HEADER] {
    let [n0, n1] = (count as u16).to_le_bytes();
    let [o0, o1] = (offset as u16).to_le_bytes();
    [operation, n0, n1, o0, o1, session]
}

#[cfg(test)]
mod tests;
