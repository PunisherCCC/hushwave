// Windows resources for our executables: icon, version information and, for
// the installer, the manifest. Shared by the build scripts of `app` and
// `setup`.
//
// The icon is drawn by the same code as the tray icon (`src/icons.rs`) and
// written as a multi-size .ico; a .rc script is compiled by the Windows SDK
// resource compiler (`rc.exe`, or the `RC` environment variable). Without
// rc.exe the build still succeeds, with a warning, and the exe has no icon.

use std::path::{Path, PathBuf};

use super::icons;

const ICON_SIZES: [u32; 7] = [16, 20, 24, 32, 48, 64, 128];

/// .ico with 32-bit BMP entries (straight alpha, empty AND mask).
fn ico_bytes() -> Vec<u8> {
    let images: Vec<Vec<u8>> = ICON_SIZES
        .iter()
        .map(|&s| {
            let img = icons::logo(s, icons::ACTIVE);
            let mask_row = s.div_ceil(32) * 4;
            let mut b = Vec::new();
            // BITMAPINFOHEADER (height is doubled: colour + mask).
            for v in [40u32, s, s * 2] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&1u16.to_le_bytes()); // planes
            b.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
            for v in [0u32, s * s * 4 + mask_row * s, 0, 0, 0, 0] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            for y in (0..s).rev() {
                for x in 0..s {
                    let o = ((y * s + x) * 4) as usize;
                    let p = &img.pixels[o..o + 4];
                    b.extend_from_slice(&[p[2], p[1], p[0], p[3]]); // BGRA
                }
            }
            b.resize(b.len() + (mask_row * s) as usize, 0);
            b
        })
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (&s, img) in ICON_SIZES.iter().zip(&images) {
        let dim = if s >= 256 { 0 } else { s as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in &images {
        out.extend_from_slice(img);
    }
    out
}

/// What goes into an executable's resources.
pub struct Exe {
    /// File name without `.exe`.
    pub name: &'static str,
    pub description: &'static str,
    /// Application manifest (XML), if any.
    pub manifest: Option<&'static str>,
}

fn rc_script(exe: &Exe, version: &str) -> String {
    let mut nums: Vec<u32> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    nums.resize(4, 0);
    let v = format!("{},{},{},{}", nums[0], nums[1], nums[2], nums[3]);
    let (name, description) = (exe.name, exe.description);
    // 24 = RT_MANIFEST.
    let manifest = match exe.manifest {
        Some(_) => format!("1 24 \"{name}.manifest\"\n"),
        None => String::new(),
    };
    format!(
        r#"1 ICON "hushwave.ico"
{manifest}1 VERSIONINFO
FILEVERSION {v}
PRODUCTVERSION {v}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Hushwave"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{name}"
      VALUE "OriginalFilename", "{name}.exe"
      VALUE "ProductName", "Hushwave"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}

/// Highest-versioned x64 rc.exe of the installed Windows SDKs.
fn find_rc() -> Option<PathBuf> {
    if let Some(rc) = std::env::var_os("RC") {
        return Some(PathBuf::from(rc));
    }
    let base = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"))
        .join(r"Windows Kits\10\bin");
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for e in std::fs::read_dir(&base).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let ver: Vec<u32> = name.split('.').filter_map(|p| p.parse().ok()).collect();
        let rc = e.path().join("x64").join("rc.exe");
        if ver.len() == 4 && rc.is_file() && best.as_ref().map_or(true, |(b, _)| ver > *b) {
            best = Some((ver, rc));
        }
    }
    best.map(|(_, p)| p)
}

/// Compile the resources of `exe` in `out`; returns the .res file.
pub fn compile(out: &Path, exe: &Exe) -> Result<PathBuf, String> {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    std::fs::write(out.join("hushwave.ico"), ico_bytes()).map_err(|e| e.to_string())?;
    let rc_file = format!("{}.rc", exe.name);
    std::fs::write(out.join(&rc_file), rc_script(exe, &version)).map_err(|e| e.to_string())?;
    if let Some(m) = exe.manifest {
        let path = out.join(format!("{}.manifest", exe.name));
        std::fs::write(path, m).map_err(|e| e.to_string())?;
    }
    let rc = find_rc().ok_or("rc.exe (Windows SDK) not found; set RC to its path")?;
    let res = out.join(format!("{}.res", exe.name));
    let status = std::process::Command::new(&rc)
        .current_dir(out)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg(&rc_file)
        .status()
        .map_err(|e| format!("{}: {e}", rc.display()))?;
    if !status.success() {
        return Err(format!("{} failed ({status})", rc.display()));
    }
    Ok(res)
}
