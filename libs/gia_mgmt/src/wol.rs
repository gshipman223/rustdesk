//! Wake-on-LAN magic packets.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

/// 6 x 0xFF followed by the MAC 16 times.
pub fn magic_packet(mac: &[u8; 6]) -> [u8; 102] {
    let mut p = [0xFFu8; 102];
    for i in 0..16 {
        p[6 + i * 6..12 + i * 6].copy_from_slice(mac);
    }
    p
}

pub fn send(macs: &[[u8; 6]], broadcast: Ipv4Addr, port: u16) -> Result<usize, String> {
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    let mut sent = 0;
    let mut last_err = None;
    for mac in macs {
        match sock.send_to(&magic_packet(mac), SocketAddrV4::new(broadcast, port)) {
            Ok(_) => sent += 1,
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    match (sent, last_err) {
        (0, Some(e)) => Err(e),
        _ => Ok(sent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_bytes() {
        let mac = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        let p = magic_packet(&mac);
        assert_eq!(&p[..6], &[0xff; 6]);
        for i in 0..16 {
            assert_eq!(&p[6 + i * 6..12 + i * 6], &mac);
        }
        assert_eq!(p.len(), 102);
    }

    #[test]
    fn sends_to_loopback() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let mac = [1, 2, 3, 4, 5, 6];
        assert_eq!(send(&[mac], Ipv4Addr::LOCALHOST, port), Ok(1));
        let mut buf = [0u8; 200];
        let n = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], &magic_packet(&mac)[..]);
    }
}
