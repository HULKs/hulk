#pragma once

// Source compatibility for the K1 motion subset. The protocol is private to
// client.cpp.
#include <array>
#include <atomic>
#include <chrono>
#include <concepts>
#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <stdexcept>
#include <string>
#include <typeindex>
#include <utility>
#include <vector>

namespace booster_interface::msg {
enum CmdType : uint32_t { PARALLEL, SERIAL };
using CommandType = CmdType;
enum ButtonEventType {
  PRESS_DOWN, PRESS_UP, SINGLE_CLICK, DOUBLE_CLICK, TRIPLE_CLICK,
  LONG_PRESS_START, LONG_PRESS_HOLD, LONG_PRESS_END
};
struct RobotStatesMsg {
  int mode, body;
  int current_mode() const { return mode; }
  int current_body_control() const { return body; }
  std::array<int, 0> current_actions() const { return {}; }
};
struct ButtonEventMsg {
  int code;
  ButtonEventType edge;
  int button() const { return code; }
  ButtonEventType event() const { return edge; }
};
struct MotorState {
  float position, velocity, acceleration, torque;
  float q() const { return position; }
  float dq() const { return velocity; }
  float ddq() const { return acceleration; }
  float tau_est() const { return torque; }
  unsigned char temperature() const { return 25; }
  // The simulator has no individual motor power switches.
  uint8_t mode() const { return 1; }
};
struct ImuState {
  std::array<float, 3> angles, rates, acceleration;
  const auto &rpy() const { return angles; }
  const auto &gyro() const { return rates; }
  const auto &acc() const { return acceleration; }
};
struct LowState {
  std::vector<MotorState> serial, parallel;
  ImuState imu;
  const auto &motor_state_serial() const { return serial; }
  const auto &motor_state_parallel() const { return parallel; }
  const auto &imu_state() const { return imu; }
};
class MotorCmd {
  uint8_t mode_ = 0;

public:
  void mode(uint8_t value) { mode_ = value; }
  uint8_t mode() const { return mode_; }
  uint8_t &mode() { return mode_; }
#define MOTOR_FIELD(name)                                                      \
private:                                                                       \
  float name##_{};                                                             \
                                                                               \
public:                                                                        \
  void name(float value) { name##_ = value; }                                  \
  float name() const { return name##_; }
  MOTOR_FIELD(q)
  MOTOR_FIELD(dq)
  MOTOR_FIELD(tau)
  MOTOR_FIELD(kp)
  MOTOR_FIELD(kd)
  MOTOR_FIELD(weight)
#undef MOTOR_FIELD
};
class LowCmd {
  CommandType type = PARALLEL;
  std::vector<MotorCmd> motors;

public:
  void cmd_type(CommandType value) { type = value; }
  CommandType cmd_type() const { return type; }
  void motor_cmd(std::vector<MotorCmd> values) { motors = std::move(values); }
  auto &motor_cmd() { return motors; }
  const auto &motor_cmd() const { return motors; }
};
struct RobotDdsBatteryStatus {
  int soc() const { return 100; }
};
struct RobotDdsJointStatus {
  bool is_connected() const { return true; }
};
struct RobotStatusDdsMsg {
  std::vector<RobotDdsJointStatus> joints{22};
  std::vector<RobotDdsBatteryStatus> battery{1};
  const auto &joint_vec() const { return joints; }
  const auto &battery_vec() const { return battery; }
};
// No virtual gamepad is connected.
struct RemoteControllerState {
  int event() const { return 0; }
  float lx() const { return 0; }
  float ly() const { return 0; }
  float rx() const { return 0; }
  float ry() const { return 0; }
  bool hat_c() const { return false; }
  bool hat_l() const { return false; }
  bool hat_lu() const { return false; }
  bool hat_ld() const { return false; }
  bool hat_r() const { return false; }
  bool hat_ru() const { return false; }
  bool hat_rd() const { return false; }
  bool hat_u() const { return false; }
  bool hat_d() const { return false; }
  bool x() const { return false; }
  bool a() const { return false; }
  bool b() const { return false; }
  bool y() const { return false; }
  bool lb() const { return false; }
  bool rb() const { return false; }
  bool lt() const { return false; }
  bool rt() const { return false; }
  bool back() const { return false; }
  bool start() const { return false; }
  bool ls() const { return false; }
  bool rs() const { return false; }
};
} // namespace booster_interface::msg

namespace booster::sim {
using Callback = std::function<void(const void *)>;
void subscribe(const void *owner, const std::string &topic,
               std::type_index type, Callback callback);
void unsubscribe(const void *owner);
bool publish(const std::string &topic,
             const booster_interface::msg::LowCmd &cmd);

// Call from a single control thread. Dispatch invokes the SDK callbacks
// synchronously.
struct Setup {
  unsigned team, player;
  bool matchAvailable, worldAvailable, cameraAvailable;
};
// Exclusive command lifetime on the simulation clock. Use 2 ms for strict
// per-frame publication. A stale or missing Custom packet fails the session.
Setup connect(
    std::chrono::milliseconds commandLifetime = std::chrono::milliseconds(20));
enum class CameraFeatures { Default, All, ObjectsOnly, MarkingsOnly };
void ready(unsigned worldEveryNSteps = 0, unsigned cameraEveryNSteps = 0,
           CameraFeatures features = CameraFeatures::Default);
bool receive(uint64_t &timeNs);
void dispatch();
void dispatchButton(booster_interface::msg::ButtonEventMsg event);
void reply();
void stopped();
void reportError(const char *message) noexcept;

// Register one timer per worker before starting the control loop. A due
// worker must finish its work and wait again (or destroy its timer) before
// dispatch returns. Stop wakes all workers and makes waitFor return false.
class Timer {
public:
  Timer();
  Timer(const Timer &) = delete;
  Timer &operator=(const Timer &) = delete;
  ~Timer();
  bool waitFor(unsigned ms);
};
void stopTimers();
} // namespace booster::sim

namespace booster::common {}
namespace booster::robot {
enum class RobotMode { kUnknown = -1, kDamping = 0, kPrepare = 1, kWalking = 2,
                       kCustom = 3, kSoccer = 4 };
enum class BodyControl {
  kUnknown = 0, kDamping = 1, kPrepare = 2, kHumanlikeGait = 3, kSoccerGait = 5,
  kCustom = 6, kGetUp = 7, kShoot = 9, kInsideFoot = 10, kGoalie = 11, kWBCGait = 12
};
namespace b1 {
inline constexpr char kTopicJointCtrl[] = "rt/joint_ctrl";
inline constexpr char kTopicLowState[] = "rt/low_state";
enum RemoteControllerEvent {
  NONE = 0,
  AXIS = 0x600,
  HAT = 0x602,
  BUTTON_DOWN = 0x603,
  BUTTON_UP = 0x604,
  REMOVE = 0x606
};

inline constexpr size_t kJointCntK1 = 22;
enum class JointIndexK1 {
  kHeadYaw,
  kHeadPitch,
  kLeftShoulderPitch,
  kLeftShoulderRoll,
  kLeftElbowPitch,
  kLeftElbowYaw,
  kRightShoulderPitch,
  kRightShoulderRoll,
  kRightElbowPitch,
  kRightElbowYaw,
  kLeftHipPitch,
  kLeftHipRoll,
  kLeftHipYaw,
  kLeftKneePitch,
  kCrankUpLeft,
  kCrankDownLeft,
  kRightHipPitch,
  kRightHipRoll,
  kRightHipYaw,
  kRightKneePitch,
  kCrankUpRight,
  kCrankDownRight
};
// The SDK's unqualified layout is T1. Never interpret it as K1 at runtime.
inline constexpr size_t kJointCnt = 23;
enum class JointIndex {
  kHeadYaw,
  kHeadPitch,
  kLeftShoulderPitch,
  kLeftShoulderRoll,
  kLeftElbowPitch,
  kLeftElbowYaw,
  kRightShoulderPitch,
  kRightShoulderRoll,
  kRightElbowPitch,
  kRightElbowYaw,
  kWaist,
  kLeftHipPitch,
  kLeftHipRoll,
  kLeftHipYaw,
  kLeftKneePitch,
  kCrankUpLeft,
  kCrankDownLeft,
  kRightHipPitch,
  kRightHipRoll,
  kRightHipYaw,
  kRightKneePitch,
  kCrankUpRight,
  kCrankDownRight
};
struct GetModeResponse {
  RobotMode mode_ = RobotMode::kUnknown;
};
struct B1LocoClient {
  int Init() { return 0; }
  int GetMode(GetModeResponse &response);
  int ChangeMode(RobotMode mode);
};
} // namespace b1
namespace light {
struct LightControlClient {
  int Init() { return 0; }
  int SetLEDLightColor(uint8_t r, uint8_t g, uint8_t b);
  int StopLEDLightControl();
};
} // namespace light
// The SDK exposes both typed wrappers and direct factory channels.
// Share registration and writer lifetime between the two APIs.
template <class T> class Channel {
  std::string topic;
  bool reading = false;
  std::atomic_bool active = false;

public:
  explicit Channel(std::string name) : topic(std::move(name)) {}
  Channel(const Channel &) = delete;
  ~Channel() { CloseReader(); }
  const std::string &GetChannelName() const { return topic; }
  void OpenReader(sim::Callback handler) {
    sim::subscribe(this, topic, typeid(T), std::move(handler));
    reading = true;
  }
  void CloseReader() {
    if (std::exchange(reading, false))
      sim::unsubscribe(this);
  }
  void OpenWriter() {
    if (topic != b1::kTopicJointCtrl ||
        !std::same_as<T, booster_interface::msg::LowCmd>)
      throw std::invalid_argument("unsupported K1 publisher: " + topic);
    active = true;
  }
  void CloseWriter() { active = false; }
  bool Write(const T *command) {
    return active && command && sim::publish(topic, *command);
  }
};

template <class T> using ChannelPtr = std::shared_ptr<Channel<T>>;

// The simulator socket replaces DDS. Channel setup accepts SDK domain,
// interface and reliability arguments for source compatibility.
struct ChannelFactory {
  static ChannelFactory *Instance() {
    static ChannelFactory factory;
    return &factory;
  }
  void Init(int32_t, const std::string & = {}) {}
  void InitDefault(int32_t) {}
  template <class T>
  ChannelPtr<T> CreateRecvChannel(const std::string &name,
                                  sim::Callback handler, bool = false) {
    auto channel = std::make_shared<Channel<T>>(name);
    channel->OpenReader(std::move(handler));
    CloseReader(name);
    readers[name] = [weak = std::weak_ptr(channel)] {
      if (auto c = weak.lock())
        c->CloseReader();
    };
    return channel;
  }
  template <class T>
  ChannelPtr<T> CreateSendChannel(const std::string &name, bool = false) {
    auto channel = std::make_shared<Channel<T>>(name);
    channel->OpenWriter();
    CloseWriter(name);
    writers[name] = [weak = std::weak_ptr(channel)] {
      if (auto c = weak.lock())
        c->CloseWriter();
    };
    return channel;
  }
  void CloseReader(const std::string &name) {
    if (auto entry = readers.extract(name))
      entry.mapped()();
  }
  void CloseWriter(const std::string &name) {
    if (auto entry = writers.extract(name))
      entry.mapped()();
  }

private:
  std::map<std::string, std::function<void()>> readers, writers;
};

template <class T> class ChannelSubscriber : public Channel<T> {
  sim::Callback callback;

public:
  explicit ChannelSubscriber(std::string topic, bool = false)
      : Channel<T>(std::move(topic)) {}
  template <std::invocable<const void *> Handler>
  ChannelSubscriber(std::string topic, Handler &&handler, bool = false)
      : Channel<T>(std::move(topic)), callback(std::forward<Handler>(handler)) {
  }
  void InitChannel(sim::Callback handler) {
    callback = std::move(handler);
    InitChannel();
  }
  void InitChannel() { this->OpenReader(callback); }
  void CloseChannel() { this->CloseReader(); }
};
template <class T> class ChannelPublisher : public Channel<T> {
public:
  explicit ChannelPublisher(std::string topic, bool = false)
      : Channel<T>(std::move(topic)) {}
  void InitChannel() { this->OpenWriter(); }
  void CloseChannel() { this->CloseWriter(); }
};
} // namespace booster::robot
