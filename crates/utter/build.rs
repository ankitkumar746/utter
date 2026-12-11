//! Embeds a small Info.plist in the `utter` binary (macOS). Inside the worker sandbox the
//! worker cannot read utter.app's own Info.plist, so Metal names its shader-cache folder
//! after this id: `<user cache>/local.utter.worker`, used by nothing else (Stage B M3,
//! call e). The app itself keeps the bundle's id, `local.utter`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let plist = out.join("worker-info.plist");
    std::fs::write(
        &plist,
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
            "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\"><dict>",
            "<key>CFBundleIdentifier</key><string>local.utter.worker</string>",
            "</dict></plist>\n"
        ),
    )
    .expect("write the embedded Info.plist");
    println!(
        "cargo:rustc-link-arg-bin=utter=-Wl,-sectcreate,__TEXT,__info_plist,{}",
        plist.display()
    );
}
