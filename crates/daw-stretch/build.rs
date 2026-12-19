fn main() {
    println!("cargo:rerun-if-changed=src/shim.cpp");
    println!("cargo:rerun-if-changed=vendor");
    cc::Build::new()
        .cpp(true)
        .std("c++14")
        .file("src/shim.cpp")
        .include("vendor")
        // The library is header-only and template-heavy: always optimize.
        .opt_level(2)
        .warnings(false)
        .compile("daw_stretch_shim");
}
