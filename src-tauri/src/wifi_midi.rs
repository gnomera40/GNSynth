use std::{
    io,
    net::{SocketAddr, UdpSocket},
    sync::{Arc, RwLock},
};

pub const IDS: [&str; 4] = ["wifi-udp", "wifi-udp-2", "wifi-udp-3", "wifi-udp-4"];
static OUTPUTS: [RwLock<Option<Arc<Destination>>>; IDS.len()] =
    [const { RwLock::new(None) }; IDS.len()];

pub fn output_index(id: &str) -> Option<usize> {
    IDS.iter().position(|candidate| *candidate == id)
}

pub fn handle(output: usize) -> usize {
    usize::MAX - output
}

pub fn output_for_handle(handle: usize) -> Option<usize> {
    let output = usize::MAX - handle;
    (output < IDS.len()).then_some(output)
}

pub struct Destination {
    address: SocketAddr,
    socket: UdpSocket,
}

pub fn parse_address(address: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = address.trim().parse().map_err(|_|
        "Enter the receiver's IP address and UDP port, for example 192.168.1.50:5004.".to_string()
    )?;
    if address.port() == 0 || address.ip().is_unspecified() || address.ip().is_multicast() {
        return Err("Enter a unicast receiver address and a nonzero UDP port.".into());
    }
    Ok(address)
}

impl Destination {
    pub fn open(address: SocketAddr) -> Result<Self, String> {
        let bind_address = if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
        let socket = UdpSocket::bind(bind_address).map_err(|error| error.to_string())?;
        socket.set_nonblocking(true).map_err(|error| error.to_string())?;
        Ok(Self { address, socket })
    }

    pub fn socket_address(&self) -> SocketAddr { self.address }

    pub fn send(&self, message: u32) -> io::Result<()> {
        let bytes = message.to_le_bytes();
        let length = if matches!(bytes[0] & 0xf0, 0xc0 | 0xd0) { 2 } else { 3 };
        self.socket.send_to(&bytes[..length], self.address)?;
        Ok(())
    }
}

pub fn set_destination(output: usize, destination: Option<Destination>) {
    *OUTPUTS[output].write().unwrap_or_else(|error| error.into_inner()) = destination.map(Arc::new);
}

pub fn destination(output: usize) -> Option<Arc<Destination>> {
    OUTPUTS[output].read().unwrap_or_else(|error| error.into_inner()).clone()
}

pub fn send_short(output: usize, message: u32) {
    // Playback does not wait for a settings update or a blocked network socket.
    if let Ok(output) = OUTPUTS[output].try_read() {
        if let Some(destination) = output.as_ref() { let _ = destination.send(message); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wifi_outputs_send_to_independent_receivers() {
        let receivers: [_; IDS.len()] = std::array::from_fn(|_| {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            socket
        });

        for (output, receiver) in receivers.iter().enumerate() {
            assert_eq!(output_index(IDS[output]), Some(output));
            assert_eq!(output_for_handle(handle(output)), Some(output));
            set_destination(output, Some(Destination::open(receiver.local_addr().unwrap()).unwrap()));
        }
        for output in 0..IDS.len() {
            send_short(output, 0x640090 | ((60 + output as u32) << 8));
        }

        let mut packet = [0; 4];
        for (output, receiver) in receivers.iter().enumerate() {
            assert_eq!(receiver.recv(&mut packet).unwrap(), 3);
            assert_eq!(packet[..3], [0x90, 60 + output as u8, 100]);
        }

        set_destination(1, None);
        send_short(1, 0x643d90);
        send_short(2, 0x643e90);
        assert_eq!(receivers[2].recv(&mut packet).unwrap(), 3);
        assert_eq!(packet[..3], [0x90, 62, 100]);

        for (output, receiver) in receivers.iter().enumerate() {
            receiver.set_nonblocking(true).unwrap();
            assert_eq!(receiver.recv(&mut packet).unwrap_err().kind(), io::ErrorKind::WouldBlock);
            set_destination(output, None);
        }
    }
}
