#pragma once

// Optional generated bindings for teams that also consume match observations.
#include "robot.pb.h"
#include <booster/simulator.hpp>

namespace booster::sim {
// Centre camera relative to the head pitch joint in assets/k1_robot.xml.
// Metres, radians. Positive pitch points the optical axis down.
namespace camera {
inline constexpr double x = 0.05868, y = 0.00002, z = 0.09849;
inline constexpr double pitch = 0.0037102401713805;
} // namespace camera


// Read static setup after connect() and before ready().
const simulator::k1::v1::Field &field();
// Both soccer adapters need a walk-in slot and a private overlay directory.
const simulator::k1::v1::Setup &matchSetup();
std::string configDirectory();
// Valid on the control thread between receive() and the next receive().
const simulator::k1::v1::Sensors &sensors();
void reply(const simulator::k1::v1::MatchOutput &output);
} // namespace booster::sim
