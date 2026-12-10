function setup_platform_settings()
    -- Discard unreferenced functions/data without the extra build cost of LTO.
    -- Keep debug builds unchanged for predictable debugger behavior.
    if is_mode("release") then
        if is_os("macosx") then
            add_ldflags("-Wl,-dead_strip")
        elseif is_os("windows") then
            add_cxflags("/Gy", "/Gw")
            add_ldflags("/OPT:REF", "/OPT:ICF")
        end
    end

    if is_os("windows") then
        add_requires("libyuv", "miniaudio 0.11.21")
        add_defines("NOMINMAX")
        add_links("Shell32", "dwmapi", "User32", "kernel32",
            "gdi32", "winmm", "setupapi", "version",
            "Imm32", "iphlpapi", "d3d11", "dxgi")
        add_cxflags("/WX")
        set_runtimes("MT")
    elseif is_os("macosx") then
        add_cxflags("-Wno-unused-variable")
        add_frameworks("Cocoa", "CoreGraphics", "ColorSync", "Metal", "QuartzCore", "IOKit",
            "IOSurface",
            "ScreenCaptureKit", "AVFoundation", "CoreMedia", "CoreVideo",
            "CoreAudio", "AudioToolbox")
    end
end
