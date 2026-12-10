#ifndef CACRREMOTE_COMMON_WINDOWS_INPUT_MARKER_H_
#define CACRREMOTE_COMMON_WINDOWS_INPUT_MARKER_H_

#include <cstdint>

namespace cacrremote {

// SendInput copies dwExtraInfo into KBDLLHOOKSTRUCT. Tag CaCrRemote-generated
// keyboard input so the controller hook can ignore only its own injections
// while still accepting input from accessibility tools or remote sessions.
inline constexpr std::uintptr_t kInjectedKeyboardInputMarker = 0x4353444B;
inline constexpr std::uintptr_t kInjectedMouseInputMarker = 0x4353444D;

}  // namespace cacrremote

#endif  // CACRREMOTE_COMMON_WINDOWS_INPUT_MARKER_H_
