#include <memory>

#include "platform/common/gui/opengl_video_renderer.h"
#include "platform/video_renderer.h"

namespace cacrremote {

std::unique_ptr<VideoRenderer> CreateVideoRenderer() {
  return std::make_unique<OpenGlVideoRenderer>();
}

}  // namespace cacrremote
