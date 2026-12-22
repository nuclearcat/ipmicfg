//! Connection abstraction over the two transports provided by `ipmi-rs`:
//! a local kernel device (`/dev/ipmi0`) and a remote LAN session (RMCP/RMCP+).
//!
//! This mirrors the `common.rs` helper from the ipmi-rs examples, extended with a
//! `send_raw` method so we can issue commands (e.g. Chassis Control) that the
//! library does not yet model as typed `IpmiCommand`s.

use std::collections::HashSet;
use std::time::Duration;

use ipmi_rs::app::auth::PrivilegeLevel;
use ipmi_rs::connection::{
    Address, Channel, IpmiCommand, IpmiConnection, LogicalUnit, Message, NetFn, Request,
    RequestTargetAddress, Response,
};
use ipmi_rs::rmcp::{
    Rmcp, RmcpIpmiError, RmcpIpmiReceiveError, RmcpIpmiSendError, V1_5WriteError, V2_0WriteError,
};
use ipmi_rs::{File, Ipmi, IpmiError};

use crate::sdr::Sdr;

#[cfg(test)]
pub mod mock;

const CMD_RESERVE_SDR_REPOSITORY: u8 = 0x22;
const CMD_GET_SDR: u8 = 0x23;
const CC_CANNOT_RETURN_REQUESTED_BYTES: u8 = 0xCA;
const CC_UNSPECIFIED: u8 = 0xFF;
const SDR_HEADER_LEN: usize = 5;
const INITIAL_SDR_CHUNK_SIZE: usize = 32;

/// How the user asked us to reach the BMC.
pub enum Target {
    /// Local kernel device, e.g. `/dev/ipmi0`.
    Device(String),
    /// Remote LAN session.
    Lan {
        address: String,
        username: String,
        password: String,
    },
}

impl Target {
    /// Only the primary local device can be paired with host-side data.
    pub fn is_primary_local(&self) -> bool {
        matches!(self, Self::Device(path) if path == "/dev/ipmi0" || path == "/dev/ipmi/0")
    }
}

/// An open IPMI connection, generic over the underlying transport.
pub enum Conn {
    File(Ipmi<File>),
    // Boxed: the RMCP session is much larger than the File handle.
    Rmcp(Box<Ipmi<Rmcp>>),
    #[cfg(test)]
    Mock(Ipmi<mock::Transport>),
}

fn io_err<T>(val: T) -> std::io::Error
where
    T: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    std::io::Error::other(val)
}

/// Collapse the rich RMCP error type into a plain `io::Error`, preserving the
/// underlying IO error where one exists (matching the ipmi-rs examples).
fn map_rmcp(e: RmcpIpmiError) -> std::io::Error {
    match e {
        RmcpIpmiError::Receive(RmcpIpmiReceiveError::Io(io))
        | RmcpIpmiError::Send(RmcpIpmiSendError::V1_5(V1_5WriteError::Io(io)))
        | RmcpIpmiError::Send(RmcpIpmiSendError::V2_0(V2_0WriteError::Io(io))) => io,
        other => io_err(format!("{other:?}")),
    }
}

impl Conn {
    /// Open a connection to the given target.
    pub fn connect(
        target: &Target,
        timeout: Duration,
        level: PrivilegeLevel,
    ) -> std::io::Result<Self> {
        match target {
            Target::Device(path) => {
                let file = File::new(path, timeout)
                    .map_err(|e| io_err(format!("could not open IPMI device '{path}': {e}")))?;
                Ok(Conn::File(Ipmi::new(file)))
            }
            Target::Lan {
                address,
                username,
                password,
            } => {
                let mut rmcp = Rmcp::new(address.as_str(), timeout)
                    .map_err(|e| io_err(format!("could not reach BMC at '{address}': {e}")))?;
                rmcp.activate(true, Some(username), Some(password.as_bytes()))
                    .map_err(|e| io_err(format!("RMCP authentication failed: {e:?}")))?;
                let mut conn = Conn::Rmcp(Box::new(Ipmi::new(rmcp)));
                conn.select_session_privilege(level)?;
                Ok(conn)
            }
        }
    }

    /// IPMI §22.18 distinguishes the authenticated maximum from the
    /// current session level. The BMC must approve the requested level.
    fn select_session_privilege(&mut self, level: PrivilegeLevel) -> std::io::Result<()> {
        if level == PrivilegeLevel::User {
            return Ok(());
        }
        const SET_SESSION_PRIVILEGE: u8 = 0x3b;
        let response = self
            .send_raw(NetFn::App, SET_SESSION_PRIVILEGE, vec![level.into()])
            .map_err(|e| io_err(format!("could not select {level:?} session privilege: {e}")))?;
        if response.netfn_raw() != 0x07 || response.cmd() != SET_SESSION_PRIVILEGE {
            return Err(io_err("unrelated Set Session Privilege Level response"));
        }
        if response.cc() != 0 {
            return Err(io_err(format!(
                "BMC rejected {level:?} session privilege (0x{:02X})",
                response.cc()
            )));
        }
        if response
            .data()
            .first()
            .is_none_or(|&b| PrivilegeLevel::try_from(b) != Ok(level))
        {
            return Err(io_err(format!(
                "BMC did not confirm {level:?} session privilege"
            )));
        }
        Ok(())
    }

    /// Send a typed command and receive its parsed response.
    pub fn send_recv<CMD>(
        &mut self,
        request: CMD,
    ) -> Result<CMD::Output, IpmiError<std::io::Error, CMD::Error>>
    where
        CMD: IpmiCommand,
    {
        match self {
            Conn::File(ipmi) => ipmi.send_recv(request),
            Conn::Rmcp(ipmi) => ipmi.send_recv(request).map_err(|e| e.map(map_rmcp)),
            #[cfg(test)]
            Conn::Mock(ipmi) => ipmi.send_recv(request),
        }
    }

    /// Collect the SDR repository while rejecting repeated record IDs.
    ///
    /// A BMC may answer a request for a missing record ID with the next
    /// record that exists (Fujitsu iRMC does this when a record's "next ID"
    /// points into a gap), so the returned ID can differ from the requested
    /// one. Accept that, as ipmitool does, but fail if a record comes back twice.
    ///
    /// Normally each record is requested in one operation. Some BMCs (notably
    /// Cisco CIMC) reject the conventional `bytes to read = 0xFF` request with
    /// completion code 0xCA or 0xFF (IPMI §33.12). Reserve the repository and
    /// switch to bounded reads for the rest of this scan.
    pub fn collect_sdrs(&mut self) -> Result<Vec<Sdr>, String> {
        let mut records = Vec::new();
        let mut seen = HashSet::new();
        let mut received = HashSet::new();
        let mut record_id = 0u16;
        let mut chunked = None;

        while record_id != u16::MAX {
            if !seen.insert(record_id) {
                return Err(format!(
                    "SDR repository cycle detected at record 0x{record_id:04X}"
                ));
            }

            let result = match chunked.as_mut() {
                Some(state) => self.read_sdr_chunked(record_id, state),
                None => match self.read_sdr_full(record_id)? {
                    FullSdrRead::Record(result) => Ok(result),
                    FullSdrRead::NeedsChunks => {
                        let reservation = self.reserve_sdr_repository()?;
                        let mut state = ChunkedSdrRead {
                            reservation,
                            chunk_size: INITIAL_SDR_CHUNK_SIZE,
                        };
                        let result = self.read_sdr_chunked(record_id, &mut state);
                        chunked = Some(state);
                        result
                    }
                },
            }?;

            let parsed = Sdr::parse(result.data).map_err(|error| {
                format!("failed to parse SDR record 0x{record_id:04X}: {error}")
            })?;
            if !received.insert(parsed.id) {
                return Err(format!(
                    "SDR repository cycle detected: request for 0x{record_id:04X} \
                     returned already-read record 0x{:04X}",
                    parsed.id
                ));
            }
            records.push(parsed);
            record_id = result.next_id;
        }
        Ok(records)
    }

    fn read_sdr_full(&mut self, record_id: u16) -> Result<FullSdrRead, String> {
        let response = self
            .send_raw(
                NetFn::Storage,
                CMD_GET_SDR,
                sdr_request(0, record_id, 0, 0xFF),
            )
            .map_err(|error| format!("Get SDR 0x{record_id:04X} failed: {error}"))?;
        if matches!(
            response.cc(),
            CC_CANNOT_RETURN_REQUESTED_BYTES | CC_UNSPECIFIED
        ) {
            return Ok(FullSdrRead::NeedsChunks);
        }
        if response.cc() != 0 {
            return Err(format!(
                "Get SDR 0x{record_id:04X} failed: completion code 0x{:02X}",
                response.cc()
            ));
        }
        Ok(FullSdrRead::Record(parse_sdr_response(
            record_id,
            response.data(),
        )?))
    }

    fn reserve_sdr_repository(&mut self) -> Result<u16, String> {
        let response = self
            .send_raw(NetFn::Storage, CMD_RESERVE_SDR_REPOSITORY, vec![])
            .map_err(|error| format!("Reserve SDR Repository failed: {error}"))?;
        if response.cc() != 0 {
            return Err(format!(
                "Reserve SDR Repository failed: completion code 0x{:02X}",
                response.cc()
            ));
        }
        let data = response.data();
        if data.len() < 2 {
            return Err("Reserve SDR Repository returned a short response".to_string());
        }
        Ok(u16::from_le_bytes([data[0], data[1]]))
    }

    fn read_sdr_chunked(
        &mut self,
        record_id: u16,
        state: &mut ChunkedSdrRead,
    ) -> Result<SdrRead, String> {
        let header_response = self.read_sdr_header(record_id)?;
        if header_response.data.len() != SDR_HEADER_LEN {
            return Err(format!(
                "Get SDR 0x{record_id:04X} returned {} header bytes, expected {SDR_HEADER_LEN}",
                header_response.data.len()
            ));
        }

        let total_len = sdr_total_len(record_id, header_response.data[4])?;
        let next_id = header_response.next_id;
        let mut data = header_response.data;
        while data.len() < total_len {
            let offset = u8::try_from(data.len()).map_err(|_| {
                format!(
                    "Get SDR 0x{record_id:04X} offset {} exceeds u8 range",
                    data.len()
                )
            })?;
            let remaining = total_len - data.len();
            let mut requested = remaining.min(state.chunk_size).min(u8::MAX as usize);
            let response = loop {
                let response = self
                    .send_raw(
                        NetFn::Storage,
                        CMD_GET_SDR,
                        sdr_request(state.reservation, record_id, offset, requested as u8),
                    )
                    .map_err(|error| {
                        format!(
                            "Get SDR 0x{record_id:04X} at offset {} failed: {error}",
                            data.len()
                        )
                    })?;
                if response.cc() == CC_CANNOT_RETURN_REQUESTED_BYTES && requested > 1 {
                    requested = (requested / 2).max(1);
                    state.chunk_size = state.chunk_size.min(requested);
                    continue;
                }
                if response.cc() != 0 {
                    return Err(format!(
                        "Get SDR 0x{record_id:04X} at offset {} failed: completion code 0x{:02X}",
                        data.len(),
                        response.cc()
                    ));
                }
                break parse_sdr_response(record_id, response.data())?;
            };
            if response.next_id != next_id {
                return Err(format!(
                    "SDR repository changed while reading record 0x{record_id:04X}"
                ));
            }
            if response.data.is_empty() {
                return Err(format!(
                    "Get SDR 0x{record_id:04X} returned no data at offset {}",
                    data.len()
                ));
            }
            data.extend_from_slice(&response.data);
        }
        data.truncate(total_len);
        Ok(SdrRead { next_id, data })
    }

    fn read_sdr_header(&mut self, record_id: u16) -> Result<SdrRead, String> {
        // IPMI table 33-6 requires reservation ID zero at offset zero.
        let response = self
            .send_raw(
                NetFn::Storage,
                CMD_GET_SDR,
                sdr_request(0, record_id, 0, SDR_HEADER_LEN as u8),
            )
            .map_err(|e| format!("Get SDR 0x{record_id:04X} header failed: {e}"))?;
        if response.cc() != 0 {
            return Err(format!(
                "Get SDR 0x{record_id:04X} header failed: completion code 0x{:02X}",
                response.cc()
            ));
        }
        parse_sdr_response(record_id, response.data())
    }

    /// Send a raw request to the BMC (LUN 0) and return the raw response.
    ///
    /// Used for commands not yet modelled by ipmi-rs, such as Chassis Control
    /// and the FRU read commands.
    pub fn send_raw(&mut self, netfn: NetFn, cmd: u8, data: Vec<u8>) -> std::io::Result<Response> {
        self.send_raw_target(
            netfn,
            cmd,
            data,
            RequestTargetAddress::Bmc(LogicalUnit::Zero),
        )
    }

    /// Send a raw request to a specific BMC or IPMB target.
    pub fn send_raw_to(
        &mut self,
        netfn: NetFn,
        cmd: u8,
        data: Vec<u8>,
        address: Address,
        channel: Channel,
        lun: LogicalUnit,
    ) -> std::io::Result<Response> {
        check_route(address, channel, matches!(self, Self::Rmcp(_)))?;
        self.send_raw_target(
            netfn,
            cmd,
            data,
            RequestTargetAddress::BmcOrIpmb(address, channel, lun),
        )
    }

    fn send_raw_target(
        &mut self,
        netfn: NetFn,
        cmd: u8,
        data: Vec<u8>,
        target: RequestTargetAddress,
    ) -> std::io::Result<Response> {
        let message = Message::new_request(netfn, cmd, data);
        let mut request = Request::new(message, target);
        match self {
            Conn::File(ipmi) => ipmi.inner_mut().send_recv(&mut request),
            Conn::Rmcp(ipmi) => ipmi.inner_mut().send_recv(&mut request).map_err(map_rmcp),
            #[cfg(test)]
            Conn::Mock(ipmi) => ipmi.inner_mut().send_recv(&mut request),
        }
    }
}

/// The pinned RMCP transport accepts a target but uses only its LUN.
/// File also collapses the local controller address to the system interface
/// regardless of channel. Avoid substituting the primary BMC for a satellite.
fn check_route(address: Address, channel: Channel, remote: bool) -> std::io::Result<()> {
    if address == Address(0x20) && channel == Channel::Primary {
        return Ok(());
    }
    if remote || address == Address(0x20) {
        let via = if remote {
            "over LAN"
        } else {
            "through the local BMC"
        };
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "cannot route to IPMB 0x{:02X} on channel {} {via}",
                address.0,
                channel.value()
            ),
        ));
    }
    Ok(())
}

enum FullSdrRead {
    Record(SdrRead),
    NeedsChunks,
}

struct ChunkedSdrRead {
    reservation: u16,
    chunk_size: usize,
}

struct SdrRead {
    next_id: u16,
    data: Vec<u8>,
}

fn sdr_total_len(record_id: u16, body_len: u8) -> Result<usize, String> {
    const MAX_SDR_LEN: usize = u8::MAX as usize + 1;
    let total_len = SDR_HEADER_LEN + body_len as usize;
    if total_len > MAX_SDR_LEN {
        return Err(format!(
            "Get SDR 0x{record_id:04X} declared length {total_len} exceeds {MAX_SDR_LEN}-byte offset limit"
        ));
    }
    Ok(total_len)
}

fn sdr_request(reservation: u16, record_id: u16, offset: u8, count: u8) -> Vec<u8> {
    let mut request = Vec::with_capacity(6);
    request.extend_from_slice(&reservation.to_le_bytes());
    request.extend_from_slice(&record_id.to_le_bytes());
    request.push(offset);
    request.push(count);
    request
}

fn parse_sdr_response(record_id: u16, response: &[u8]) -> Result<SdrRead, String> {
    if response.len() < 2 {
        return Err(format!(
            "Get SDR 0x{record_id:04X} returned a short response"
        ));
    }
    Ok(SdrRead {
        next_id: u16::from_le_bytes([response[0], response[1]]),
        data: response[2..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_primary_bmc_is_addressable_on_lan() {
        let other = Channel::new(1).unwrap();
        for remote in [true, false] {
            assert!(check_route(Address(0x20), Channel::Primary, remote).is_ok());
            assert!(check_route(Address(0x20), other, remote).is_err());
        }
        for channel in [Channel::Primary, other] {
            assert!(check_route(Address(0x22), channel, false).is_ok());
            let error = check_route(Address(0x22), channel, true).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            assert!(error.to_string().contains("0x22"));
        }
    }

    #[test]
    fn active_privilege_must_be_confirmed_before_dispatch() {
        use PrivilegeLevel::{Administrator, Operator, User};
        mock::run(
            &[(&[6, 0x3b, 3], &[0, 3]), (&[6, 0x3b, 4], &[0, 4])],
            |conn| {
                conn.select_session_privilege(User).unwrap();
                conn.select_session_privilege(Operator).unwrap();
                conn.select_session_privilege(Administrator).unwrap();
            },
        );
        for reply in [&[0, 2][..], &[0], &[0x81], &[]] {
            mock::run(&[(&[6, 0x3b, 3], reply)], |conn| {
                assert!(conn.select_session_privilege(Operator).is_err());
            });
        }
    }

    #[test]
    fn retries_full_reads_with_zero_reservation_only_for_the_header() {
        for cc in [0xca, 0xff] {
            mock::run(
                &[
                    (&[10, 0x23, 0, 0, 0, 0, 0, 255], &[cc]),
                    (&[10, 0x22], &[0, 0x67, 0x45]),
                    (
                        &[10, 0x23, 0, 0, 0, 0, 0, 5],
                        &[0, 0xff, 0xff, 1, 0, 0x51, 0xc0, 3],
                    ),
                    (
                        &[10, 0x23, 0x67, 0x45, 0, 0, 5, 3],
                        &[0, 0xff, 0xff, 0x57, 1, 0],
                    ),
                ],
                |conn| assert_eq!(conn.collect_sdrs().unwrap().len(), 1),
            );
        }
    }

    #[test]
    fn builds_get_sdr_request() {
        assert_eq!(
            sdr_request(0x1234, 0x5678, 5, 32),
            [0x34, 0x12, 0x78, 0x56, 5, 32]
        );
    }

    #[test]
    fn separates_next_record_id_from_sdr_data() {
        let response = parse_sdr_response(1, &[2, 0, 1, 0, 0x51, 1, 0x3A]).unwrap();
        assert_eq!(response.next_id, 2);
        assert_eq!(response.data, [1, 0, 0x51, 1, 0x3A]);
    }

    #[test]
    fn rejects_sdr_length_exceeding_u8_offset_limit() {
        assert_eq!(sdr_total_len(1, 59), Ok(64));
        assert_eq!(sdr_total_len(1, 251), Ok(256));
        assert!(sdr_total_len(1, 252).is_err());
        assert!(sdr_total_len(1, 255).is_err());
    }
}
