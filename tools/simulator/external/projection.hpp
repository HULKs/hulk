#pragma once

// The two fixtures decode the same surveyed frame with their own team's libraries.
#include "robot.pb.h"
#include <cmath>
#include <iostream>
#include <utility>

template<typename Project> int checkProjection(Project project) {
  using namespace simulator::k1::v1;
  CameraFrame f;
  if (!f.ParseFromIstream(&std::cin) || f.fx() != f.fy() || !f.width())
    return 1;
  int posts = 0, marks = 0;
  for (const auto &d : f.objects()) {
    const bool post = d.label() == Detection::GOAL_POST;
    if (!post && d.label() != Detection::PENALTY_MARK)
      continue;
    const float x = (d.min().x() + d.max().x()) * .5f;
    const float y = post ? d.max().y() : (d.min().y() + d.max().y()) * .5f;
    const auto [forward, left] = project(f, x, y);
    // The camera is one metre inside the opposing half and one metre above ground.
    const double error = std::hypot(forward - (post ? 3.5 : 2.),
                                    left - (post ? (x < f.cx() ? .95 : -.95) : 0.));
    std::cerr << "Projection error (m) " << error << '\n';
    if (!(error < .001))
      return 2;
    post ? ++posts : ++marks;
  }
  return posts == 2 && marks == 1 ? 0 : 3;
}
