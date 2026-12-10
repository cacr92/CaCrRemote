/*
 * @Author: DI JUNKUN
 * @Date: 2026-04-21
 * Copyright (c) 2026 by DI JUNKUN, All Rights Reserved.
 */

#ifndef _SESSION_HELPER_SHARED_H_
#define _SESSION_HELPER_SHARED_H_

#include <Windows.h>

#include <cstdint>
#include <string>

#include "secure_desktop_cursor_state.h"

namespace cacrremote {

inline constexpr wchar_t kCaCrRemoteSessionHelperPipePrefix[] =
    L"\\\\.\\pipe\\CaCrRemoteSessionHelper-";
inline constexpr wchar_t kCaCrRemoteSecureInputHelperPipePrefix[] =
    L"\\\\.\\pipe\\CaCrRemoteSecureInputHelper-";
inline constexpr char kCaCrRemoteSessionHelperStatusCommand[] = "status";
inline constexpr char kCaCrRemoteSecureInputKeyboardCommandPrefix[] =
    "keyboard:";
inline constexpr char kCaCrRemoteSecureInputMouseCommandPrefix[] = "mouse:";
inline constexpr char kCaCrRemoteRelativeMouseCommandPrefix[] = "relative-mouse:";
// Local IPC flags following legacy mouse flags 0..8. Older helpers reject these
// instead of interpreting a high-resolution delta as a number of notches.
inline constexpr int kServicePreciseWheelVertical = 9;
inline constexpr int kServicePreciseWheelHorizontal = 10;
inline constexpr char kCaCrRemoteSecureInputCaptureCommandPrefix[] = "capture:";
inline constexpr char kCaCrRemoteSecureInputCaptureStartCommandPrefix[] =
    "capture-start:";
inline constexpr char kCaCrRemoteSecureInputCaptureStopCommand[] =
    "capture-stop";
inline constexpr DWORD kCaCrRemoteSecureInputPipeBufferBytes = 16 * 1024 * 1024;
inline constexpr wchar_t kCaCrRemoteSecureDesktopFrameMappingPrefix[] =
    L"Global\\CaCrRemoteSecureDesktopFrame-";
inline constexpr wchar_t kCaCrRemoteSecureDesktopFrameReadyEventPrefix[] =
    L"Global\\CaCrRemoteSecureDesktopFrameReady-";
inline constexpr uint32_t kCaCrRemoteSecureDesktopFrameMagic = 0x50444358;
// Version 3 distinguishes embedded, hidden and unavailable cursor states.
// The GUI and local session helper must be deployed together.
inline constexpr uint32_t kCaCrRemoteSecureDesktopFrameVersion = 3;

#pragma pack(push, 1)
struct CaCrRemoteSecureDesktopFrameHeader {
  uint32_t magic;
  uint32_t version;
  int32_t left;
  int32_t top;
  uint32_t width;
  uint32_t height;
  uint32_t payload_size;
  SecureDesktopCursorSnapshot cursor;
};

struct CaCrRemoteSecureDesktopSharedFrameHeader {
  uint32_t magic;
  uint32_t version;
  volatile uint32_t writing;
  uint32_t sequence;
  int32_t left;
  int32_t top;
  uint32_t width;
  uint32_t height;
  uint32_t payload_size;
  uint32_t buffer_size;
  SecureDesktopCursorSnapshot cursor;
};
#pragma pack(pop)

inline std::wstring GetCaCrRemoteSessionHelperPipeName(DWORD session_id) {
  return std::wstring(kCaCrRemoteSessionHelperPipePrefix) +
         std::to_wstring(session_id);
}

inline std::wstring GetCaCrRemoteSecureInputHelperPipeName(DWORD session_id) {
  return std::wstring(kCaCrRemoteSecureInputHelperPipePrefix) +
         std::to_wstring(session_id);
}

inline std::wstring GetCaCrRemoteSecureDesktopFrameMappingName(
    DWORD session_id) {
  return std::wstring(kCaCrRemoteSecureDesktopFrameMappingPrefix) +
         std::to_wstring(session_id);
}

inline std::wstring GetCaCrRemoteSecureDesktopFrameReadyEventName(
    DWORD session_id) {
  return std::wstring(kCaCrRemoteSecureDesktopFrameReadyEventPrefix) +
         std::to_wstring(session_id);
}

}  // namespace cacrremote

#endif
