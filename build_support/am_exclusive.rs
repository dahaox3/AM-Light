//! Build the companion DLL for the Windows x64 full app from this checkout.
//! All object files stay in Cargo's per-profile OUT_DIR. The ASIO crate is
//! dependency-free, so invoking rustc directly avoids recursive Cargo builds.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET: &str = "x86_64-pc-windows-msvc";
const C_SOURCES: &[&str] = &[
    "third_party/minhook-1.3.4/src/buffer.c",
    "third_party/minhook-1.3.4/src/hook.c",
    "third_party/minhook-1.3.4/src/trampoline.c",
    "third_party/minhook-1.3.4/src/hde/hde64.c",
];
const CPP_SOURCES: &[&str] = &[
    "src/IpcTransport.cpp",
    "src/audio_v2/AudioCoreCoordinator.cpp",
    "src/audio_v2/AudioCoreRuntime.cpp",
    "src/audio_v2/NativeRenderGateProxy.cpp",
    "src/audio_v2/PlaybackSink.cpp",
    "src/audio_v2/ResampledPcmSource.cpp",
    "src/audio_v2/SharedRenderRecovery.cpp",
    "src/audio_v2/WasapiExclusiveSink.cpp",
    "src/LosslessQualityLock.cpp",
    "src/HookDll.cpp",
];

fn tool(name: &str) -> Command {
    cc::windows_registry::find(TARGET, name)
        .unwrap_or_else(|| panic!("MSVC x64 {name} unavailable. Install Visual C++ and a Windows SDK."))
}

fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|e| panic!("Cannot run {command:?}: {e}"));
    assert!(status.success(), "Audio DLL build failed ({status}) using {command:?}");
}

fn compile(root: &Path, dir: &Path, files: &[&str], cpp: bool) {
    let mut cl = tool("cl.exe");
    cl.current_dir(dir)
        .args(["/nologo", "/c", "/utf-8", "/MT", "/O2", "/Gy", "/Gw", "/DNDEBUG"])
        .arg("/I")
        .arg(root.join("third_party/minhook-1.3.4/include"));
    if cpp {
        cl.args([
            "/std:c++20", "/EHsc", "/GR-", "/DUNICODE", "/D_UNICODE",
            "/DWIN32_LEAN_AND_MEAN", "/DNOMINMAX", "/D_WIN32_WINNT=0x0A00",
            "/DNTDDI_VERSION=0x0A000000",
        ])
        .arg("/I")
        .arg(root.join("src"))
        .arg("/I")
        .arg(root.join("third_party/rigtorp-SPSCQueue/include"));
    }
    run(cl.args(files.iter().map(|file| root.join(file))));
}

pub fn build(manifest: &Path) {
    println!("cargo:rerun-if-changed=build_support/am_exclusive.rs");
    for path in [
        "src", "rust_audio/src", "rust_audio/aml_asio.h", "rust_audio/Cargo.toml",
        "third_party/minhook-1.3.4/src", "third_party/minhook-1.3.4/include",
        "third_party/rigtorp-SPSCQueue/include",
    ] {
        println!("cargo:rerun-if-changed=c_proxy/am_exclusive/{path}");
    }
    for key in ["VCToolsInstallDir", "WindowsSdkDir", "WindowsSDKVersion", "CL", "_CL_", "LINK"] {
        println!("cargo:rerun-if-env-changed={key}");
    }

    let root = manifest.join("c_proxy/am_exclusive");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let dir = out.join("am_exclusive_msvc");
    fs::create_dir_all(&dir).expect("create audio intermediates directory");

    let rustc = env::var_os("RUSTC").expect("Cargo must provide RUSTC");
    run(Command::new(rustc)
        .current_dir(&dir)
        .args([
            "--crate-name", "aml_asio", "--edition=2021", "--crate-type=staticlib",
            "--target", TARGET, "-Cpanic=abort", "-Copt-level=3", "-Ccodegen-units=1",
            "-Ctarget-feature=+crt-static", "-o", "aml_asio.lib",
        ])
        .arg(root.join("rust_audio/src/lib.rs")));

    // The sources have distinct base names. Explicitly list the objects to
    // avoid linking stale objects left by a previous revision of this crate.
    compile(&root, &dir, C_SOURCES, false);
    compile(&root, &dir, CPP_SOURCES, true);
    let mut linker = tool("link.exe");
    linker.current_dir(&dir).args([
        "/NOLOGO", "/DLL", "/MACHINE:X64", "/INCREMENTAL:NO", "/OPT:REF", "/OPT:ICF",
        "/OUT:../am_exclusive_hook.dll",
    ]);
    for source in C_SOURCES.iter().chain(CPP_SOURCES) {
        linker.arg(Path::new(source).with_extension("obj").file_name().unwrap());
    }
    run(linker.args([
        "aml_asio.lib", "kernel32.lib", "user32.lib", "ole32.lib", "uuid.lib",
        "advapi32.lib", "avrt.lib", "ksuser.lib",
    ]));
    assert!(out.join("am_exclusive_hook.dll").is_file(), "MSVC did not produce the audio DLL");
}
