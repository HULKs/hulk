//! Local UDP delivery for the production message nodes.
#[cfg(all(unix, feature = "external"))]
pub(crate) mod external;
use crate::TeamId;
use color_eyre::Result;
use std::collections::BTreeMap;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::UdpSocket, task::JoinHandle};

#[derive(Clone, Copy)]
pub(crate) struct Ports {
    pub state: u16,
    pub returns: u16,
    pub team: u16,
    pub team_relay: u16,
}
type Clients = Arc<Mutex<Vec<(TeamId, Ports)>>>;

pub(crate) struct Connection {
    pub ports: Ports,
    clients: Clients,
    task: JoinHandle<()>,
    runtime: tokio::runtime::Handle,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.clients
            .lock()
            .unwrap()
            .retain(|(_, ports)| ports.state != self.ports.state);
        self.task.abort();
        drain(&self.runtime, std::iter::once(&mut self.task));
    }
}
/// One assignment for the match, read before the HULK namespace translation.
#[derive(Clone, Default)]
pub(crate) struct Jerseys(Arc<Mutex<Option<hsl_network_messages::GameControllerStateMessage>>>);

impl Jerseys {
    fn update(&self, packet: &[u8]) {
        if home_team(packet).is_some()
            && let Ok(state) = hsl_network_messages::GameControllerStateMessage::try_from(packet)
        {
            *self.0.lock().unwrap() = Some(state);
        }
    }

    pub fn color(&self, id: crate::RobotId) -> hsl_network_messages::TeamColor {
        use hsl_network_messages::TeamColor;
        let state = self.0.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return match id.team {
                TeamId::Hulks => TeamColor::Blue,
                TeamId::Opponents => TeamColor::Red,
            };
        };
        let team = match id.team {
            TeamId::Hulks => &state.hulks_team,
            TeamId::Opponents => &state.opponent_team,
        };
        if team
            .goal_keeper_player_number
            .is_some_and(|p| p as u8 + 1 == id.number)
        {
            team.goal_keeper_color.clone()
        } else {
            team.field_player_color.clone()
        }
    }
}

pub(crate) struct Network {
    pub jerseys: Jerseys,
    #[cfg(all(unix, feature = "external"))]
    external: external::Subscribers,
    clients: Clients,
    source: Arc<Mutex<Option<SocketAddr>>>,
    socket: Arc<UdpSocket>,
    tasks: Vec<JoinHandle<()>>,
    return_port: u16,
    team_relays: BTreeMap<TeamId, u16>,
    runtime: tokio::runtime::Handle,
}
impl Network {
    pub async fn new(port: u16, return_port: u16) -> Result<Self> {
        Self::create(("0.0.0.0", port), return_port, None).await
    }
    pub async fn automatic(endpoints: crate::autoref::transport::Endpoints) -> Result<Self> {
        Self::create(("127.0.0.1", 0), endpoints.returns, Some(endpoints)).await
    }
    pub fn address(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }
    async fn create(
        bind: (&str, u16),
        return_port: u16,
        automatic: Option<crate::autoref::transport::Endpoints>,
    ) -> Result<Self> {
        let socket = Arc::new(UdpSocket::bind(bind).await?);
        let clients = Clients::default();
        let source = Arc::new(Mutex::new(None));
        let mut team_relays = BTreeMap::new();
        let mut team_sockets = Vec::new();
        for team in TeamId::ALL {
            // HSL packets have no team ID. Give each side a private relay because
            // loopback broadcasts do not reach all listeners on macOS.
            let relay = UdpSocket::bind("127.0.0.1:0").await?;
            team_relays.insert(team, relay.local_addr()?.port());
            team_sockets.push((team, relay));
        }
        let allowed = automatic.as_ref().map(|config| config.source);
        #[cfg(all(unix, feature = "external"))]
        let external = external::Subscribers::default();
        let jerseys = Jerseys::default();
        let task = {
            let jerseys = jerseys.clone();
            #[cfg(all(unix, feature = "external"))]
            let external = external.clone();
            let socket = socket.clone();
            let clients = clients.clone();
            let source = source.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 65536];
                while let Ok((size, from)) = socket.recv_from(&mut buffer).await {
                    if allowed.is_some_and(|source| source != from) {
                        continue;
                    }
                    jerseys.update(&buffer[..size]);
                    *source.lock().unwrap() = Some(from);
                    #[cfg(all(unix, feature = "external"))]
                    external.deliver(None, &buffer[..size]);
                    let recipients = clients.lock().unwrap().clone();
                    for (team, ports) in recipients {
                        let mut packet = buffer[..size].to_vec();
                        if team == TeamId::Opponents && !translate_state(&mut packet) {
                            continue;
                        }
                        if let Err(error) =
                            socket.send_to(&packet, ("127.0.0.1", ports.state)).await
                        {
                            log::warn!("Simulator GameController delivery: {error}");
                        }
                    }
                }
            })
        };
        let mut tasks = vec![task];
        for (team, relay) in team_sockets {
            #[cfg(all(unix, feature = "external"))]
            let external = external.clone();
            let clients = clients.clone();
            let socket = socket.clone();
            let team_source = source.clone();
            let budget_port = automatic
                .as_ref()
                .map_or(10000 + u16::from(team.wire_number()), |config| {
                    config.budgets[&team]
                });
            tasks.push(tokio::spawn(async move {
                let mut buffer = [0; 65536];
                while let Ok((size, _from)) = relay.recv_from(&mut buffer).await {
                    #[cfg(all(unix, feature = "external"))]
                    external.deliver(Some((team, _from)), &buffer[..size]);
                    let recipients = clients.lock().unwrap().clone();
                    for (side, ports) in recipients {
                        if side == team
                            && let Err(error) = relay
                                .send_to(&buffer[..size], ("127.0.0.1", ports.team))
                                .await
                        {
                            log::warn!("Simulator team packet to robot: {error}");
                        }
                    }
                    // The controller counts the original transmission once per team.
                    let destination = *team_source.lock().unwrap();
                    if let Some(destination) = destination
                        && let Err(error) = socket
                            .send_to(&buffer[..size], (destination.ip(), budget_port))
                            .await
                    {
                        log::warn!("Simulator team packet to GameController: {error}");
                    }
                }
            }));
        }
        Ok(Self {
            #[cfg(all(unix, feature = "external"))]
            external,
            jerseys,
            clients,
            source,
            socket,
            tasks,
            team_relays,
            runtime: tokio::runtime::Handle::current(),
            return_port,
        })
    }
    // Initial robots bind their own sockets only after all players are allocated.
    // Keep any ports already assigned to them out of the ephemeral pool on retry.
    async fn robot_socket(&self) -> Result<UdpSocket> {
        let mut reserved = Vec::new();
        loop {
            let socket = UdpSocket::bind("127.0.0.1:0").await?;
            let port = socket.local_addr()?.port();
            if !self
                .clients
                .lock()
                .unwrap()
                .iter()
                .any(|(_, ports)| port == ports.state || port == ports.team)
            {
                return Ok(socket);
            }
            reserved.push(socket);
        }
    }

    pub async fn add_robot(&mut self, team: TeamId) -> Result<Connection> {
        let state = self.robot_socket().await?;
        let messages = self.robot_socket().await?;
        let returns = self.robot_socket().await?;
        let ports = Ports {
            state: state.local_addr()?.port(),
            team: messages.local_addr()?.port(),
            returns: returns.local_addr()?.port(),
            team_relay: self.team_relays[&team],
        };
        let source = self.source.clone();
        let return_port = self.return_port;
        let socket = self.socket.clone();
        let task = tokio::spawn(async move {
            let mut buffer = [0; 65536];
            while let Ok((size, _)) = returns.recv_from(&mut buffer).await {
                if team == TeamId::Opponents && !translate_return(&mut buffer[..size]) {
                    continue;
                }
                let destination = *source.lock().unwrap();
                if let Some(destination) = destination
                    && let Err(error) = socket
                        .send_to(&buffer[..size], (destination.ip(), return_port))
                        .await
                {
                    log::warn!("Simulator GameController return: {error}");
                }
            }
        });
        self.clients.lock().unwrap().push((team, ports));
        Ok(Connection {
            ports,
            clients: self.clients.clone(),
            task,
            runtime: self.runtime.clone(),
        })
    }
}
impl Drop for Network {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        drain(&self.runtime, self.tasks.iter_mut());
    }
}

// The simulator uses a multithreaded runtime; drain aborted tasks before
// releasing the simulator lease so an immediate restart can bind the sockets.
pub(crate) fn drain<'a>(
    runtime: &tokio::runtime::Handle,
    tasks: impl Iterator<Item = &'a mut JoinHandle<()>>,
) {
    let join = async {
        for task in tasks {
            let _ = task.await;
        }
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        if runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            tokio::task::block_in_place(|| runtime.block_on(join));
        }
    } else {
        runtime.block_on(join);
    }
}

// Wire offsets from RoboCupGameControlData.hpp, version 20 (158 bytes).
// The order of the team records defines the physical field side.
pub(crate) fn home_team(packet: &[u8]) -> Option<TeamId> {
    if packet.len() != 158 || &packet[..4] != b"RGme" || packet[4] != 20 {
        return None;
    }
    match (packet[18], packet[88]) {
        (24, 5) => Some(TeamId::Hulks),
        (5, 24) => Some(TeamId::Opponents),
        _ => None,
    }
}

// Swap identifiers, never team records.
fn translate_state(packet: &mut [u8]) -> bool {
    if home_team(packet).is_none() {
        return false;
    }
    for offset in [13, 18, 88] {
        packet[offset] = match packet[offset] {
            24 => 5,
            5 => 24,
            other => other,
        };
    }
    true
}
// RoboCupGameControlReturnData, version 4. Coordinates are already team-relative.
fn translate_return(packet: &mut [u8]) -> bool {
    if packet.len() != 32 || &packet[..4] != b"RGrt" || packet[4] != 4 || packet[6] != 24 {
        return false;
    }
    packet[6] = 5;
    true
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn state_packet() -> Vec<u8> {
        let mut packet = vec![0; 158];
        packet[..4].copy_from_slice(b"RGme");
        packet[4] = 20;
        packet[6] = 5;
        packet[7] = 1;
        packet[10] = 1;
        packet[12] = 1;
        packet[13] = 24;
        packet[18] = 24;
        packet[88] = 5;
        packet[22] = 1;
        packet[92] = 2;
        packet[104] = 6; // Away player 3, pick up.
        packet
    }
    #[test]
    fn jerseys_follow_team_numbers_and_keeper_changes() {
        use hsl_network_messages::TeamColor::*;
        let jerseys = Jerseys::default();
        let mut packet = state_packet();
        packet[19..22].copy_from_slice(&[2, 5, 1]);
        packet[89..92].copy_from_slice(&[3, 4, 2]);
        for _ in 0..2 {
            jerseys.update(&packet);
            let color = |team, number| jerseys.color(crate::RobotId { team, number });
            assert!(matches!(color(TeamId::Hulks, 1), Green));
            assert!(matches!(color(TeamId::Hulks, 2), Yellow));
            assert!(matches!(color(TeamId::Opponents, 1), Black));
            assert!(matches!(color(TeamId::Opponents, 2), White));
            let (first, second) = packet[18..].split_at_mut(70);
            first.swap_with_slice(second);
        }
        packet[21] = 2;
        jerseys.update(&packet);
        assert!(matches!(jerseys.color(crate::RobotId::FIRST), Yellow));
    }

    #[test]
    fn adapter_preserves_side_penalties_scores_and_kickoff_with_production_parser() {
        use hsl_network_messages::{GameControllerStateMessage, GamePhase, Team};
        for reverse_sides in [false, true] {
            for phase in [0, 1] {
                for kicking in [24, 5, 255] {
                    let mut packet = state_packet();
                    packet[9] = phase;
                    packet[13] = kicking;
                    if reverse_sides {
                        let (first, second) = packet[18..].split_at_mut(70);
                        first.swap_with_slice(second);
                    }
                    let before = packet.clone();
                    assert!(translate_state(&mut packet));
                    let parsed = GameControllerStateMessage::try_from(packet.as_slice()).unwrap();
                    assert_eq!(parsed.hulks_team_is_home_after_coin_toss, reverse_sides);
                    assert_eq!(parsed.hulks_team.score, 2);
                    assert_eq!(parsed.opponent_team.score, 1);
                    assert!(parsed.hulks_team.players[2].penalty.is_some());
                    assert!(parsed.opponent_team.players[2].penalty.is_none());
                    assert_eq!(
                        parsed.kicking_team,
                        match kicking {
                            24 => Some(Team::Opponent),
                            5 => Some(Team::Hulks),
                            _ => None,
                        }
                    );
                    if phase == 1 {
                        assert_eq!(
                            parsed.game_phase,
                            GamePhase::PenaltyShootout {
                                kicking_team: if kicking == 5 {
                                    Team::Hulks
                                } else {
                                    Team::Opponent
                                }
                            }
                        );
                    }
                    for i in 0..packet.len() {
                        if ![13, 18, 88].contains(&i) {
                            assert_eq!(packet[i], before[i]);
                        }
                    }
                }
            }
        }
        for size in [0, 4, 157, 159] {
            assert!(!translate_state(&mut vec![0; size]));
        }
        let mut packet = state_packet();
        packet[4] = 21;
        assert!(!translate_state(&mut packet));
        let mut packet = state_packet();
        packet[88] = 7;
        assert!(!translate_state(&mut packet));
        let mut returns: Vec<_> = (0..32).collect();
        returns[..4].copy_from_slice(b"RGrt");
        returns[4] = 4;
        returns[5] = 3;
        returns[6] = 24;
        let before = returns.clone();
        assert!(translate_return(&mut returns));
        assert_eq!(returns[6], 5);
        for i in 0..32 {
            if i != 6 {
                assert_eq!(returns[i], before[i]);
            }
        }
        returns[4] = 5;
        assert!(!translate_return(&mut returns));
    }
    #[tokio::test]
    async fn team_messages_reach_only_teammates_even_without_a_controller() {
        let mut network = Network::new(0, 0).await.unwrap();
        let mut robots = Vec::new();
        for team in TeamId::ALL {
            for _ in 0..2 {
                let connection = network.add_robot(team).await.unwrap();
                let socket = UdpSocket::bind(("127.0.0.1", connection.ports.team))
                    .await
                    .unwrap();
                robots.push((team, connection, socket));
            }
        }
        // Repeat from both players, including the sender as on a broadcast network.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            for sender in 0..2 {
                for team in robots.as_chunks::<2>().0 {
                    let (side, connection, socket) = &team[sender];
                    socket
                        .send_to(
                            &[side.wire_number(), sender as u8],
                            ("127.0.0.1", connection.ports.team_relay),
                        )
                        .await
                        .unwrap();
                }
                for (side, _, socket) in &robots {
                    let mut packet = [0; 8];
                    let size = socket.recv(&mut packet).await.unwrap();
                    assert_eq!(&packet[..size], &[side.wire_number(), sender as u8]);
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn both_sides_receive_their_view_and_return_distinct_team_ids() {
        let returns = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut network = Network::new(0, returns.local_addr().unwrap().port())
            .await
            .unwrap();
        let mut robots = Vec::new();
        for team in TeamId::ALL {
            let connection = network.add_robot(team).await.unwrap();
            let socket = UdpSocket::bind(("127.0.0.1", connection.ports.state))
                .await
                .unwrap();
            robots.push((team, connection, socket));
        }
        assert_ne!(robots[0].1.ports.team_relay, robots[1].1.ports.team_relay);
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender
            .send_to(&state_packet(), network.socket.local_addr().unwrap())
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let mut buffer = [0; 1024];
            for (team, connection, robot) in &robots {
                let (size, _) = robot.recv_from(&mut buffer).await.unwrap();
                let parsed =
                    hsl_network_messages::GameControllerStateMessage::try_from(&buffer[..size])
                        .unwrap();
                assert_eq!(
                    parsed.hulks_team_is_home_after_coin_toss,
                    *team == TeamId::Hulks
                );
                let mut packet = [0; 32];
                packet[..4].copy_from_slice(b"RGrt");
                packet[4] = 4;
                packet[5] = 1;
                packet[6] = 24;
                robot
                    .send_to(&packet, ("127.0.0.1", connection.ports.returns))
                    .await
                    .unwrap();
                let (size, _) = returns.recv_from(&mut buffer).await.unwrap();
                assert_eq!(size, 32);
                assert_eq!(buffer[5], 1);
                assert_eq!(buffer[6], team.wire_number());
            }
        })
        .await
        .unwrap();
    }

    #[cfg(all(unix, feature = "external"))]
    #[tokio::test]
    async fn native_and_external_teammates_share_the_relay() -> Result<()> {
        let mut network = Network::new(0, 0).await?;
        let native = network.add_robot(TeamId::Hulks).await?;
        let external = network
            .add_external(crate::RobotId {
                team: TeamId::Hulks,
                number: 2,
            })
            .await?;
        let socket = UdpSocket::bind(("127.0.0.1", native.ports.team)).await?;
        let mut buffer = [0; 8];
        let wait = std::time::Duration::from_secs(2);
        external.send(&[], &[vec![2]]).await?;
        let size = tokio::time::timeout(wait, socket.recv(&mut buffer)).await??;
        assert_eq!(&buffer[..size], &[2]);

        socket
            .send_to(&[1], ("127.0.0.1", native.ports.team_relay))
            .await?;
        let size = tokio::time::timeout(wait, socket.recv(&mut buffer)).await??;
        assert_eq!(&buffer[..size], &[1]);
        assert_eq!(external.inbox.lock().unwrap().team.take(), [vec![1]]);
        Ok(())
    }

    #[cfg(all(unix, feature = "external"))]
    #[tokio::test]
    async fn external_player_exchanges_native_packets_with_external_controller() {
        let controller = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let network = Network::new(0, controller.local_addr().unwrap().port())
            .await
            .unwrap();
        let player = network
            .add_external(crate::RobotId {
                team: TeamId::Opponents,
                number: 5,
            })
            .await
            .unwrap();
        let port = network.address().unwrap().port();
        let state = state_packet();
        controller
            .send_to(&state, ("127.0.0.1", port))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let packets = player.inbox.lock().unwrap().state.take();
                if !packets.is_empty() {
                    assert_eq!(packets, [state]);
                    break;
                }
                tokio::task::yield_now().await;
            }
            let mut reply = [0; 32];
            reply[..7].copy_from_slice(b"RGrt\x04\x05\x05");
            player.send(&reply, &[]).await.unwrap();
            let mut buffer = [0; 64];
            let (n, from) = controller.recv_from(&mut buffer).await.unwrap();
            assert_eq!(from.port(), port);
            assert_eq!(buffer[..n], reply);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn fans_out_raw_packets_and_preserves_every_robot_return() {
        let returns = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut network = Network::new(0, returns.local_addr().unwrap().port())
            .await
            .unwrap();
        let mut robots = Vec::new();
        for _ in 0..5 {
            let connection = network.add_robot(TeamId::Hulks).await.unwrap();
            let ports = connection.ports;
            let socket = UdpSocket::bind(("127.0.0.1", ports.state)).await.unwrap();
            robots.push((connection, socket));
        }
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender
            .send_to(
                b"RGme-real-payload",
                ("127.0.0.1", network.socket.local_addr().unwrap().port()),
            )
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let mut buffer = [0; 1024];
            for (index, (connection, robot)) in robots.iter().enumerate() {
                let (size, source) = robot.recv_from(&mut buffer).await.unwrap();
                assert_eq!(&buffer[..size], b"RGme-real-payload");
                robot
                    .send_to(&[index as u8], (source.ip(), connection.ports.returns))
                    .await
                    .unwrap();
            }
            let mut received = Vec::new();
            for _ in 0..5 {
                let (size, _) = returns.recv_from(&mut buffer).await.unwrap();
                assert_eq!(size, 1);
                received.push(buffer[0]);
            }
            received.sort();
            assert_eq!(received, [0, 1, 2, 3, 4]);
        })
        .await
        .unwrap();
        drop(robots);
        assert!(network.clients.lock().unwrap().is_empty());
    }
}
