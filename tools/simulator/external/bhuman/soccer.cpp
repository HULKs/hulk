#include "Framework/ModuleGraphCreator.h"
#include "Framework/ModuleGraphRunner.h"
#include "Framework/ThreadFrame.h"
#ifdef K1_ROBOEIREANN
#include "Modules/Infrastructure/RobotProvider/BoosterK1Provider.h"
#include "Representations/Communication/RETeamMessage2025.h"

using BoosterProvider = BoosterK1Provider;
#else
#include "Modules/Infrastructure/BoosterProvider/BoosterProvider.h"
#include "Representations/Communication/BHumanMessageOutputGenerator.h"
#endif
#include <onnxruntime_cxx_api.h>
#include "Platform/File.h"
#include "Platform/Time.h"
#include "Representations/Infrastructure/GameState.h"
#include "Representations/Infrastructure/GroundTruthWorldState.h"
#include "Representations/Infrastructure/RobotHealth.h"
#include "Representations/Modeling/Whistle.h"
#include "Representations/MotionControl/HeadMotionRequest.h"
#include "Representations/Sensing/FallDownState.h"
#include "Streaming/FunctionList.h"
#include "Streaming/InStreams.h"
#include "Streaming/OutStreams.h"
#include "configuration.hpp"
#include "transport.hpp"
#include <booster/match.hpp>
#include <iostream>
#include <optional>
#include <stdexcept>

namespace Main {
booster::robot::b1::B1LocoClient client;
booster::robot::light::LightControlClient ledControl;
} // namespace Main
namespace wire = simulator::k1::v1;
static Whistle whistle;
MODULE(MatchInputs, {
                        ,
                        PROVIDES(FrameInfo),
                        PROVIDES(Whistle),
                        PROVIDES(GroundTruthWorldState),
                    });
class MatchInputs : public MatchInputsBase {
  void update(FrameInfo &f) override { f.time = Time::getCurrentSystemTime(); }
  void update(Whistle &w) override { w = whistle; }
  void update(GroundTruthWorldState &w) override {
    const auto &s = booster::sim::sensors();
    if (!s.has_world())
      throw std::runtime_error("missing world on cognition frame");
    const auto &world = s.world();
    auto pose = [](const wire::Pose2 &p) {
      return Pose2f(p.yaw(), p.x() * 1000.f, p.y() * 1000.f);
    };
    w.ownPose = pose(world.self_pose());
    w.balls.clear();
    if (world.has_ball()) {
      auto &b = w.balls.emplace_back();
      const auto &p = world.ball().position();
      const auto &v = world.ball().velocity();
      b.position = Vector3f(p.x(), p.y(), p.z()) * 1000.f;
      b.velocity = Vector3f(v.x(), v.y(), v.z()) * 1000.f;
    }
    w.ownTeamPlayers.clear();
    w.opponentTeamPlayers.clear();
    for (auto &other : world.others()) {
      auto &o = (int(other.team()) == Global::getSettings().teamNumber
                     ? w.ownTeamPlayers
                     : w.opponentTeamPlayers)
                    .emplace_back();
      o.number = other.player();
      o.upright = other.upright();
      o.pose = pose(other.pose());
    }
  }
};
MAKE_MODULE(MatchInputs);
class ModuleRuntime : public ThreadFrame {
  std::unique_ptr<ModuleGraphRunner> graph;

public:
  explicit ModuleRuntime(const Settings &settings)
      : ThreadFrame(settings, "BHuman", nullptr, nullptr) {
    setGlobals();
  }
  ~ModuleRuntime() override {
    setGlobals();
    graph.reset();
  }
  void configure(ModuleGraphCreator &creator, size_t index, size_t count) {
    setGlobals();
    OutBinaryMemory execution;
    execution << creator.getExecutionValues(index) << 1u;
    graph = std::make_unique<ModuleGraphRunner>(count);
    InBinaryMemory input(execution.data());
    graph->update(input);
  }
  void execute() {
    setGlobals();
    graph->execute();
    debugSender->clear();
  }
  void transfer(ModuleRuntime &receiver, size_t destination, size_t source) {
    setGlobals();
    OutBinaryMemory packet;
    graph->writePacket(packet, destination);
    receiver.setGlobals();
    InBinaryMemory input(packet.data());
    receiver.graph->readPacket(input, source);
  }
  template <typename T> const T &get(const char *name) {
    setGlobals();
    return static_cast<const T &>(Blackboard::getInstance()[name]);
  }

private:
  int getPriority() const override { return 0; }
  void init() override {}
  bool main() override { return true; }
  void terminate() override {}
};

#ifdef K1_ROBOEIREANN
#include "../roboeireann/player.hpp"
#else
SystemCall::Mode SystemCall::getMode() { return SystemCall::simulatedRobot; }

static constexpr auto activationRequest = "module:GameStateProvider:active";
static unsigned startHardware() { return 100000; }
static void updateHardware(unsigned elapsed, wire::Mode) {
  if (!elapsed && Main::client.ChangeMode(booster::robot::RobotMode::kCustom))
    throw std::runtime_error("Custom refused");
}

static void sendTeamMessage(ModuleRuntime &cognition) {
  const auto &gen = cognition.get<BHumanMessageOutputGenerator>(
      "BHumanMessageOutputGenerator");
  if (gen.send && gen.sendThisFrame && gen.sendThisFrame())
    gen.send();
}

static Ort::Env createInference() {
  Ort::ThreadingOptions threading;
  threading.SetGlobalIntraOpNumThreads(2)
      .SetGlobalInterOpNumThreads(1)
      .SetGlobalSpinControl(0);
  return Ort::Env(threading, ORT_LOGGING_LEVEL_WARNING, "k1-soccer");
}
#endif

static void configure(ModuleRuntime &motion, ModuleRuntime &cognition,
                      ModuleRuntime *camera) {
  Configuration original, config;
  InMapFile input(std::string(File::getBHDir()) +
                  "/Config/Scenarios/Default/K1/threads.cfg");
  if (!input.exists())
    throw std::runtime_error("Missing Config/Scenarios/Default/K1/threads.cfg");
  input >> original;
  for (const char *name : {"Motion", "Cognition"}) {
    auto it = std::find_if(original().begin(), original().end(),
                           [name](auto &t) { return t.name == name; });
    if (it == original().end())
      throw std::runtime_error("missing native graph");
    config().push_back(*it);
  }
#ifdef K1_ROBOEIREANN
  configureGraphs(original, config);
#else
  config.defaultRepresentations = {"CameraCalibrationStatus",
                                   "EmergencyButtonState",
                                   "GroundTruthRobotPose", "BallSpots"};
  auto &p = config()[1].representationProviders;
  std::vector<std::string> replaced = {
      "ColorFrameInfoProvider", "MotionProvider", "IMUCalibrationProvider"};
  if (!camera)
    replaced.insert(replaced.end(),
                    {"SelfLocator", "AlternativeRobotPoseProvider",
                     "BallStateEstimator", "BallPerceptFilter",
                     "PerceptRegistrationProvider", "ObstacleModelProvider",
                     "GlobalOpponentsTracker", "StaticInitialPoseProvider",
                     "SideInformationProvider"});
  std::erase_if(p, [&](auto &e) {
    return std::find(replaced.begin(), replaced.end(), e.provider) !=
           replaced.end();
  });
  for (const char *name : {"FrameInfo", "Whistle"})
    p.emplace_back(name, "MatchInputs");
  if (!camera) {
    config.defaultRepresentations.insert(
        config.defaultRepresentations.end(),
        {"CameraCalibration", "CameraInfo", "CameraMatrix", "RobotPercept",
         "AlternativeRobotPoseHypothesis", "StaticInitialPose",
         "SideInformation"});
    p.emplace_back("GroundTruthWorldState", "MatchInputs");
    for (const char *name :
         {"RobotPose", "BallModel", "ObstacleModel", "GlobalOpponentsModel"})
      p.emplace_back(name, "SimulatedWorldModelProvider");
  } else {
    auto it = std::find_if(original().begin(), original().end(),
                           [](auto &t) { return t.name == "Color"; });
    if (it == original().end())
      throw std::runtime_error("missing Color graph");
    config().push_back(*it);
    auto &color = config()[2].representationProviders;
    const std::vector<std::string> native = {
        "ConfigurationDataProvider",     "RobotCameraMatrixProvider",
        "CameraMatrixProvider",          "BodyContourProvider",
        "CenterCircleWithLinePerceptor", "FieldLinesProvider",
        "MeasurementCovarianceProvider"};
    std::erase_if(color, [&](auto &e) {
      return std::find(native.begin(), native.end(), e.provider) ==
             native.end();
    });
    color.emplace_back("FrameInfo", "MatchInputs");
    color.emplace_back("CameraCalibration", "ConfigurationDataProvider");
    color.emplace_back("CameraInfo", "SimOptics");
    for (const char *name :
         {"BallPercept", "PenaltyMarkPercept", "RobotPercept", "FieldBoundary",
          "LinesPercept", "IntersectionsPercept", "CirclePercept"})
      color.emplace_back(name, "SimDetections");
  }
#endif
  ModuleGraphCreator creator(config);
  OutBinaryMemory serialized;
  serialized << config;
  InBinaryMemory cfg(serialized.data());
  if (!creator.update(cfg))
    throw std::runtime_error("invalid soccer graph");
  motion.configure(creator, 0, config().size());
  cognition.configure(creator, 1, config().size());
  if (camera)
    camera->configure(creator, 2, 3);
  motion.execute();
}
static void receiveTraffic(const wire::Sensors &s, unsigned now) {
  const auto &input = s.match();
  if (!input.game_controller().empty())
    match_io::receivedAt = now;
  for (auto &p : input.game_controller())
    match_io::referee.push_back(p);
  for (auto &p : input.team_packets())
    match_io::team.push_back(p);
  whistle.channelsUsedForWhistleDetection = 2;
  for (auto t : input.whistle_times_ns()) {
    whistle.lastTimeWhistleDetected =
        now - unsigned((s.time_ns() - t) / 1000000);
    whistle.confidenceOfLastWhistleDetection = 2;
  }
}
static void play(const Settings &settings, bool world) {
  ModuleRuntime motion(settings), cognition(settings);
  std::unique_ptr<ModuleRuntime> camera;
  if (!world)
    camera = std::make_unique<ModuleRuntime>(settings);
  configure(motion, cognition, camera.get());
  booster::sim::ready(world ? 10 : 0, world ? 0 : 10);
  uint64_t ns;
  std::optional<uint64_t> origin;
  const auto startTime = startHardware();
  bool activated = false;
  wire::MatchOutput out;
  while (booster::sim::receive(ns)) {
    if (!origin)
      origin = ns;
    unsigned elapsed = static_cast<unsigned>((ns - *origin) / 1000000);
    unsigned now = startTime + elapsed;
    Time::addSimulatedTime(int(now) - int(Time::getCurrentSystemTime()));
    const auto &s = booster::sim::sensors();
    updateHardware(elapsed, s.mode());
    receiveTraffic(s, now);
    motion.setGlobals();
    booster::sim::dispatch();
    BoosterProvider::waitForFrameData();
    motion.execute();
    BoosterProvider::finishFrame();
    if (elapsed % 20 == 0) {
      if (camera) {
        if (s.has_world() || !s.has_camera() || s.camera().time_ns() != ns)
          throw std::runtime_error("invalid camera sample");
        motion.transfer(*camera, 2, 0);
        camera->execute();
        camera->transfer(cognition, 1, 2);
        camera->transfer(motion, 0, 2);
      }
      motion.transfer(cognition, 1, 0);
      // One activation replaces the operator button after the hardware
      // leaves damping. Strategy and skills own every MotionRequest.
      if (!activated && elapsed >= 60) {
        Global::getDebugRequestTable().addRequest(DebugRequest(activationRequest));
        activated = true;
      }
      cognition.execute();
      sendTeamMessage(cognition);
      const auto &game = cognition.get<GameState>("GameState");
      out.set_penalized(game.isPenalized());
      out.set_second_half_initialized(game.phase == GameState::secondHalf &&
                                      game.isInitial());
      cognition.transfer(motion, 0, 1);
      if (camera)
        cognition.transfer(*camera, 2, 1);
    }
    out.set_game_controller_return(match_io::status);
    match_io::status.clear();
    for (auto &p : match_io::sent)
      out.add_team_packets(p);
    match_io::sent.clear();
    booster::sim::reply(out);
    out.clear_team_packets();
  }
}
int main() {
  try {
    auto setup = booster::sim::connect(std::chrono::milliseconds(2));
    const auto directory = booster::sim::configDirectory();
    match_io::configureSimulation(File::getBHDir(), directory);
    auto inference = createInference();
    FunctionList::execute();
    Time::initialize();
    Time::setSimulatedTime(true);
    const char *scenario = "Default";
#ifdef K1_ROBOEIREANN
    const auto players = booster::sim::matchSetup().players_per_team();
    if (players && players <= 3)
      scenario = "RC2026-3v3";
    setup.worldAvailable = false;
#endif
    Settings settings("SimulatedK1",
#ifdef K1_ROBOEIREANN
                      "SimulatedK1",
#endif
                      0.002f, Settings::k1, setup.team,
                      setup.team == 24 ? Settings::blue : Settings::red,
                      setup.team == 24 ? Settings::blue : Settings::red,
                      setup.player, "Default", scenario, 0);
    settings.searchPath.insert(settings.searchPath.begin(),
                               {directory + "/", "./config/"});
    play(settings, setup.worldAvailable);
    booster::sim::stopped();
    return 0;
  } catch (const std::exception &e) {
    booster::sim::reportError(e.what());
    std::cerr << e.what() << "\n";
    return 1;
  }
}
