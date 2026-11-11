//! Packs a macOS build of mp3mkr into an app (mp3mkr.app) and zips it with
//! its file modes, so it opens with a double-click. Used by build.sh.
//!
//!   macapp bundle <out.app> <binary> <version>
//!   macapp zip <in.app> <out.zip>

#[path = "../icon.rs"]
#[allow(dead_code)]
mod icon;

use std::io::Write;
use std::path::Path;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = match a.get(1).map(|s| s.as_str()) {
        Some("bundle") if a.len() == 5 => bundle(Path::new(&a[2]), Path::new(&a[3]), &a[4]),
        Some("zip") if a.len() == 4 => zip_app(Path::new(&a[2]), Path::new(&a[3])),
        _ => Err("usage: macapp bundle <out.app> <binary> <version> | macapp zip <in.app> <out.zip>".into()),
    };
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn bundle(app: &Path, bin: &Path, version: &str) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(app);
    let c = app.join("Contents");
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(c.join("MacOS")).map_err(io)?;
    std::fs::create_dir_all(c.join("Resources")).map_err(io)?;
    std::fs::copy(bin, c.join("MacOS/mp3mkr")).map_err(io)?;
    set_exec(&c.join("MacOS/mp3mkr"));
    std::fs::write(c.join("Resources/mp3mkr.icns"), icns()).map_err(io)?;
    std::fs::write(c.join("PkgInfo"), "APPL????").map_err(io)?;
    std::fs::write(
        c.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>mp3mkr</string>
	<key>CFBundleDisplayName</key><string>mp3mkr</string>
	<key>CFBundleIdentifier</key><string>app.mp3mkr</string>
	<key>CFBundleExecutable</key><string>mp3mkr</string>
	<key>CFBundleIconFile</key><string>mp3mkr</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>{version}</string>
	<key>CFBundleVersion</key><string>{version}</string>
	<key>LSMinimumSystemVersion</key><string>11.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"#
        ),
    )
    .map_err(io)
}

fn set_exec(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
    }
    let _ = p;
}

/// PNG icons in the sizes Finder and the Dock use.
fn icns() -> Vec<u8> {
    let mut body = Vec::new();
    for (kind, size) in [("ic07", 128), ("ic08", 256), ("ic09", 512), ("ic10", 1024)] {
        let png = icon::png(size);
        body.extend_from_slice(kind.as_bytes());
        body.extend_from_slice(&((8 + png.len()) as u32).to_be_bytes());
        body.extend_from_slice(&png);
    }
    let mut out = b"icns".to_vec();
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

fn zip_app(app: &Path, out: &Path) -> Result<(), String> {
    let f = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let mut z = zip::ZipWriter::new(f);
    let base = app.parent().unwrap_or(Path::new("."));
    let mut stack = vec![app.to_path_buf()];
    while let Some(p) = stack.pop() {
        let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
        let md = std::fs::metadata(&p).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o777;
        #[cfg(not(unix))]
        let mode = if md.is_dir() { 0o755 } else { 0o644 };
        if md.is_dir() {
            z.add_directory(format!("{rel}/"), zip::write::SimpleFileOptions::default().unix_permissions(mode)).map_err(|e| e.to_string())?;
            let mut kids: Vec<_> = std::fs::read_dir(&p).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
            kids.sort();
            stack.extend(kids.into_iter().rev());
        } else {
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).unix_permissions(mode);
            z.start_file(rel, o).map_err(|e| e.to_string())?;
            z.write_all(&std::fs::read(&p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        }
    }
    z.finish().map_err(|e| e.to_string())?;
    Ok(())
}
