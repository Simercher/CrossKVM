// SPDX-License-Identifier: MIT
// Motion merging for Game Mode, shared by the pinned engine patch and its
// device-free tests. All times are monotonic nanoseconds.
#pragma once
#include <chrono>
#include <cstdint>

#ifndef DDC_MOTION_NOW
#define DDC_MOTION_NOW()                                                       \
    static_cast<int64_t>(std::chrono::duration_cast<std::chrono::nanoseconds>( \
        std::chrono::steady_clock::now().time_since_epoch()).count())
#endif

struct DdcGameMotion {
    static constexpr int64_t kWindow = 8 * 1000000;
    int32_t dx = 0;
    int32_t dy = 0;
    int64_t sentAt = 0;
    bool pending = false;
};
