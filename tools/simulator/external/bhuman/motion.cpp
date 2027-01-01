// Stand and motion fixtures. All joint state and joint commands cross the
// upstream hardware provider. Only the inputs normally sent by cognition
// are supplied by the test.
#include "Framework/ModuleGraphCreator.h"
#include "Framework/ModuleGraphRunner.h"
#include "Framework/ThreadFrame.h"
#include "Modules/Infrastructure/BoosterProvider/BoosterProvider.h"
#include "Platform/File.h"
#include "Platform/Time.h"
#include "Representations/Infrastructure/RobotHealth.h"
#include "Representations/MotionControl/HeadMotionRequest.h"
#include "Representations/Sensing/FallDownState.h"
#include "Streaming/FunctionList.h"
#include "Streaming/InStreams.h"
#include "Streaming/OutStreams.h"
#include <iostream>
#include <onnxruntime_cxx_api.h>
#include <optional>
#include <stdexcept>

namespace Main {
booster::robot::b1::B1LocoClient client;
booster::robot::light::LightControlClient ledControl;
} // namespace Main
SystemCall::Mode SystemCall::getMode() { return SystemCall::physicalRobot; }

MODULE(TestInputs, {
                       ,
                       PROVIDES(MotionRequest),
                       PROVIDES(HeadMotionRequest),
                       PROVIDES(RobotHealth),
                   });

#ifdef K1_MOTION_TEST
constexpr bool exerciseMotion = true;
#else
constexpr bool exerciseMotion = false;
#endif
static unsigned elapsedMs;
class TestInputs : public TestInputsBase {
  void update(MotionRequest &request) override {
    request.motion = elapsedMs < 40    ? MotionRequest::playDead
                     : elapsedMs < 140 ? MotionRequest::prepare
                                       : MotionRequest::stand;
    if (exerciseMotion && elapsedMs >= 3000 && elapsedMs < 7000) {
      request.motion = MotionRequest::walkAtRelativeSpeed;
      request.walkSpeed = Pose2f(0.f, 0.3f, 0.f);
    }
  }
  void update(HeadMotionRequest &request) override {
    request = HeadMotionRequest();
  }
  void update(RobotHealth &health) override {
    health.olderPerceptionTimestamp = Time::getCurrentSystemTime();
  }
};
MAKE_MODULE(TestInputs);

class MotionFixture : public ThreadFrame {
  std::unique_ptr<ModuleGraphRunner> graph;
  MotionPhase::Type previousPhase = MotionPhase::numOfTypes;
  bool fallen = false;
  bool gettingUp = false;

  void checkMotion(const MotionInfo &info, const FallDownState &fall) {
    const bool standing = info.isMotion(MotionPhase::stand) &&
                          fall.state == FallDownState::upright;
    if (!exerciseMotion) {
      if (elapsedMs >= 3000 && !standing)
        throw std::runtime_error("native standing check failed");
      return;
    }
    if (elapsedMs >= 2000 && elapsedMs < 9000) {
      if (fall.state != FallDownState::upright ||
          ((elapsedMs < 3000 || elapsedMs >= 8750) && !standing) ||
          (elapsedMs >= 3500 && elapsedMs < 7000 &&
           !info.isMotion(MotionPhase::walk)))
        throw std::runtime_error("expected upright stand, walk and stand");
    }
    if (elapsedMs < 9000)
      return;

    // Each push leaves eight seconds for a fall, native get-up and stable
    // stand.
    const unsigned sincePush = (elapsedMs - 9000) % 8000;
    if (sincePush == 0)
      fallen = gettingUp = false;
    if (info.isMotion(MotionPhase::fall) && fall.state == FallDownState::fallen)
      fallen = true;
    if (fallen && info.isMotion(MotionPhase::getUp))
      gettingUp = true;
    if (sincePush >= 6000 && !(gettingUp && standing))
      throw std::runtime_error("expected fall, getUp and upright stand");
  }

  int getPriority() const override { return 0; }
  void init() override {}
  bool main() override { return true; }
  void terminate() override {}
  template <class T> const T &get(const char *name) {
    return static_cast<const T &>(Blackboard::getInstance()[name]);
  }

public:
  explicit MotionFixture(const Settings &settings)
      : ThreadFrame(settings, "K1", nullptr, nullptr) {
    setGlobals();
    Configuration original, config;
    InMapFile input(std::string(File::getBHDir()) +
                    "/Config/Scenarios/Default/K1/threads.cfg");
    if (!input.exists())
      throw std::runtime_error("Missing B-Human Config/Scenarios/Default/K1/threads.cfg");
    input >> original;
    for (const auto &t : original())
      if (t.name == "Motion")
        config().push_back(t);
    config.defaultRepresentations = {"ArmMotionRequest",
                                     "CalibrationRequest",
                                     "CameraCalibration",
                                     "CameraCalibrationStatus",
                                     "CameraInfo",
                                     "CameraMatrix",
                                     "EmergencyButtonState",
                                     "FieldInterceptBall",
                                     "GameState",
                                     "LEDRequest",
                                     "RobotPercept",
                                     "RobotPose"};
    for (const char *name :
         {"MotionRequest", "HeadMotionRequest", "RobotHealth"})
      config().at(0).representationProviders.emplace_back(name, "TestInputs");
    ModuleGraphCreator creator(config);
    OutBinaryMemory serialized;
    serialized << config;
    InBinaryMemory configInput(serialized.data());
    if (!creator.update(configInput))
      throw std::runtime_error("invalid Motion module graph");
    OutBinaryMemory execution;
    execution << creator.getExecutionValues(0) << 1u;
    graph = std::make_unique<ModuleGraphRunner>(1);
    InBinaryMemory modules(execution.data());
    graph->update(modules);
    // The graph creates its modules lazily, including the SDK subscribers.
    graph->execute();
  }
  void step() {
    booster::sim::dispatch();
    BoosterProvider::waitForFrameData();
    graph->execute();
    BoosterProvider::finishFrame();
    debugSender->clear();
    const auto &info = get<MotionInfo>("MotionInfo");
    const auto &status = get<SystemSensorData>("SystemSensorData");
    const auto &fall = get<FallDownState>("FallDownState");
    if (get<FrameInfo>("FrameInfo").time != Time::getCurrentSystemTime())
      throw std::runtime_error(
          "provider timestamp differs from simulation time");
    if (info.executedPhase != previousPhase || elapsedMs % 10000 == 0 ||
        elapsedMs == 3000 || elapsedMs == 63000)
      std::cerr << elapsedMs << " ms "
                << TypeRegistry::getEnumName(info.executedPhase) << " "
                << TypeRegistry::getEnumName(fall.state)
                << " emergency=" << status.emergencyMode << "\n";
    previousPhase = info.executedPhase;
    // Allow the provider to poll Custom mode during the initial play-dead
    // request.
    if (elapsedMs >= (exerciseMotion ? 40u : 3000u) &&
        (status.emergencyMode || get<DampingState>("DampingState").isDamping))
      throw std::runtime_error("provider in emergency or damping mode");
    checkMotion(info, fall);
  }
};

int main() {
  try {
    auto setup = booster::sim::connect(std::chrono::milliseconds(2));
    Ort::ThreadingOptions threading;
    threading.SetGlobalIntraOpNumThreads(2)
        .SetGlobalInterOpNumThreads(1)
        .SetGlobalSpinControl(0);
    Ort::Env inference(threading, ORT_LOGGING_LEVEL_WARNING, "k1-motion");
    FunctionList::execute();
    Time::initialize();
    Time::setSimulatedTime(true);
    SystemCall::mute(true);
    Settings settings("SimulatedK1", 0.002f, Settings::k1, setup.team,
                      Settings::white, Settings::purple, setup.player,
                      "Default", "Default", 0);
    {
      MotionFixture motion(settings);
      booster::sim::ready();
      uint64_t ns;
      std::optional<uint64_t> origin;
      while (booster::sim::receive(ns)) {
        if (!origin)
          origin = ns;
        elapsedMs = static_cast<unsigned>((ns - *origin) / 1000000);
        Time::addSimulatedTime(int(100000 + elapsedMs) -
                               int(Time::getCurrentSystemTime()));
        booster::robot::b1::GetModeResponse mode;
        using booster::robot::RobotMode;
        if (Main::client.GetMode(mode) ||
            mode.mode_ !=
                (elapsedMs ? RobotMode::kCustom : RobotMode::kDamping))
          throw std::runtime_error("unexpected hardware mode");
        if (!elapsedMs && Main::client.ChangeMode(RobotMode::kCustom))
          throw std::runtime_error("could not request Custom mode");
        motion.step();
        booster::sim::reply();
      }
    }
    booster::sim::stopped();
    return 0;
  } catch (const std::exception &e) {
    booster::sim::reportError(e.what());
    std::cerr << "K1 at " << elapsedMs << " ms: " << e.what() << '\n';
    return 1;
  }
}
