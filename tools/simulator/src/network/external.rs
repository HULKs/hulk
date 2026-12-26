//! Raw match endpoints. External clients never pass through HULK's ID translation.
use super::*;
use crate::RobotId;
use color_eyre::eyre::ensure;
use std::{collections::VecDeque, sync::Weak};

#[derive(Default)]
pub(crate) struct Packets(VecDeque<Vec<u8>>);

impl Packets {
    pub(crate) fn push(&mut self, data: &[u8]) {
        // Keep recent packets during pauses. Fit both queues in one sensor frame,
        // even for maximum-sized UDP datagrams.
        while self.0.len() >= 64
            || self.0.iter().map(Vec::len).sum::<usize>() + data.len() > 400_000
        {
            self.0.pop_front();
        }
        self.0.push_back(data.to_vec());
    }
    pub fn take(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.0).into()
    }
}

#[derive(Default)]
pub(crate) struct Inbox {
    pub state: Packets,
    pub team: Packets,
}

#[derive(Default, Clone)]
pub(super) struct Subscribers(Arc<Mutex<BTreeMap<RobotId, Weak<Endpoint>>>>);

impl Subscribers {
    pub fn deliver(&self, sender: Option<(TeamId, SocketAddr)>, packet: &[u8]) {
        for (id, endpoint) in self.0.lock().unwrap().iter() {
            let Some(endpoint) = endpoint.upgrade() else {
                continue;
            };
            match sender {
                None => endpoint.inbox.lock().unwrap().state.push(packet),
                Some((team, from)) if id.team == team && endpoint.address != from => {
                    endpoint.inbox.lock().unwrap().team.push(packet);
                }
                _ => {}
            }
        }
    }
}

pub(crate) struct Endpoint {
    id: RobotId,
    address: SocketAddr,
    team_socket: UdpSocket,
    controller_socket: Arc<UdpSocket>,
    team_port: u16,
    source: Arc<Mutex<Option<SocketAddr>>>,
    return_port: u16,
    pub inbox: Mutex<Inbox>,
}

impl Network {
    pub async fn add_external(&self, id: RobotId) -> Result<Arc<Endpoint>> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        socket.set_broadcast(true)?;
        let endpoint = Arc::new(Endpoint {
            id,
            address: socket.local_addr()?,
            team_socket: socket,
            controller_socket: self.socket.clone(),
            team_port: self.team_ports[&id.team],
            source: self.source.clone(),
            return_port: self.return_port,
            inbox: Default::default(),
        });
        self.external
            .0
            .lock()
            .unwrap()
            .insert(id, Arc::downgrade(&endpoint));
        Ok(endpoint)
    }
}

impl Endpoint {
    pub async fn send(&self, status: &[u8], packets: &[Vec<u8>]) -> Result<()> {
        // Validate the entire batch before making any part of it visible.
        ensure!(
            packets.len() <= 64 && packets.iter().all(|p| p.len() <= 65_507),
            "invalid team datagram batch"
        );
        if !status.is_empty() {
            let message = game_controller_msgs::StatusMessage::try_from(
                bytes::Bytes::copy_from_slice(status),
            )
            .map_err(|error| color_eyre::eyre::eyre!("invalid GameController return: {error}"))?;
            ensure!(
                message.team_number == self.id.team.wire_number()
                    && message.player_number == self.id.number,
                "GameController return identity mismatch for {}",
                self.id
            );
            let destination = *self.source.lock().unwrap();
            if let Some(destination) = destination {
                self.controller_socket
                    .send_to(status, (destination.ip(), self.return_port))
                    .await?;
            }
        }
        // Same broadcast as production. The team socket forwards one copy to
        // the budget listener, including oversized (illegal) messages.
        for packet in packets {
            self.team_socket
                .send_to(packet, ("127.255.255.255", self.team_port))
                .await?;
        }
        Ok(())
    }
}
