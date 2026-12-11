#pragma once

#include <cstddef>
#include <cstdint>

extern "C" {

struct HorizonApp;

HorizonApp* horizon_uwp_init_with_assets(
    void* core_window,
    std::uint32_t width,
    std::uint32_t height,
    float dpi_scale,
    const std::uint8_t* local_folder_utf8,
    std::size_t local_folder_len,
    const std::uint8_t* installed_location_utf8,
    std::size_t installed_location_len);

HorizonApp* horizon_uwp_init(
    void* core_window,
    std::uint32_t width,
    std::uint32_t height,
    float dpi_scale,
    const std::uint8_t* local_folder_utf8,
    std::size_t local_folder_len);

void horizon_uwp_resize(
    HorizonApp* app,
    std::uint32_t width,
    std::uint32_t height,
    float dpi_scale);

void horizon_uwp_key_event(
    HorizonApp* app,
    std::uint32_t virtual_key,
    bool pressed);

// kind: 0 moved, 1 pressed, 2 released, 3 wheel (buttons then carry the
// delta as int32 bits, 120 per notch). x/y are physical pixels; buttons is
// the held-button mask (1 left, 2 right, 4 middle) for the other kinds.
void horizon_uwp_pointer_event(
    HorizonApp* app,
    std::uint32_t kind,
    float x,
    float y,
    std::uint32_t buttons);

void horizon_uwp_gamepad_state(
    HorizonApp* app,
    bool connected,
    std::uint32_t buttons,
    float left_x,
    float left_y,
    float right_x,
    float right_y,
    float left_trigger,
    float right_trigger);

bool horizon_uwp_tick_and_render(HorizonApp* app);

void horizon_uwp_audio_render(
    float* out_f32,
    std::size_t sample_count,
    std::uint32_t sample_rate,
    std::uint32_t channels);

void horizon_uwp_shutdown(HorizonApp* app);

} // extern "C"
