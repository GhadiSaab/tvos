// Compiles the C layer (csrc/tav.c, csrc/tonemap.c) and links FFmpeg, libva and alsa-lib. In the
// Buildroot build, CC is the target compiler and its sysroot has the
// headers and libraries; on a desktop, the system's.
fn main() {
    println!("cargo:rerun-if-changed=csrc/tav.c");
    println!("cargo:rerun-if-changed=csrc/live.c");
    println!("cargo:rerun-if-changed=csrc/tav.h");
    println!("cargo:rerun-if-changed=csrc/tonemap.c");
    println!("cargo:rerun-if-changed=csrc/tonemap.h");
    println!("cargo:rerun-if-changed=csrc/va_probe.c");
    // libva, where the system has it (not the QEMU board's): frames for
    // display planes are exported as DMA-BUFs with it. Without it, frames
    // are always converted by the CPU.
    let vaapi = cc::Build::new().file("csrc/va_probe.c").cargo_metadata(false).cargo_warnings(false).try_compile("tav_va_probe").is_ok();
    let mut build = cc::Build::new();
    build
        .file("csrc/tav.c")
        .file("csrc/live.c")
        .file("csrc/tonemap.c")
        .include("csrc")
        .warnings(true);
    if vaapi {
        build.define("TAV_VAAPI", None);
    }
    build.compile("tav");
    let mut libs = vec!["avformat", "avcodec", "swscale", "swresample", "avutil", "ass", "asound"];
    if vaapi {
        libs.push("va");
    }
    for lib in libs {
        println!("cargo:rustc-link-lib={lib}");
    }
}
