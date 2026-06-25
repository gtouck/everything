fn main() {
    // Link against CoreServices for FSEvents symbols (FSEventStreamCreate et al.).
    // core-foundation pulls in CoreFoundation but not CoreServices; we declare
    // the FSEvents extern fns ourselves in ffi.rs, so we need this explicitly.
    println!("cargo:rustc-link-lib=framework=CoreServices");
}
