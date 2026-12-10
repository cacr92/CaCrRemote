// Differential-test oracle: runs the C++ wire implementation on commands read
// from stdin and prints one canonical JSON result per line.
//
// Every command is a JSON object with an "op" field. See ../README.md for the
// list. The Rust twin in ../src/main.rs must produce byte-identical lines.

#include <app_version.h>
#include <display_resolution_preferences.h>
#include <display_stream_id.h>
#include <file_transfer_format.h>
#include <first_frame_retry.h>
#include <mobile_controller_protocol.h>
#include <mobile_cursor_presentation.h>
#include <mobile_device_trust.h>
#include <mobile_game_input.h>
#include <mobile_game_layout.h>
#include <mobile_video_timing.h>
#include <file_transfer_core.h>
#include <preview_subscription.h>
#include <relative_mouse_motion.h>
#include <remote_action.h>
#include <terminal_renderer.h>
#include <remote_cursor_presentation.h>
#include <web_clipboard_protocol.h>

// Compiled in so the oracle can reach FileBrowser's file-local helpers; the
// exported FileBrowser symbols are shared with controller_files.cpp.
#include "../../../libs/controller/src/file_browser.cpp"
#include <controller_files.h>
#include <automation_protocol.h>

#include <nlohmann/json.hpp>
#include <zlib.h>

#include <cmath>
#include <cstdint>
#include <cstring>
#include <cstdlib>
#include <algorithm>
#include <cctype>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iterator>
#include <iostream>
#include <limits>
#include <optional>
#include <string>
#include <vector>

// Defined in app_version.cpp but not declared in app_version.h.
namespace cacrremote {
std::string ExtractNumericPart(const std::string& version);
std::string ExtractDateFromVersion(const std::string& version);
bool IsNewerDate(const std::string& date1, const std::string& date2);
}  // namespace cacrremote

using cacrremote::ControlType;
using cacrremote::DisplayResolution;
using cacrremote::DisplayResolutionChange;
using cacrremote::DisplayResolutionInfo;
using cacrremote::DisplayResolutionPreference;
using cacrremote::HostDisplay;
using cacrremote::HostInfo;
using cacrremote::HostPlatform;
using cacrremote::RemoteAction;
using json = nlohmann::json;

namespace {

namespace fs = std::filesystem;

std::string FixturePath(const std::string& value) {
  if (value != "@fixture" && value != "@dest") return value;
  const char* fixture = std::getenv("DIFFTEST_FIXTURE");
  const fs::path base = fixture ? fs::path(fixture) : fs::path();
  if (value == "@fixture") return base.string();
  return (base.parent_path() / "dest").string();
}

std::vector<std::string> g_input_events;
bool g_pointer_ok = true;
bool g_text_ok = true;

std::string InputHex(const void* data, std::size_t size) {
  static const char* digits = "0123456789abcdef";
  const auto* bytes = static_cast<const unsigned char*>(data);
  std::string out;
  out.reserve(size * 2);
  for (std::size_t i = 0; i < size; ++i) {
    out.push_back(digits[bytes[i] >> 4]);
    out.push_back(digits[bytes[i] & 0xf]);
  }
  return out;
}

}  // namespace

// Input is the only terminal consumer of these methods in the oracle, so the
// harness records them instead of linking a live ControllerSession.
namespace cacrremote {

void ControllerSession::SetControl(bool enabled) {
  g_input_events.push_back(std::string("control ") + (enabled ? "1" : "0"));
}

bool ControllerSession::Key(int key, bool down) {
  g_input_events.push_back("key " + std::to_string(key) + " " +
                           (down ? "1" : "0"));
  return true;
}

bool ControllerSession::Text(const std::string& utf8) {
  g_input_events.push_back("text " + InputHex(utf8.data(), utf8.size()) + " " +
                           (g_text_ok ? "1" : "0"));
  return g_text_ok;
}

bool ControllerSession::Pointer(float x, float y, int flag, int wheel) {
  uint32_t bits_x = 0, bits_y = 0;
  std::memcpy(&bits_x, &x, 4);
  std::memcpy(&bits_y, &y, 4);
  g_input_events.push_back("pointer " + std::to_string(bits_x) + " " +
                           std::to_string(bits_y) + " " +
                           std::to_string(flag) + " " + std::to_string(wheel) +
                           " " + (g_pointer_ok ? "1" : "0"));
  return g_pointer_ok;
}

}  // namespace cacrremote

namespace {

std::string ToHex(const void* data, std::size_t size) {
  static const char* digits = "0123456789abcdef";
  const auto* bytes = static_cast<const unsigned char*>(data);
  std::string out;
  out.reserve(size * 2);
  for (std::size_t i = 0; i < size; ++i) {
    out.push_back(digits[bytes[i] >> 4]);
    out.push_back(digits[bytes[i] & 0xf]);
  }
  return out;
}

std::string ToHex(const std::string& value) {
  return ToHex(value.data(), value.size());
}



std::string FromBase64(const std::string& text) {
  auto value = [](char c) -> int {
    if (c >= 'A' && c <= 'Z') return c - 'A';
    if (c >= 'a' && c <= 'z') return c - 'a' + 26;
    if (c >= '0' && c <= '9') return c - '0' + 52;
    if (c == '+') return 62;
    if (c == '/') return 63;
    return -1;
  };
  std::string out;
  out.reserve(text.size() * 3 / 4);
  unsigned buffer = 0;
  int bits = 0;
  for (char c : text) {
    if (c == '=') break;
    const int v = value(c);
    if (v < 0) continue;
    buffer = (buffer << 6) | unsigned(v);
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out += char((buffer >> bits) & 255);
    }
  }
  return out;
}

cacrremote::terminal::Viewport ReadTerminalViewport(const json& source) {
  cacrremote::terminal::Viewport v;
  v.columns = source.value("columns", 80);
  v.rows = source.value("rows", 23);
  v.cell_aspect = source.value("cell_aspect", .5);
  v.utf8 = source.value("utf8", true);
  v.colors = source.value("colors", 24);
  v.detail = source.value("detail", 0)
                 ? cacrremote::terminal::AnsiDetail::Quadrant
                 : cacrremote::terminal::AnsiDetail::Half;
  v.zoom = source.value("zoom", 1.0);
  v.center_x = source.value("center_x", .5);
  v.center_y = source.value("center_y", .5);
  v.pixel_width = source.value("pixel_width", 0);
  v.pixel_height = source.value("pixel_height", 0);
  v.native = source.value("native", false);
  v.pixel_mode = source.value("pixel_mode", false);
  v.row_offset = source.value("row_offset", 0);
  return v;
}

cacrremote::DecodedFrame MakeRenderFrame(unsigned width, unsigned height,
                                        uint64_t seed) {
  cacrremote::DecodedFrame f;
  f.width = width;
  f.height = height;
  f.nv12.resize(size_t(width) * height * 3 / 2);
  for (size_t i = 0; i < f.nv12.size(); ++i)
    f.nv12[i] = uint8_t(i * 37 + seed * 11);
  return f;
}

std::string FromHex(const std::string& hex) {
  auto nibble = [](char c) -> int {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return 0;
  };
  std::string out;
  out.reserve(hex.size() / 2);
  for (std::size_t i = 0; i + 1 < hex.size(); i += 2)
    out.push_back(static_cast<char>((nibble(hex[i]) << 4) | nibble(hex[i + 1])));
  return out;
}

float ReadFloat(const json& value, float fallback = 0.0f) {
  if (value.is_number()) return value.get<float>();
  if (value.is_string()) {
    const std::string text = value.get<std::string>();
    if (text == "nan") return std::numeric_limits<float>::quiet_NaN();
    if (text == "inf") return std::numeric_limits<float>::infinity();
    if (text == "-inf") return -std::numeric_limits<float>::infinity();
    if (text.rfind("bits:", 0) == 0) {
      const uint32_t bits =
          static_cast<uint32_t>(std::stoul(text.substr(5), nullptr, 16));
      float result = 0;
      std::memcpy(&result, &bits, sizeof(result));
      return result;
    }
  }
  return fallback;
}

HostPlatform ReadPlatform(const json& value) {
  return cacrremote::ParseHostPlatform(value.is_string()
                                          ? value.get<std::string>()
                                          : std::string{});
}

DisplayResolution ReadResolution(const json& value) {
  return {value.value("width", 0), value.value("height", 0)};
}

DisplayResolutionChange ReadChange(const json& value) {
  DisplayResolutionChange change;
  change.display_id = value.value("display_id", 0);
  change.display_key = value.value("display_key", std::string{});
  change.resolution = ReadResolution(value);
  change.request_id = value.value("request_id", 0u);
  change.accepted = value.value("accepted", false);
  return change;
}

std::vector<DisplayResolutionInfo> ReadResolutionInfos(const json& values) {
  std::vector<DisplayResolutionInfo> result;
  for (const auto& value : values) {
    DisplayResolutionInfo info;
    info.display_id = value.value("display_id", 0);
    info.display_key = value.value("display_key", std::string{});
    info.current = ReadResolution(value);
    if (value.contains("pixel_size"))
      info.pixel_size = ReadResolution(value["pixel_size"]);
    if (value.contains("modes"))
      for (const auto& mode : value["modes"]) info.modes.push_back(ReadResolution(mode));
    result.push_back(std::move(info));
  }
  return result;
}

std::vector<DisplayResolutionPreference> ReadPreferences(const json& values) {
  std::vector<DisplayResolutionPreference> result;
  for (const auto& value : values) {
    DisplayResolutionPreference preference;
    preference.display_key = value.value("display_key", std::string{});
    preference.resolution = ReadResolution(value);
    if (value.contains("pixel_size"))
      preference.pixel_size = ReadResolution(value["pixel_size"]);
    result.push_back(std::move(preference));
  }
  return result;
}

cacrremote::CursorState ReadCursorState(const json& value) {
  cacrremote::CursorState state{};
  state.seq = value.value("seq", 0u);
  state.visible = value.value("visible", false);
  state.shape = static_cast<cacrremote::RemoteCursorShape>(value.value("shape", 0));
  state.position_valid = value.value("position_valid", false);
  state.x = ReadFloat(value.contains("x") ? value["x"] : json(0.5f));
  state.y = ReadFloat(value.contains("y") ? value["y"] : json(0.5f));
  state.visual_offset_x =
      ReadFloat(value.contains("visual_offset_x") ? value["visual_offset_x"] : json(0.0f));
  state.visual_offset_y =
      ReadFloat(value.contains("visual_offset_y") ? value["visual_offset_y"] : json(0.0f));
  state.display_id = value.value("display_id", -1);
  state.position_update = value.value("position_update", true);
  state.render_mode = static_cast<cacrremote::CursorRenderMode>(value.value("render_mode", 0));
  state.hidden_reason =
      static_cast<cacrremote::CursorHiddenReason>(value.value("hidden_reason", 0));
  state.image_id = value.value("image_id", uint64_t{0});
  return state;
}

// Builds a RemoteAction from the same spec the Rust harness accepts.
RemoteAction BuildAction(const json& spec) {
  RemoteAction action{};
  const int type = spec.value("type", -1);
  action.type = static_cast<ControlType>(type);
  action.pointer_sequence = spec.value("pointer_sequence", uint64_t{0});
  action.mouse_display = spec.value("mouse_display", -1);
  action.separate_display_cursor = spec.value("separate_display_cursor", false);
  if (spec.contains("text")) action.text = spec.value("text", std::string{});
  if (spec.contains("window_displays"))
    action.window_displays = spec["window_displays"].get<std::vector<int>>();
  if (spec.contains("touch_display")) action.touch_display = spec.value("touch_display", 0);
  if (spec.contains("display_resolutions"))
    action.display_resolutions = ReadResolutionInfos(spec["display_resolutions"]);
  if (spec.contains("preferred_display_resolutions"))
    action.preferred_display_resolutions =
        ReadPreferences(spec["preferred_display_resolutions"]);
  if (spec.contains("resolution_change"))
    action.resolution_change = ReadChange(spec["resolution_change"]);
  if (spec.contains("cursor_bitmap")) {
    const auto& value = spec["cursor_bitmap"];
    action.cursor_bitmap.image_id = value.value("image_id", uint64_t{0});
    action.cursor_bitmap.width = value.value("width", 0u);
    action.cursor_bitmap.height = value.value("height", 0u);
    action.cursor_bitmap.hotspot_x = value.value("hotspot_x", 0);
    action.cursor_bitmap.hotspot_y = value.value("hotspot_y", 0);
    action.cursor_bitmap.scale_factor = ReadFloat(
        value.contains("scale_factor") ? value["scale_factor"] : json(1.0f), 1.0f);
    action.cursor_bitmap.data = value.value("data", std::string{});
  }
  if (spec.contains("contacts")) {
    for (const auto& point : spec["contacts"]) {
      cacrremote::TouchContact contact{};
      contact.id = point.value("id", 0);
      contact.phase = static_cast<cacrremote::TouchPhase>(point.value("phase", 0));
      contact.x = ReadFloat(point.contains("x") ? point["x"] : json(0.0f));
      contact.y = ReadFloat(point.contains("y") ? point["y"] : json(0.0f));
      if (point.contains("pen")) {
        const auto& pen = point["pen"];
        contact.pen = cacrremote::PenSample{
            ReadFloat(pen.contains("pressure") ? pen["pressure"] : json(0.0f)),
            pen.value("tilt_x", 0), pen.value("tilt_y", 0), pen.value("flags", 0)};
      }
      action.contacts.push_back(contact);
    }
  }
  switch (action.type) {
    case ControlType::mouse: {
      const auto& value = spec["mouse"];
      action.m.x = ReadFloat(value.contains("x") ? value["x"] : json(0.0f));
      action.m.y = ReadFloat(value.contains("y") ? value["y"] : json(0.0f));
      action.m.s = value.value("s", 0);
      action.m.flag = static_cast<cacrremote::MouseFlag>(value.value("flag", 0));
      action.m.relative = value.value("relative", false);
      action.m.dx = ReadFloat(value.contains("dx") ? value["dx"] : json(0.0f));
      action.m.dy = ReadFloat(value.contains("dy") ? value["dy"] : json(0.0f));
      action.m.wheel_delta = value.value("wheel_delta", 0);
      break;
    }
    case ControlType::keyboard: {
      const auto& value = spec["keyboard"];
      action.k.key_value = value.value("key_value", std::size_t{0});
      action.k.scan_code = value.value("scan_code", 0u);
      action.k.extended = value.value("extended", false);
      action.k.flag = static_cast<cacrremote::KeyFlag>(value.value("flag", 0));
      break;
    }
    case ControlType::keyboard_state: {
      const auto& value = spec["keyboard_state"];
      action.ks.seq = value.value("seq", 0u);
      action.ks.pressed_count = 0;
      if (value.contains("pressed_keys")) {
        const auto& keys = value["pressed_keys"];
        for (std::size_t i = 0; i < keys.size() && i < cacrremote::kMaxKeyboardStateKeys; ++i) {
          action.ks.pressed_keys[i].key_value = keys[i].value("key_value", std::size_t{0});
          action.ks.pressed_keys[i].scan_code = keys[i].value("scan_code", 0u);
          action.ks.pressed_keys[i].extended = keys[i].value("extended", false);
          action.ks.pressed_count = i + 1;
        }
      }
      break;
    }
    case ControlType::cursor_state:
      action.cs = ReadCursorState(spec["cursor_state"]);
      break;
    case ControlType::cursor_image:
      // Built above from cursor_bitmap.
      break;
    case ControlType::video_codec_status:
      std::memset(&action.vcs, 0, sizeof(action.vcs));
      std::strncpy(action.vcs.encoder, spec["video_codec"].value("encoder", "").c_str(),
                   sizeof(action.vcs.encoder) - 1);
      std::strncpy(action.vcs.hevc_timeout_stream,
                   spec["video_codec"].value("hevc_timeout_stream", "").c_str(),
                   sizeof(action.vcs.hevc_timeout_stream) - 1);
      break;
    case ControlType::audio_capture:
      action.a = spec.value("audio_capture", false);
      break;
    case ControlType::display_id:
      action.d = spec.value("display_id", 0);
      break;
    case ControlType::service_status:
      action.ss.available = spec["service_status"].value("available", false);
      std::memset(action.ss.interactive_stage, 0, sizeof(action.ss.interactive_stage));
      std::strncpy(action.ss.interactive_stage,
                   spec["service_status"].value("interactive_stage", "").c_str(),
                   sizeof(action.ss.interactive_stage) - 1);
      break;
    case ControlType::service_command:
      action.c.flag = static_cast<cacrremote::ServiceCommandFlag>(
          spec["service_command"].value("flag", 0));
      break;
    case ControlType::privacy_command:
      action.pc.flag = static_cast<cacrremote::PrivacyCommandFlag>(
          spec["privacy_command"].value("flag", 0));
      action.pc.block_local_input =
          spec["privacy_command"].value("block_local_input", false);
      break;
    case ControlType::privacy_status: {
      const auto& value = spec["privacy_status"];
      action.ps.state = static_cast<cacrremote::PrivacyState>(value.value("state", 0));
      action.ps.supported = value.value("supported", false);
      action.ps.input_block_supported = value.value("input_block_supported", false);
      action.ps.overlay_active = value.value("overlay_active", false);
      action.ps.input_blocked = value.value("input_blocked", false);
      action.ps.remote_paused = value.value("remote_paused", false);
      action.ps.revision = value.value("revision", 0u);
      action.ps.local_unlock_revision = value.value("local_unlock_revision", 0u);
      std::memset(action.ps.reason, 0, sizeof(action.ps.reason));
      std::strncpy(action.ps.reason, value.value("reason", "").c_str(),
                   sizeof(action.ps.reason) - 1);
      break;
    }
    case ControlType::video_settings:
    case ControlType::video_settings_status: {
      const auto& value = spec["video_settings"];
      action.vs.quality = value.value("quality", 0);
      action.vs.frame_rate = value.value("frame_rate", 30);
      action.vs.preference = value.value("preference", 0);
      action.vs.request_id = value.value("request_id", 0u);
      action.vs.accepted = value.value("accepted", false);
      break;
    }
    case ControlType::microphone_request:
    case ControlType::microphone_status: {
      const auto& value = spec["microphone"];
      action.microphone.request_id = value.value("request_id", 0u);
      action.microphone.state =
          static_cast<cacrremote::MicrophoneState>(value.value("state", 0));
      break;
    }
    case ControlType::display_resolution:
    case ControlType::display_resolution_status:
      action.resolution_change = ReadChange(spec["resolution_change"]);
      break;
    case ControlType::host_infomation: {
      HostInfo& info = action.i;
      std::memset(&info, 0, sizeof(info));
      const auto& value = spec["host_info"];
      info.platform = ReadPlatform(value.value("platform", json("unknown")));
      const std::string name = value.value("host_name", std::string{});
      info.host_name_size =
          std::min(name.size(), sizeof(info.host_name) - 1);
      std::memcpy(info.host_name, name.data(), info.host_name_size);
      info.host_name[info.host_name_size] = '\0';
      const std::string version = value.value("app_version", std::string{});
      std::memcpy(info.app_version, version.c_str(), version.size() + 1);
      info.supports_privacy_screen = value.value("supports_privacy_screen", false);
      info.supports_video_settings = value.value("supports_video_settings", false);
      info.supports_microphone = value.value("supports_microphone", false);
      info.supports_high_frame_rate = value.value("supports_high_frame_rate", false);
      info.supports_video_codec_status = value.value("supports_video_codec_status", false);
      info.supports_text_input = value.value("supports_text_input", false);
      info.supports_relative_mouse = value.value("supports_relative_mouse", false);
      info.supports_precise_wheel = value.value("supports_precise_wheel", false);
      info.supports_display_windows = value.value("supports_display_windows", false);
      info.supports_display_input = value.value("supports_display_input", false);
      info.supports_separate_display_cursor =
          value.value("supports_separate_display_cursor", false);
      info.supports_native_touch = value.value("supports_native_touch", false);
      info.supports_native_pen = value.value("supports_native_pen", false);
      info.uses_wayland_pointer = value.value("uses_wayland_pointer", false);
      info.supports_deskhub_preview = value.value("supports_deskhub_preview", false);
      info.supports_deskhub_resolution = value.value("supports_deskhub_resolution", false);
      info.supports_deskhub_fps15 = value.value("supports_deskhub_fps15", false);
      info.supports_deskhub_bandwidth = value.value("supports_deskhub_bandwidth", false);
      info.supports_file_browser = value.value("supports_file_browser", false);
      info.supports_chunked_clipboard_text =
          value.value("supports_chunked_clipboard_text", false);
      info.supports_file_clipboard = value.value("supports_file_clipboard", false);
      info.file_clipboard_version = value.value("file_clipboard_version", 0);
      info.supports_cursor_image = value.value("supports_cursor_image", false);
      info.wayland_share_ended = value.value("wayland_share_ended", false);
      const auto& displays = value["displays"];
      info.display_num = displays.size();
      if (info.display_num > 0) {
        info.display_list = static_cast<char**>(
            std::calloc(info.display_num, sizeof(char*)));
        info.left = static_cast<int*>(std::malloc(info.display_num * sizeof(int)));
        info.top = static_cast<int*>(std::malloc(info.display_num * sizeof(int)));
        info.right = static_cast<int*>(std::malloc(info.display_num * sizeof(int)));
        info.bottom = static_cast<int*>(std::malloc(info.display_num * sizeof(int)));
        for (std::size_t i = 0; i < info.display_num; ++i) {
          const std::string display_name = displays[i].value("name", std::string{});
          info.display_list[i] =
              static_cast<char*>(std::malloc(display_name.size() + 1));
          std::memcpy(info.display_list[i], display_name.c_str(), display_name.size() + 1);
          info.left[i] = displays[i].value("left", 0);
          info.top[i] = displays[i].value("top", 0);
          info.right[i] = displays[i].value("right", 0);
          info.bottom[i] = displays[i].value("bottom", 0);
        }
      }
      break;
    }
    default:
      break;
  }
  return action;
}

json Handle(const json& command) {
  const std::string op = command.value("op", std::string{});
  json out;

  if (op == "ra_decode") {
    RemoteAction action{};
    const bool ok = RemoteAction::FromJson(command.value("json", std::string{}), action);
    out["ok"] = ok;
    out["out"] = ok ? RemoteAction::ToJson(action) : std::string{};
    cacrremote::FreeRemoteAction(action);
  } else if (op == "ra_encode") {
    RemoteAction action = BuildAction(command["spec"]);
    out["out"] = RemoteAction::ToJson(action);
    cacrremote::FreeRemoteAction(action);
  } else if (op == "ra_make_host") {
    std::vector<HostDisplay> displays;
    for (const auto& value : command.value("displays", json::array())) {
      displays.push_back(HostDisplay{value.value("name", std::string{}),
                                     value.value("left", 0), value.value("top", 0),
                                     value.value("right", 0), value.value("bottom", 0)});
    }
    RemoteAction action = cacrremote::MakeHostInformation(
        command.value("host_name", std::string{}), displays,
        command.value("supports_privacy_screen", false),
        command.value("app_version", std::string{}),
        ReadPlatform(command.value("platform", json("unknown"))));
    out["out"] = RemoteAction::ToJson(action);
    cacrremote::FreeRemoteAction(action);
  } else if (op == "ra_relative_mouse") {
    out["out"] = cacrremote::HostSupportsRelativeMouse();
  } else if (op == "ver_parse") {
    const auto info = cacrremote::ParseVersionInfoJSON(command.value("json", std::string{}));
    out["ok"] = info.has_value();
    if (info) {
      out["version"] = info->version;
      out["release_name"] = info->release_name;
      out["release_notes"] = info->release_notes;
      out["release_date"] = info->release_date;
      out["patch"] = info->patch;
    }
  } else if (op == "ver_valid") {
    out["out"] = cacrremote::IsValidAppVersion(command.value("version", std::string{}));
  } else if (op == "ver_newer") {
    out["out"] = cacrremote::IsNewerVersionWithMetadata(
        command.value("current", std::string{}), command.value("latest", std::string{}),
        command.value("date", std::string{}), command.value("patch", -1));
  } else if (op == "ver_available") {
    const auto& latest = command["latest"];
    cacrremote::VersionInfo info;
    info.version = latest.value("version", std::string{});
    info.release_date = latest.value("release_date", std::string{});
    info.patch = latest.value("patch", -1);
    const auto result =
        cacrremote::AvailableAppUpdate(command.value("current", std::string{}), info);
    out["ok"] = result.has_value();
    out["out"] = result.value_or(std::string{});
  } else if (op == "ver_platform") {
    const auto result = cacrremote::CheckPlatformAppUpdate(
        command.value("current", std::string{}), command.value("manifest", std::string{}),
        command.value("platform", std::string{}));
    out["ok"] = result.has_value();
    out["out"] = result.value_or(std::string{});
  } else if (op == "ver_numeric") {
    out["out"] = cacrremote::ExtractNumericPart(command.value("version", std::string{}));
  } else if (op == "ver_date") {
    out["out"] = cacrremote::ExtractDateFromVersion(command.value("version", std::string{}));
  } else if (op == "ver_newer_date") {
    out["out"] = cacrremote::IsNewerDate(command.value("a", std::string{}),
                                        command.value("b", std::string{}));
  } else if (op == "file_encode_chunk") {
    const std::string data = FromHex(command.value("data", std::string{}));
    const bool has_name = command.contains("name") && !command["name"].is_null();
    const std::string name = has_name ? command["name"].get<std::string>() : std::string{};
    const auto encoded = cacrremote::EncodeFileChunk(
        command.value("file_id", 0u), command.value("offset", uint64_t{0}),
        command.value("total", uint64_t{0}), data.data(),
        static_cast<uint32_t>(data.size()), has_name ? &name : nullptr,
        command.value("first", false), command.value("last", false));
    out["out"] = ToHex(encoded.data(), encoded.size());
  } else if (op == "file_decode_chunk") {
    const std::string bytes = FromHex(command.value("hex", std::string{}));
    cacrremote::FileChunkView view;
    const bool ok = cacrremote::DecodeFileChunk(bytes.data(), bytes.size(), &view);
    out["ok"] = ok;
    if (ok) {
      out["file_id"] = view.header.file_id;
      out["offset"] = view.header.offset;
      out["total"] = view.header.total_size;
      out["chunk_size"] = view.header.chunk_size;
      out["name_len"] = view.header.name_len;
      out["flags"] = view.header.flags;
      out["name"] = ToHex(view.file_name);
      out["payload"] = ToHex(view.payload, view.payload_size);
    }
  } else if (op == "file_cancel") {
    const auto encoded = cacrremote::EncodeFileCancel(
        command.value("file_id", 0u), command.value("total", uint64_t{0}));
    out["out"] = ToHex(encoded.data(), encoded.size());
  } else if (op == "file_ack_encode") {
    cacrremote::FileTransferAck ack{};
    ack.magic = command.value("magic", 0u);
    ack.file_id = command.value("file_id", 0u);
    ack.acked_offset = command.value("acked_offset", uint64_t{0});
    ack.total_size = command.value("total_size", uint64_t{0});
    ack.flags = command.value("flags", 0u);
    const auto encoded = cacrremote::EncodeFileTransferAck(ack);
    out["out"] = ToHex(encoded.data(), encoded.size());
  } else if (op == "file_ack_decode") {
    const std::string bytes = FromHex(command.value("hex", std::string{}));
    cacrremote::FileTransferAck ack{};
    const bool ok = cacrremote::DecodeFileTransferAck(bytes.data(), bytes.size(), &ack);
    out["ok"] = ok;
    if (ok) {
      out["magic"] = ack.magic;
      out["file_id"] = ack.file_id;
      out["acked_offset"] = ack.acked_offset;
      out["total_size"] = ack.total_size;
      out["flags"] = ack.flags;
    }
  } else if (op == "preview_parse") {
    json value;
    try {
      value = json::parse(command.value("json", std::string{}));
    } catch (...) {
      out["ok"] = false;
      return out;
    }
    const auto sub = cacrremote::PreviewSubscription::Parse(value);
    out["ok"] = sub.has_value();
    out["out"] = sub ? sub->ToJson().dump() : std::string{};
  } else if (op == "preview_to_json") {
    const auto& value = command["sub"];
    cacrremote::PreviewSubscription sub;
    sub.request_id = value.value("request_id", 0u);
    sub.fps = value.value("fps", 0);
    sub.quality = value.value("quality", 0);
    sub.frame_rate = value.value("frame_rate", 30);
    sub.preference = value.value("preference", 0);
    sub.audio = value.value("audio", false);
    sub.width = value.value("width", 0);
    sub.height = value.value("height", 0);
    sub.version = value.value("version", 1);
    if (value.contains("max_bitrate_bps") && !value["max_bitrate_bps"].is_null())
      sub.max_bitrate_bps = value["max_bitrate_bps"].get<int>();
    out["out"] = sub.ToJson().dump();
  } else if (op == "prefs_parse") {
    std::vector<DisplayResolutionPreference> result;
    const bool ok = cacrremote::ParseDisplayResolutionPreferences(
        command.value("text", std::string{}), result);
    out["ok"] = ok;
    out["out"] = ok ? cacrremote::DisplayResolutionPreferencesJson(result).dump()
                    : std::string{};
  } else if (op == "webclip_valid") {
    const std::string bytes = FromHex(command.value("hex", std::string{}));
    out["out"] = cacrremote::web_clipboard::ValidText(
        bytes, command.value("limit", cacrremote::web_clipboard::kMaxTextBytes));
  } else if (op == "webclip_send") {
    const std::string bytes = FromHex(command.value("text", std::string{}));
    std::vector<std::string> frames;
    const bool ok = cacrremote::web_clipboard::SendText(
        bytes, command.value("id", 0u), command.value("message_limit", std::size_t{0}),
        [&](std::string_view frame) {
          frames.emplace_back(frame);
          return true;
        });
    out["ok"] = ok;
    out["frames"] = json::array();
    for (const auto& frame : frames) out["frames"].push_back(ToHex(frame));
  } else if (op == "webclip_receive") {
    cacrremote::web_clipboard::Assembler assembler;
    const std::size_t limit =
        command.value("limit", cacrremote::web_clipboard::kMaxTextBytes);
    out["out"] = json::array();
    for (const auto& frame : command.value("frames", json::array())) {
      const std::string bytes = FromHex(frame.get<std::string>());
      out["out"].push_back(ToHex(assembler.ReceiveText(bytes, limit)));
    }
  } else if (op == "stream_resolve") {
    const bool has_reported = command.contains("reported") && !command["reported"].is_null();
    const std::string reported =
        has_reported ? command["reported"].get<std::string>() : std::string{};
    out["out"] = cacrremote::ResolveDisplayStreamId(
        has_reported ? reported.c_str() : nullptr, command.value("count", std::size_t{0}),
        command.value("preferred", -1), command.value("previous", std::string{}));
  } else if (op == "stream_registered") {
    out["out"] = cacrremote::IsRegisteredDisplayStreamId(
        command.value("id", std::string{}), command.value("count", std::size_t{0}));
  } else if (op == "cursor_events") {
    cacrremote::CursorPresentation presentation;
    out["out"] = json::array();
    for (const auto& event : command["events"]) {
      const std::string kind = event.value("op", std::string{});
      const uint64_t now = event.value("now", uint64_t{0});
      if (kind == "observe") {
        presentation.Observe(ReadCursorState(event["state"]), now);
      } else if (kind == "note_input") {
        presentation.NoteInput(now);
      } else if (kind == "resolve") {
        out["out"].push_back(static_cast<int>(presentation.Resolve(
            now, ReadPlatform(event.value("platform", json("unknown"))))));
      }
    }
  } else if (op == "retry_events") {
    cacrremote::FirstFrameRetry retry;
    out["out"] = json::array();
    for (const auto& event : command["events"]) {
      const auto now = cacrremote::FirstFrameRetry::Clock::time_point{} +
                       std::chrono::milliseconds(event.value("now", uint64_t{0}));
      out["out"].push_back(retry.Due(event.value("waiting", false), now));
    }
  } else if (op == "layout_update") {
    out["out"] = cacrremote::mobile_controller::UpdateGameLayout(
        command.value("request", std::string{}));
  } else if (op == "relative_mouse_events") {
    cacrremote::RelativeMouseMotion motion;
    out["out"] = json::array();
    for (const auto& move : command.value("moves", json::array())) {
      cacrremote::RemoteAction action{};
      action.type = cacrremote::ControlType::mouse;
      action.m = motion.Move(ReadFloat(move.at(0)), ReadFloat(move.at(1)));
      out["out"].push_back(action.to_json());
    }
  } else if (op == "video_timing") {
    out["out"] = cacrremote::mobile_controller::VideoLatencyMilliseconds(
        command.value("captured_us", uint64_t{0}),
        command.value("received_us", uint64_t{0}),
        command.value("submitted_us", int64_t{0}));
  } else if (op == "proto_privacy") {
    out["out"] = cacrremote::mobile_controller::PrivacyMessage(
        command.value("flag", 0), command.value("block_local_input", false));
  } else if (op == "proto_sas") {
    out["out"] = cacrremote::mobile_controller::SecureAttentionMessage();
  } else if (op == "proto_relative_mouse") {
    out["out"] = cacrremote::mobile_controller::RelativeMouseMessage(
        command.value("flag", 0), ReadFloat(command.value("dx", json(0.0f))),
        ReadFloat(command.value("dy", json(0.0f))), command.value("wheel", 0));
  } else if (op == "proto_video_settings") {
    out["out"] = cacrremote::mobile_controller::VideoSettingsMessage(
        command.value("quality", 0), command.value("frame_rate", 30),
        command.value("preference", 0), command.value("request_id", uint32_t{0}));
  } else if (op == "proto_resolution") {
    out["out"] = cacrremote::mobile_controller::DisplayResolutionMessage(
        command.value("display_id", 0), command.value("display_key", std::string{}),
        command.value("width", 0), command.value("height", 0),
        command.value("request_id", uint32_t{0}));
  } else if (op == "game_input_events") {
    cacrremote::mobile_controller::GameInput input;
    out["out"] = json::array();
    for (const auto& event : command["events"]) {
      cacrremote::mobile_controller::GamePointer pointer;
      if (event.contains("pointer")) {
        const auto& value = event["pointer"];
        pointer.relative = value.value("relative", false);
        pointer.x = ReadFloat(value.contains("x") ? value["x"] : json(0.5f), 0.5f);
        pointer.y = ReadFloat(value.contains("y") ? value["y"] : json(0.5f), 0.5f);
      }
      input.Update(
          static_cast<cacrremote::mobile_controller::GameControl>(event.value("control", 0)),
          ReadFloat(event.contains("x") ? event["x"] : json(0.0f)),
          ReadFloat(event.contains("y") ? event["y"] : json(0.0f)),
          event.value("binding", 0), pointer,
          [&](const cacrremote::RemoteAction& action) {
            out["out"].push_back(action.to_json());
          });
    }
  } else if (op == "cursor_display_scale") {
    cacrremote::CapturedCursorImage image;
    image.width = command.value("width", 0u);
    image.height = command.value("height", 0u);
    const std::string rgba = FromHex(command.value("rgba", std::string{}));
    image.rgba.assign(rgba.begin(), rgba.end());
    out["out"] = cacrremote::mobile_controller::MobileCursorPresentation::DisplayScale(image);
  } else if (op == "device_trust") {
    using cacrremote::mobile_controller::DeviceTrustIdentity;
    const std::string seed = command.value("seed", std::string{});
    const std::string device_id = command.value("device_id", std::string{});
    const std::string name = command.value("name", std::string{});
    out["ok"] = false;
    out["fingerprint"] = std::string{};
    out["pairing"] = nullptr;
    out["advertise"] = nullptr;
    out["responses"] = json::array();
    std::unique_ptr<DeviceTrustIdentity> identity;
    try {
      identity = std::make_unique<DeviceTrustIdentity>(seed);
    } catch (const std::exception&) {
    }
    if (identity) {
      out["ok"] = true;
      out["fingerprint"] = identity->Fingerprint();
      try {
        out["pairing"] = identity->PairingInfo(device_id, name);
      } catch (const std::exception&) {
      }
      for (const auto& challenge : command.value("challenges", json::array())) {
        const auto response =
            identity->ChallengeResponse(challenge.get<std::string>(), device_id, name);
        out["responses"].push_back(response ? json(*response) : json(nullptr));
      }
    }
    if (command.contains("host") && command["host"].is_string()) {
      try {
        out["advertise"] =
            DeviceTrustIdentity::Advertise(command["host"].get<std::string>());
      } catch (const std::exception&) {
      }
    }
    out["challenges"] = json::array();
    for (const auto& check : command.value("checks", json::array()))
      out["challenges"].push_back(DeviceTrustIdentity::IsChallenge(check.get<std::string>()));
    std::string secret = command.value("secret", std::string{});
    DeviceTrustIdentity::ClearSecret(secret);
    out["secret_cleared"] = secret.empty();
    const std::string generated = DeviceTrustIdentity::GeneratePrivateKey();
    out["generated_ok"] =
        generated.size() == 64 &&
        std::all_of(generated.begin(), generated.end(), [](char c) {
          return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
        });
  } else if (op == "ft_session") {
    namespace fs = std::filesystem;
    const fs::path root = fs::temp_directory_path() /
        ("cacrremote-ft-" + std::to_string(
            std::chrono::steady_clock::now().time_since_epoch().count()));
    std::error_code ec;
    fs::remove_all(root, ec);
    fs::create_directories(root, ec);
    auto relative = [&](const fs::path& path) {
      return path.lexically_relative(root).generic_string();
    };
    auto normalize = [](std::string path) {
      std::vector<std::string> parts;
      std::size_t start = 0;
      for (;;) {
        const auto slash = path.find('/', start);
        parts.push_back(path.substr(
            start, slash == std::string::npos ? std::string::npos : slash - start));
        if (slash == std::string::npos) break;
        start = slash + 1;
      }
      for (auto& part : parts) {
        if (part.rfind(".cacrremote-", 0) == 0) {
          part = ".cacrremote-staging";
          continue;
        }
        bool token = !part.empty() && part.find('-') != std::string::npos;
        for (char c : part)
          if (!std::isdigit(static_cast<unsigned char>(c)) && c != '-') token = false;
        if (token) {
          part = "token";
          continue;
        }
        for (std::size_t i = 0; i < part.size();) {
          if (part[i] == '_') {
            std::size_t j = i + 1;
            while (j < part.size() && std::isdigit(static_cast<unsigned char>(part[j])))
              ++j;
            if (j - i - 1 >= 10) {
              part.replace(i, j - i, "_stamp");
              i += 6;
              continue;
            }
          }
          ++i;
        }
      }
      std::string joined;
      for (const auto& part : parts) {
        if (!joined.empty()) joined += '/';
        joined += part;
      }
      return joined;
    };
    const json file_map = command.value("files", json::object());
    for (const auto& [path, hex] : file_map.items()) {
      const fs::path file = root / fs::u8path(path);
      fs::create_directories(file.parent_path(), ec);
      std::ofstream output(file, std::ios::binary);
      const std::string bytes = FromHex(hex.get<std::string>());
      output.write(bytes.data(), static_cast<std::streamsize>(bytes.size()));
    }

    cacrremote::file_transfer::Options options;
    options.remove_source = command.value("remove_source", false);
    options.receive_subdirectory = command.value("receive_subdirectory", false);
    options.max_incoming = command.value("max_incoming", std::size_t{0});
    std::vector<std::pair<std::string, std::string>> packets;
    json events = json::array();
    json receives = json::array();
    cacrremote::file_transfer::Session session(
        [&](const char* stream, const char* data, std::size_t size) {
          packets.emplace_back(stream, ToHex(data, size));
          return 0;
        },
        [&](const std::string& name, double value, bool sending, const std::string& path) {
          events.push_back(json{{"name", ToHex(name.data(), name.size())},
                                {"value", value},
                                {"sending", sending},
                                {"path", normalize(relative(fs::u8path(path)))}});
        },
        options,
        [&](const cacrremote::file_transfer::ReceiveState& state) {
          receives.push_back(json{{"id", state.id},
                                  {"name", ToHex(state.name.data(), state.name.size())},
                                  {"total", state.total},
                                  {"received", state.received},
                                  {"status", static_cast<int>(state.status)}});
        });

    json steps = json::array();
    // Real clock base: CancelReceive/Cancel internally use Clock::now(), so a
    // synthetic epoch base would make injected and internal times disagree.
    const auto base = cacrremote::file_transfer::Session::Clock::now();
    for (const auto& step : command.value("steps", json::array())) {
      const std::string what = step.value("do", std::string{});
      const auto now = base + std::chrono::milliseconds(step.value("now", uint64_t{0}));
      json result;
      if (what == "start") {
        result["ret"] = session.Start(root / fs::u8path(step.value("path", std::string{})),
                                      step.value("name", std::string{}), now,
                                      step.value("id", 0u));
      } else if (what == "pump") {
        result["ret"] = session.Pump(now);
      } else if (what == "ack") {
        const std::string bytes = FromHex(step.value("hex", std::string{}));
        session.Ack(bytes.data(), bytes.size(), now);
        result["ret"] = nullptr;
      } else if (what == "receive") {
        const std::string bytes = FromHex(step.value("hex", std::string{}));
        result["ret"] = session.Receive(bytes.data(), bytes.size(), now);
      } else if (what == "receive_fields") {
        const std::string payload = FromHex(step.value("payload", std::string{}));
        const std::string name = step.value("name", std::string{});
        const bool first = step.value("first", false);
        const auto chunk = cacrremote::EncodeFileChunk(
            step.value("file_id", 0u), step.value("offset", uint64_t{0}),
            step.value("total", uint64_t{0}), payload.data(), payload.size(),
            first ? &name : nullptr, first, step.value("last", false));
        result["ret"] = session.Receive(chunk.data(), chunk.size(), now);
      } else if (what == "cancel_receive") {
        session.CancelReceive(step.value("id", 0u));
        result["ret"] = nullptr;
      } else if (what == "cancel_send") {
        result["ret"] = session.CancelSend();
      } else if (what == "cancel") {
        session.Cancel();
        result["ret"] = nullptr;
      } else if (what == "set_directory") {
        session.SetDirectory(root / fs::u8path(step.value("dir", std::string{})));
        result["ret"] = nullptr;
      } else if (what == "reserve") {
        result["ret"] = session.ReserveDirectory(
            step.value("id", 0u), root / fs::u8path(step.value("dir", std::string{})));
      } else if (what == "snapshot") {
        const auto state = session.Snapshot();
        result["state"] = json{{"id", state.id}, {"total", state.total},
                               {"acknowledged", state.acknowledged},
                               {"status", static_cast<int>(state.status)}};
        result["ret"] = nullptr;
      } else {
        result["error"] = "unknown step";
      }
      result["do"] = what;
      steps.push_back(result);
    }

    out["steps"] = steps;
    out["packets"] = json::array();
    for (const auto& [stream, hex] : packets)
      out["packets"].push_back(json{{"stream", stream}, {"hex", hex}});
    out["events"] = events;
    out["receives"] = receives;
    const auto state = session.Snapshot();
    out["state"] = json{{"id", state.id}, {"total", state.total},
                        {"acknowledged", state.acknowledged},
                        {"status", static_cast<int>(state.status)}};
    std::vector<json> files;
    for (const auto& dir : command.value("list", json::array())) {
      const fs::path base = root / fs::u8path(dir.get<std::string>());
      if (!fs::exists(base, ec)) continue;
      for (fs::recursive_directory_iterator it(base, ec), end; it != end; ++it) {
        if (!it->is_regular_file()) continue;
        // Staging files are still open and buffered; only published output counts.
        if (it->path().filename() == ".partial") continue;
        std::ifstream input(it->path(), std::ios::binary);
        const std::string content((std::istreambuf_iterator<char>(input)),
                                  std::istreambuf_iterator<char>());
        files.push_back(json{{"path", normalize(relative(it->path()))},
                             {"content", ToHex(content.data(), content.size())}});
      }
    }
    std::sort(files.begin(), files.end(), [](const json& left, const json& right) {
      return left["path"].get<std::string>() < right["path"].get<std::string>();
    });
    out["files"] = files;
    fs::remove_all(root, ec);
  } else if (op == "term_status") {
    cacrremote::terminal::StatusBar bar;
    auto field = [&](const char* key) {
      return FromHex(command.value(key, std::string{}));
    };
    bar.progress = field("progress");
    bar.compact_progress = field("compact_progress");
    bar.error = field("error");
    bar.view = field("view");
    bar.network = field("network");
    bar.fps = field("fps");
    bar.control = command.value("control", false);
    bar.command_mode = command.value("command_mode", false);
    out["lines"] = json::array();
    for (const auto& line : cacrremote::terminal::StatusLines(
             bar, command.value("columns", 80)))
      out["lines"].push_back(ToHex(line.data(), line.size()));
  } else if (op == "term_metrics") {
    cacrremote::terminal::TerminalMetrics metrics;
    for (const auto& event : command.value("events", json::array())) {
      const std::string what = event.value("do", std::string{});
      if (what == "begin") {
        metrics.BeginQuery();
      } else if (what == "report") {
        const std::string bytes = FromHex(event.value("hex", std::string{}));
        metrics.Report(bytes);
      }
    }
    cacrremote::terminal::Viewport viewport;
    viewport.columns = command.value("columns", 80);
    viewport.rows = command.value("rows", 23);
    metrics.Apply(viewport);
    out["known"] = metrics.Known();
    out["cell_aspect"] = viewport.cell_aspect;
    out["pixel_width"] = viewport.pixel_width;
    out["pixel_height"] = viewport.pixel_height;
  } else if (op == "term_render") {
    const json viewport_json = command.value("viewport", json::object());
    const unsigned width = command.value("width", 64u);
    const unsigned height = command.value("height", 48u);
    const auto viewport = ReadTerminalViewport(viewport_json);
    const auto grid =
        cacrremote::terminal::Convert(
            MakeRenderFrame(width, height, command.value("seed", uint64_t{0})),
            viewport);
    auto rect_json = [](const cacrremote::terminal::Rect& r) {
      return json{{"x", r.x}, {"y", r.y}, {"width", r.width}, {"height", r.height}};
    };
    out["layout"] = json{{"content", rect_json(grid.content)},
                         {"source", rect_json(grid.source)},
                         {"samples_x", grid.samples_x},
                         {"samples_y", grid.samples_y}};
    std::string cells;
    cells.reserve(grid.cells.size() * 12);
    auto append_u32 = [&](std::string& raw, uint32_t value) {
      for (int shift = 0; shift < 32; shift += 8)
        raw += char((value >> shift) & 255);
    };
    for (const auto& cell : grid.cells) {
      append_u32(cells, cell.top);
      append_u32(cells, cell.bottom);
      append_u32(cells, cell.glyph);
    }
    out["cells"] = ToHex(cells.data(), cells.size());
    out["lines"] = json::array();
    for (const auto& line : cacrremote::terminal::Lines(grid))
      out["lines"].push_back(ToHex(line.data(), line.size()));
    std::optional<cacrremote::terminal::Grid> previous;
    if (command.contains("previous_seed")) {
      const json previous_json = command.value("previous_viewport", viewport_json);
      previous = cacrremote::terminal::Convert(
          MakeRenderFrame(width, height,
                          command.value("previous_seed", uint64_t{0})),
          ReadTerminalViewport(previous_json));
    }
    const auto difference = cacrremote::terminal::Difference(grid, previous);
    out["difference"] = ToHex(difference.data(), difference.size());
    out["map"] = json::array();
    for (const auto& point : command.value("points", json::array())) {
      if (!point.is_array() || point.size() != 2) {
        out["map"].push_back(nullptr);
        continue;
      }
      const auto mapped = cacrremote::terminal::MapPointer(
          grid, point[0].get<int>(), point[1].get<int>());
      if (!mapped) {
        out["map"].push_back(nullptr);
        continue;
      }
      uint32_t bits_x = 0, bits_y = 0;
      std::memcpy(&bits_x, &mapped->first, 4);
      std::memcpy(&bits_y, &mapped->second, 4);
      out["map"].push_back(json::array({bits_x, bits_y}));
    }
    if (command.value("image", false)) {
      const auto pixels = cacrremote::terminal::ImagePixels(
          MakeRenderFrame(width, height, command.value("seed", uint64_t{0})),
          viewport);
      out["pixels"] = json{{"width", pixels.width},
                           {"height", pixels.height},
                           {"rgb", ToHex(pixels.rgb.data(), pixels.rgb.size())}};
    }
  } else if (op == "term_sixel") {
    const json viewport_json = command.value("viewport", json::object());
    const auto bytes = cacrremote::terminal::Sixel(
        MakeRenderFrame(command.value("width", 64u),
                        command.value("height", 48u),
                        command.value("seed", uint64_t{0})),
        ReadTerminalViewport(viewport_json));
    out["out"] = ToHex(bytes.data(), bytes.size());
  } else if (op == "sixel_reply") {
    out["reply"] = cacrremote::terminal::SixelReply(
        FromHex(command.value("hex", std::string{})));
  } else if (op == "term_input") {
    g_input_events.clear();
    g_pointer_ok = command.value("pointer_ok", true);
    g_text_ok = command.value("text_ok", true);
    const json init = command.value("init", json::object());
    cacrremote::terminal::Input input;
    input.control = init.value("control", false);
    input.command_mode = init.value("command_mode", false);
    input.native = init.value("native", false);
    input.zoom = init.value("zoom", 1.0);
    input.center_x = init.value("center_x", .5);
    input.center_y = init.value("center_y", .5);
    std::optional<cacrremote::terminal::Grid> grid;
    if (command.value("grid", false))
      grid = cacrremote::terminal::Convert(
          MakeRenderFrame(command.value("width", 64u),
                          command.value("height", 48u),
                          command.value("seed", uint64_t{0})),
          ReadTerminalViewport(command.value("viewport", json::object())));
    // The stubs never touch the object; its constructor/destructor would pull
    // in the live controller. Only a reference is needed for the call.
    auto& session = *static_cast<cacrremote::ControllerSession*>(
        std::malloc(sizeof(cacrremote::ControllerSession)));
    for (const auto& step : command.value("steps", json::array()))
      input.Feed(FromHex(step.get<std::string>()), session,
                 grid ? &*grid : nullptr);
    out["events"] = g_input_events;
    out["exit"] = input.exit;
    out["control"] = input.control;
    out["native"] = input.native;
    out["command_mode"] = input.command_mode;
    out["error"] = input.error;
    auto bits64 = [](double value) {
      uint64_t bits = 0;
      std::memcpy(&bits, &value, 8);
      return bits;
    };
    out["zoom"] = bits64(input.zoom);
    out["center_x"] = bits64(input.center_x);
    out["center_y"] = bits64(input.center_y);
    out["view_revision"] = input.view_revision;
    out["mouse_reports"] = input.mouse_reports;
    out["mouse_legacy_reports"] = input.mouse_legacy_reports;
    out["mouse_forwarded"] = input.mouse_forwarded;
    out["mouse_send_failures"] = input.mouse_send_failures;
    if (input.kitty_ack)
      out["kitty_ack"] = json{{"image_id", input.kitty_ack->image_id},
                              {"ok", input.kitty_ack->ok}};
    else
      out["kitty_ack"] = nullptr;
  } else if (op == "kitty_shared") {
    const std::string upload = cacrremote::terminal::KittySharedUpload(
        FromHex(command.value("name", std::string{})),
        command.value("width", 10), command.value("height", 20),
        command.value("alternate", false), command.value("query", false));
    out["out"] = ToHex(upload.data(), upload.size());
  } else if (op == "kitty_present") {
    const json viewport_json = command.value("viewport", json::object());
    const std::string present = cacrremote::terminal::KittyPresent(
        ReadTerminalViewport(viewport_json), command.value("alternate", false));
    out["out"] = ToHex(present.data(), present.size());
  } else if (op == "kitty_ack") {
    const auto ack = cacrremote::terminal::ParseKittyAck(
        FromHex(command.value("hex", std::string{})));
    out["parsed"] = ack.has_value();
    out["image_id"] = ack ? ack->image_id : 0;
    out["ok"] = ack && ack->ok;
  } else if (op == "kitty_reply") {
    out["reply"] = cacrremote::terminal::KittyReply(
        FromHex(command.value("hex", std::string{})));
  } else if (op == "kitty") {
    const json viewport_json = command.value("viewport", json::object());
    const std::string image = cacrremote::terminal::Kitty(
        MakeRenderFrame(command.value("width", 64u),
                        command.value("height", 48u),
                        command.value("seed", uint64_t{0})),
        ReadTerminalViewport(viewport_json), command.value("alternate", false));
    // The zlib stream differs by backend; compare structure, framing and the
    // decompressed RGB buffer instead.
    std::string head, payload, tail;
    json flags = json::array();
    size_t pos = 0;
    bool ok = true;
    while (image.compare(pos, 3, "\033_G") == 0) {
      const auto end = image.find("\033\\", pos + 3);
      if (end == std::string::npos) {
        ok = false;
        break;
      }
      const auto body = image.substr(pos + 3, end - pos - 3);
      const auto separator = body.find(';');
      if (separator == std::string::npos) {
        ok = false;
        break;
      }
      auto header = body.substr(0, separator);
      const auto flag = header.size() >= 3 ? header.substr(header.size() - 3)
                                           : std::string{};
      if (flag != "m=0" && flag != "m=1") {
        ok = false;
        break;
      }
      if (pos == 0) {
        const auto comma = header.rfind(',');
        if (comma != std::string::npos &&
            header.compare(comma + 1, 2, "m=") == 0)
          header.resize(comma + 1);
        head = header;
      }
      flags.push_back(flag);
      payload += body.substr(separator + 1);
      pos = end + 2;
    }
    tail = image.substr(pos);
    auto number_after = [&](const char* key) -> long {
      const auto at = head.find(key);
      if (at == std::string::npos) return -1;
      return std::strtol(head.c_str() + at + std::strlen(key), nullptr, 10);
    };
    const long width = number_after("s="), height = number_after("v=");
    if (!ok || width <= 0 || height <= 0) {
      out["error"] = "kitty structure";
    } else {
      std::vector<unsigned char> rgb(size_t(width) * size_t(height) * 3);
      uLongf length = rgb.size();
      const std::string raw = FromBase64(payload);
      if (uncompress(rgb.data(), &length, reinterpret_cast<const Bytef*>(raw.data()),
                     raw.size()) != Z_OK ||
          length != rgb.size()) {
        out["error"] = "kitty structure";
      } else {
        bool framing = !flags.empty() && flags.back() == "m=0";
        for (size_t i = 0; i + 1 < flags.size(); ++i)
          framing = framing && flags[i] == "m=1";
        out["head"] = ToHex(head.data(), head.size());
        out["framing"] = framing;
        out["rgb"] = ToHex(rgb.data(), rgb.size());
        out["tail"] = ToHex(tail.data(), tail.size());
      }
    }
  } else if (op == "fb_directory") {
    out["out"] = cacrremote::FileBrowser::Directory(
        FixturePath(command.value("path", std::string{})));
  } else if (op == "fb_page") {
    try {
      out["out"] = cacrremote::Page(command.at("listing"),
                                   command.value("offset", size_t{}),
                                   command.value("snapshot", std::string{}));
    } catch (const std::exception& error) {
      out["error"] = error.what();
    }
  } else if (op == "fb_cursor") {
    try {
      const auto [token, offset] = cacrremote::ParseCursor(
          command.value("cursor", std::string{}));
      out["token"] = token;
      out["offset"] = offset;
    } catch (const std::exception& error) {
      out["error"] = error.what();
    }
  } else if (op == "fb_text") {
    try {
      out["text"] = cacrremote::Text(
          command.contains("value") ? command["value"] : json(),
          command.value("key", std::string{}).c_str());
    } catch (const std::exception& error) {
      out["error"] = error.what();
    }
  } else if (op == "fb_wire") {
    try {
      out["out"] = cacrremote::WireDirectory(
          fs::u8path(command.value("relative", std::string{})),
          command.value("windows", false));
    } catch (const std::exception& error) {
      out["error"] = error.what();
    }
  } else if (op == "fb_destination") {
    const auto root = fs::u8path(FixturePath(command.value("root", std::string{})));
    std::error_code ec;
    fs::remove_all(root, ec);
    fs::create_directories(root, ec);
    if (ec) {
      out["error"] = "directory_not_writable";
    } else {
      try {
        auto created = cacrremote::Destination(
            root, command.value("relative", std::string{}),
            static_cast<char>(command.value("separator", 47)));
        out["path"] = cacrremote::Utf8(created.lexically_relative(root));
      } catch (const std::exception& error) {
        out["error"] = error.what();
      }
    }
  } else if (op == "auto_steps" || op == "auto_sequence" ||
             op == "auto_unlock") {
    using namespace cacrremote::cli::automation;
    const json geometry_json = command.value("geometry", json::object());
    InputGeometry geometry{};
    geometry.width = geometry_json.value("width", 0);
    geometry.height = geometry_json.value("height", 0);
    geometry.source_width = geometry_json.value("source_width", 0);
    geometry.source_height = geometry_json.value("source_height", 0);
    const json region = geometry_json.value("region", json::object());
    geometry.region.x = region.value("x", 0);
    geometry.region.y = region.value("y", 0);
    geometry.region.width = region.value("width", 0);
    geometry.region.height = region.value("height", 0);
    auto step_json = [](const Step& step) {
      std::uint32_t x = 0;
      std::uint32_t y = 0;
      static_assert(sizeof(step.x) == sizeof(x));
      std::memcpy(&x, &step.x, sizeof(x));
      std::memcpy(&y, &step.y, sizeof(y));
      const char* kind = step.kind == StepKind::Key    ? "key"
                         : step.kind == StepKind::Text ? "text"
                                                       : "pointer";
      return json{{"kind", kind},    {"delay", step.delay}, {"key", step.key},
                  {"flag", step.flag}, {"wheel", step.wheel}, {"x", x},
                  {"y", y},          {"down", step.down},
                  {"text", ToHex(step.text)}};
    };
    if (op == "auto_unlock") {
      json steps = json::array();
      for (const auto& step :
           BuildUnlockSteps(command.value("secret", std::string{}),
                            command.value("macos", false)))
        steps.push_back(step_json(step));
      out["steps"] = std::move(steps);
    } else {
      const json action = command.value("action", json::object());
      if (op == "auto_steps") {
        json steps = json::array();
        for (const auto& step : BuildInputSteps(action, geometry))
          steps.push_back(step_json(step));
        out["steps"] = std::move(steps);
      } else {
        json sequences = json::array();
        for (const auto& sequence : BuildInputSequence(action, geometry)) {
          json steps = json::array();
          for (const auto& step : sequence) steps.push_back(step_json(step));
          sequences.push_back(std::move(steps));
        }
        out["out"] = std::move(sequences);
      }
    }
  } else if (op == "cf_command") {
    cacrremote::ControllerFiles files(
        [](const char*, const std::string&) { return true; });
    json results = json::array();
    for (const auto& item : command.value("commands", json::array())) {
      json entry;
      try {
        entry["out"] = files.Command(item);
      } catch (const std::exception& error) {
        entry["error"] = error.what();
      }
      results.push_back(std::move(entry));
    }
    out["results"] = std::move(results);
  } else {
    out["error"] = "unknown op";
  }
  return out;
}

}  // namespace

int main() {
  std::ios::sync_with_stdio(false);
  std::string line;
  while (std::getline(std::cin, line)) {
    if (line.empty()) continue;
    json result;
    try {
      result = Handle(json::parse(line));
    } catch (const std::exception& exception) {
      result = json{{"error", exception.what()}};
    }
    std::cout << result.dump() << '\n';
  }
  return 0;
}
