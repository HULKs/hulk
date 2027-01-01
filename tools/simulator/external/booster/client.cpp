#include "robot.pb.h"
#include <algorithm>
#include <arpa/inet.h>
#include <booster/simulator.hpp>
#include <cerrno>
#include <condition_variable>
#include <cstdlib>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <stdexcept>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

namespace wire = simulator::k1::v1;
using namespace booster_interface::msg;
using booster::robot::RobotMode;

namespace {
struct Subscription {
  const void *owner;
  std::string topic;
  std::type_index type;
  booster::sim::Callback callback;
};
// A callback can close itself or another reader. Keep the current iteration
// stable and mark closed readers in all snapshots before the next delivery.
using Subscriptions = std::vector<std::shared_ptr<Subscription>>;
auto subscriptions = std::make_shared<Subscriptions>();
template <class T> void deliver(const std::string &topic, const T &message) {
  for (auto snapshot = subscriptions; const auto &sub : *snapshot)
    if (sub->owner && sub->type == typeid(T) && sub->topic == topic)
      sub->callback(&message);
}

struct Connection {
  int fd = -1;
  uint64_t sequence = 0;
  bool awaitingReply = false;
  wire::Request request;
  ~Connection() {
    if (fd >= 0)
      close(fd);
  }
  void transfer(char *bytes, size_t length, bool writing) {
    while (length) {
      const auto count = writing ? send(fd, bytes, length, MSG_NOSIGNAL)
                                 : recv(fd, bytes, length, 0);
      if (count < 0 && errno == EINTR)
        continue;
      if (count <= 0)
        throw std::runtime_error("K1 socket closed");
      bytes += count;
      length -= count;
    }
  }
  void read() {
    uint32_t size;
    transfer(reinterpret_cast<char *>(&size), 4, false);
    size = ntohl(size);
    if (!size || size > (1 << 20))
      throw std::runtime_error("bad K1 frame length");
    std::string bytes(size, '\0');
    transfer(bytes.data(), size, false);
    if (!request.ParseFromString(bytes) || request.sequence() != sequence)
      throw std::runtime_error("bad K1 frame or sequence");
    awaitingReply = true;
  }
  void write(wire::Reply &reply) {
    awaitingReply = false;
    reply.set_sequence(sequence++);
    auto bytes = reply.SerializeAsString();
    uint32_t size = htonl(bytes.size());
    transfer(reinterpret_cast<char *>(&size), 4, true);
    transfer(bytes.data(), bytes.size(), true);
  }
} connection;

std::optional<LowCmd> command;
std::optional<uint32_t> led;
RobotMode current = RobotMode::kUnknown;
// GetMode sees only host feedback. Keep the requested output separate even
// between sending a transition and receiving its acknowledgement.
RobotMode target = RobotMode::kDamping;
bool modePending = false;
std::mutex clockMutex;
std::condition_variable clockChanged;
// Only the control thread touches the socket. Publishers, timers and mode
// clients share the following clock and the output state under clockMutex.
uint64_t sampleNs = 0, originNs = 0;
uint64_t sampleMs = 0, dispatchedMs = 0;
uint64_t publishedMs = 0, lifetimeMs = 0;
std::map<const booster::sim::Timer *, uint64_t> deadlines;
bool closing = false;
const std::array<std::string, 22> names = {"head_yaw",
                                           "head_pitch",
                                           "left_shoulder_pitch",
                                           "left_shoulder_roll",
                                           "left_elbow_pitch",
                                           "left_elbow_yaw",
                                           "right_shoulder_pitch",
                                           "right_shoulder_roll",
                                           "right_elbow_pitch",
                                           "right_elbow_yaw",
                                           "left_hip_pitch",
                                           "left_hip_roll",
                                           "left_hip_yaw",
                                           "left_knee_pitch",
                                           "left_ankle_pitch",
                                           "left_ankle_roll",
                                           "right_hip_pitch",
                                           "right_hip_roll",
                                           "right_hip_yaw",
                                           "right_knee_pitch",
                                           "right_ankle_pitch",
                                           "right_ankle_roll"};
} // namespace

namespace booster::sim {
void subscribe(const void *owner, const std::string &topic,
               std::type_index type, Callback callback) {
  const bool supported =
      (topic == robot::b1::kTopicLowState && type == typeid(LowState)) ||
      (topic == "rt/device_gateway" && type == typeid(RobotStatusDdsMsg)) ||
      (topic == "rt/robot_states" && type == typeid(RobotStatesMsg)) ||
      ((topic == "rt/remote_controller_stat2" || topic == "rt/remote_controller_re") &&
       type == typeid(RemoteControllerState)) ||
      ((topic == "rt/button_event" || topic == "rt/button_even2" || topic == "rt/button_re") &&
       type == typeid(ButtonEventMsg));
  if (!supported || !callback)
    throw std::invalid_argument("unsupported K1 subscription or handler: " +
                                topic);
  unsubscribe(owner);
  subscriptions->push_back(
      std::make_shared<Subscription>(owner, topic, type, std::move(callback)));
}
void unsubscribe(const void *owner) {
  if (subscriptions.use_count() > 1)
    subscriptions = std::make_shared<Subscriptions>(*subscriptions);
  std::erase_if(*subscriptions, [owner](const auto &sub) {
    if (sub->owner != owner)
      return false;
    sub->owner = nullptr;
    return true;
  });
}
bool publish(const std::string &topic, const LowCmd &packet) {
  if (topic != robot::b1::kTopicJointCtrl || packet.cmd_type() != SERIAL ||
      packet.motor_cmd().size() != names.size())
    return false;
  std::lock_guard lock(clockMutex);
  if (closing)
    return false;
  command = packet;
  publishedMs = sampleMs;
  return true;
}
Setup connect(std::chrono::milliseconds commandLifetime) {
  auto path = std::getenv("SIMULATOR_SOCKET");
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  if (!path || strlen(path) >= sizeof(address.sun_path))
    throw std::runtime_error("invalid SIMULATOR_SOCKET");
  std::strcpy(address.sun_path, path);
  connection.fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (::connect(connection.fd, reinterpret_cast<sockaddr *>(&address),
                sizeof(address)))
    throw std::runtime_error("cannot connect to simulator");
  connection.read();
  if (commandLifetime.count() <= 0)
    throw std::invalid_argument("command lifetime must be positive");
  lifetimeMs = commandLifetime.count();
  const auto &setup = connection.request.setup();
  if (setup.version() != 1 || setup.step_ns() != 2000000 ||
      !std::equal(names.begin(), names.end(), setup.joint_names().begin(),
                  setup.joint_names().end()))
    throw std::runtime_error("unsupported K1 setup");
  return {setup.team(), setup.player(), setup.match_available(),
          setup.world_available(), setup.camera_available()};
}

const wire::Field &field() { return connection.request.setup().field(); }

const wire::Setup &matchSetup() {
  const auto &setup = connection.request.setup();
  if (!setup.match_available() || !setup.has_field() || !setup.player() ||
      setup.player() > static_cast<unsigned>(setup.walk_in_size()))
    throw std::runtime_error("missing match field or walk-in slot");
  return setup;
}

std::string configDirectory() {
  const auto *dir = std::getenv("SIMULATOR_CONFIG_DIR");
  if (!dir || !*dir)
    throw std::runtime_error("missing SIMULATOR_CONFIG_DIR");
  return dir;
}

void ready(unsigned worldEveryNSteps, unsigned cameraEveryNSteps,
           CameraFeatures features) {
  if (cameraEveryNSteps && !connection.request.setup().camera_available())
    throw std::runtime_error("camera unavailable");
  if (worldEveryNSteps && !connection.request.setup().world_available())
    throw std::runtime_error("world access disabled");
  wire::Reply response;
  auto *ready = response.mutable_ready();
  ready->set_version(1);
  ready->set_world_every_n_steps(worldEveryNSteps);
  ready->set_camera_every_n_steps(cameraEveryNSteps);
  switch (features) {
  case CameraFeatures::Default:
    break;
  case CameraFeatures::All:
    ready->set_camera_features(wire::ALL);
    break;
  case CameraFeatures::ObjectsOnly:
    ready->set_camera_features(wire::OBJECTS_ONLY);
    break;
  case CameraFeatures::MarkingsOnly:
    ready->set_camera_features(wire::MARKINGS_ONLY);
    break;
  }
  connection.write(response);
}

bool receive(uint64_t &timeNs) {
  connection.read();
  if (connection.request.has_stop()) {
    stopTimers();
    return false;
  }
  const auto &sample = connection.request.sensors();
  if (sample.joints_size() != static_cast<int>(names.size()) ||
      !sample.has_imu() || !wire::Mode_IsValid(sample.mode()) ||
      (connection.sequence > 1 && sample.time_ns() != sampleNs + 2000000))
    throw std::runtime_error("invalid K1 sample or clock");
  std::lock_guard lock(clockMutex);
  timeNs = sampleNs = sample.time_ns();
  if (connection.sequence == 1)
    originNs = sampleNs;
  sampleMs = (sampleNs - originNs) / 1000000;
  current = static_cast<RobotMode>(sample.mode());
  if (!modePending && current != target) {
    target = current;
    command.reset();
  }
  return true;
}

Timer::Timer() {
  std::lock_guard lock(clockMutex);
  deadlines.emplace(this, 0);
}
Timer::~Timer() {
  std::lock_guard lock(clockMutex);
  deadlines.erase(this);
  clockChanged.notify_all();
}
bool Timer::waitFor(unsigned ms) {
  if (!ms)
    throw std::invalid_argument("timer period must be positive");
  std::unique_lock lock(clockMutex);
  auto &deadline = deadlines.at(this);
  deadline = dispatchedMs + ms;
  clockChanged.notify_all();
  clockChanged.wait(lock, [&] { return dispatchedMs >= deadline || closing; });
  return !closing;
}
void stopTimers() {
  std::lock_guard lock(clockMutex);
  closing = true;
  clockChanged.notify_all();
}

void dispatchButton(ButtonEventMsg event) {
  deliver("rt/button_even2", event);
  deliver("rt/button_event", event);
  deliver("rt/button_re", event);
}

void dispatch() {
  const auto &sample = connection.request.sensors();
  for (const auto &button : sample.buttons())
    dispatchButton({button.button(), button.pressed() ? PRESS_DOWN : PRESS_UP});
  using robot::BodyControl;
  const auto mode = static_cast<RobotMode>(sample.mode());
  const auto body = mode == RobotMode::kCustom ? BodyControl::kCustom
                    : mode == RobotMode::kPrepare ? BodyControl::kPrepare
                    : BodyControl::kDamping;
  deliver("rt/robot_states", RobotStatesMsg{int(mode), int(body)});
  static const RobotStatusDdsMsg status;
  deliver("rt/device_gateway", status);
  LowState state;
  state.serial.reserve(names.size());
  for (const auto &joint : sample.joints())
    state.serial.push_back(
        {joint.q(), joint.dq(), joint.ddq(), joint.tau_est()});
  // No parallel ankle linkage or thermal model. Supply serial estimates by
  // index.
  state.parallel = state.serial;
  auto vector = [](const wire::Vector3 &v) {
    return std::array{v.x(), v.y(), v.z()};
  };
  const auto &imu = sample.imu();
  state.imu = {vector(imu.rpy()), vector(imu.gyro()), vector(imu.acc())};
  deliver(robot::b1::kTopicLowState, state);

  // Release workers after delivering this tick's sensors. Re-arming a
  // timer acknowledges that the worker finished publishing for this tick.
  std::unique_lock lock(clockMutex);
  dispatchedMs = sampleMs;
  clockChanged.notify_all();
  clockChanged.wait(lock, [] {
    return closing || std::ranges::all_of(deadlines, [](const auto &entry) {
             return entry.second > dispatchedMs;
           });
  });
}

const wire::Sensors &sensors() { return connection.request.sensors(); }
static void sendReply(const wire::MatchOutput *match) {
  wire::Reply response;
  auto &output = *response.mutable_actuators();
  if (match)
    *output.mutable_match() = *match;
  {
    std::lock_guard lock(clockMutex);
    output.set_mode(static_cast<wire::Mode>(target));
    if (led)
      output.set_led_rgb(*led);
    if (target == RobotMode::kCustom) {
      if (!command)
        throw std::runtime_error("missing Custom joint packet");
      const auto ageMs = sampleMs - publishedMs;
      if (ageMs >= lifetimeMs)
        throw std::runtime_error("expired Custom joint packet, age " +
                                 std::to_string(ageMs) + " ms");
      for (const auto &m : command->motor_cmd()) {
        auto &j = *output.add_joints();
        j.set_q(m.q());
        j.set_dq(m.dq());
        j.set_tau(m.tau());
        j.set_kp(m.kp());
        j.set_kd(m.kd());
      }
    } else {
      command.reset();
    }
    modePending = false;
  }
  connection.write(response);
}
void reply() { sendReply(nullptr); }
void reply(const wire::MatchOutput &output) { sendReply(&output); }

void reportError(const char *message) noexcept {
  stopTimers();
  if (!connection.awaitingReply)
    return;
  try {
    wire::Reply response;
    response.set_error(message);
    connection.write(response);
  } catch (...) {
    // The host may already have disconnected. Preserve the original error.
  }
}
void stopped() {
  wire::Reply response;
  response.mutable_stopped();
  connection.write(response);
}
} // namespace booster::sim
namespace booster::robot {
int b1::B1LocoClient::GetMode(GetModeResponse &response) {
  std::lock_guard lock(clockMutex);
  response.mode_ = current;
  return current == RobotMode::kUnknown ? -1 : 0;
}
int b1::B1LocoClient::ChangeMode(RobotMode mode) {
  if (mode != RobotMode::kCustom && mode != RobotMode::kDamping &&
      mode != RobotMode::kPrepare)
    return -1;
  std::lock_guard lock(clockMutex);
  if (closing)
    return -1;
  if (mode != target)
    command.reset();
  target = mode;
  modePending = true;
  return 0;
}
int light::LightControlClient::SetLEDLightColor(uint8_t r, uint8_t g,
                                                uint8_t b) {
  std::lock_guard lock(clockMutex);
  led = (uint32_t(r) << 16) | (uint32_t(g) << 8) | b;
  return 0;
}
int light::LightControlClient::StopLEDLightControl() {
  std::lock_guard lock(clockMutex);
  led.reset();
  return 0;
}
} // namespace booster::robot
