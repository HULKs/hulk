use std::{
    io,
    net::{Ipv4Addr as Ipv4AddrStd, SocketAddr, SocketAddrV4},
};

use log::warn;
use ros_z::Message;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use thiserror::Error;
use tokio::{net::UdpSocket, select};
use types::messages::{IncomingMessage, OutgoingMessage};

pub struct Endpoint {
    game_controller_return: u16,
    hsl_destination: SocketAddrV4,
    game_controller_state_socket: UdpSocket,
    hsl_socket: UdpSocket,
}

#[derive(Error, Debug)]
pub enum Error {
    #[error("failed to bind socket")]
    CannotBind(io::Error),
    #[error("failed to create team message socket")]
    CreateTeamSocket(io::Error),
    #[error("failed to enable broadcast socket option")]
    EnableBroadcast(io::Error),
    #[error("failed to read from socket")]
    ReadError(io::Error),
}

impl Endpoint {
    pub async fn new(parameters: Ports) -> Result<Self, Error> {
        let game_controller_state_socket = UdpSocket::bind(SocketAddrV4::new(
            Ipv4AddrStd::UNSPECIFIED,
            parameters.game_controller_state,
        ))
        .await
        .map_err(Error::CannotBind)?;
        let hsl_destination = SocketAddrV4::new(
            parameters.hsl_broadcast_address.into(),
            parameters.hsl_destination_port.unwrap_or(parameters.hsl),
        );
        let hsl_socket = if *hsl_destination.ip() == Ipv4AddrStd::LOCALHOST {
            UdpSocket::bind((Ipv4AddrStd::LOCALHOST, parameters.hsl))
                .await
                .map_err(Error::CannotBind)?
        } else {
            let socket = bind_team_socket(parameters.hsl)?;
            socket.set_broadcast(true).map_err(Error::EnableBroadcast)?;
            socket
        };
        Ok(Self {
            game_controller_return: parameters.game_controller_return,
            hsl_destination,
            game_controller_state_socket,
            hsl_socket,
        })
    }

    pub async fn read(&self) -> Result<IncomingMessage, Error> {
        loop {
            let mut game_controller_state_buffer = [0; 1024];
            let mut hsl_buffer = [0; 1024];
            select! {
                result = self.game_controller_state_socket.recv_from(&mut game_controller_state_buffer) => {
                    let (received_bytes, address) = result.map_err(Error::ReadError)?;
                    match game_controller_state_buffer[0..received_bytes].try_into() {
                        Ok(parsed_message) => {
                            break Ok(IncomingMessage::GameController(address, parsed_message));
                        }
                        Err(error) => {
                            warn!("Failed to parse GameController state message (will be discarded): {error:?}");
                            continue;
                        }
                    }
                },
                result = self.hsl_socket.recv_from(&mut hsl_buffer) => {
                    let (received_bytes, _address) = result.map_err(Error::ReadError)?;
                    match bincode::deserialize(&hsl_buffer[0..received_bytes]) {
                        Ok(parsed_message) => {
                            break Ok(IncomingMessage::Hsl(parsed_message));
                        }
                        Err(error) => {
                            warn!("Failed to parse HSL message (will be discarded): {error:?}");
                            continue;
                        }
                    }
                }
            }
        }
    }

    pub async fn write(&self, message: OutgoingMessage) {
        match message {
            OutgoingMessage::GameController(destination, message) => {
                let message: Vec<u8> = message.into();
                self.send_game_controller_visual_referee_message(destination, message)
                    .await;
            }
            OutgoingMessage::Hsl(message) => match bincode::serialize(&message) {
                Ok(message) => {
                    if let Err(error) = self
                        .hsl_socket
                        .send_to(message.as_slice(), self.hsl_destination)
                        .await
                    {
                        warn!("Failed to send UDP datagram via HSL socket: {error:?}")
                    }
                }
                Err(error) => {
                    warn!("Failed to serialize Hulk Message: {error:?}")
                }
            },
        };
    }

    async fn send_game_controller_visual_referee_message(
        &self,
        destination: SocketAddr,
        message: Vec<u8>,
    ) {
        if let Err(error) = self
            .game_controller_state_socket
            .send_to(
                message.as_slice(),
                SocketAddr::new(destination.ip(), self.game_controller_return),
            )
            .await
        {
            warn!("Failed to send UDP datagram to GameController: {error:?}")
        }
    }
}

fn bind_team_socket(port: u16) -> Result<UdpSocket, Error> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(Error::CreateTeamSocket)?;
    // GameController also listens for team broadcasts. Both receivers must opt
    // into sharing before binding, regardless of which application starts first.
    socket
        .set_reuse_address(true)
        .map_err(Error::CreateTeamSocket)?;
    #[cfg(target_os = "macos")]
    socket
        .set_reuse_port(true)
        .map_err(Error::CreateTeamSocket)?;
    socket
        .bind(&SocketAddrV4::new(Ipv4AddrStd::UNSPECIFIED, port).into())
        .map_err(Error::CannotBind)?;
    socket
        .set_nonblocking(true)
        .map_err(Error::CreateTeamSocket)?;
    UdpSocket::from_std(socket.into()).map_err(Error::CreateTeamSocket)
}

#[derive(Clone, Debug, Serialize, Deserialize, Message)]
pub struct Ports {
    game_controller_state: u16,
    game_controller_return: u16,
    hsl: u16,
    hsl_broadcast_address: Ipv4Addr,
    /// When omitted, send to the same port that receives team broadcasts.
    #[serde(default)]
    hsl_destination_port: Option<u16>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Message)]
pub struct Ipv4Addr {
    octets: [u8; 4],
}

impl From<Ipv4Addr> for Ipv4AddrStd {
    fn from(addr: Ipv4Addr) -> Self {
        Self::from_octets(addr.octets)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    // Match the Linux bind options of GameController's team receiver.
    fn controller_receiver(port: u16) -> std::net::UdpSocket {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
        socket.set_reuse_address(true).unwrap();
        socket
            .bind(&SocketAddrV4::new(Ipv4AddrStd::UNSPECIFIED, port).into())
            .unwrap();
        socket.into()
    }

    async fn hulk_endpoint(team_port: u16) -> Endpoint {
        Endpoint::new(Ports {
            game_controller_state: 0,
            game_controller_return: 0,
            hsl: team_port,
            hsl_destination_port: None,
            hsl_broadcast_address: Ipv4Addr {
                octets: [127, 255, 255, 255],
            },
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn game_controller_can_bind_the_team_port_after_hulk() {
        let hulk = hulk_endpoint(0).await;
        let address = hulk.hsl_socket.local_addr().unwrap();
        let controller = controller_receiver(address.port());
        assert_eq!(controller.local_addr().unwrap(), address);
    }

    #[tokio::test]
    async fn hulk_can_bind_the_team_port_after_game_controller() {
        let controller = controller_receiver(0);
        let address = controller.local_addr().unwrap();
        let hulk = hulk_endpoint(address.port()).await;
        assert_eq!(hulk.hsl_socket.local_addr().unwrap(), address);
    }
}
