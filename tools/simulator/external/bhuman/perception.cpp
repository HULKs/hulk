// Adapt already detected pixels to the native K1 Color graph. Projection uses
// the team's measured joints, torso estimate and camera calibration.
#include <booster/match.hpp>
#include "transport.hpp"
#include "Framework/Module.h"
#include "Framework/Settings.h"
#include "Representations/Configuration/BallSpecification.h"
#include "Representations/Configuration/FieldDimensions.h"
#include "Representations/Infrastructure/CameraInfo.h"
#include "Representations/Perception/MeasurementCovariance.h"
#include "Representations/Perception/BallPercepts/BallPercept.h"
#include "Representations/Perception/FieldPercepts/CirclePercept.h"
#include "Representations/Perception/FieldPercepts/IntersectionsPercept.h"
#include "Representations/Perception/FieldPercepts/LinesPercept.h"
#include "Representations/Perception/FieldPercepts/PenaltyMarkPercept.h"
#include "Representations/Perception/ImagePreprocessing/CameraMatrix.h"
#include "Representations/Perception/ImagePreprocessing/FieldBoundary.h"
#ifdef K1_ROBOEIREANN
#include "Representations/Perception/ObstaclesPercepts/ObstaclesImagePercept.h"
#include "Representations/Perception/ObstaclesPercepts/ObstaclesFieldPercept.h"
#include "Representations/Perception/FieldPercepts/MLIntersectionsPercept.h"
#else
#include "Representations/Perception/ObstaclePercepts/RobotPercept.h"
#endif
#include "Tools/Math/Transformation.h"
#include <map>

namespace wire = simulator::k1::v1;
using Box = wire::Detection;
static const wire::CameraFrame &frame() {
  return booster::sim::sensors().camera();
}
static Vector2f pixel(const wire::Pixel &p) { return Vector2f(p.x(), p.y()); }
static Vector2f center(const Box &b) {
  return (pixel(b.min()) + pixel(b.max())) * .5f;
}

MODULE(SimOptics, {
                      ,
                      PROVIDES(CameraInfo),
                  });
class SimOptics : public SimOpticsBase {
  void update(CameraInfo &info) override {
    const auto &f = frame();
    info.width = static_cast<int>(f.width());
    info.height = static_cast<int>(f.height());
    info.frameRate = 50;
    info.opticalCenter = Vector2f(f.cx(), f.cy());
    info.openingAngleWidth = 2.f * std::atan(float(info.width) * .5f / f.fx());
    info.openingAngleHeight =
        2.f * std::atan(float(info.height) * .5f / f.fy());
    info.updateFocalLength();
  }
};
MAKE_MODULE(SimOptics);

MODULE(SimDetections, {
                          ,
                          REQUIRES(CameraInfo),
                          REQUIRES(CameraMatrix),
                          REQUIRES(MeasurementCovariance),
                          REQUIRES(BallSpecification),
                          REQUIRES(FieldDimensions),
                          PROVIDES(BallPercept),
#ifdef K1_ROBOEIREANN
                          PROVIDES(ObstaclesFieldPercept),
                          PROVIDES(ObstaclesImagePercept),
                          PROVIDES(MLIntersectionsPercept),
#else
                          PROVIDES(RobotPercept),
#endif
                          PROVIDES(PenaltyMarkPercept),
                          PROVIDES(FieldBoundary),
                          PROVIDES(CirclePercept),
                          PROVIDES(LinesPercept),
                          REQUIRES(LinesPercept),
                          PROVIDES(IntersectionsPercept),
                      });
class SimDetections : public SimDetectionsBase {
  bool ground(const Vector2f &p, Vector2f &pos) const {
    return theCameraMatrix.isValid &&
           Transformation::imageToRobot(p, theCameraMatrix, theCameraInfo,
                                        pos) &&
           pos.squaredNorm() < sqr(15000.f);
  }
  void update(BallPercept &value) override {
    value.status = BallPercept::notSeen;
    if (!theCameraMatrix.isValid)
      return;
    for (const auto &b : frame().objects())
      if (b.label() == Box::BALL) {
        Vector2f pos;
        Matrix2f cov;
        if (theMeasurementCovariance.transformPointWithCov(
                center(b), theBallSpecification.radius, pos, cov))
          value =
              BallPercept(center(b), (b.max().x() - b.min().x()) * .5f, pos,
                          theBallSpecification.radius, cov, BallPercept::seen);
      }
  }
  void update(PenaltyMarkPercept &value) override {
    value.wasSeen = false;
    if (!theCameraMatrix.isValid)
      return;
    for (const auto &b : frame().objects())
      if (b.label() == Box::PENALTY_MARK) {
        if (theMeasurementCovariance.transformPointWithCov(
                center(b), 0.f, value.positionOnField,
                value.covarianceOnField)) {
          value.positionInImage = center(b).cast<int>();
          value.wasSeen = true;
          return;
        }
      }
  }
#ifdef K1_ROBOEIREANN
  void update(MLIntersectionsPercept &value) override {
    using I = MLIntersectionsPercept::Intersection;
    value.intersections.clear();
    if (!theCameraMatrix.isValid)
      return;
    for (const auto &b : frame().objects()) {
      if (b.label() != Box::T && b.label() != Box::L && b.label() != Box::X)
        continue;
      Vector2f pos;
      Matrix2f cov;
      if (theMeasurementCovariance.transformPointWithCov(center(b), 0.f, pos, cov))
        value.intersections.emplace_back(b.label() == Box::L ? I::L :
                                         b.label() == Box::T ? I::T : I::X, pos, cov);
    }
  }
  void update(ObstaclesImagePercept &value) override {
    value.obstacles.clear();
    for (const auto &b : frame().objects())
      if (b.label() == Box::ROBOT) {
        auto &r = value.obstacles.emplace_back();
        r.left = int(b.min().x());
        r.right = int(b.max().x());
        r.top = int(b.min().y());
        r.bottom = int(b.max().y());
        r.bottomFound = true;
        r.fallen = b.fallen();
      }
  }
  void update(ObstaclesFieldPercept &value) override {
    using Robot = ObstaclesFieldPercept::Obstacle;
    using Percept = ObstaclesFieldPercept;
    auto &robots = value.obstacles;
#else
  void update(RobotPercept &value) override {
    using Robot = RobotPercept::Robot;
    using Percept = RobotPercept;
    auto &robots = value.robots;
#endif
    robots.clear();
    if (!theCameraMatrix.isValid)
      return;
    for (const auto &b : frame().objects())
      if (b.label() == Box::ROBOT) {
        Robot r;
        Vector2f bottom(center(b).x(), b.max().y());
        if (!theMeasurementCovariance.transformPointWithCov(
                bottom, 0.f, r.center, r.covariance) ||
            !ground(Vector2f(b.min().x(), bottom.y()), r.left) ||
            !ground(pixel(b.max()), r.right))
          continue;
        r.fallen = b.fallen();
#ifdef K1_ROBOEIREANN
        r.confidence = 1.f;
#else
        r.topLeftInImage = pixel(b.min()).cast<int>();
        r.bottomRightInImage = pixel(b.max()).cast<int>();
#endif
        if (const auto team = match_io::teamForJersey(b.jersey()))
          r.type = int(team) == Global::getSettings().teamNumber
                       ? Percept::ownPlayer
                       : Percept::opponentPlayer;
        robots.push_back(r);
      }
  }
  void update(FieldBoundary &value) override {
    value.boundaryInImage.clear();
    value.boundaryOnField.clear();
    std::map<int, int> columns;
    for (const auto &m : frame().markings())
      if (m.kind() == wire::Marking::TURF_EDGE)
        for (auto &p : m.points())
          columns.emplace(int(p.x()), int(p.y()));
    for (auto [x, y] : columns) {
      Vector2f pos;
      if (ground(Vector2f(float(x), float(y)), pos)) {
        value.boundaryInImage.emplace_back(x, y);
        value.boundaryOnField.push_back(pos);
      }
    }
    value.isValid = value.boundaryInImage.size() >= 2;
  }
  void update(LinesPercept &value) override {
    value.lines.clear();
    for (auto &m : frame().markings())
      if (m.kind() == wire::Marking::LINE) {
        LinesPercept::Line l;
        for (auto &p : m.points()) {
          Vector2f pos;
          if (ground(pixel(p), pos)) {
            l.spotsInField.push_back(pos);
            l.spotsInImg.push_back(pixel(p).cast<int>());
          }
        }
        if (l.spotsInField.size() < 2)
          continue;
        l.firstImg = l.spotsInImg.front();
        l.lastImg = l.spotsInImg.back();
        l.firstField = l.spotsInField.front();
        l.lastField = l.spotsInField.back();
        l.line.base = l.firstField;
        l.line.direction = l.lastField - l.firstField;
        if (l.line.direction.norm() > 100.f)
          value.lines.push_back(std::move(l));
      }
  }
  void update(CirclePercept &value) override {
    value.wasSeen = false;
    // Fit a circle to visible arc samples in the robot's ground plane.
    Matrix3f normal = Matrix3f::Zero();
    Vector3f rhs = Vector3f::Zero();
    unsigned count = 0;
    for (auto &m : frame().markings())
      if (m.kind() == wire::Marking::CIRCLE_ARC)
        for (auto &p : m.points()) {
          Vector2f pos;
          if (!ground(pixel(p), pos))
            continue;
          pos *= .001f;
          Vector3f a(2.f * pos.x(), 2.f * pos.y(), 1.f);
          normal += a * a.transpose();
          rhs += a * pos.squaredNorm();
          ++count;
        }
    if (count < 10 || std::abs(normal.determinant()) < .001f)
      return;
    const Vector3f solution = normal.inverse() * rhs;
    const float r = theFieldDimensions.centerCircleRadius * .001f;
    if (std::abs(solution.head<2>().squaredNorm() + solution.z() - r * r) >
        .25f * r * r)
      return;
    value.pos = solution.head<2>() * 1000.f;
    value.cov = theMeasurementCovariance.computeForRelativePosition(value.pos);
    value.wasSeen = true;
  }
  void update(IntersectionsPercept &value) override {
    value.intersections.clear();
    using I = IntersectionsPercept::Intersection;
    for (auto &b : frame().objects()) {
      if (b.label() != Box::T && b.label() != Box::L && b.label() != Box::X)
        continue;
      Vector2f pos;
      if (!ground(center(b), pos))
        continue;
      // Only associate visible segments. For a T, the first direction is the
      // stem.
      struct Arm {
        unsigned index;
        Vector2f direction;
        float offset;
      };
      std::vector<Arm> arms;
      for (unsigned i = 0; i < theLinesPercept.lines.size(); ++i) {
        const auto &line = theLinesPercept.lines[i];
        const Vector2f a = line.firstField - pos, c = line.lastField - pos;
        const Vector2f dir = (a - c).normalized();
        const float off = std::min(a.norm(), c.norm());
        if (std::abs(a.x() * dir.y() - a.y() * dir.x()) > 70.f ||
            (a.dot(c) > 0 && off > 150.f))
          continue;
        arms.push_back(
            {i, (a.squaredNorm() > c.squaredNorm() ? a : c).normalized(), off});
      }
      if (arms.size() != 2 ||
          std::abs(arms[0].direction.dot(arms[1].direction)) > .35f)
        continue;
      if (b.label() == Box::T && arms[1].offset < arms[0].offset)
        std::swap(arms[0], arms[1]);
      value.intersections.emplace_back(
          b.label() == Box::L   ? I::L
          : b.label() == Box::T ? I::T
                                : I::X,
          pos, theMeasurementCovariance.computeForRelativePosition(pos),
          arms[0].direction, arms[1].direction, arms[0].index, arms[1].index);
    }
  }
};
MAKE_MODULE(SimDetections);
