//! Resources (icon, version, administrator manifest) for both executables and
//! the embedded package.
//!
//! `HUSHWAVE_MSI`: the MSI that `hushwave-setup.exe` carries
//! (`tools\build-release.ps1` sets it). Without it the setup still builds, but
//! says that it has nothing to install.
//! `HUSHWAVE_DRIVER_SIGNER`: `microsoft` if Microsoft signed the driver in that
//! MSI; anything else means a test signature.

use std::path::PathBuf;

#[allow(dead_code)]
#[path = "../app/src/icons.rs"]
mod icons;
#[path = "../app/winres.rs"]
mod winres;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

fn main() {
    for f in ["build.rs", "../app/winres.rs", "../app/src/icons.rs"] {
        println!("cargo:rerun-if-changed={f}");
    }
    for v in ["RC", "HUSHWAVE_MSI", "HUSHWAVE_DRIVER_SIGNER"] {
        println!("cargo:rerun-if-env-changed={v}");
    }
    let Some(out) = std::env::var_os("OUT_DIR").map(PathBuf::from) else {
        return;
    };

    let msi = match std::env::var_os("HUSHWAVE_MSI").map(PathBuf::from) {
        Some(p) => {
            println!("cargo:rerun-if-changed={}", p.display());
            p
        }
        None => {
            let empty = out.join("empty.msi");
            if let Err(e) = std::fs::write(&empty, b"") {
                println!("cargo:warning={}: {e}", empty.display());
            }
            empty
        }
    };
    println!("cargo:rustc-env=HUSHWAVE_MSI_FILE={}", msi.display());
    let signer = std::env::var("HUSHWAVE_DRIVER_SIGNER").unwrap_or_default();
    println!("cargo:rustc-env=HUSHWAVE_DRIVER_SIGNER={signer}");

    let windows_msvc = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !windows_msvc {
        return;
    }
    for (name, description) in [
        ("hushwave-setup", "Hushwave Setup"),
        ("hushwave-uninstall", "Hushwave Uninstall"),
    ] {
        let exe = winres::Exe {
            name,
            description,
            manifest: Some(MANIFEST),
        };
        match winres::compile(&out, &exe) {
            Ok(res) => {
                println!("cargo:rustc-link-arg-bin={name}={}", res.display());
                println!("cargo:rustc-link-arg-bin={name}=/MANIFEST:NO");
            }
            Err(e) => println!("cargo:warning={name}.exe gets no icon or manifest: {e}"),
        }
    }
}
