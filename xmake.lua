set_project("cacrremote")
set_xmakever("3.1.1")
set_license("GPL-3.0-only")

local source_dir = os.getenv("CACRREMOTE_SOURCE_DIR") or os.scriptdir()

add_rules("mode.release", "mode.debug")
set_languages("c++17")
set_encodings("utf-8")
if is_plat("windows") then
    -- Shared wire targets and third-party packages must use the same CRT as
    -- the native application.
    set_runtimes("MT")
end
add_requires("nlohmann_json 3.11.3")

-- The desktop hosts link MiniRTC from Rust; the mobile applications include
-- their own copies with the controller helper.
if is_plat("windows", "macosx") then
    includes(path.join(source_dir, "deps/minirtc"))
end

local wire_dir = path.join(source_dir, "libs/wire")

target("cacrremote_wire")
    set_kind("static")
    add_packages("nlohmann_json", {public = true})
    add_files(path.join(wire_dir, "src/*.cpp"))
    add_headerfiles(path.join(wire_dir,
        "include/(*.h)"))
    add_includedirs(path.join(wire_dir, "include"), {public = true})
target_end()

-- iOS packages this controller helper alongside the wire and MiniRTC archives.
-- Keep crypto headers out of the Objective-C++ bridge's public include paths.
if is_plat("iphoneos") then
    includes(path.join(source_dir, "deps/minirtc/thirdparty/openssl"))
    add_requires("openssl3 3.3.2", {system = false, configs = {shared = false}})
    -- MiniRTC patches the TLS socket layout. Both static archives must use its recipe.
    includes(path.join(source_dir, "deps/minirtc/thirdparty/websocketpp"))
    includes(path.join(source_dir, "libs/controller/mobile_direct.lua"))
    add_requires("asio 1.32.0", "websocketpp 0.8.2", {system = false})
    target("cacrremote_mobile_trust")
        add_mobile_direct_connection(source_dir)
        set_kind("static")
        add_packages("nlohmann_json", "openssl3")
        add_includedirs(path.join(source_dir, "libs/controller/include"), path.join(wire_dir, "include"))
        add_files(path.join(source_dir, "libs/controller/src/mobile_device_trust.cpp"))
        add_files(path.join(source_dir, "libs/controller/src/mobile_game_layout.cpp"))
        add_files(path.join(source_dir, "libs/shared/gui/runtime/cursor_image_decode.cpp"), {defines = "CACRREMOTE_MOBILE_CURSOR_DECODER"})
    target_end()
end

target("cacrremote_file_browser")
    set_kind("static")
    set_languages("c++20")
    add_deps("cacrremote_wire")
    add_includedirs(path.join(source_dir, "libs/controller/include"), {public = true})
    add_files(path.join(source_dir, "libs/controller/src/file_browser.cpp"))
target_end()

-- Full checkouts retain these existing targets.
if os.isdir(path.join(wire_dir, "tests")) then
    target("cacrremote_wire_test")
        set_kind("binary")
        set_default(false)
        add_deps("cacrremote_wire")
        add_files(path.join(wire_dir, "tests/wire_test.cpp"))
    target_end()

    target("keyboard_state_wire_test")
        set_kind("binary")
        set_default(false)
        add_deps("cacrremote_wire")
        add_files(path.join(wire_dir,
            "tests/keyboard_state_wire_test.cpp"))
    target_end()
end
