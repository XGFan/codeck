//! Which way the crates depend on each other: read from their manifests.

use std::path::Path;

fn deps(krate: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(krate)
        .join("Cargo.toml");
    let text = std::fs::read_to_string(path).unwrap();
    let mut section = "";
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with('[') {
            section = line.trim();
        } else if section.ends_with("dependencies]")
            && let Some((name, _)) = line.split_once(['=', '.'])
        {
            out.push(name.trim().to_string());
        }
    }
    out
}

#[test]
fn crates_depend_one_way() {
    for (krate, banned) in [
        (
            "transcript",
            &["rusqlite", "tauri", "codeck-core", "codeck-host"][..],
        ),
        ("codeck-core", &["tauri", "codeck-host"]),
        ("codeck-host", &["tauri"]),
        (
            "ccrpc",
            &["rusqlite", "tauri", "codeck-core", "codeck-host"],
        ),
    ] {
        let deps = deps(krate);
        assert!(!deps.is_empty(), "{krate}: no dependencies read");
        for b in banned {
            assert!(!deps.iter().any(|d| d == b), "{krate} 不依赖 {b}");
        }
    }
}
