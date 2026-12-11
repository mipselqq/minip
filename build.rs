use std::env;

fn main() {
    // libtest decides which tests to ignore at compile time. Keep the existing
    // environment opt-ins without reporting missing prerequisites as passes.
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=MINIP_TEST_CORE_DIR");
    println!("cargo::rerun-if-env-changed=MINIP_TEST_TUN_NETWORK");
    println!("cargo::rustc-check-cfg=cfg(test_cores)");
    println!("cargo::rustc-check-cfg=cfg(test_tun_namespace)");
    if env::var_os("MINIP_TEST_CORE_DIR").is_some() {
        println!("cargo::rustc-cfg=test_cores");
        if env::var("MINIP_TEST_TUN_NETWORK").as_deref() == Ok("isolated") {
            println!("cargo::rustc-cfg=test_tun_namespace");
        }
    }
}
