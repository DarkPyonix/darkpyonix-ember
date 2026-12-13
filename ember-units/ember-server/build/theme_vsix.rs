//! Packs the DarkPyonix theme (`extensions/vscode-darkpyonix-theme`) into a VSIX (SPEC FR-W6 (2),
//! #1235). `build.rs` writes it to `OUT_DIR` for the binary to embed; the unit tests in
//! `src/editor_settings.rs` pack it again to check that the embedded file is the same bytes.
//!
//! The layout is vsce's: `extension.vsixmanifest` and `[Content_Types].xml` at the top, the
//! extension's files under `extension/` (README, CHANGELOG and LICENSE under vsce's names). The
//! archive is deterministic, so the hash a node is sent changes only when the theme does: every
//! entry is stored (no compressor whose output could change), dated 1980-01-01, marked as written
//! on Unix with mode 0644, and the files under `extension/` are in name order.

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::path::Path;

/// The theme's folder, from the ember-server crate's manifest directory.
pub const THEME_DIR: &str = "../../extensions/vscode-darkpyonix-theme";
/// The VSIX's file name in `OUT_DIR`.
pub const FILE_NAME: &str = "darkpyonix-theme.vsix";

fn read(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    std::fs::read(dir.join(name)).map_err(|e| format!("{}: {e}", dir.join(name).display()))
}

/// `s` for XML text and attribute values.
fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The content type of an entry, by its extension.
fn content_type(ext: &str) -> &'static str {
    match ext {
        "json" => "application/json",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "vsixmanifest" => "text/xml",
        _ => "application/octet-stream",
    }
}

fn manifest(package: &serde_json::Value) -> Result<String, String> {
    let field = |k: &str| package.get(k).and_then(serde_json::Value::as_str);
    let required = |k: &str| field(k).ok_or_else(|| format!("package.json has no {k}"));
    let publisher = required("publisher")?;
    let name = required("name")?;
    let version = required("version")?;
    let display_name = field("displayName").unwrap_or(name);
    let description = field("description").unwrap_or("");
    let engine = package
        .get("engines")
        .and_then(|e| e.get("vscode"))
        .and_then(serde_json::Value::as_str)
        .ok_or("package.json has no engines.vscode")?;
    let categories = package
        .get("categories")
        .and_then(serde_json::Value::as_array)
        .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>().join(","))
        .unwrap_or_default();
    Ok(format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Identity Language="en-US" Id="{name}" Version="{version}" Publisher="{publisher}" />
    <DisplayName>{display_name}</DisplayName>
    <Description xml:space="preserve">{description}</Description>
    <Tags>theme,color-theme</Tags>
    <Categories>{categories}</Categories>
    <GalleryFlags>Public</GalleryFlags>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="{engine}" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionDependencies" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionPack" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value="ui,workspace" />
      <Property Id="Microsoft.VisualStudio.Code.LocalizedLanguages" Value="" />
    </Properties>
    <License>extension/LICENSE.txt</License>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code" />
  </Installation>
  <Dependencies />
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/readme.md" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Changelog" Path="extension/changelog.md" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.License" Path="extension/LICENSE.txt" Addressable="true" />
  </Assets>
</PackageManifest>
"#,
        name = xml(name),
        version = xml(version),
        publisher = xml(publisher),
        display_name = xml(display_name),
        description = xml(description),
        categories = xml(&categories),
        engine = xml(engine),
    ))
}

/// The VSIX of the theme in `dir`: package.json, themes/*, README.md, LICENSE and CHANGELOG.md.
pub fn pack(dir: &Path) -> Result<Vec<u8>, String> {
    let package_bytes = read(dir, "package.json")?;
    let package: serde_json::Value =
        serde_json::from_slice(&package_bytes).map_err(|e| format!("{}: {e}", dir.join("package.json").display()))?;
    let manifest = manifest(&package)?;

    let mut files: Vec<(String, Vec<u8>)> = vec![
        ("extension/package.json".into(), package_bytes),
        ("extension/readme.md".into(), read(dir, "README.md")?),
        ("extension/changelog.md".into(), read(dir, "CHANGELOG.md")?),
        ("extension/LICENSE.txt".into(), read(dir, "LICENSE")?),
    ];
    let themes = dir.join("themes");
    for entry in std::fs::read_dir(&themes).map_err(|e| format!("{}: {e}", themes.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", themes.display()))?;
        if !entry.file_type().map_err(|e| format!("{}: {e}", entry.path().display()))?.is_file() {
            continue;
        }
        let name = entry.file_name().into_string().map_err(|n| format!("not UTF-8: {n:?}"))?;
        let bytes = std::fs::read(entry.path()).map_err(|e| format!("{}: {e}", entry.path().display()))?;
        files.push((format!("extension/themes/{name}"), bytes));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut types = BTreeMap::new();
    types.insert("vsixmanifest", content_type("vsixmanifest"));
    for (name, _) in &files {
        if let Some((_, ext)) = name.rsplit_once('.') {
            types.insert(ext, content_type(ext));
        }
    }
    let mut content_types = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
    );
    for (ext, ty) in types {
        content_types.push_str(&format!("<Default Extension=\".{}\" ContentType=\"{ty}\"/>", xml(ext)));
    }
    content_types.push_str("</Types>\n");

    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::DEFAULT)
        .system(zip::System::Unix)
        .unix_permissions(0o644);
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let top = [("extension.vsixmanifest".to_string(), manifest.into_bytes()), ("[Content_Types].xml".to_string(), content_types.into_bytes())];
    for (name, bytes) in top.iter().chain(files.iter()) {
        zip.start_file(name.as_str(), options).map_err(|e| format!("{name}: {e}"))?;
        zip.write_all(bytes).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(zip.finish().map_err(|e| format!("VSIX: {e}"))?.into_inner())
}
