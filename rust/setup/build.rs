// 嵌入圖示，並把 build.ps1 做好的 MSI 包進安裝程式（沒設 PODBRIDGE_MSI 就是空的，只夠編譯和看畫面）
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=PODBRIDGE_MSI");
    println!("cargo:rerun-if-changed=../../app.ico");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    match env::var("PODBRIDGE_MSI") {
        Ok(msi) => {
            println!("cargo:rerun-if-changed={msi}");
            fs::copy(&msi, out.join("payload.msi")).expect("讀不到 PODBRIDGE_MSI");
        }
        Err(_) => fs::write(out.join("payload.msi"), []).unwrap(),
    }
    let mut resources = winresource::WindowsResource::new();
    resources.set_icon("../../app.ico");
    resources.set("ProductName", "PodBridge").set("FileDescription", "PodBridge 安裝程式");
    resources.compile().expect("嵌入 exe 資源失敗（需要 Windows SDK 的 rc.exe）");
}
