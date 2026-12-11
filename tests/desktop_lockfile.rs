//! The desktop crate's own lock file still covers the workspace crates it
//! links (PERSO-440).
//!
//! `clients/desktop/src-tauri` is outside the workspace and carries its own
//! `Cargo.lock`, which the Mac builds with `--locked`. It links `mp-core`,
//! `mp-client` and `mp-protocol` by path, so a dependency added to one of
//! them lands in the workspace's lock file at once and in the desktop's only
//! when someone resolves that crate again. Until then the desktop does not
//! build, and it builds only on the Mac, where the change is seen last; and a
//! version the workspace takes for granted may not even resolve against the
//! desktop's other pins (`toml_edit` 0.22.27 needs a `toml_datetime` the
//! desktop holds at 0.6.3 through Tauri). This test reads both from here: every
//! non-optional registry dependency a linked crate's manifest names is among
//! that crate's dependencies in the desktop lock file.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_toml(path: &Path) -> toml::Table {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    text.parse()
        .unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()))
}

/// The package names a manifest's `[dependencies]` names that the crate
/// always takes from the registry: no path dependency, no optional one.
fn registry_dependencies(manifest: &toml::Table) -> Vec<String> {
    let Some(deps) = manifest.get("dependencies").and_then(|d| d.as_table()) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for (key, spec) in deps {
        let (package, path, optional) = match spec.as_table() {
            Some(spec) => (
                spec.get("package").and_then(|p| p.as_str()).unwrap_or(key),
                spec.contains_key("path"),
                spec.get("optional")
                    .and_then(|o| o.as_bool())
                    .unwrap_or(false),
            ),
            None => (key.as_str(), false, false),
        };
        if !path && !optional {
            names.push(package.to_string());
        }
    }
    names.sort();
    names
}

#[test]
fn the_desktop_lock_file_covers_every_dependency_of_the_crates_it_links() {
    let root = repo_root();
    let lock = read_toml(&root.join("clients/desktop/src-tauri/Cargo.lock"));
    let packages = lock["package"].as_array().expect("a package list");
    let mut missing = Vec::new();
    for (name, dir) in [
        ("mp-core", "crates/mp-core"),
        ("mp-client", "crates/mp-client"),
        ("mp-protocol", "crates/mp-protocol"),
    ] {
        let entry = packages
            .iter()
            .filter_map(|p| p.as_table())
            .find(|p| p["name"].as_str() == Some(name) && !p.contains_key("source"))
            .unwrap_or_else(|| panic!("{name} is not in the desktop lock file"));
        // `toml 0.8.23` when the lock holds two versions of `toml`.
        let locked: Vec<&str> = entry
            .get("dependencies")
            .and_then(|d| d.as_array())
            .map(|deps| {
                deps.iter()
                    .filter_map(|d| d.as_str())
                    .filter_map(|d| d.split(' ').next())
                    .collect()
            })
            .unwrap_or_default();
        let manifest = read_toml(&root.join(dir).join("Cargo.toml"));
        for dependency in registry_dependencies(&manifest) {
            if !locked.contains(&dependency.as_str()) {
                missing.push(format!("{name} -> {dependency}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "clients/desktop/src-tauri/Cargo.lock lacks these dependencies of the crates it links; \
         resolve the desktop crate again, on a version its other pins accept:\n{}",
        missing.join("\n")
    );
}
