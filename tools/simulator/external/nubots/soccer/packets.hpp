#pragma once
#include <nuclear>
// Preserve both native parsers, substituting only their UDP endpoints.
struct Referee : NUClear::dsl::word::UDP::Packet {};
struct Teammate : NUClear::dsl::word::UDP::Packet {};
struct ReturnPacket {
  std::string bytes;
};
struct TeamPacket {
  std::string bytes;
};
