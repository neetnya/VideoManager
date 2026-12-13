fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.ico");
    println!("cargo:rerun-if-changed=../../assets/app.manifest");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico");
        res.set_manifest_file("../../assets/app.manifest");
        res.set("ProductName", "VideoManager");
        res.set("FileDescription", "本地媒体库管理器");
        res.set("InternalName", "VideoManager");
        res.set("OriginalFilename", "VideoManager.exe");
        res.compile().expect("嵌入 Windows 图标与清单资源失败");
    }
}
