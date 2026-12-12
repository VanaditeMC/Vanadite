//! Status (server list ping) state.

use crate::ids::status::{clientbound as cb, serverbound as sb};
use crate::packet;

packet!(StatusRequest = sb::STATUS_REQUEST; {});
packet!(PingRequest = sb::PING_REQUEST; { time: i64 });
packet!(StatusResponse = cb::STATUS_RESPONSE; { json: String });
packet!(PongResponse = cb::PONG_RESPONSE; { time: i64 });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        crate::round_trip(&StatusRequest {});
        crate::round_trip(&PingRequest { time: 1234 });
        crate::round_trip(&StatusResponse { json: "{}".into() });
        crate::round_trip(&PongResponse { time: -5 });
    }
}
