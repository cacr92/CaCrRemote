#ifndef CACRREMOTE_PLATFORM_CLIPBOARD_BACKEND_H_
#define CACRREMOTE_PLATFORM_CLIPBOARD_BACKEND_H_

namespace cacrremote::platform {

bool ClipboardMonitoring();
void HandleClipboardChange();
void RunClipboardMonitor(int check_interval_ms);
void WakeClipboardMonitor();

}  // namespace cacrremote::platform

#endif  // CACRREMOTE_PLATFORM_CLIPBOARD_BACKEND_H_
