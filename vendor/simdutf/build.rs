fn cpp11(cc: &mut cc::Build) {
    cc.cpp(true);
    if cfg!(not(all(windows, target_env = "msvc"))) {
        cc.flag("-std=c++11");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=cpp/");

    let mut cc = cc::Build::new();
    cpp11(&mut cc);
    // Keep the C shim ABI intact while isolating the C++ symbols from V8.
    cc.define("simdutf", "untitled_terminal_simdutf");
    cc.file("cpp/simdutfrs.cpp").compile("simdutfrs");
}
