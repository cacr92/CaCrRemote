/*
 * @Author: DI JUNKUN
 * @Date: 2026-03-20
 * Copyright (c) 2026 by DI JUNKUN, All Rights Reserved.
 */

#ifndef _WGC_PLUGIN_API_H_
#define _WGC_PLUGIN_API_H_

#include "screen_capturer.h"

namespace cacrremote {
class ScreenCapturer;
}

#if defined(_WIN32) && defined(CACRREMOTE_WGC_PLUGIN_BUILD)
#define CACRREMOTE_WGC_PLUGIN_API __declspec(dllexport)
#else
#define CACRREMOTE_WGC_PLUGIN_API
#endif

extern "C" {
using CaCrRemoteWgcReadFrameRate = int (*)(const void* context);
CACRREMOTE_WGC_PLUGIN_API cacrremote::ScreenCapturer*
CaCrRemoteCreateWgcCapturer();
CACRREMOTE_WGC_PLUGIN_API void CaCrRemoteDestroyWgcCapturer(
    cacrremote::ScreenCapturer* capturer);
// Optional extensions; they do not change ScreenCapturer's virtual ABI.
CACRREMOTE_WGC_PLUGIN_API cacrremote::ScreenCapturer*
CaCrRemoteCreateWgcCapturerWithFrameRate(CaCrRemoteWgcReadFrameRate read_rate,
                                        const void* context);
CACRREMOTE_WGC_PLUGIN_API int CaCrRemoteSetWgcCursorCapture(
    cacrremote::ScreenCapturer* capturer, bool enabled);
CACRREMOTE_WGC_PLUGIN_API bool CaCrRemoteWgcFrameCapturesCursor();
CACRREMOTE_WGC_PLUGIN_API bool CaCrRemoteWgcFrameIsRepeat();
CACRREMOTE_WGC_PLUGIN_API void CaCrRemoteSetWgcPointerRefresh(
    cacrremote::ScreenCapturer* capturer, bool enabled);
}

#endif
