#include "../../projection.hpp"
#include "message/input/Image.hpp"
#include "utility/vision/projection.hpp"

int main() {
  return checkProjection([](const auto &f, float x, float y) {
    const double w = f.width();
    const Eigen::Vector2d size(1., f.height() / w);
    message::input::Image::Lens lens;
    lens.projection = message::input::Image::Lens::Projection::RECTILINEAR;
    lens.focal_length = f.fx() / w;
    lens.k.setZero();
    lens.centre = (size * .5 - Eigen::Vector2d(f.cx(), f.cy()) / w).cast<float>();
    const auto ray = utility::vision::unproject(Eigen::Vector2d(x / w, y / w), lens, size);
    return std::pair{ray.x() / -ray.z(), ray.y() / -ray.z()};
  });
}
