#include "horizon_uwp.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <cstdint>
#include <string>
#include <vector>

#include <windows.h>
#include <xaudio2.h>

#include <winrt/Windows.ApplicationModel.Core.h>
#include <winrt/Windows.ApplicationModel.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Display.h>
#include <winrt/Windows.Storage.h>
#include <winrt/Windows.System.h>
#include <winrt/Windows.UI.Core.h>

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
        m_running.store(false, std::memory_order_release);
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
    std::atomic<bool> m_running{false};
    std::array<std::array<float, kFramesPerBuffer * kChannels>, kBufferCount> m_buffers{};
};

struct App : implements<App, IFrameworkViewSource, IFrameworkView> {
    HorizonApp* m_app = nullptr;
    XAudio2Output m_audio;
    bool m_closed = false;

    IFrameworkView CreateView() {
        return *this;
    }

    void Initialize(CoreApplicationView const&) {}

    void Load(hstring const&) {}

    void Uninitialize() {
        m_audio.Stop();
        if (m_app) {
            horizon_uwp_shutdown(m_app);
            m_app = nullptr;
        }
    }

    void SetWindow(CoreWindow const& window) {
        auto display = DisplayInformation::GetForCurrentView();
        float dpiScale = static_cast<float>(display.RawPixelsPerViewPixel());
        if (dpiScale <= 0.0f) {
            dpiScale = 1.0f;
        }

        auto bounds = window.Bounds();
        std::uint32_t width = (std::max)(1u, static_cast<std::uint32_t>(bounds.Width * dpiScale));
        std::uint32_t height = (std::max)(1u, static_cast<std::uint32_t>(bounds.Height * dpiScale));

        std::string localFolder = ToUtf8(ApplicationData::Current().LocalFolder().Path());
        std::string installedLocation = ToUtf8(Package::Current().InstalledLocation().Path());

        m_app = horizon_uwp_init_with_assets(
            winrt::get_abi(window),
            width,
            height,
            dpiScale,
            reinterpret_cast<const std::uint8_t*>(localFolder.data()),
            localFolder.size(),
            reinterpret_cast<const std::uint8_t*>(installedLocation.data()),
            installedLocation.size());

        m_audio.Start();

        window.SizeChanged([this](CoreWindow const&, WindowSizeChangedEventArgs const& args) {
            if (!m_app) {
                return;
            }
            auto display = DisplayInformation::GetForCurrentView();
            float scale = static_cast<float>(display.RawPixelsPerViewPixel());
            if (scale <= 0.0f) {
                scale = 1.0f;
            }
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

        window.Closed([this](CoreWindow const&, CoreWindowEventArgs const&) {
            m_closed = true;
        });
    }

    void Run() {
        auto window = CoreWindow::GetForCurrentThread();
        window.Activate();

        auto dispatcher = window.Dispatcher();
        while (!m_closed) {
            dispatcher.ProcessEvents(CoreProcessEventsOption::ProcessAllIfPresent);
            if (m_app && !horizon_uwp_tick_and_render(m_app)) {
                m_closed = true;
            }
        }
    }
};

} // namespace

int __stdcall wWinMain(HINSTANCE, HINSTANCE, PWSTR, int) {
    winrt::init_apartment();
    CoreApplication::Run(make<App>());
    return 0;
}
