#include "horizon_uwp.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include <windows.h>
#include <xaudio2.h>

#include <winrt/Windows.ApplicationModel.Activation.h>
#include <winrt/Windows.ApplicationModel.Core.h>
#include <winrt/Windows.ApplicationModel.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Gaming.Input.h>
#include <winrt/Windows.Graphics.Display.h>
#include <winrt/Windows.Storage.h>
#include <winrt/Windows.System.h>
#include <winrt/Windows.UI.Core.h>
#include <winrt/Windows.UI.Input.h>

using namespace winrt;
using namespace Windows::ApplicationModel;
using namespace Windows::ApplicationModel::Core;
using namespace Windows::Graphics::Display;
using namespace Windows::Storage;
using namespace Windows::UI::Core;

namespace {

std::string ToUtf8(winrt::hstring const& wide) {
    if (wide.empty()) {
        return {};
    }
    int len = WideCharToMultiByte(
        CP_UTF8, 0, wide.c_str(), static_cast<int>(wide.size()), nullptr, 0, nullptr, nullptr);
    if (len <= 0) {
        return {};
    }
    std::string out(static_cast<std::size_t>(len), '\0');
    WideCharToMultiByte(
        CP_UTF8, 0, wide.c_str(), static_cast<int>(wide.size()), out.data(), len, nullptr, nullptr);
    return out;
}

// Close after each checkpoint so an abrupt process exit preserves the last stage.
void StartupLog(char const* stage, bool reset = false, HRESULT error = S_OK) noexcept {
    try {
        std::filesystem::path path{ApplicationData::Current().LocalFolder().Path().c_str()};
        std::ofstream out(path / L"startup.log", reset ? std::ios::trunc : std::ios::app);
        out << GetTickCount64() << " ms " << stage;
        if (FAILED(error)) {
            out << " HRESULT=0x" << std::hex << static_cast<unsigned long>(error);
        }
        out << '\n';
    } catch (...) {
        // Diagnostics must never prevent activation or mask the original error.
    }
}

class XAudio2Output final : public IXAudio2VoiceCallback {
public:
    static constexpr std::uint32_t kSampleRate = 48000;
    static constexpr std::uint32_t kChannels = 2;
    static constexpr std::size_t kFramesPerBuffer = 1024;
    static constexpr std::size_t kBufferCount = 3;

    bool Start() {
        if (FAILED(XAudio2Create(&m_xaudio, 0, XAUDIO2_DEFAULT_PROCESSOR))) {
            return false;
        }
        if (FAILED(m_xaudio->CreateMasteringVoice(&m_master, kChannels, kSampleRate))) {
            Stop();
            return false;
        }
        WAVEFORMATEX fmt{};
        fmt.wFormatTag = WAVE_FORMAT_IEEE_FLOAT;
        fmt.nChannels = static_cast<WORD>(kChannels);
        fmt.nSamplesPerSec = kSampleRate;
        fmt.wBitsPerSample = 32;
        fmt.nBlockAlign = fmt.nChannels * (fmt.wBitsPerSample / 8);
        fmt.nAvgBytesPerSec = fmt.nSamplesPerSec * fmt.nBlockAlign;

        if (FAILED(m_xaudio->CreateSourceVoice(&m_source, &fmt, 0, XAUDIO2_DEFAULT_FREQ_RATIO, this))) {
            Stop();
            return false;
        }
        m_running.store(true, std::memory_order_release);
        for (std::size_t i = 0; i < kBufferCount; ++i) {
            SubmitBuffer(i);
        }
        m_source->Start(0);
        return true;
    }

    void Stop() {
        {
            // Drain an active SubmitBuffer, then let callbacks return while
            // DestroyVoice waits for them. Never hold their lock across teardown.
            std::lock_guard<std::mutex> lock(m_mutex);
            m_running.store(false, std::memory_order_release);
        }
        if (m_source) {
            m_source->Stop(0);
            m_source->FlushSourceBuffers();
            m_source->DestroyVoice();
            m_source = nullptr;
        }
        if (m_master) {
            m_master->DestroyVoice();
            m_master = nullptr;
        }
        if (m_xaudio) {
            m_xaudio->Release();
            m_xaudio = nullptr;
        }
    }

    // IXAudio2VoiceCallback
    void STDMETHODCALLTYPE OnVoiceProcessingPassStart(UINT32) override {}
    void STDMETHODCALLTYPE OnVoiceProcessingPassEnd() override {}
    void STDMETHODCALLTYPE OnStreamEnd() override {}
    void STDMETHODCALLTYPE OnBufferStart(void*) override {}
    void STDMETHODCALLTYPE OnLoopEnd(void*) override {}
    void STDMETHODCALLTYPE OnVoiceError(void*, HRESULT) override {}

    void STDMETHODCALLTYPE OnBufferEnd(void* context) override {
        std::lock_guard<std::mutex> lock(m_mutex);
        if (!m_running.load(std::memory_order_acquire)) {
            return;
        }
        auto index = reinterpret_cast<std::uintptr_t>(context);
        SubmitBuffer(static_cast<std::size_t>(index));
    }

private:
    void SubmitBuffer(std::size_t index) {
        if (!m_source || index >= kBufferCount) {
            return;
        }
        auto& buf = m_buffers[index];
        horizon_uwp_audio_render(buf.data(), buf.size(), kSampleRate, kChannels);

        XAUDIO2_BUFFER xbuf{};
        xbuf.AudioBytes = static_cast<UINT32>(buf.size() * sizeof(float));
        xbuf.pAudioData = reinterpret_cast<const BYTE*>(buf.data());
        xbuf.pContext = reinterpret_cast<void*>(static_cast<std::uintptr_t>(index));
        m_source->SubmitSourceBuffer(&xbuf);
    }

    IXAudio2* m_xaudio = nullptr;
    IXAudio2MasteringVoice* m_master = nullptr;
    IXAudio2SourceVoice* m_source = nullptr;
    std::mutex m_mutex;
    std::atomic<bool> m_running{false};
    std::array<std::array<float, kFramesPerBuffer * kChannels>, kBufferCount> m_buffers{};
};

struct App : implements<App, IFrameworkViewSource, IFrameworkView> {
    HorizonApp* m_app = nullptr;
    XAudio2Output m_audio;
    bool m_closed = false;
    bool m_activated = false;
    bool m_visible = true;
    float m_dpiScale = 1.0f;

    IFrameworkView CreateView() {
        return *this;
    }

    void Initialize(CoreApplicationView const& view) {
        StartupLog("Initialize", true);
        view.Activated([this](CoreApplicationView const&,
                              winrt::Windows::ApplicationModel::Activation::IActivatedEventArgs const&) {
            CoreWindow::GetForCurrentThread().Activate();
            m_activated = true;
            StartupLog("Window activated");
        });
        CoreApplication::Suspending([](IInspectable const&, SuspendingEventArgs const& args) {
            auto deferral = args.SuspendingOperation().GetDeferral();
            deferral.Complete();
        });
    }

    void Load(hstring const&) {}

    void Uninitialize() {
        m_audio.Stop();
        if (m_app) {
            horizon_uwp_shutdown(m_app);
            m_app = nullptr;
        }
    }

    void StartGame(CoreWindow const& window) {
        auto display = DisplayInformation::GetForCurrentView();
        float dpiScale = static_cast<float>(display.RawPixelsPerViewPixel());
        if (dpiScale <= 0.0f) {
            dpiScale = 1.0f;
        }
        m_dpiScale = dpiScale;

        auto bounds = window.Bounds();
        std::uint32_t width = (std::max)(1u, static_cast<std::uint32_t>(bounds.Width * dpiScale));
        std::uint32_t height = (std::max)(1u, static_cast<std::uint32_t>(bounds.Height * dpiScale));

        std::string localFolder = ToUtf8(ApplicationData::Current().LocalFolder().Path());
        std::string installedLocation = ToUtf8(Package::Current().InstalledLocation().Path());

        StartupLog("Rust init begin");
        m_app = horizon_uwp_init_with_assets(
            winrt::get_abi(window),
            width,
            height,
            dpiScale,
            reinterpret_cast<const std::uint8_t*>(localFolder.data()),
            localFolder.size(),
            reinterpret_cast<const std::uint8_t*>(installedLocation.data()),
            installedLocation.size());

        StartupLog(m_app ? "Rust init returned" : "Rust init failed");
        if (m_app) {
            StartupLog(m_audio.Start() ? "Audio started" : "Audio unavailable");
        }
    }

    void SetWindow(CoreWindow const& window) try {
        StartupLog("SetWindow");
        window.SizeChanged([this](CoreWindow const&, WindowSizeChangedEventArgs const& args) {
            if (!m_app) {
                return;
            }
            auto display = DisplayInformation::GetForCurrentView();
            float scale = static_cast<float>(display.RawPixelsPerViewPixel());
            if (scale <= 0.0f) {
                scale = 1.0f;
            }
            m_dpiScale = scale;
            auto size = args.Size();
            std::uint32_t w = (std::max)(1u, static_cast<std::uint32_t>(size.Width * scale));
            std::uint32_t h = (std::max)(1u, static_cast<std::uint32_t>(size.Height * scale));
            horizon_uwp_resize(m_app, w, h, scale);
        });

        window.KeyDown([this](CoreWindow const&, KeyEventArgs const& args) {
            if (m_app) {
                horizon_uwp_key_event(m_app, static_cast<std::uint32_t>(args.VirtualKey()), true);
            }
        });

        window.KeyUp([this](CoreWindow const&, KeyEventArgs const& args) {
            if (m_app) {
                horizon_uwp_key_event(m_app, static_cast<std::uint32_t>(args.VirtualKey()), false);
            }
        });

        // USB mouse/touch on the console, forwarded as physical pixels.
        auto pointerButtons = [](winrt::Windows::UI::Input::PointerPoint const& point) {
            auto props = point.Properties();
            std::uint32_t bits = 0;
            if (props.IsLeftButtonPressed()) bits |= 1u;
            if (props.IsRightButtonPressed()) bits |= 2u;
            if (props.IsMiddleButtonPressed()) bits |= 4u;
            return bits;
        };
        auto pointerPos = [this](winrt::Windows::UI::Input::PointerPoint const& point) {
            auto pos = point.Position();
            return std::pair<float, float>{
                static_cast<float>(pos.X * m_dpiScale),
                static_cast<float>(pos.Y * m_dpiScale)};
        };
        window.PointerMoved([this, pointerButtons, pointerPos](CoreWindow const&, PointerEventArgs const& args) {
            if (!m_app) return;
            auto point = args.CurrentPoint();
            auto [x, y] = pointerPos(point);
            horizon_uwp_pointer_event(m_app, 0, x, y, pointerButtons(point));
        });
        window.PointerPressed([this, pointerButtons, pointerPos](CoreWindow const&, PointerEventArgs const& args) {
            if (!m_app) return;
            auto point = args.CurrentPoint();
            auto [x, y] = pointerPos(point);
            horizon_uwp_pointer_event(m_app, 1, x, y, pointerButtons(point));
        });
        window.PointerReleased([this, pointerButtons, pointerPos](CoreWindow const&, PointerEventArgs const& args) {
            if (!m_app) return;
            auto point = args.CurrentPoint();
            auto [x, y] = pointerPos(point);
            horizon_uwp_pointer_event(m_app, 2, x, y, pointerButtons(point));
        });
        window.PointerWheelChanged([this, pointerPos](CoreWindow const&, PointerEventArgs const& args) {
            if (!m_app) return;
            auto point = args.CurrentPoint();
            auto [x, y] = pointerPos(point);
            auto delta = static_cast<std::uint32_t>(point.Properties().MouseWheelDelta());
            horizon_uwp_pointer_event(m_app, 3, x, y, delta);
        });

        window.VisibilityChanged([this](CoreWindow const&, VisibilityChangedEventArgs const& args) {
            m_visible = args.Visible();
        });

        window.Closed([this](CoreWindow const&, CoreWindowEventArgs const&) {
            StartupLog("CoreWindow closed");
            m_closed = true;
        });
    } catch (...) {
        StartupLog("SetWindow exception", false, winrt::to_hresult());
        throw;
    }

    void Run() try {
        StartupLog("Run");
        auto window = CoreWindow::GetForCurrentThread();
        auto dispatcher = window.Dispatcher();
        // Dispatch activation before loading resources and compiling shaders.
        while (!m_activated && !m_closed) {
            dispatcher.ProcessEvents(CoreProcessEventsOption::ProcessOneAndAllPending);
        }
        if (m_closed) return;
        StartGame(window);
        bool firstTick = true;
        while (!m_closed) {
            if (m_visible) {
                dispatcher.ProcessEvents(CoreProcessEventsOption::ProcessAllIfPresent);
                if (m_app) {
                    auto pads = winrt::Windows::Gaming::Input::Gamepad::Gamepads();
                    if (pads.Size() > 0) {
                        using GB = winrt::Windows::Gaming::Input::GamepadButtons;
                        auto reading = pads.GetAt(0).GetCurrentReading();
                        std::uint32_t buttons = 0;
                        auto has = [&](GB flag) { return (reading.Buttons & flag) == flag; };
                        if (has(GB::A)) buttons |= (1u << 0);
                        if (has(GB::B)) buttons |= (1u << 1);
                        if (has(GB::X)) buttons |= (1u << 2);
                        if (has(GB::Y)) buttons |= (1u << 3);
                        if (has(GB::LeftShoulder)) buttons |= (1u << 4);
                        if (has(GB::RightShoulder)) buttons |= (1u << 5);
                        if (has(GB::View)) buttons |= (1u << 8);
                        if (has(GB::Menu)) buttons |= (1u << 9);
                        if (has(GB::LeftThumbstick)) buttons |= (1u << 10);
                        if (has(GB::RightThumbstick)) buttons |= (1u << 11);
                        if (has(GB::DPadUp)) buttons |= (1u << 12);
                        if (has(GB::DPadDown)) buttons |= (1u << 13);
                        if (has(GB::DPadLeft)) buttons |= (1u << 14);
                        if (has(GB::DPadRight)) buttons |= (1u << 15);
                        horizon_uwp_gamepad_state(
                            m_app,
                            true,
                            buttons,
                            static_cast<float>(reading.LeftThumbstickX),
                            static_cast<float>(reading.LeftThumbstickY),
                            static_cast<float>(reading.RightThumbstickX),
                            static_cast<float>(reading.RightThumbstickY),
                            static_cast<float>(reading.LeftTrigger),
                            static_cast<float>(reading.RightTrigger));
                    } else {
                        horizon_uwp_gamepad_state(m_app, false, 0, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f);
                    }
                    if (firstTick) StartupLog("First tick begin");
                    if (!horizon_uwp_tick_and_render(m_app)) {
                        StartupLog("Rust requested exit");
                        m_closed = true;
                    } else if (firstTick) {
                        StartupLog("First tick returned");
                        firstTick = false;
                    }
                } else {
                    // Init failed (see the log in LocalFolder): do not spin a
                    // core for nothing while the window stays open.
                    std::this_thread::sleep_for(std::chrono::milliseconds(16));
                }
            } else {
                dispatcher.ProcessEvents(CoreProcessEventsOption::ProcessOneAndAllPending);
                std::this_thread::sleep_for(std::chrono::milliseconds(16));
            }
        }
    } catch (...) {
        StartupLog("Run exception", false, winrt::to_hresult());
        throw;
    }
};

} // namespace

int __stdcall wWinMain(HINSTANCE, HINSTANCE, PWSTR, int) {
    // CoreApplication sets up the view thread and its WinRT apartment.
    try {
        CoreApplication::Run(make<App>());
        StartupLog("CoreApplication::Run returned");
    } catch (...) {
        StartupLog("CoreApplication::Run exception", false, winrt::to_hresult());
        throw;
    }
    return 0;
}
