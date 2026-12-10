#include <filesystem>
#include <fstream>
#include <iostream>
#include <sstream>
#include <string>

#ifdef _WIN32
#include <windows.h>
#endif

namespace {

std::string ReadFile(const std::filesystem::path& path) {
  std::ifstream file(path, std::ios::binary);
  if (!file) {
    return {};
  }

  std::ostringstream stream;
  stream << file.rdbuf();
  return stream.str();
}

std::filesystem::path FindRepoRoot() {
  std::filesystem::path current = std::filesystem::current_path();
  while (!current.empty()) {
    if (std::filesystem::exists(current / "xmake.lua") &&
        std::filesystem::exists(current / "apps/desktop/resources/windows/cacrremote.rc")) {
      return current;
    }
    current = current.parent_path();
  }
  return {};
}

bool ExpectContains(const char* name, const std::string& value,
                    const std::string& expected) {
  if (value.find(expected) != std::string::npos) {
    return true;
  }

  std::cerr << name << " missing expected text: " << expected << "\n";
  return false;
}

bool ExpectNotContains(const char* name, const std::string& value,
                       const std::string& unexpected) {
  if (value.find(unexpected) == std::string::npos) {
    return true;
  }

  std::cerr << name << " contains unexpected text: " << unexpected << "\n";
  return false;
}

#ifdef _WIN32
bool ExpectActivationContext(const std::filesystem::path& manifest_path) {
  ACTCTXW context = {};
  context.cbSize = sizeof(context);
  std::wstring source = manifest_path.wstring();
  context.lpSource = source.c_str();

  HANDLE activation_context = CreateActCtxW(&context);
  if (activation_context == INVALID_HANDLE_VALUE) {
    std::cerr << "CreateActCtxW failed for " << manifest_path.string()
              << ", error=" << GetLastError() << "\n";
    return false;
  }

  ReleaseActCtx(activation_context);
  return true;
}
#endif

}  // namespace

int main() {
  const std::filesystem::path repo_root = FindRepoRoot();
  if (repo_root.empty()) {
    std::cerr << "failed to locate repository root\n";
    return 1;
  }

  const std::string rc = ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote.rc");
  const std::string portable_rc =
      ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote_portable.rc");
  const std::string service_rc =
      ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote_service.rc");
  const std::string session_helper_rc =
      ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote_session_helper.rc");
  const std::string wgc_plugin_rc =
      ReadFile(repo_root / "apps/desktop/resources/windows/wgc_plugin.rc");
  const std::string version_info =
      ReadFile(repo_root / "apps/desktop/resources/windows/version_info.rcinc");
  const std::string manifest =
      ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote.manifest");
  const std::string debug_manifest =
      ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote_debug.manifest");
  const std::string portable_manifest =
      ReadFile(repo_root / "apps/desktop/resources/windows/cacrremote_portable.manifest");
  const std::string targets = ReadFile(repo_root / "apps/desktop/xmake/targets.lua");

  bool ok = true;
  ok &= ExpectContains("cacrremote.rc", rc, "cacrremote.manifest");
  ok &= ExpectContains("cacrremote.rc", rc, "cacrremote_debug.manifest");
  ok &= ExpectContains("cacrremote.rc", rc, "CACRREMOTE_DEBUG");
  ok &= ExpectContains("cacrremote.rc", rc, "RT_MANIFEST");
  ok &= ExpectContains("cacrremote_portable.rc", portable_rc,
                       "cacrremote_portable.manifest");
  ok &= ExpectContains("cacrremote_portable.rc", portable_rc, "RT_MANIFEST");
  ok &= ExpectContains("cacrremote.rc", rc, "version_info.rcinc");
  ok &= ExpectContains("cacrremote_portable.rc", portable_rc,
                       "version_info.rcinc");
  ok &= ExpectContains("cacrremote_service.rc", service_rc,
                       "cacrremote_service.exe");
  ok &= ExpectContains("cacrremote_session_helper.rc", session_helper_rc,
                       "cacrremote_session_helper.exe");
  ok &= ExpectContains("cacrremote_session_helper.rc", session_helper_rc,
                       "CREATEPROCESS_MANIFEST_RESOURCE_ID RT_MANIFEST "
                       "\"cacrremote_session_helper.manifest\"");
  ok &= ExpectContains("cacrremote_session_helper.rc", session_helper_rc,
                       "version_info.rcinc");
  ok &= ExpectContains("wgc_plugin.rc", wgc_plugin_rc, "wgc_plugin.dll");
  ok &= ExpectContains("version_info.rcinc", version_info, "ProductName");
  ok &= ExpectContains("version_info.rcinc", version_info,
                       "ProductVersion");
  ok &= ExpectContains("version_info.rcinc", version_info,
                       "OriginalFilename");
  ok &= ExpectContains("apps/desktop/xmake/targets.lua", targets,
                       "apps/desktop/resources/windows/cacrremote_portable.rc");
  ok &= ExpectContains("apps/desktop/xmake/targets.lua", targets,
                       "apps/desktop/resources/windows/cacrremote_service.rc");
  ok &= ExpectContains("apps/desktop/xmake/targets.lua", targets,
                       "apps/desktop/resources/windows/cacrremote_session_helper.rc");
  ok &= ExpectContains("apps/desktop/xmake/targets.lua", targets,
                       "apps/desktop/resources/windows/wgc_plugin.rc");
  ok &= ExpectContains("apps/desktop/xmake/targets.lua", targets, "CACRREMOTE_PORTABLE");
  ok &= ExpectContains("cacrremote.manifest", manifest,
                       "level=\"requireAdministrator\"");
  ok &= ExpectContains("cacrremote.manifest", manifest,
                       "http://schemas.microsoft.com/SMI/2005/WindowsSettings");
  ok &= ExpectContains("cacrremote.manifest", manifest,
                       "http://schemas.microsoft.com/SMI/2016/WindowsSettings");
  ok &= ExpectNotContains("cacrremote.manifest", manifest,
                          "processorArchitecture=\"*\"");
  ok &= ExpectContains("cacrremote_debug.manifest", debug_manifest,
                       "level=\"asInvoker\"");
  ok &= ExpectContains("cacrremote_debug.manifest", debug_manifest,
                       "http://schemas.microsoft.com/SMI/2005/WindowsSettings");
  ok &= ExpectContains("cacrremote_debug.manifest", debug_manifest,
                       "http://schemas.microsoft.com/SMI/2016/WindowsSettings");
  ok &= ExpectNotContains("cacrremote_debug.manifest", debug_manifest,
                          "processorArchitecture=\"*\"");
  ok &= ExpectContains("cacrremote_portable.manifest", portable_manifest,
                       "level=\"asInvoker\"");
  ok &= ExpectNotContains("cacrremote_portable.manifest", portable_manifest,
                          "level=\"requireAdministrator\"");
  ok &= ExpectContains("cacrremote_portable.manifest", portable_manifest,
                       "http://schemas.microsoft.com/SMI/2005/WindowsSettings");
  ok &= ExpectContains("cacrremote_portable.manifest", portable_manifest,
                       "http://schemas.microsoft.com/SMI/2016/WindowsSettings");
  ok &= ExpectNotContains("cacrremote_portable.manifest", portable_manifest,
                          "processorArchitecture=\"*\"");
#ifdef _WIN32
  ok &=
      ExpectActivationContext(repo_root / "apps/desktop/resources/windows/cacrremote.manifest");
  ok &= ExpectActivationContext(repo_root /
                                "apps/desktop/resources/windows/cacrremote_debug.manifest");
  ok &= ExpectActivationContext(repo_root /
                                "apps/desktop/resources/windows/cacrremote_portable.manifest");
#endif
  return ok ? 0 : 1;
}
