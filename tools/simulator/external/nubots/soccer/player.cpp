#include <booster/match.hpp>
#include "clock.hpp"
#include "field.hpp"
#include "packets.hpp"
#include "extension/FileWatch.hpp"
#include "message/platform/RawSensors.hpp"
#include "message/input/GameState.hpp"
#include "message/input/Sensors.hpp"
#include "message/localisation/Field.hpp"
#include "message/input/Whistle.hpp"
#include "message/input/Buttons.hpp"
#include "message/input/Image.hpp"
#include "message/booster/BoosterLowCmd.hpp"
#include "message/behaviour/state/Stability.hpp"
#include "message/support/GlobalConfig.hpp"
#include "message/vision/Ball.hpp"
#include "message/vision/FieldIntersections.hpp"
#include "message/vision/Robot.hpp"
#include "message/vision/Goal.hpp"
#include "utility/vision/projection.hpp"
#include <atomic>
#include <iostream>
#include <optional>
#include <syncstream>
using namespace std::chrono_literals;
namespace wire = simulator::k1::v1;
namespace sim = ::booster::sim;
using namespace message;
using namespace Eigen;
void install_role(NUClear::PowerPlant &plant);

struct Player : NUClear::Reactor {
  ::booster::robot::b1::B1LocoClient mode;
  wire::MatchOutput out;
  bool started = false, failed = false;
  // Reserve zero for unset times in team messages. Each half starts a fresh process.
  static constexpr auto epoch = NUClear::clock::time_point(100s);
  uint64_t origin = 0;
  int commands = 0;
  const double ball_radius = sim::field().ball_radius();
  using Raw = platform::RawSensors;

  Player(std::unique_ptr<NUClear::Environment> e, SimulationClock &clock, unsigned number)
      : Reactor(std::move(e)) {
    // Load immutable YAML once on registration instead of watching for edits.
    on<Trigger<extension::FileWatchRequest>>().then([](const extension::FileWatchRequest &request) {
      // Loading the base file also merges the absolute per-player overlay.
      if (request.path.is_absolute())
        return;
      extension::FileWatch watch{request.path, extension::FileWatch::CHANGED};
      extension::FileWatch::FileWatchStore::value = &watch;
      auto task = request.reaction->get_task(true);
      extension::FileWatch::FileWatchStore::value = nullptr;
      if (task)
        task->run();
    });
    // Give native localisation warnings and recovery transitions the same
    // player and half-relative timestamp, even with six interleaved clients.
    auto trace = [number](const auto &...parts) {
      auto ms =
          std::chrono::duration_cast<std::chrono::milliseconds>(NUClear::clock::now() - epoch);
      std::osyncstream line(std::cerr);
      line << "NUbots " << number << " +" << ms.count() << "ms ";
      (line << ... << parts) << '\n';
    };
    // Match Sensors.cpp when the native role resets its field frame.
    on<Trigger<localisation::ResetFieldLocalisation>>().then([this] { reset_odometry = true; });
    using Stability = message::behaviour::state::Stability;
    on<Trigger<Stability>>().then([trace](const Stability &state) {
      if (state.value == Stability::FALLEN)
        trace("get-up started");
      else if (state.value == Stability::STANDING)
        trace("get-up completed");
    });
    on<Trigger<NUClear::message::LogMessage>>().then(
        [trace](const NUClear::message::LogMessage &log) {
          if (log.level >= NUClear::LogLevel::WARN)
            trace(log.reactor_name, " ", log.message);
        });
    on<Trigger<NUClear::message::ReactionStatistics>>().then(
        [this](const NUClear::message::ReactionStatistics &stat) {
          if (stat.exception)
            try {
              std::rethrow_exception(stat.exception);
            } catch (const std::exception &ex) {
              fail(ex.what());
            }
        });
    on<Trigger<message::booster::BoosterLowCmd>>().then(
        [this](const message::booster::BoosterLowCmd &input) {
          if (input.cmd_type != message::booster::BoosterLowCmd::CmdType::SERIAL)
            throw std::runtime_error("parallel linkage unavailable");
          booster_interface::msg::LowCmd cmd;
          cmd.cmd_type(booster_interface::msg::SERIAL);
          for (const auto &m : input.motor_cmd) {
            auto &j = cmd.motor_cmd().emplace_back();
            j.mode(m.mode);
            j.q(m.q);
            j.dq(m.dq);
            j.kp(m.kp);
            j.kd(m.kd);
            j.tau(m.tau);
            j.weight(m.weight);
          }
          if (mode.ChangeMode(::booster::robot::RobotMode::kCustom) ||
              !sim::publish("rt/joint_ctrl", cmd))
            fail("invalid servo command");
          ++commands;
        });
    on<Trigger<ReturnPacket>>().then(
        [this](const ReturnPacket &p) { out.set_game_controller_return(p.bytes); });
    on<Trigger<TeamPacket>>().then([this](const TeamPacket &p) { out.add_team_packets(p.bytes); });
    on<Trigger<input::GameState>>().then([this](const input::GameState &g) {
      out.set_penalized(g.self.penalty_reason != input::GameState::PenaltyReason::UNPENALISED);
      out.set_second_half_initialized(!g.first_half && g.phase == input::GameState::Phase::INITIAL);
    });
    // Global idle covers Director as well as the default pool. Only
    // reply once all work caused by the preceding sample has drained.
    on<Idle<>>().then([this, &clock] {
      try {
        if (started) {
          sim::reply(out);
          out.clear_game_controller_return();
          out.clear_team_packets();
        } else
          sim::ready(0, 10);
        uint64_t ns;
        if (!sim::receive(ns)) {
          powerplant.shutdown();
          return;
        }
        if (!started) {
          origin = ns;
          started = true;
          mode.ChangeMode(::booster::robot::RobotMode::kPrepare);
        }
        const auto now = epoch + std::chrono::nanoseconds(ns - origin);
        NUClear::clock::set_clock(now, 0);
        sim::dispatch();
        const auto &s = sim::sensors();
        if (s.has_world())
          throw std::runtime_error("unexpected world access");
        for (auto &p : s.match().game_controller()) {
          if (p.size() != 158)
            throw std::runtime_error("wrong referee packet size");
          receive<Referee>(p);
        }
        for (auto &p : s.match().team_packets())
          receive<Teammate>(p);
        for (auto t : s.match().whistle_times_ns())
          emit(std::make_unique<input::Whistle>(now - std::chrono::nanoseconds(ns - t), 1.f));
        body(s);
        // One operator activation enables the native fall-recovery
        // task. Soccer owns all subsequent decisions.
        if (ns == origin)
          emit(std::make_unique<input::ButtonMiddleDown>());
        clock.run_due();
      } catch (const std::exception &ex) {
        fail(ex.what());
      }
    });
  }
  void fail(const char *reason) {
    std::cerr << reason << "\n";
    failed = true;
    sim::reportError(reason);
    powerplant.shutdown();
  }
  template <class P> void receive(const std::string &data) {
    auto packet = std::make_unique<P>();
    packet->valid = true;
    packet->remote.address = "127.0.0.1";
    packet->payload.assign(data.begin(), data.end());
    emit(std::move(packet));
  }
  Isometry3d trunk = Isometry3d::Identity();
  Vector3d feet[2];
  std::optional<double> initial_yaw;
  std::atomic<bool> reset_odometry{false};
  void body(const wire::Sensors &s);
  void see(const wire::CameraFrame &f, const Isometry3d &camera);
};
int main() {
  try {
    auto slot = sim::connect(42ms);
    if (!slot.matchAvailable || !slot.cameraAvailable)
      throw std::runtime_error("NUbots requires a match with camera detections");
    const auto profile = sim::configDirectory();
    configureField(profile);
    NUClear::clock::set_clock(Player::epoch, 0);
    NUClear::Configuration config;
    config.default_pool_concurrency = 1;
    const char *args[] = {profile.c_str()};
    NUClear::PowerPlant plant(config, 1, args);
    auto &timer = plant.install<SimulationClock>();
    auto &player = plant.install<Player>(timer, slot.player);
    plant.emit(std::make_unique<support::GlobalConfig>(slot.player, slot.team));
    install_role(plant);
    plant.start();
    if (player.failed)
      return 1;
    sim::stopped();
    std::osyncstream(std::cerr) << "NUbots " << slot.player << " applied " << player.commands
                                << " policy outputs\n";
    return 0;
  } catch (const std::exception &e) {
    sim::reportError(e.what());
    std::cerr << e.what() << "\n";
    return 1;
  }
}

// Replace the two firmware measurements (head pose and planar odometry)
// using only the IMU and serial encoder feedback. Integrate the lower sole
// as the planted foot. There is no field origin in this frame.
void Player::body(const wire::Sensors &s) {
  auto raw = std::make_unique<Raw>();
  raw->timestamp = NUClear::clock::now();
  raw->battery = 100;
  auto vec = [](const wire::Vector3 &p) { return Vector3f(p.x(), p.y(), p.z()); };
  raw->imu_rpy = vec(s.imu().rpy());
  raw->gyroscope = vec(s.imu().gyro());
  raw->accelerometer = vec(s.imu().acc());
  // The setup handshake validates the K1 serial joint order.
  auto &j = raw->servo;
  Raw::Servo *serial[] = {&j.head_pan,      &j.head_tilt,   &j.l_shoulder_pitch, &j.l_shoulder_roll,
                          &j.l_elbow,       &j.l_elbow_yaw, &j.r_shoulder_pitch, &j.r_shoulder_roll,
                          &j.r_elbow,       &j.r_elbow_yaw, &j.l_hip_pitch,      &j.l_hip_roll,
                          &j.l_hip_yaw,     &j.l_knee,      &j.l_ankle_pitch,    &j.l_ankle_roll,
                          &j.r_hip_pitch,   &j.r_hip_roll,  &j.r_hip_yaw,        &j.r_knee,
                          &j.r_ankle_pitch, &j.r_ankle_roll};
  for (int i = 0; i < 22; i++) {
    serial[i]->present_position = s.joints(i).q();
    serial[i]->present_velocity = s.joints(i).dq();
  }
  const auto &imu = s.imu().rpy();
  const auto x = Vector3d::UnitX(), y = Vector3d::UnitY(), z = Vector3d::UnitZ();
  auto q = [&](int i) { return s.joints(i).q(); };
  if (reset_odometry.exchange(false)) {
    initial_yaw.reset();
    trunk.translation().setZero();
  }
  double yaw = imu.z() - initial_yaw.value_or(imu.z());
  trunk.linear() = (AngleAxisd(yaw, z) * AngleAxisd(imu.y(), y) * AngleAxisd(imu.x(), x)).matrix();
  Vector3d now[2];
  for (int side : {0, 1}) {
    int i = 10 + side * 6;
    now[side] =
        trunk.linear() *
        (Translation3d(0, side ? -.096 : .096, -.077) * AngleAxisd(q(i), y) *
         Translation3d(0, 0, -.026) * AngleAxisd(q(i + 1), x) * Translation3d(.012, 0, -.0485) *
         AngleAxisd(q(i + 2), z) * Translation3d(-.014, 0, -.117) * AngleAxisd(q(i + 3), y) *
         Translation3d(.000197, .0002, -.24519) * AngleAxisd(q(i + 4), y) *
         AngleAxisd(q(i + 5), x) * Vector3d(.025, 0, -.038));
  }
  int support = now[0].z() < now[1].z() ? 0 : 1;
  if (initial_yaw && trunk.linear()(2, 2) > .7)
    trunk.translation() += feet[support] - now[support];
  if (!initial_yaw)
    initial_yaw = imu.z();
  for (int i : {0, 1})
    feet[i] = now[i];
  trunk.translation().z() = -now[support].z();
  emit(std::move(raw));
  if (!s.has_camera())
    return;
  if (s.camera().time_ns() != s.time_ns())
    throw std::runtime_error("stale detections");
  // MuJoCo looks along camera -Z. After the camera_body -pi/2 rotation
  // this is +X in NUbots, with the MJCF's positive pitch pointing down.
  namespace mount = sim::camera;
  const Isometry3d camera = trunk * Translation3d(.0056, 0, .2479) * AngleAxisd(q(0), z) *
                            AngleAxisd(q(1), y) * Translation3d(mount::x, mount::y, mount::z) *
                            AngleAxisd(mount::pitch, y);
  auto sensors = std::make_unique<input::Sensors>();
  sensors->timestamp = NUClear::clock::now();
  sensors->Htw = trunk.inverse();
  sensors->Hrw =
      (Translation3d(trunk.translation().x(), trunk.translation().y(), 0) * AngleAxisd(yaw, z))
          .inverse();
  sensors->Hcw = camera.inverse();
  sensors->battery = 100;
  emit(std::move(sensors));
  see(s.camera(), camera);
}

void Player::see(const wire::CameraFrame &f, const Isometry3d &camera) {
  auto image = std::make_unique<input::Image>();
  image->dimensions << f.width(), f.height();
  auto &lens = image->lens;
  const double w = f.width();
  const Vector2d size(1., f.height() / w);
  lens.projection = input::Image::Lens::Projection::RECTILINEAR;
  lens.focal_length = f.fx() / w;
  lens.k.setZero();
  lens.centre = (size * .5 - Vector2d(f.cx(), f.cy()) / w).cast<float>();
  auto balls = std::make_unique<vision::Balls>();
  auto goals = std::make_unique<vision::Goals>();
  auto robots = std::make_unique<vision::Robots>();
  auto lines = std::make_unique<vision::FieldIntersections>();
  auto stamp = [&](auto &m) {
    m->timestamp = NUClear::clock::now();
    m->Hcw = camera.inverse();
  };
  stamp(image);
  stamp(balls);
  stamp(goals);
  stamp(robots);
  stamp(lines);
  using Box = wire::Detection;
  using Intersection = vision::FieldIntersection;
  for (const auto &b : f.objects()) {
    auto ray = [&](double v) {
      return utility::vision::unproject(Vector2d((b.min().x() + b.max().x()) / (2 * w), v / w),
                                        lens, size);
    };
    auto d = ray((b.label() == Box::ROBOT || b.label() == Box::GOAL_POST)
                     ? b.max().y()
                     : (b.min().y() + b.max().y()) * .5);
    const double dz = (camera.linear() * d).z();
    if (dz >= -.01)
      continue;
    const double distance =
        ((b.label() == Box::BALL ? ball_radius : 0) - camera.translation().z()) / dz;
    if (distance <= 0 || distance > 15)
      continue;
    const Vector3d p = d * distance;
    switch (b.label()) {
    case Box::BALL: {
      auto &ball = balls->balls.emplace_back();
      ball.uBCc = d;
      ball.radius = ball_radius;
      auto &measurement = ball.measurements.emplace_back();
      measurement.rBCc = p;
      measurement.type = vision::Ball::MeasurementType::PROJECTION;
      break;
    }
    case Box::GOAL_POST: {
      auto &post = goals->goals.emplace_back().post;
      post.bottom = d;
      post.top = ray(b.min().y());
      post.distance = distance;
      break;
    }
    case Box::ROBOT:
      robots->robots.emplace_back().rRCc = p;
      break;
    case Box::L:
    case Box::T:
    case Box::X: {
      auto &i = lines->intersections.emplace_back();
      i.rIWw = camera * p;
      i.type = b.label() == Box::L   ? Intersection::IntersectionType::L_INTERSECTION
               : b.label() == Box::T ? Intersection::IntersectionType::T_INTERSECTION
                                     : Intersection::IntersectionType::X_INTERSECTION;
      break;
    }
    default:
      break;
    }
  }
  emit(std::move(image));
  emit(std::move(goals));
  emit(std::move(lines));
  emit(std::move(robots));
  emit(std::move(balls));
}
