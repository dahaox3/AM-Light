# AM-Light Rust ASIO host

This private static library targets x86_64-pc-windows-msvc and has no crate dependencies. The Windows x64 full app uses `build_support/am_exclusive.rs` to build the Rust library and the C++ audio endpoint in Cargo's `OUT_DIR` from the current checkout. It requires the Visual C++ x64 tools and Windows SDK. The build script never starts a device.

## Hardware-free tests

Run this command from the AM-Light repository root in an x64 MSVC developer PowerShell with the x64 MSVC Rust toolchain available.

```powershell
.\c_proxy\am_exclusive\rust_audio\tests\run_offline.ps1 -Repeat 15
```

The script builds this independent crate offline and runs debug and release Rust tests, a C++ ABI smoke test, two standalone mock endpoint tests and the runtime worker. It puts artifacts in a unique temporary directory by default. Use `-TargetDir` to choose another directory. `-Repeat` controls the runtime and queue stress test count, with one run by default.

`tests/playback_sink.cpp` drives three concurrent roles. A producer publishes 43-frame packets and a consumer reads 13-frame periods while the control thread checks frame totals and diagnostics. Each run verifies 688,000 frames. The same executable checks queue overflow, event ordering, late queue-item observations, reconnect, cancellation, failed release and conversion continuity. `tests/wasapi_pause.cpp` checks the WASAPI state machine including the lifetime of the borrowed producer event. The tests use the vendored queue header and synthetic data.

For individual checks, run the following from `c_proxy/am_exclusive/rust_audio`.

```powershell
cargo build --release --offline --locked
cargo test --release --offline --locked
cl.exe /EHsc /std:c++20 /W4 /WX /MT tests/abi_smoke.cpp /link target/release/aml_asio.lib ole32.lib user32.lib kernel32.lib
.\abi_smoke.exe
```

If CARGO_TARGET_DIR is set, adjust the library path accordingly. The tests substitute the driver factory at compile time, use synthetic samples and never call COM. The C++ smoke test links the production static library and passes an invalid GUID to exercise early rejection.

The two standalone C++ tests exercise the IPC contract, routing, precision, retries, pause, resampling continuity, device clock faults and teardown. They replace the registry and driver interfaces locally in each test translation unit. No audio hardware, user configuration or player process is needed. The only disabled warning is C4324 for intentional alignment in the vendored SPSC queue.

```powershell
$flags = @('/nologo', '/std:c++20', '/EHsc', '/utf-8', '/MT', '/O2', '/W4', '/WX',
           '/wd4324', '/DUNICODE', '/D_UNICODE', '/DWIN32_LEAN_AND_MEAN', '/DNOMINMAX',
           '/D_WIN32_WINNT=0x0A00', '/DNTDDI_VERSION=0x0A000000',
           '/I../src', '/I../third_party/rigtorp-SPSCQueue/include')
cl.exe @flags tests/playback_sink.cpp ../src/audio_v2/AudioCoreCoordinator.cpp ../src/audio_v2/ResampledPcmSource.cpp ../src/audio_v2/AudioCoreRuntime.cpp /link ole32.lib
.\playback_sink.exe
cl.exe @flags tests/wasapi_pause.cpp /link ole32.lib avrt.lib uuid.lib ksuser.lib
.\wasapi_pause.exe
```

## Route contract

Version 2.4 retains the 1,680-byte message. Both peers advertise `AMLIGHT_AUDIO_24` in their handshake. A broker status with empty `endpointId` selects native WASAPI exclusive. A value of `asio:{CLSID}` selects an ASIO driver registered in the 64-bit machine-wide ASIO key. Choose the route with exclusive output disabled. Reopening rechecks registration. Unsupported layouts and missing devices produce explicit errors. Only an explicitly enabled conversion allows a substitute sample rate or narrower output.

Pausing drains submitted periods before the client is released. Resume preserves the current queue and any staged conversion history. The worker retries a busy endpoint after 150, 400 and 900 ms when no source frames were consumed. A vendor call already in progress has its own duration. Control operations wait for in-flight callbacks before releasing their context.

After a successful ASIO close, the helper waits 700 ms for a new stream. If playback stays idle and one active Windows render interface matches the registered driver, a background worker checks the shared clock and buffer consumption with silence. Two independent frozen streams at the same mix rate allow one 150 ms silent exclusive stream on that same endpoint. A fresh shared stream checks the result. Reopening either output cancels pending work. A busy or ambiguous device receives no recovery attempt. No default route, volume or persistent format setting changes. The log records the closure, clock observations and result. The check runs in the Apple agent process and cannot survive termination of that process.

## Host integration

- Include `aml_asio.h`. Create one handle per sink. Serialize open, start, stop and close on a control thread. Retain the handle until concurrent stats and block requests have finished. Never call a control operation from a driver callback or DllMain.
- Validate the user-selected CLSID against installed 64-bit ASIO drivers before calling open. Only output channels 0 and 1 are used. The driver owns its double buffers, preferred period and latency. Sample rate and channel layouts are negotiated on every open.
- Supply a nonblocking stereo Q31 source. The reader must prepare a period before filling it. It may report a short packet only at EOF. Source state must live until stop or close returns. When conversion is explicitly enabled, the caller must resample or requantize into the returned format before providing Q31. The host packs that data into the negotiated planar integer or float32 buffers.
- Stop with drain to pause while retaining the driver. Close with drain to release the device and keep application-side queued audio for a later open. Immediate close is appropriate for abandoned streams. Driver stop, dispose and release execute on their owning STA. The library waits for callbacks and vendor calls to finish before permitting destruction.
- On a reopen request, stop consumption and have the control thread close and renegotiate the device. Recheck the media generation and pause state before restarting. End-of-stream completion allows for device latency. A data wait, a blocked source and a drained tail contribute to silence counters independently of submitted media frames.
- Open and start report errors directly. Stats preserve rendering and shutdown failures through close. Check the result and state before treating an output selection as active.
- Include the attribution from `NOTICE` when packaging this library.
