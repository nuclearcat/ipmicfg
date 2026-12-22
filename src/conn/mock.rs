//! Scripted exchanges through the real command encoders and response parsers.
use super::*;
use std::collections::VecDeque;
use std::io;

pub struct Transport {
    steps: VecDeque<(Vec<u8>, Vec<u8>)>,
    targets: Vec<RequestTargetAddress>,
}

/// Each pair contains a request (NetFn, command, data) and a reply (completion
/// code, data). An empty reply simulates a transport failure.
pub fn run(steps: &[(&[u8], &[u8])], test: impl FnOnce(&mut Conn)) -> Vec<RequestTargetAddress> {
    let transport = Transport {
        steps: steps
            .iter()
            .map(|(q, a)| (q.to_vec(), a.to_vec()))
            .collect(),
        targets: Vec::new(),
    };
    let mut conn = Conn::Mock(Ipmi::new(transport));
    test(&mut conn);
    let Conn::Mock(ipmi) = conn else {
        unreachable!()
    };
    let transport = ipmi.release();
    assert!(
        transport.steps.is_empty(),
        "unissued requests: {:?}",
        transport.steps
    );
    transport.targets
}

impl IpmiConnection for Transport {
    type Error = io::Error;
    type SendError = io::Error;
    type RecvError = io::Error;

    fn send(&mut self, _: &mut Request) -> io::Result<()> {
        unreachable!()
    }
    fn recv(&mut self) -> io::Result<Response> {
        unreachable!()
    }

    fn send_recv(&mut self, request: &mut Request) -> io::Result<Response> {
        let mut bytes = vec![request.netfn_raw(), request.cmd()];
        bytes.extend_from_slice(request.data());
        let Some((expected, reply)) = self.steps.pop_front() else {
            panic!("unexpected request {bytes:02x?}");
        };
        assert_eq!(bytes, expected);
        self.targets.push(request.target());
        if reply.is_empty() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(Response::new(
            Message::new_response(request.netfn(), request.cmd(), reply),
            0,
        )
        .unwrap())
    }
}
