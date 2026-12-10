#include "screen_capturer_factory.h"

#include "screen_capturer_linux.h"

namespace cacrremote {

ScreenCapturer* ScreenCapturerFactory::Create() {
  return new ScreenCapturerLinux();
}

}  // namespace cacrremote
