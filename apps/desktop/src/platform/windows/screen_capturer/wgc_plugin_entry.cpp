#include <mutex>

#include "captured_cursor_state.h"
#include "path_manager.h"
#include "rd_log.h"
#include "screen_capturer_wgc.h"
#include "wgc_plugin_api.h"

namespace {

void InitializePluginLogger() {
  static std::once_flag once;
  std::call_once(once, []() {
    cacrremote::PathManager path_manager("CaCrRemote");
    cacrremote::InitLogger(path_manager.GetLogPath(), "cacrremote-wgc");
  });
}

}  // namespace

extern "C" {

cacrremote::ScreenCapturer* CaCrRemoteCreateWgcCapturer() {
  return CaCrRemoteCreateWgcCapturerWithFrameRate(nullptr, nullptr);
}

cacrremote::ScreenCapturer* CaCrRemoteCreateWgcCapturerWithFrameRate(
    CaCrRemoteWgcReadFrameRate read_rate, const void* context) {
  InitializePluginLogger();
  return new cacrremote::ScreenCapturerWgc(read_rate, context);
}

void CaCrRemoteDestroyWgcCapturer(cacrremote::ScreenCapturer* capturer) {
  delete capturer;
}

int CaCrRemoteSetWgcCursorCapture(cacrremote::ScreenCapturer* capturer, bool enabled) {
  return static_cast<cacrremote::ScreenCapturerWgc*>(capturer)->SetCursorCapture(enabled);
}

void CaCrRemoteSetWgcPointerRefresh(cacrremote::ScreenCapturer* capturer, bool enabled) {
  static_cast<cacrremote::ScreenCapturerWgc*>(capturer)->SetPointerRefresh(enabled);
}

bool CaCrRemoteWgcFrameIsRepeat() {
  return cacrremote::current_capture_frame.repeated;
}

bool CaCrRemoteWgcFrameCapturesCursor() {
  return cacrremote::current_capture_frame.cursor_embedded;
}
}
