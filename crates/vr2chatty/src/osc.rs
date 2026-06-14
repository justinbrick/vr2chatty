// OSC client — sends translated text to VRChat via OSC (/chatbox/input).

use rosc::{encoder, OscMessage, OscPacket, OscType};
use std::net::{SocketAddr, UdpSocket};

/// Result of an OSC send operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OscSendResult {
    /// OSC packet was successfully sent to the target address.
    Delivered,
    /// The target address is unreachable or encoding/send failed.
    Unreachable { reason: String },
    /// Send was skipped because the text was empty or whitespace-only.
    Skipped,
}

/// OSC client that sends translated text to the VRChat chatbox over UDP.
///
/// Encodes text as an OSC string argument to `/chatbox/input` and sends it
/// via UDP to the configured target address (default `127.0.0.1:9000`).
pub struct OscClient {
    socket: UdpSocket,
    target: SocketAddr,
}

impl OscClient {
    /// Create a new OSC client bound to an ephemeral local port and targeting
    /// the given VRChat OSC address.
    ///
    /// # Errors
    /// Returns `std::io::Error` if the local UDP socket cannot be bound.
    pub fn new(target: SocketAddr) -> Result<Self, std::io::Error> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        Ok(Self { socket, target })
    }

    /// Send translated text to the VRChat chatbox at the configured target.
    ///
    /// - Returns [`OscSendResult::Skipped`] when `text` is empty or
    ///   whitespace-only, per spec `!group.osc-client.behavior`.
    /// - Returns [`OscSendResult::Unreachable`] on encoding errors or when
    ///   the target cannot be reached.
    /// - Returns [`OscSendResult::Delivered`] when the UDP datagram is
    ///   successfully sent (best-effort; no acknowledgment from VRChat).
    pub fn send_chatbox(&self, text: &str) -> OscSendResult {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return OscSendResult::Skipped;
        }

        let message = OscPacket::Message(OscMessage {
            addr: "/chatbox/input".to_string(),
            args: vec![OscType::String(trimmed.to_string()), OscType::Bool(true)],
        });

        let buf = match encoder::encode(&message) {
            Ok(buf) => buf,
            Err(e) => {
                return OscSendResult::Unreachable {
                    reason: format!("OSC encode error: {}", e),
                }
            }
        };

        match self.socket.send_to(&buf, self.target) {
            Ok(_) => OscSendResult::Delivered,
            Err(e) => OscSendResult::Unreachable {
                reason: format!("UDP send error: {}", e),
            },
        }
    }

    /// Change the OSC target address at runtime (e.g., when the user updates
    /// settings).
    pub fn update_target(&mut self, new_target: SocketAddr) {
        self.target = new_target;
    }

    /// Return a reference to the current target address.
    #[cfg(test)]
    pub fn target(&self) -> SocketAddr {
        self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    /// Helper: build a client targeting localhost:9000 for tests.
    fn test_client() -> OscClient {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
        OscClient::new(addr).expect("failed to bind test UDP socket")
    }

    #[test]
    fn send_empty_string_returns_skipped() {
        let client = test_client();
        assert_eq!(client.send_chatbox(""), OscSendResult::Skipped);
    }

    #[test]
    fn send_whitespace_string_returns_skipped() {
        let client = test_client();
        assert_eq!(client.send_chatbox("   \t \n "), OscSendResult::Skipped);
    }

    #[test]
    fn osc_message_encoding_is_correct() {
        // Verify that send_chatbox encodes the message as a well-formed
        // OSC packet with the correct address, type tag, and argument.
        let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
        let listener_addr = listener
            .local_addr()
            .expect("failed to get listener address");

        let client = OscClient::new(listener_addr).expect("failed to bind client");
        let result = client.send_chatbox("Testing 1 2 3");
        assert_eq!(result, OscSendResult::Delivered);

        let mut buf = [0u8; 1024];
        let (n, _src) = listener.recv_from(&mut buf).expect("listener recv failed");

        let (remaining, packet) =
            rosc::decoder::decode_udp(&buf[..n]).expect("failed to decode OSC packet");
        assert!(remaining.is_empty());
        match packet {
            OscPacket::Message(msg) => {
                assert_eq!(msg.addr, "/chatbox/input");
                assert_eq!(
                    msg.args.len(),
                    2,
                    "expected exactly one string argument and one boolean argument"
                );
                assert_eq!(
                    msg.args[0],
                    OscType::String("Testing 1 2 3".to_string()),
                    "OSC argument should match the input text"
                );
                assert_eq!(
                    msg.args[1],
                    OscType::Bool(true),
                    "OSC argument should match the input boolean"
                );
            }
            _ => panic!("expected an OscMessage"),
        }
    }

    #[test]
    fn update_target_changes_address() {
        let mut client = test_client();
        let new_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 100)), 9001);
        client.update_target(new_addr);
        assert_eq!(client.target(), new_addr);
    }

    #[test]
    fn send_to_local_listener_is_delivered() {
        // Spin up a listener on an OS-assigned port to receive the OSC packet.
        let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
        let listener_addr = listener
            .local_addr()
            .expect("failed to get listener address");

        let client = OscClient::new(listener_addr).expect("failed to bind client");

        let result = client.send_chatbox("Hello VRChat");
        assert_eq!(result, OscSendResult::Delivered);

        // Verify the listener received the encoded OSC packet.
        let mut buf = [0u8; 1024];
        let (n, _src) = listener.recv_from(&mut buf).expect("listener recv failed");
        assert!(n > 0, "expected to receive OSC packet bytes");

        // Decode the packet and verify structure.
        let (remaining, packet) =
            rosc::decoder::decode_udp(&buf[..n]).expect("failed to decode OSC packet");
        assert!(
            remaining.is_empty(),
            "expected single packet, got trailing bytes"
        );
        match packet {
            OscPacket::Message(msg) => {
                assert_eq!(msg.addr, "/chatbox/input");
                assert_eq!(
                    msg.args.len(),
                    2,
                    "expected exactly one string argument and one boolean argument"
                );
                assert_eq!(msg.args[0], OscType::String("Hello VRChat".to_string()));
                assert_eq!(msg.args[1], OscType::Bool(true));
            }
            _ => panic!("expected an OscMessage, got a bundle"),
        }
    }

    #[test]
    fn send_trims_whitespace_and_sends_trimmed() {
        let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
        let listener_addr = listener
            .local_addr()
            .expect("failed to get listener address");

        let client = OscClient::new(listener_addr).expect("failed to bind client");

        let result = client.send_chatbox("  Hello  ");
        assert_eq!(result, OscSendResult::Delivered);

        let mut buf = [0u8; 1024];
        let (n, _src) = listener.recv_from(&mut buf).expect("listener recv failed");
        let (remaining, packet) =
            rosc::decoder::decode_udp(&buf[..n]).expect("failed to decode OSC packet");
        assert!(
            remaining.is_empty(),
            "expected single packet, got trailing bytes"
        );
        match packet {
            OscPacket::Message(msg) => {
                assert_eq!(msg.args[0], OscType::String("Hello".to_string()));
                assert_eq!(msg.args[1], OscType::Bool(true));
            }
            _ => panic!("expected an OscMessage"),
        }
    }
}
