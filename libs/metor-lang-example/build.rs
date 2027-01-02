fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "native")]
    metor_lang_next::Build::new()
        .file("programs/frames.py")
        .file("programs/control.py")
        .file("programs/kinds.py")
        .existing_type("frames.Imu", "crate::Imu")
        .existing_type("frames.Mode", "crate::Mode")
        .compile("programs");
}
