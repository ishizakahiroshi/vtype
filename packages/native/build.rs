// Takes the desktop app's strings from the extension's dictionaries, which stay the one place a
// user-facing string lives (parent plan D22). Only keys that start with `native_` are taken.
//
// The build fails when en and ja do not have the same `native_` keys, or when the Rust source
// asks for a key (`t("native_…")` / `t_with("native_…"`) that the dictionaries do not have.
// A typo in a key would otherwise show the key itself to the user.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const LOCALES: [&str; 2] = ["en", "ja"];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let locales_dir = manifest_dir.join("../extension/_locales");
    println!("cargo:rerun-if-changed=src");

    let mut tables: BTreeMap<&str, BTreeMap<String, String>> = BTreeMap::new();
    for code in LOCALES {
        let path = locales_dir.join(code).join("messages.json");
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let json: serde_json::Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()));
        let mut table = BTreeMap::new();
        for (key, entry) in json.as_object().expect("messages.json must be an object") {
            if !key.starts_with("native_") {
                continue;
            }
            let message =
                entry.get("message").and_then(|m| m.as_str()).unwrap_or_else(|| panic!("{code}/{key} has no message"));
            table.insert(key.clone(), message.to_string());
        }
        tables.insert(code, table);
    }

    let en: Vec<&String> = tables["en"].keys().collect();
    for code in LOCALES {
        let keys: Vec<&String> = tables[code].keys().collect();
        if keys != en {
            let missing: Vec<_> = en.iter().filter(|k| !tables[code].contains_key(k.as_str())).collect();
            let extra: Vec<_> = keys.iter().filter(|k| !tables["en"].contains_key(k.as_str())).collect();
            panic!("_locales/{code} does not have the same native_ keys as en (missing {missing:?}, extra {extra:?})");
        }
    }

    let mut used = Vec::new();
    collect_used_keys(&manifest_dir.join("src"), &mut used);
    for key in &used {
        for code in LOCALES {
            if !tables[code].contains_key(key) {
                panic!("the source uses {key}, which _locales/{code}/messages.json does not have");
            }
        }
    }

    let mut out = String::new();
    for code in LOCALES {
        out.push_str(&format!("pub static {}: &[(&str, &str)] = &[\n", code.to_uppercase()));
        for (key, message) in &tables[code] {
            out.push_str(&format!("    ({key:?}, {message:?}),\n"));
        }
        out.push_str("];\n");
    }
    let dest = PathBuf::from(env::var("OUT_DIR").unwrap()).join("native_messages.rs");
    fs::write(dest, out).unwrap();

    embed_speech_page(&manifest_dir.join("../extension/dist-desktop"));
    windows_resources(&manifest_dir);
}

/// The icon Explorer shows for vtype.exe (the extension's, assets/icons/favicon.ico: 16, 32, 48
/// and 256 px), and the version details on its Properties page (from Cargo.toml). Windows builds
/// only; the resource compiler comes with the Windows SDK that the MSVC toolchain needs anyway.
fn windows_resources(manifest_dir: &Path) {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Built from components rather than "../..": the resource compiler gets a plain path.
    let repo = manifest_dir.parent().and_then(Path::parent).expect("packages/native sits two levels down");
    let icon = repo.join("assets").join("icons").join("favicon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=Cargo.toml");
    winresource::WindowsResource::new()
        .set_icon(&icon.to_string_lossy())
        .compile()
        .unwrap_or_else(|e| panic!("cannot embed the icon and version details into vtype.exe: {e}"));
}

/// The speech page the daemon serves on 127.0.0.1 (standalone plan C2 / C3), built by
/// packages/extension/build.mjs into dist-desktop/. Every file is compiled in with its path and
/// Content-Type; a missing directory fails the build rather than shipping an empty page.
fn embed_speech_page(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    if !dir.join("speech.html").is_file() {
        panic!(
            "{} is missing: the speech page is built by the extension. Run `pnpm install` and \
             `pnpm -r build` at the repository root first.",
            dir.display()
        );
    }
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files);
    files.sort();
    let mut out = String::from("pub static SPEECH_ASSETS: &[(&str, &str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        println!("cargo:rerun-if-changed={}", abs.display());
        let content_type = if rel.ends_with(".html") {
            "text/html; charset=utf-8"
        } else if rel.ends_with(".js") {
            "text/javascript; charset=utf-8"
        } else if rel.ends_with(".png") {
            "image/png"
        } else if rel.ends_with(".txt") || rel.ends_with(".md") {
            "text/plain; charset=utf-8"
        } else {
            "application/octet-stream"
        };
        out.push_str(&format!("    ({rel:?}, {content_type:?}, include_bytes!({:?})),\n", abs.display().to_string()));
    }
    out.push_str("];\n");
    let dest = PathBuf::from(env::var("OUT_DIR").unwrap()).join("speech_assets.rs");
    fs::write(dest, out).unwrap();
}

fn collect_files(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        // The extension's build writes plain files. A link would compile in whatever it points at.
        if entry.file_type().is_ok_and(|t| t.is_symlink()) {
            panic!("{} is a link; run `pnpm -r build` at the repository root again", path.display());
        }
        if path.is_dir() {
            collect_files(root, &path, files);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>();
            files.push((rel.join("/"), path));
        }
    }
}

fn collect_used_keys(dir: &Path, used: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_used_keys(&path, used);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = fs::read_to_string(&path).unwrap_or_default();
            for needle in ["t(\"", "t_with(\""] {
                let mut rest = text.as_str();
                while let Some(i) = rest.find(needle) {
                    let before = rest[..i].chars().last();
                    rest = &rest[i + needle.len()..];
                    if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let end = rest.find('"').unwrap_or(0);
                    let key = &rest[..end];
                    // Only real keys; a doc comment's `t("native_…")` is not one.
                    let is_key =
                        key.len() > "native_".len() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                    if key.starts_with("native_") && is_key && !used.iter().any(|k| k == key) {
                        used.push(key.to_string());
                    }
                }
            }
        }
    }
}
