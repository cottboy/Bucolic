fn main() {
    println!("cargo:rerun-if-changed=assets/bucolic.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/bucolic.ico")
            .set_language(0x0804)
            .set("ProductName", "Bucolic")
            .set("FileDescription", "Bucolic 文件比较与同步")
            .set("OriginalFilename", "Bucolic.exe")
            .set("LegalCopyright", "© 2026 Bucolic 贡献者 · GPL-3.0")
            .compile()
            .expect("无法生成 Windows 图标资源");
    }
}
