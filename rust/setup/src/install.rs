//! 實際安裝：畫面只是殼，安裝、更新和解除安裝都交給包在裡面的 MSI。
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows_registry::CURRENT_USER;

const MSI: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.msi"));
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// 這次打包的 MSI ProductCode（build.ps1 產生）
const PRODUCT: Option<&str> = option_env!("PODBRIDGE_PRODUCT");

pub fn parts(version: &str) -> Vec<u32> {
    version.split(['.', '-']).take(3).map(|x| x.parse().unwrap_or(0)).collect()
}

/// MSI 安裝時寫下的資料
fn installed(value: &str) -> Option<String> {
    CURRENT_USER.open(r"Software\PodBridge").ok()?.get_string(value).ok().filter(|v| !v.is_empty())
}

pub fn installed_version() -> Option<String> {
    installed("Version")
}

/// 上次安裝的位置；沒裝過就用預設位置
pub fn folder() -> PathBuf {
    match installed("InstallFolder") {
        Some(folder) => PathBuf::from(folder.trim_end_matches('\\')),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"Programs\PodBridge"),
    }
}

/// 成功時回傳「要不要重新開機」
pub fn install(folder: &Path) -> Result<bool, String> {
    if MSI.is_empty() {
        return Err("此安裝程式未包含安裝內容（需以 build.ps1 打包）".into());
    }
    let temp = std::env::temp_dir().join("PodBridge-setup");
    std::fs::create_dir_all(&temp).map_err(|e| format!("建立暫存資料夾失敗：{e}"))?;
    let (msi, log) = (temp.join("PodBridge.msi"), temp.join("install.log"));
    std::fs::write(&msi, MSI).map_err(|e| format!("寫入暫存檔失敗：{e}"))?;

    // 執行中的 PodBridge 由 MSI 負責關閉
    let mut command = Command::new("msiexec.exe");
    command.arg("/i").arg(&msi).args(["/qn", "/norestart", "/l*v"]).arg(&log);
    command.raw_arg(format!("INSTALLFOLDER=\"{}\"", folder.display()));
    // 同一個安裝檔再跑一次 = 修復：不指定的話 msiexec 什麼都不做
    if PRODUCT.is_some_and(|p| installed("ProductCode").as_deref() == Some(p)) {
        command.args(["REINSTALL=ALL", "REINSTALLMODE=vomus"]);
    }
    let code = command.status().map_err(|e| format!("無法執行 msiexec：{e}"))?.code().unwrap_or(-1);
    let _ = std::fs::remove_file(&msi);
    match code {
        0 | 3010 => Ok(code == 3010),
        1602 => Err("安裝已取消".into()),
        1618 => Err("另一個安裝正在進行，請稍後再試".into()),
        _ => Err(format!("安裝失敗（代碼 {code}），詳細記錄：{}", log.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(parts("3.0.0") > parts("2.1.10"));
        assert_eq!(parts("3.0.0-dev"), parts("3.0.0"));
    }
}
