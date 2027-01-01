#include "transport.hpp"
#include "Tools/Communication/TeamMessageChannel.h"
#include "Network/RoboCupGameControlData.h"
#include <cstring>
#include <stdexcept>

static RoboCup::RoboCupGameControlData latest{};

unsigned match_io::teamForJersey(unsigned jersey) {
  // The wire enum reserves zero for UNKNOWN, followed by the HSL colors.
  unsigned number = 0;
  for (const auto &team : latest.teams)
    if (jersey == 1u + team.fieldPlayerColor ||
        (team.goalkeeper && jersey == 1u + team.goalkeeperColor)) {
      if (number)
        return 0;
      number = team.teamNumber;
    }
  return number;
}

int match_io::RefereeSocket::read(char *buffer, size_t capacity,
                                  unsigned &from) {
  from = 0;
  if (!acceptReferee || referee.empty())
    return 0;
  auto packet = std::move(referee.front());
  referee.pop_front();
  RoboCup::RoboCupGameControlData data;
  if (packet.size() != sizeof(data) || capacity != sizeof(data))
    throw std::runtime_error("invalid GameController packet size");
  // Unknown penalty codes become active players in B-Human release builds.
  // Stop before its strategy tries to assign more positions than it has.
  std::memcpy(&data, packet.data(), sizeof(data));
  for (const auto &team : data.teams) {
    unsigned active = 0;
    for (const auto &player : team.players) {
      if (player.penalty > PENALTY_SUBSTITUTE)
        throw std::runtime_error("invalid GameController penalty code " +
                                 std::to_string(player.penalty));
      active += player.penalty == PENALTY_NONE;
    }
    if (active > data.playersPerTeam)
      throw std::runtime_error("more active players than allowed by GameController");
  }
  latest = data;
  std::memcpy(buffer, packet.data(), capacity);
  return static_cast<int>(capacity);
}

void TeamMessageChannel::startLocal(int port, unsigned localId) {
  this->port = port;
  this->localId = localId;
}
void TeamMessageChannel::start(int port) { this->port = port; }
#ifdef K1_ROBOEIREANN
void TeamMessageChannel::trySetBroadcastTarget() {}
bool TeamMessageChannel::send() {
#else
void TeamMessageChannel::trySetWifiTarget() {}
void TeamMessageChannel::send() {
#endif
  if (out.length == 0 || out.length > sizeof(out.data))
    throw std::runtime_error("invalid outgoing native team packet");
  match_io::sent.emplace_back(reinterpret_cast<const char *>(out.data),
                              out.length);
#ifdef K1_ROBOEIREANN
  return true;
#endif
}
bool TeamMessageChannel::receive() {
  auto &queue = match_io::team;
  if (queue.empty())
    return false;
  const auto &packet = queue.front();
  if (packet.empty() || packet.size() > sizeof(in.data) || packet.size() > UINT8_MAX)
    throw std::runtime_error("invalid incoming native team packet");
  std::memcpy(in.data, packet.data(), packet.size());
  in.length = static_cast<uint8_t>(packet.size());
  queue.pop_front();
  return true;
}
