#include <booster/match.hpp>
#include "Representations/Infrastructure/CameraInfo.h"
#include "Representations/Perception/ImagePreprocessing/CameraMatrix.h"
#include "Tools/Math/Transformation.h"
#include "Platform/SystemCall.h"
#include "../projection.hpp"

namespace Main {
booster::robot::b1::B1LocoClient client;
booster::robot::light::LightControlClient ledControl;
} // namespace Main
SystemCall::Mode SystemCall::getMode() { return SystemCall::simulatedRobot; }

int main() {
  return checkProjection([](const auto &f, float x, float y) {
    CameraInfo info;
    info.width = static_cast<int>(f.width());
    info.height = static_cast<int>(f.height());
    info.opticalCenter = Vector2f(f.cx(), f.cy());
    info.openingAngleWidth = 2.f * std::atan(float(info.width) * .5f / f.fx());
    info.openingAngleHeight = 2.f * std::atan(float(info.height) * .5f / f.fy());
    info.updateFocalLength();
    const CameraMatrix matrix(Pose3f(0.f, 0.f, 1000.f));
    Vector2f relative;
    if (!Transformation::imageToRobot(Vector2f(x, y), matrix, info, relative))
      throw std::runtime_error("K1 camera projection failed");
    return std::pair{relative.x() * .001, relative.y() * .001};
  });
}
