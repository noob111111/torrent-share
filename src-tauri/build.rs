fn main() {
    println!("cargo:rustc-check-cfg=cfg(bundled_seeder)");
    println!("cargo:rerun-if-env-changed=TORRENT_SHARE_SEEDER");
    if std::env::var_os("TORRENT_SHARE_SEEDER").is_some() {
        println!("cargo:rustc-cfg=bundled_seeder");
    }
    tauri_build::build()
}
