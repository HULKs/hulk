#pragma once
#include <deque>
#include <string>
#include <vector>

// The simulator runs one process per player. Both native channels are drained
// by cognition, which runs less frequently than the hardware exchange.
namespace match_io {
inline std::deque<std::string> team, referee;
inline std::vector<std::string> sent;
inline std::string status;
inline unsigned receivedAt;
inline bool acceptReferee = true;
// Zero means the color has no unique team in the last referee packet.
unsigned teamForJersey(unsigned jersey);

struct RefereeSocket {
  bool setBlocking(bool) { return true; }
  bool bind(const char *, int) { return true; }
  void setTarget(const char *, int) {}
  unsigned getLastReadTimestamp() const { return receivedAt; }
  int read(char *buffer, size_t capacity, unsigned &from);
  bool write(const char *buffer, size_t length) {
    status.assign(buffer, length);
    return true;
  }
};
} // namespace match_io
