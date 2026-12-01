use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use amafu_domain::MacAddress;

use crate::announcement::{AnnouncementError, arp_request, interface_named};

const ETHER_TYPE_ARP: [u8; 2] = [0x08, 0x06];
const ARP_OPERATION_REPLY: [u8; 2] = [0x00, 0x02];
const READ_TIMEOUT: Duration = Duration::from_millis(200);
const REQUESTS: u32 = 3;
const DNS_PORT: u16 = 53;
const DNS_QUESTION: &[u8] = b"\x05amafu\x07example\x00\x00\x01\x00\x01";

#[must_use]
pub fn arp_reply_from(frame: &[u8], address: Ipv4Addr) -> Option<MacAddress> {
    let is_reply =
        frame.get(12..14) == Some(&ETHER_TYPE_ARP[..]) && frame.get(20..22) == Some(&ARP_OPERATION_REPLY[..]);
    let sender_address = frame.get(28..32)?;
    if !is_reply || sender_address != address.octets() {
        return None;
    }
    let mac = <[u8; 6]>::try_from(frame.get(22..28)?).ok()?;
    Some(MacAddress::new(mac))
}

pub fn who_has(
    interface_name: &str,
    sender: Ipv4Addr,
    target: Ipv4Addr,
    wait: Duration,
) -> Result<Option<MacAddress>, AnnouncementError> {
    let (interface, mac) = interface_named(interface_name)?;
    let settings =
        pnet_datalink::Config { read_timeout: Some(READ_TIMEOUT), ..pnet_datalink::Config::default() };
    let pnet_datalink::Channel::Ethernet(mut outgoing, mut incoming) =
        pnet_datalink::channel(&interface, settings).map_err(AnnouncementError::Channel)?
    else {
        return Err(AnnouncementError::Channel(std::io::Error::other("not an Ethernet interface")));
    };
    let request = arp_request(mac, sender, target);
    let started = Instant::now();
    let mut sent = 0;
    while started.elapsed() < wait {
        if sent < REQUESTS && started.elapsed() >= wait / REQUESTS * sent {
            if let Some(result) = outgoing.send_to(&request, None) {
                result.map_err(AnnouncementError::Send)?;
            }
            sent += 1;
        }
        if let Ok(frame) = incoming.next()
            && let Some(owner) = arp_reply_from(frame, target)
            && owner != mac
        {
            return Ok(Some(owner));
        }
    }
    Ok(None)
}

#[must_use]
pub fn dns_query(identifier: u16) -> Vec<u8> {
    let mut query = Vec::with_capacity(12 + DNS_QUESTION.len());
    query.extend_from_slice(&identifier.to_be_bytes());
    query.extend_from_slice(&[0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    query.extend_from_slice(DNS_QUESTION);
    query
}

#[must_use]
pub fn resolver_answers(resolver: Ipv4Addr, wait: Duration) -> bool {
    let Ok(socket) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) else {
        return false;
    };
    let identifier = u16::try_from(std::process::id() & 0xffff).unwrap_or(1);
    if socket.set_read_timeout(Some(wait)).is_err()
        || socket.send_to(&dns_query(identifier), SocketAddrV4::new(resolver, DNS_PORT)).is_err()
    {
        return false;
    }
    let mut answer = [0_u8; 512];
    socket.recv(&mut answer).is_ok_and(|length| length >= 12 && answer[..2] == identifier.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::announcement::arp_request;

    #[test]
    fn an_arp_reply_names_who_owns_the_address() {
        let owner = MacAddress::new([2, 0, 0, 0, 0, 7]);
        let mut reply = arp_request(owner, Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 9));
        reply[20..22].copy_from_slice(&ARP_OPERATION_REPLY);
        assert_eq!(arp_reply_from(&reply, Ipv4Addr::new(10, 0, 0, 1)), Some(owner));
        assert_eq!(arp_reply_from(&reply, Ipv4Addr::new(10, 0, 0, 2)), None);
        let request = arp_request(owner, Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 9));
        assert_eq!(arp_reply_from(&request, Ipv4Addr::new(10, 0, 0, 1)), None);
    }

    #[test]
    fn a_dns_query_asks_one_question_with_recursion() {
        let query = dns_query(0x1234);
        assert_eq!(&query[..2], &[0x12, 0x34]);
        assert_eq!(query[2], 0x01);
        assert_eq!(&query[4..6], &[0, 1]);
        assert!(query.ends_with(&[0, 1, 0, 1]));
    }
}
