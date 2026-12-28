// Exercise the SDK through its public API. The socket peer checks every reply.
#include <booster/idl/b1/MotorCmd.h>
#include <booster/match.hpp>
#include <booster/robot/channel/channel_factory.hpp>
#include <thread>

using namespace booster::robot;
using namespace booster_interface::msg;
namespace sim = booster::sim;

static_assert(b1::kJointCntK1 == 22 && b1::kJointCnt == 23);
static_assert(int(b1::JointIndexK1::kLeftHipPitch) == 10);
static_assert(int(b1::JointIndexK1::kCrankDownRight) == 21);
static_assert(b1::NONE == 0 && b1::REMOVE == 0x606);

int main(int argc, char **argv) {
  if (argc != 2)
    return 2;
  const std::string action = argv[1];
  try {
    if (action == "strict")
      sim::connect(std::chrono::milliseconds(2));
    else
      sim::connect();
    ChannelFactory::Instance()->Init(0);
    b1::B1LocoClient mode;
    ChannelPublisher<LowCmd> publisher(b1::kTopicJointCtrl, true);
    publisher.InitChannel();
    ChannelSubscriber<LowState> sensors(b1::kTopicLowState, true);
    LowCmd packet;
    packet.motor_cmd(std::vector<MotorCmd>(b1::kJointCntK1));
    if (publisher.Write(&packet))
      throw std::runtime_error("accepted parallel commands");
    packet.cmd_type(SERIAL);
    packet.motor_cmd(std::vector<MotorCmd>(b1::kJointCnt));
    if (publisher.Write(&packet))
      throw std::runtime_error("accepted a T1 packet");
    packet.motor_cmd(std::vector<MotorCmd>(b1::kJointCntK1));
    sensors.InitChannel([&](const void *message) {
      auto &state = *static_cast<const LowState *>(message);
      packet.motor_cmd()[0].q(state.motor_state_serial().at(0).q());
      if (action == "callback" && !publisher.Write(&packet))
        throw std::runtime_error("callback publish failed");
    });
    // A direct factory channel and a typed wrapper may share the same topic.
    ChannelPtr<LowState> reader;
    ChannelPtr<LowCmd> writer;
    ChannelSubscriber<LowState> pending(b1::kTopicLowState);
    int deliveries = 0;
    auto factory = ChannelFactory::Instance();
    if (action == "factory") {
      reader = factory->CreateRecvChannel<LowState>(
          b1::kTopicLowState, [&](const void *msg) {
            const auto &sensor =
                static_cast<const LowState *>(msg)->motor_state_serial().at(0);
            if (!sensor.mode() || ++deliveries != 1)
              throw std::runtime_error(
                  "unexpected motor state or duplicate delivery");
            packet.motor_cmd()[0].mode(sensor.mode());
            factory->CloseReader(b1::kTopicLowState);
            pending.CloseChannel();
          });
      pending.InitChannel([](const void *) {
        throw std::runtime_error("delivered to a closed reader");
      });
      writer = factory->CreateSendChannel<LowCmd>(b1::kTopicJointCtrl);
    }
    int presses = 0;
    auto press = [&](const void *) { ++presses; };
    ChannelSubscriber<ButtonEventMsg> button("rt/button_event", press, true);
    ChannelSubscriber<ButtonEventMsg> legacy("rt/button_even2", press);
    ChannelSubscriber<ButtonEventMsg> reButton("rt/button_re", press);
    int currentMode = -1;
    ChannelSubscriber<RobotStatesMsg> states("rt/robot_states", [&](const void *msg) {
      currentMode = static_cast<const RobotStatesMsg *>(msg)->current_mode();
    });
    states.InitChannel();
    reButton.InitChannel();
    button.InitChannel();
    legacy.InitChannel();
    if (action == "topic") {
      ChannelSubscriber<LowState> invalid("rt/no_such_topic");
      invalid.InitChannel([](const void *) {});
    }
    if (action == "modes")
      mode.ChangeMode(RobotMode::kPrepare);
    else
      mode.ChangeMode(RobotMode::kCustom);

    sim::Timer motion, lights;
    std::jthread motorWorker([&](std::stop_token stop) {
      std::stop_callback cancel(stop, sim::stopTimers);
      while (motion.waitFor(20))
        if (action == "workers")
          publisher.Write(&packet);
    });
    std::jthread lightWorker([&](std::stop_token stop) {
      std::stop_callback cancel(stop, sim::stopTimers);
      light::LightControlClient led;
      unsigned ticks = 0;
      while (lights.waitFor(4))
        led.SetLEDLightColor(0, 0, ++ticks);
    });

    if (action == "objects")
      sim::ready(0, 10, sim::CameraFeatures::ObjectsOnly);
    else
      sim::ready(action == "match" ? 10 : 0);
    uint64_t time;
    unsigned tick = 0;
    while (sim::receive(time)) {
      sim::dispatch();
      if (!tick && action != "modes" && action != "callback") {
        if (presses != 3 || currentMode != int(RobotMode::kDamping) ||
            !publisher.Write(&packet))
          throw std::runtime_error("button delivery or publish failed");
      }
      if (writer) {
        if (deliveries != 1 || packet.motor_cmd()[0].mode() != 1 ||
            !writer->Write(&packet))
          throw std::runtime_error("factory channel failed");
        factory->CloseWriter(b1::kTopicJointCtrl);
        if (writer->Write(&packet))
          throw std::runtime_error("closed writer still active");
        writer = factory->CreateSendChannel<LowCmd>(b1::kTopicJointCtrl);
      }
      if (action == "switch" && tick == 1)
        mode.ChangeMode(RobotMode::kDamping);
      if (action == "switch" && tick == 2)
        mode.ChangeMode(RobotMode::kCustom);
      if (action == "match") {
        const auto &s = sim::sensors();
        if (!s.has_world() || s.world().self_pose().x() != 1.25f ||
            !s.has_match() || s.match().team_packets_size() != 1 ||
            s.match().whistle_times_ns_size() != 1 ||
            s.match().whistle_times_ns(0) != time)
          throw std::runtime_error("missing world or match input");
        simulator::k1::v1::MatchOutput out;
        out.add_team_packets(s.match().team_packets(0));
        out.set_penalized(true);
        sim::reply(out);
      } else {
        sim::reply();
      }
      if (!tick && action == "modes")
        mode.ChangeMode(RobotMode::kDamping);
      ++tick;
    }
    sim::stopped();
    return 0;
  } catch (const std::exception &e) {
    sim::reportError(e.what());
    return 1;
  }
}
