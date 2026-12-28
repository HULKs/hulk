#pragma once

#include <booster/match.hpp>
#include <cmath>
#include <filesystem>
#include <fstream>
#include <map>
#include <numbers>

namespace match_io {
inline void configureSimulation(const std::filesystem::path &root,
                                const std::filesystem::path &dir) {
  const auto &setup = booster::sim::matchSetup();
  const auto &f = setup.field();
  auto overlay = [&](const std::filesystem::path &file,
                     std::map<std::string, std::string> values) {
    std::ifstream src(root / "Config" / file);
    std::ofstream out;
    out.exceptions(std::ios::failbit | std::ios::badbit);
    out.open(dir / file.filename());
    for (std::string line; std::getline(src, line);) {
      auto entry = values.find(line.substr(0, line.find(" = ")));
      if (entry != values.end()) {
        out << entry->first << " = " << entry->second << ";\n";
        values.erase(entry);
      } else
        out << line << '\n';
    }
    out.close();
    if (!src.eof() || !values.empty())
      throw std::runtime_error("invalid K1 template: " + file.string());
  };
  // Use the simulator optical centre and pitch for both K1 camera models.
  namespace camera = booster::sim::camera;
  auto mm = [](double m) { return std::to_string(m * 1000.); };
  const auto pitch = std::to_string(camera::pitch * 180. / std::numbers::pi);
#ifdef K1_ROBOEIREANN
  overlay("Robots/Default/K1/robotDimensions.cfg",
          {{"offsetNeckToUpperCamera", "{x = " + mm(camera::x) + "; y = " + mm(camera::y) +
                                       "; z = " + mm(camera::z) + ";}"},
           {"tiltNeckToUpperCamera", pitch + "deg"}});
  const auto field = "Locations/Field2026-S/fieldDimensions.cfg";
  const auto players = setup.players_per_team();
  if (players)
    overlay(players <= 3 ? "Scenarios/RC2026-3v3/REGameConfig.cfg"
                         : "Scenarios/Default/REGameConfig.cfg",
            {{"playersPerTeam", std::to_string(players)}});
#else
  const auto field = "Locations/SField/fieldDimensions.cfg";
  overlay("Robots/Default/K1/robotDimensions.cfg",
          {{"offsetNeckToCamera", "{x = " + mm(camera::x) + "; y = " + mm(camera::y) +
                                  "; z = " + mm(camera::z) + ";}"}});
  overlay("Robots/SimulatedK1/cameraCalibration.cfg",
          {{"cameraRotationCorrection", "{x = 0deg; y = " + pitch + "deg; z = 0deg;}"}});

#endif
  // The pinned S/M/L files share the same symbolic line and corner definitions.
  // Simulator markings are already measured between line centres.
  const float x = f.length() / 2, y = f.width() / 2;
  overlay(field,
          {
              {"xPosOpponentFieldBorder", mm(x + f.border_strip_width())},
              {"xPosOpponentGoal", mm(x + f.goal_depth())},
              {"xPosOpponentGoalPost", mm(x)},
              {"xPosOpponentGoalLine", mm(x)},
              {"xPosOpponentGoalArea", mm(x - f.goal_box_area_length())},
              {"xPosOpponentPenaltyMark", mm(x - f.penalty_marker_distance())},
              {"xPosOpponentPenaltyArea", mm(x - f.penalty_area_length())},
              {"yPosLeftFieldBorder", mm(y + f.border_strip_width())},
              {"yPosLeftReturnFromPenalty", mm(y + .5f)},
              {"yPosLeftTouchline", mm(y)},
              {"yPosLeftPenaltyArea", mm(f.penalty_area_width() / 2)},
              {"yPosLeftGoalArea", mm(f.goal_box_area_width() / 2)},
              {"yPosLeftGoal",
               mm((f.goal_inner_width() + f.goal_post_diameter()) / 2)},
              {"fieldLinesWidth", mm(f.line_width())},
              {"centerCircleRadius", mm(f.center_circle_diameter() / 2)},
              {"goalPostRadius", mm(f.goal_post_diameter() / 2)},
              {"goalHeight", mm(f.goal_height())},
#ifdef K1_ROBOEIREANN
              {"penaltyMarkSize", mm(f.penalty_marker_size())},
#else
              {"markRadius", mm(f.penalty_marker_size() / 2)},
              {"hasCornerArcs", f.corner_arc_radius() > 0 ? "true" : "false"},
              {"cornerArcRadius", mm(f.corner_arc_radius())},
#endif
          });
  overlay("Locations/Default/K1/ballSpecification.cfg",
          {{"radius", mm(f.ball_radius())}});

  std::ofstream poses;
  poses.exceptions(std::ios::failbit | std::ios::badbit);
  poses.open(dir / "setupPosesProvider.cfg");
  poses << "poses = [\n";
  int number = 0;
  for (const auto &p : setup.walk_in()) {
    poses << "  { playerNumber = " << ++number
          << "; position = {x = " << mm(p.x()) << "; y = " << mm(p.y())
          << ";}; turnedTowards = {x = " << mm(p.x() + std::cos(p.yaw()))
          << "; y = " << mm(p.y() + std::sin(p.yaw())) << ";}; },\n";
  }
  poses << "];\n";
  poses.close();
}
} // namespace match_io
