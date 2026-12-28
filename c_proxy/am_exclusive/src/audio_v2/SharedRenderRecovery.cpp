// Adapted from AMExclusive SharedRenderRecovery, Copyright (c) 2026
// AMExclusive contributors. MIT license in THIRD_PARTY_NOTICES.md.
#include "SharedRenderRecovery.h"
#include "NativeRenderGateProxy.h"

#include <audioclient.h>
#include <mmdeviceapi.h>
#include <functiondiscoverykeys_devpkey.h>
#include <ks.h>
#include <ksmedia.h>
#include <wrl/client.h>

#include <algorithm>
#include <vector>
#include <utility>

namespace ammod::handoff {
using Microsoft::WRL::ComPtr;

bool Ticket::Wait(DWORD milliseconds) const noexcept {
    const auto until = GetTickCount64() + milliseconds;
    while (!Cancelled()) {
        const auto now = GetTickCount64();
        if (now >= until) return true;
        Sleep(static_cast<DWORD>((std::min)(until - now, 10ULL)));
    }
    return false;
}

namespace {
std::wstring Hex(HRESULT hr) {
    wchar_t value[16]{};
    swprintf_s(value, L"0x%08lX", static_cast<unsigned long>(hr));
    return value;
}

// Re-read the selected driver's 64-bit registration off the playback thread.
// Matching an interface by name requires both a unique driver and a unique
// active Windows output. Never fall back to the default device.
std::wstring DriverLabel(const GUID& selected) {
    struct Key {
        HKEY value{};
        ~Key() { if (value) RegCloseKey(value); }
    } root;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\ASIO", 0,
                      KEY_READ | KEY_WOW64_64KEY, &root.value) != ERROR_SUCCESS) return {};
    std::wstring name;
    std::vector<std::wstring> labels;
    for (DWORD i = 0;; ++i) {
        wchar_t key[256]{}, label[512]{}, id[40]{};
        DWORD length = static_cast<DWORD>(std::size(key));
        const auto entry = RegEnumKeyExW(root.value, i, key, &length, nullptr, nullptr, nullptr, nullptr);
        if (entry == ERROR_NO_MORE_ITEMS) break;
        if (entry != ERROR_SUCCESS) return {};
        constexpr DWORD flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
        DWORD bytes = sizeof(id);
        GUID clsid{};
        if (RegGetValueW(root.value, key, L"CLSID", flags, nullptr, id, &bytes) != ERROR_SUCCESS ||
            bytes != 39 * sizeof(wchar_t) || FAILED(CLSIDFromString(id, &clsid))) continue;
        bytes = sizeof(label);
        const auto read = RegGetValueW(root.value, key, L"Description", flags, nullptr, label, &bytes);
        if (read != ERROR_SUCCESS && read != ERROR_FILE_NOT_FOUND) return {};
        labels.emplace_back(read == ERROR_SUCCESS && *label ? label : key);
        if (IsEqualGUID(selected, clsid)) {
            if (!name.empty()) return {};
            name = labels.back();
        }
    }
    if (name.empty() || std::count_if(labels.begin(), labels.end(), [&](const auto& label) {
            return !_wcsicmp(label.c_str(), name.c_str());
        }) != 1) return {};
    return name;
}

ComPtr<IMMDevice> Match(const GUID& driver) {
    const auto name = DriverLabel(driver);
    if (name.empty()) return {};

    ComPtr<IMMDeviceEnumerator> enumerator;
    ComPtr<IMMDeviceCollection> devices;
    UINT count{};
    if (FAILED(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                                IID_PPV_ARGS(&enumerator))) ||
        FAILED(enumerator->EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &devices)) ||
        FAILED(devices->GetCount(&count))) return {};
    ComPtr<IMMDevice> match;
    for (UINT i = 0; i < count; ++i) {
        ComPtr<IMMDevice> device;
        ComPtr<IPropertyStore> properties;
        if (FAILED(devices->Item(i, &device)) ||
            FAILED(device->OpenPropertyStore(STGM_READ, &properties))) return {};
        PROPVARIANT value{};
        const auto hr = properties->GetValue(PKEY_DeviceInterface_FriendlyName, &value);
        const bool same = SUCCEEDED(hr) && value.vt == VT_LPWSTR && value.pwszVal &&
            !_wcsicmp(DeviceName(value.pwszVal).data(), name.c_str());
        PropVariantClear(&value);
        if (FAILED(hr)) return {};
        if (same) {
            if (match) return {};
            match = device;
        }
    }
    return match;
}

bool SameEndpoint(IMMDevice* a, IMMDevice* b) noexcept {
    LPWSTR oldId{}, newId{};
    const bool same = a && b && SUCCEEDED(a->GetId(&oldId)) && SUCCEEDED(b->GetId(&newId)) &&
        oldId && *oldId && newId && !wcscmp(oldId, newId);
    CoTaskMemFree(oldId);
    CoTaskMemFree(newId);
    return same;
}

struct Stream final {
    ComPtr<IAudioClient> client;
    ComPtr<IAudioRenderClient> render;
    ComPtr<IAudioClock> clock;
    UINT32 frames{};
    WORD align{};
    bool running{};

    ~Stream() { if (running) client->Stop(); }

    HRESULT Submit(UINT32 n) const noexcept {
        BYTE* data{};
        const auto hr = render->GetBuffer(n, &data);
        if (FAILED(hr)) return hr;
        if (data) ZeroMemory(data, static_cast<std::size_t>(n) * align);
        return render->ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT);
    }
    HRESULT Start(const Ticket& ticket) noexcept {
        HRESULT hr = client->GetBufferSize(&frames);
        if (FAILED(hr)) return hr;
        if (!frames || !align) return E_UNEXPECTED;
        if (FAILED(hr = client->GetService(IID_PPV_ARGS(&render))) ||
            FAILED(hr = client->GetService(IID_PPV_ARGS(&clock))) ||
            FAILED(hr = Submit(frames))) return hr;
        if (ticket.Cancelled()) return E_ABORT;
        hr = client->Start();
        running = SUCCEEDED(hr);
        return hr;
    }
    HRESULT Refill(unsigned& count) const noexcept {
        UINT32 padding{};
        HRESULT hr = client->GetCurrentPadding(&padding);
        if (FAILED(hr)) return hr;
        if (padding > frames) return E_UNEXPECTED;
        if (padding == frames) return S_FALSE;
        hr = Submit(frames - padding);
        if (SUCCEEDED(hr)) ++count;
        return hr;
    }
};

HRESULT Observe(IMMDevice* device, const Ticket& ticket, Sample& s) noexcept {
    Stream stream;
    HRESULT hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                                  reinterpret_cast<void**>(stream.client.GetAddressOf()));
    if (FAILED(hr)) return hr;
    WAVEFORMATEX* mix{};
    hr = stream.client->GetMixFormat(&mix);
    if (FAILED(hr)) return hr;
    if (!mix) return E_UNEXPECTED;
    s.rate = mix->nSamplesPerSec;
    stream.align = mix->nBlockAlign;
    if (ticket.Cancelled()) {
        CoTaskMemFree(mix);
        return E_ABORT;
    }
    hr = stream.client->Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_NOPERSIST,
                                    1000000, 0, mix, nullptr);
    CoTaskMemFree(mix);
    if (FAILED(hr) || FAILED(hr = stream.Start(ticket))) return hr;
    if (FAILED(hr = stream.clock->GetFrequency(&s.frequency))) return hr;
    if (!s.frequency) return E_UNEXPECTED;
    if (!ticket.Wait(40)) return E_ABORT;
    // Discard the first engine period. Some drivers consume one period then stop.
    unsigned warmup{};
    if (FAILED(hr = stream.Refill(warmup))) return hr;
    const auto start = GetTickCount64();
    auto previous = start;
    UINT64 first{}, last{};
    do {
        if (ticket.Cancelled()) return E_ABORT;
        if (FAILED(hr = stream.Refill(s.refills))) return hr;
        UINT64 position{};
        hr = stream.clock->GetPosition(&position, nullptr);
        if (FAILED(hr)) return hr;
        if (hr == S_OK) {
            if (!s.observations) first = position;
            else if (position < last) return E_UNEXPECTED;
            ++s.observations;
            last = position;
            s.ticks = last - first;
        }
        const auto now = GetTickCount64();
        if (now - previous > 100) return E_UNEXPECTED;
        previous = now;
        s.elapsed = now - start;
        if (Classify(s) == Progress::Moving) break;
        if (s.elapsed >= 400) break;
        Sleep(10);
    } while (true);
    return S_OK;
}

// Only two independently stalled clocks on an unambiguous endpoint reach
// here. There is no fallback to another device, format conversion or reset of
// any system setting. Keep the exclusive stream short and entirely silent.
HRESULT Restore(IMMDevice* device, unsigned rate, const Ticket& ticket) noexcept {
    if (rate < 8000 || rate > 384000) return AUDCLNT_E_UNSUPPORTED_FORMAT;
    Stream stream;
    HRESULT hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                                  reinterpret_cast<void**>(stream.client.GetAddressOf()));
    if (FAILED(hr)) return hr;
    WAVEFORMATEX* mix{};
    if (FAILED(hr = stream.client->GetMixFormat(&mix))) return hr;
    if (!mix) return E_UNEXPECTED;
    const bool same = mix->nSamplesPerSec == rate && mix->nChannels == 2;
    CoTaskMemFree(mix);
    if (!same) return AUDCLNT_E_UNSUPPORTED_FORMAT;
    WAVEFORMATEXTENSIBLE pcm{};
    auto& f = pcm.Format;
    f.wFormatTag = WAVE_FORMAT_EXTENSIBLE;
    f.nChannels = 2;
    f.nSamplesPerSec = rate;
    f.cbSize = sizeof(pcm) - sizeof(f);
    pcm.dwChannelMask = KSAUDIO_SPEAKER_STEREO;
    pcm.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
    for (WORD bits : {WORD{16}, WORD{24}, WORD{32}}) {
        f.wBitsPerSample = bits;
        f.nBlockAlign = bits / 4;
        f.nAvgBytesPerSec = rate * f.nBlockAlign;
        pcm.Samples.wValidBitsPerSample = bits == 32 ? 24 : bits;
        if (stream.client->IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &f, nullptr) == S_OK) {
            stream.align = f.nBlockAlign;
            break;
        }
    }
    if (!stream.align) return AUDCLNT_E_UNSUPPORTED_FORMAT;
    if (ticket.Cancelled()) return E_ABORT;
    constexpr REFERENCE_TIME duration = 200000;
    hr = stream.client->Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, duration, duration, &f, nullptr);
    if (FAILED(hr) || FAILED(hr = stream.Start(ticket))) return hr;
    unsigned refills{};
    const auto start = GetTickCount64();
    while (GetTickCount64() - start < 150) {
        if (!ticket.Wait(5)) return E_ABORT;
        if (FAILED(hr = stream.Refill(refills))) return hr;
    }
    hr = stream.client->Stop();
    if (SUCCEEDED(hr)) stream.running = false;
    return hr;
}

Outcome Run(const GUID& driver, const Ticket& ticket, Logger log) {
    if (ticket.Cancelled()) return Outcome::Cancelled;
    auto device = Match(driver);
    if (!device) {
        log(L"ASIO handoff skipped: no unique matching Windows output");
        return Outcome::Unverified;
    }
    unsigned probes{};
    auto probe = [&]() {
        Sample sample;
        sample.error = Observe(device.Get(), ticket, sample);
        // A rate change can invalidate an existing Windows audio client.
        // Retry the first observation on the very same endpoint once. An
        // invalidated client by itself never permits an exclusive recovery.
        if (++probes == 1 && sample.error == AUDCLNT_E_DEVICE_INVALIDATED && ticket.Wait(120)) {
            auto reopened = Match(driver);
            if (SameEndpoint(device.Get(), reopened.Get()) && !ticket.Cancelled()) {
                log(L"ASIO handoff shared client invalidated, retrying same endpoint");
                device = std::move(reopened);
                sample = {};
                sample.error = Observe(device.Get(), ticket, sample);
            }
        }
        sample.result = ticket.Cancelled() ? Progress::Cancelled : Classify(sample);
        log(L"ASIO handoff shared mixHz=" + std::to_wstring(sample.rate) +
            L" elapsedMs=" + std::to_wstring(sample.elapsed) +
            L" ticks=" + std::to_wstring(sample.ticks) +
            L" frequency=" + std::to_wstring(sample.frequency) +
            L" refills=" + std::to_wstring(sample.refills) +
            L" observations=" + std::to_wstring(sample.observations) +
            L" result=" + Hex(sample.error));
        return sample;
    };
    auto restore = [&](unsigned rate) {
        const auto current = Match(driver);
        if (!SameEndpoint(device.Get(), current.Get()) || ticket.Cancelled()) return E_ABORT;
        const auto hr = Restore(current.Get(), rate, ticket);
        log(L"ASIO handoff two stalled clocks, silent WASAPI result=" + Hex(hr));
        return hr;
    };
    auto result = Check(ticket, probe, restore);
    const auto label = result == Outcome::Healthy ? L"healthy" :
        result == Outcome::Recovered ? L"recovered" :
        result == Outcome::Cancelled ? L"cancelled" :
        result == Outcome::RecoveryFailed ? L"recovery failed" : L"unverified";
    log(std::wstring(L"ASIO handoff ") + label);
    return result;
}

// This DLL is pinned for the agent's lifetime. No static destructor, join
// or COM activity runs from DLL_PROCESS_DETACH.
// The single worker exits when there is no pending handoff, and the owner
// closes the thread handle immediately after creation.
struct Queue {
    SRWLOCK lock = SRWLOCK_INIT;
    CONDITION_VARIABLE changed = CONDITION_VARIABLE_INIT;
    std::atomic<std::uint64_t> generation{};
    GUID pending{};
    ULONGLONG releasedDue{}, due{};
    bool running{}, probing{};
    Logger log{};
};
Queue queue;
constexpr ULONGLONG kReleaseDelay = 700;

DWORD WINAPI WorkerMain(void*) noexcept {
    for (;;) {
        AcquireSRWLockExclusive(&queue.lock);
        while (!IsEqualGUID(queue.pending, GUID{})) {
            const auto now = GetTickCount64();
            if (now >= queue.due) break;
            // This releases the lock while sleeping. A pause, seek commit
            // or new open can shorten, extend or cancel the same deadline.
            SleepConditionVariableSRW(&queue.changed, &queue.lock,
                                      static_cast<DWORD>(queue.due - now), 0);
        }
        if (IsEqualGUID(queue.pending, GUID{})) {
            queue.running = false;
            ReleaseSRWLockExclusive(&queue.lock);
            return 0;
        }
        const auto driver = queue.pending;
        const Ticket ticket{queue.generation, queue.generation.load()};
        queue.probing = true;
        ReleaseSRWLockExclusive(&queue.lock);
        const auto com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        try {
            // The helper's own IAudioClient must reach the real endpoint and
            // must never be registered as Apple's software render client.
            audio_v2::ScopedNativeProxyBypass bypass;
            if (SUCCEEDED(com)) Run(driver, ticket, queue.log);
            else queue.log(L"ASIO handoff COM unavailable " + Hex(com));
        } catch (...) {
            // A diagnostic failure must not take down Apple's playback host.
        }
        if (SUCCEEDED(com)) CoUninitialize();
        AcquireSRWLockExclusive(&queue.lock);
        queue.probing = false;
        if (!ticket.Cancelled()) queue.pending = {};
        ReleaseSRWLockExclusive(&queue.lock);
    }
}
} // namespace

void SetLogger(Logger log) noexcept {
    queue.log = log; // Before the runtime or any endpoint can start.
}

bool SetWindow(Window window) noexcept {
    AcquireSRWLockExclusive(&queue.lock);
    if (!IsEqualGUID(queue.pending, GUID{})) {
        // A drag has no fixed duration. Bound the wait if the owner never
        // sends a commit. A commit or graph change starts the ordinary
        // release delay after the existing 500 ms playback quiet window.
        queue.due = window == Window::Released ? queue.releasedDue :
            GetTickCount64() + (window == Window::Seeking ? 8000 : 500 + kReleaseDelay);
        // The helper may already be inside a COM call. Preserve the close
        // ticket for a possible pause until a real Open consumes it.
        if (queue.probing && window != Window::Released) ++queue.generation;
        WakeConditionVariable(&queue.changed);
    }
    const bool ready = !queue.probing;
    ReleaseSRWLockExclusive(&queue.lock);
    return ready;
}

bool BeforeOpen() noexcept {
    AcquireSRWLockExclusive(&queue.lock);
    ++queue.generation;
    queue.pending = {};
    WakeConditionVariable(&queue.changed);
    const bool ready = !queue.probing;
    ReleaseSRWLockExclusive(&queue.lock);
    return ready;
}

void Schedule(const GUID& driver) noexcept {
    if (!queue.log || ProcessExiting() || IsEqualGUID(driver, GUID{})) return;
    AcquireSRWLockExclusive(&queue.lock);
    ++queue.generation;
    queue.pending = driver;
    queue.releasedDue = queue.due = GetTickCount64() + kReleaseDelay;
    WakeConditionVariable(&queue.changed);
    if (!queue.running) {
        if (HANDLE thread = CreateThread(nullptr, 0, WorkerMain, nullptr, 0, nullptr)) {
            queue.running = true;
            CloseHandle(thread);
        } else {
            queue.pending = {};
        }
    }
    ReleaseSRWLockExclusive(&queue.lock);
}

} // namespace ammod::handoff
