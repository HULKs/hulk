#pragma once

// The walking engine interpolates measured joints only in hardware mode.
SystemCall::Mode SystemCall::getMode() { return SystemCall::physicalRobot; }

static constexpr auto activationRequest = "module:GameStateProvider:prepare";

static unsigned startHardware() {
  // Start with STAND held down. After the first Damping sample, complete
  // the normal operator safety reset without advancing match time.
  booster::sim::dispatchButton({1, booster_interface::msg::PRESS_DOWN});
  match_io::acceptReferee = false;
  return Time::getCurrentSystemTime() + 3000;
}

static void updateHardware(unsigned elapsed, wire::Mode mode) {
  using namespace booster_interface::msg;
  if (elapsed == 2)
    booster::sim::dispatchButton({1, LONG_PRESS_HOLD});
  if (elapsed == 4)
    booster::sim::dispatchButton({1, PRESS_UP});
  // Queue early GC packets until Motion acknowledges Prepare. Otherwise
  // GameStateProvider skips straight from unstiff to active.
  if (mode == wire::PREPARE)
    match_io::acceptReferee = true;
}

static void sendTeamMessage(ModuleRuntime &cognition) {
  const auto &gen = cognition.get<RETeamMessage2025OutputGenerator>(
      "RETeamMessage2025OutputGenerator");
  if (gen.sendIfNeeded)
    gen.sendIfNeeded();
}

// The release bundles ORT 1.10, before the C++ ThreadingOptions wrapper.
static Ort::Env createInference() {
  OrtThreadingOptions *threading{};
  const auto &ort = Ort::GetApi();
  Ort::ThrowOnError(ort.CreateThreadingOptions(&threading));
  std::unique_ptr<OrtThreadingOptions, decltype(ort.ReleaseThreadingOptions)>
      options(threading, ort.ReleaseThreadingOptions);
  Ort::ThrowOnError(ort.SetGlobalIntraOpNumThreads(threading, 1));
  Ort::ThrowOnError(ort.SetGlobalInterOpNumThreads(threading, 1));
  Ort::ThrowOnError(ort.SetGlobalSpinControl(threading, 0));
  return Ort::Env(threading);
}

// Keep the competition Motion and Cognition providers. Replace only the
// physical camera, microphone and online calibration inputs.
static void configureGraphs(const Configuration &original, Configuration &config) {
  config.defaultRepresentations = original.defaultRepresentations;
  std::erase(config.defaultRepresentations, "ObstaclesFieldPercept");
  config.defaultRepresentations.push_back("CameraCalibrationStatus");
  config.defaultRepresentations.push_back("RefereeSignal");
  config.defaultRepresentations.push_back("OptionalECImage");
  auto &providers = config()[1].representationProviders;
  std::erase_if(providers, [](const auto &entry) {
    return entry.provider == "UpperFrameInfoProvider" ||
           entry.provider == "AutomaticCameraCalibrator" ||
           entry.provider == "IMUCalibrationProvider";
  });
  for (const char *name : {"FrameInfo", "Whistle"})
    providers.emplace_back(name, "MatchInputs");
  for (const char *name : {"CameraCalibration", "IMUCalibration"})
    providers.emplace_back(name, "ConfigurationDataProvider");

  const auto upper = std::find_if(original().begin(), original().end(),
                                 [](const auto &t) { return t.name == "Upper"; });
  if (upper == original().end())
    throw std::runtime_error("missing Upper graph");
  config().push_back(*upper);
  auto &camera = config()[2].representationProviders;
  std::erase_if(camera, [](auto &e) {
    return e.provider != "ConfigurationDataProvider" &&
           e.provider != "CoordinateSystemProvider" &&
           e.provider != "ImageFrameProvider" &&
           e.provider != "RobotCameraMatrixProvider" &&
           e.provider != "CameraMatrixProvider" &&
           e.provider != "FieldLinesProvider" &&
           e.provider != "LegacyMeasurementCovarianceProvider";
  });
  camera.emplace_back("FrameInfo", "MatchInputs");
  camera.emplace_back("CameraInfo", "SimOptics");
  for (const char *name : {"BallPercept", "PenaltyMarkPercept",
                           "ObstaclesFieldPercept", "ObstaclesImagePercept",
                           "FieldBoundary", "LinesPercept", "IntersectionsPercept",
                           "CirclePercept", "MLIntersectionsPercept"})
    camera.emplace_back(name, "SimDetections");
}
