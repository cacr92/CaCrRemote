#include "path_manager.h"

#include <clocale>
#include <mutex>

#include "platform/path_backend.h"

#ifndef CACRREMOTE_PORTABLE
#define CACRREMOTE_PORTABLE 0
#endif

namespace {

#if CACRREMOTE_PORTABLE
std::filesystem::path GetPortableRootPath() {
  std::filesystem::path executable_dir =
      cacrremote::platform::GetExecutableDirectory();
  if (!executable_dir.empty()) return executable_dir;

  std::error_code error;
  const std::filesystem::path current =
      std::filesystem::current_path(error);
  return error ? std::filesystem::path(".") : current;
}
#endif

}  // namespace

namespace cacrremote {

PathManager::PathManager(const std::string& app_name) : app_name_(app_name) {
#ifdef _WIN32
  // Older Windows versions ignore the UTF-8 manifest. Initialize each static
  // CRT (including the WGC plug-in's) before passing paths to narrow APIs.
  static std::once_flag path_encoding;
  std::call_once(path_encoding, [] { std::setlocale(LC_CTYPE, ".UTF8"); });
#endif
}

std::filesystem::path PathManager::GetConfigPath() {
#if CACRREMOTE_PORTABLE
  return GetPortableRootPath() / "data";
#else
  return platform::GetConfigPath(app_name_);
#endif
}

std::filesystem::path PathManager::GetCachePath() {
#if CACRREMOTE_PORTABLE
  return GetPortableRootPath() / "data";
#else
  return platform::GetCachePath(app_name_);
#endif
}

std::filesystem::path PathManager::GetLogPath() {
#if CACRREMOTE_PORTABLE
  return GetPortableRootPath() / "logs";
#else
  return platform::GetLogPath(app_name_);
#endif
}

bool PathManager::CreateDirectories(const std::filesystem::path& path) {
  std::error_code error;
  const bool created = std::filesystem::create_directories(path, error);
  return !error && (created || std::filesystem::exists(path));
}

}  // namespace cacrremote
