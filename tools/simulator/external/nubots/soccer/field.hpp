#pragma once

#include <booster/match.hpp>
#include <cmath>
#include <filesystem>
#include <fstream>
#include <yaml-cpp/yaml.h>

// NUClear merges this private per-binary overlay with the role's base YAML.
inline void configureField(const std::filesystem::path &dir) {
  const auto &setup = booster::sim::matchSetup();
  const auto &f = setup.field();
  auto write = [&](const char *name, const YAML::Node &config) {
    std::ofstream out;
    out.exceptions(std::ios::failbit | std::ios::badbit);
    out.open(dir / name);
    out << config << '\n';
    out.close();
  };
  YAML::Node field;
  field["field_type"] = "simulator";
  field["BallRadius"] = f.ball_radius();
  field["LineWidth"] = f.line_width();
  field["BorderStripMinWidth"] = f.border_strip_width();
  field["GoalNetHeight"] = f.goal_height();
  for (auto key : {"GoalpostWidth", "GoalpostDepth", "GoalCrossbarWidth", "GoalCrossbarDepth"})
    field[key] = f.goal_post_diameter();
  auto preset = field["presets"]["simulator"];
  preset["FieldLength"] = f.length();
  preset["FieldWidth"] = f.width();
  // FieldLocalisationNLopt places the post centres at +/- GoalWidth / 2.
  preset["GoalWidth"] = f.goal_inner_width() + f.goal_post_diameter();
  preset["GoalDepth"] = f.goal_depth();
  preset["GoalCrossbarHeight"] = f.goal_height();
  preset["GoalAreaLength"] = f.goal_box_area_length();
  preset["GoalAreaWidth"] = f.goal_box_area_width();
  preset["PenaltyAreaLength"] = f.penalty_area_length();
  preset["PenaltyAreaWidth"] = f.penalty_area_width();
  preset["PenaltyMarkDistance"] = f.penalty_marker_distance();
  preset["CenterCircleDiameter"] = f.center_circle_diameter();
  write("FieldDescription.yaml", field);

  // NUbots defends +X. Rotate the team-relative walk-in pose by half a turn.
  const auto &p = setup.walk_in(setup.player() - 1);
  YAML::Node localisation;
  localisation["starting_side"] = "CUSTOM";
  localisation["initial_state"] =
      std::vector<float>{-p.x(), -p.y(), std::atan2(-std::sin(p.yaw()), -std::cos(p.yaw()))};
  // Reset at the walk-in pose before the first turn changes the odometry.
  localisation["start_time_delay"] = 0;
  // Match greedily on each NLopt evaluation so a reset fits the reply deadline.
  localisation["use_hungarian"] = false;
  localisation["step_size"] = 0.8;
  localisation["num_angles"] = 4;
  localisation["uncertainty_opt"]["maxeval"] = 40;
  write("FieldLocalisationNLopt.yaml", localisation);

  // Keep players 4 and 5 on their walk-in sides when defending a kickoff.
  const auto slots = YAML::LoadFile("config/Formation.yaml")["modes"]["kickoff_them"]["robots"];
  YAML::Node formation;
  auto defenders = formation["modes"]["kickoff_them"]["robots"];
  defenders["4"]["offset"] = slots["5"]["offset"];
  defenders["5"]["offset"] = slots["4"]["offset"];
  write("Formation.yaml", formation);

  std::filesystem::copy_file("config/bin/nusim/behaviour/PlanWalkPath.yaml",
                             dir / "PlanWalkPath.yaml");
}
