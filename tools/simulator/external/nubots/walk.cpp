#include <algorithm>
#include <cmath>

#include "utility/math/comparison.hpp"
#include "utility/math/euler.hpp"
#include "utility/onnx/ONNXRuntime.hpp"
#include "utility/platform/Booster/channel_factory.hpp"
#include <booster/simulator.hpp>
#include <nuclear>
#include <yaml-cpp/yaml.h>

using namespace booster::robot;
using b1::JointIndexK1;
using utility::math::euler::rpy_intrinsic_to_mat;
using Configuration = YAML::Node;
namespace sim = booster::sim;

// The fields used from the two NUClear messages. The real serial mapping
// in both directions is compiled from HardwareIO.cpp.
struct RawSensors {
  struct Servo {
    float present_position, present_velocity, present_current, temperature;
    bool torque_enabled;
  };
  struct {
    Servo head_pan, head_tilt;
    Servo l_shoulder_pitch, l_shoulder_roll, l_elbow, l_elbow_yaw;
    Servo r_shoulder_pitch, r_shoulder_roll, r_elbow, r_elbow_yaw;
    Servo l_hip_pitch, l_hip_roll, l_hip_yaw, l_knee, l_ankle_pitch,
        l_ankle_roll;
    Servo r_hip_pitch, r_hip_roll, r_hip_yaw, r_knee, r_ankle_pitch,
        r_ankle_roll;
  } servo;
  Eigen::Vector3f gyroscope, accelerometer, imu_rpy;
  NUClear::clock::time_point timestamp;
};
struct BoosterLowCmd {
  enum class CmdType { PARALLEL, SERIAL } cmd_type;
  struct Motor {
    uint32_t mode;
    float q, dq, tau, kp, kd, weight;
  };
  std::vector<Motor> motor_cmd;
};

class SimK1Walk {
#include "fields.inc"
public:
  SimK1Walk();
  void step(Eigen::Vector3d cmd);
  uint64_t updates() const { return tick; }

private:
  std::unique_ptr<RawSensors> latest;
  ChannelPtr<booster_interface::msg::LowState> low_state_channel;
  ChannelPtr<booster_interface::msg::LowCmd> low_cmd_channel;
  void publish(const BoosterLowCmd &cmd) {
#include "motors.inc"
    if (!low_cmd_channel->Write(&low))
      throw std::runtime_error("SDK rejected LowCmd");
  }
#include "servo.inc"
  void low_state_handler(const void *msg) {
#include "sensors.inc"
    latest = std::move(sensors);
  }
};

#include "helpers.inc"

SimK1Walk::SimK1Walk() {
  const Configuration config = YAML::LoadFile("config/SimK1Walk.yaml");
#include "settings.inc"
  policy =
      std::make_unique<utility::onnx::ONNXRuntime>(cfg.model_path, cfg.device);
  reset_policy_state();
  utility::platform::Booster::ensure_channel_factory();
#include "channels.inc"
}

void SimK1Walk::step(Eigen::Vector3d cmd) {
  if (!latest || latest->timestamp != NUClear::clock::now())
    throw std::runtime_error("missing current LowState");
  const auto &raw = *latest;
#include "walk.inc"
  publish(*low);
}

int main() {
  try {
    sim::connect();
    SimK1Walk controller;
    b1::B1LocoClient mode;
    if (mode.Init() || mode.ChangeMode(RobotMode::kCustom))
      throw std::runtime_error("Custom mode request failed");
    sim::ready();
    uint64_t ns, origin = 0;
    unsigned samples = 0;
    while (sim::receive(ns)) {
      if (samples == 0)
        origin = ns;
      ++samples;
      NUClear::clock::time =
          NUClear::clock::time_point(std::chrono::nanoseconds(ns));
      sim::dispatch();
      const uint64_t ms = (ns - origin) / 1000000;
      if (ms % 20 == 0)
        controller.step({ms >= 2000 && ms < 6000 ? 0.45 : 0.0, 0, 0});
      sim::reply();
    }
    std::cerr << samples << " body samples, " << controller.updates()
              << " policy updates\n";
    sim::stopped();
    return 0;
  } catch (const std::exception &error) {
    sim::reportError(error.what());
    std::cerr << error.what() << '\n';
    return 1;
  }
}
