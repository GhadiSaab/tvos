fn main() {
    println!("cargo:rerun-if-changed=csrc/capture.c");
    cc::Build::new()
        .file("csrc/capture.c")
        .compile("tvos_capture");
}
