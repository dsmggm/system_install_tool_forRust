//! 构建脚本：把图标与版本信息嵌入发布 exe（← `SKS_SysInstallTool.spec` 的
//! `icon=['icon.ico']` + PyInstaller 版本资源，文档 §11.3）。
//!
//! 仅在 Windows 目标生效；其他平台（如 CI 上做 lint）静默跳过。
//!
//! 【为什么要自己找 rc.exe】winresource 默认会调用
//! `reg.exe query HKLM\...\Windows Kits\Installed Roots` 查 SDK 根目录；
//! 在禁止 reg.exe 的命令安全策略下，这一步会让整个构建失败。这里主动定位
//! SDK 自带的 `rc.exe`，通过 `RC_PATH` 告知 winresource（该变量存在时它
//! 完全不查注册表），既避开受限命令，又能正常嵌入图标与版本资源。

/// 定位 Windows SDK 的 x64 `rc.exe`：
/// 1. 显式指定的 `RC_PATH`；2. VS 开发环境的 `WindowsSdkVerBinPath`；
/// 3. 扫描 `Windows Kits\10\bin\*\x64\rc.exe`（优先版本号最大的）。
#[cfg(windows)]
fn find_rc_exe() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    if let Some(p) = std::env::var_os("RC_PATH") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(bin) = std::env::var_os("WindowsSdkVerBinPath") {
        let p = PathBuf::from(bin).join("x64").join("rc.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    for root in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        for v in versions.iter().rev() {
            let p = v.join("x64").join("rc.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn main() {
    #[cfg(windows)]
    {
        match find_rc_exe() {
            Some(rc) => std::env::set_var("RC_PATH", &rc),
            None => println!(
                "cargo:warning=未找到 Windows SDK 的 rc.exe；若资源嵌入失败，\
                 请设置环境变量 RC_PATH 指向 rc.exe 的完整路径"
            ),
        }

        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "硕科斯系统安装工具");
        res.set("FileDescription", "硕科斯系统安装工具");
        res.set("OriginalFilename", "sks_installer.exe");
        res.set("CompanyName", "硕科斯");
        res.set("LegalCopyright", "");
        let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "2.1.2".into());
        res.set("FileVersion", &version);
        res.set("ProductVersion", &version);
        if let Err(e) = res.compile() {
            panic!("嵌入 Windows 资源失败: {e}");
        }
    }

    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
}
