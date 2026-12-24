use {
    crate::{error::CliError, style},
    serde::Deserialize,
    std::{
        collections::HashSet,
        fs,
        path::{Path, PathBuf},
        process::{Command, Stdio},
    },
};

/// Read rustflags from .cargo/config.toml for the bpfel-unknown-none target.
pub(super) fn read_target_rustflags() -> Vec<String> {
    let config_path = Path::new(".cargo").join("config.toml");
    let Ok(contents) = fs::read_to_string(&config_path) else { return vec![] };
    let Ok(value) = contents.parse::<toml::Value>() else { return vec![] };
    value
        .get("target")
        .and_then(|t| t.get("bpfel-unknown-none"))
        .and_then(|t| t.get("rustflags"))
        .and_then(|f| f.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

pub(super) fn ensure_lockfile(sp: &indicatif::ProgressBar) -> Result<(), CliError> {
    let lock_path = Path::new("Cargo.lock");
    let lock_exists = lock_path.exists();

    let needs_refresh = !lock_exists
        || fs::metadata(lock_path).and_then(|m| m.modified()).ok().is_none_or(|lock_t| {
            workspace_manifest_paths().is_none_or(|paths| {
                paths
                    .into_iter()
                    .filter_map(|path| fs::metadata(path).and_then(|m| m.modified()).ok())
                    .any(|manifest_t| manifest_t > lock_t)
            })
        });

    if !needs_refresh {
        return Ok(());
    }

    let result = Command::new("cargo")
        .args(["generate-lockfile", "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();

    let failed = match result {
        Ok(o) if o.status.success() => return Ok(()),
        Ok(o) => String::from_utf8_lossy(&o.stderr).into_owned(),
        Err(e) => e.to_string(),
    };

    if !lock_exists {
        sp.finish_and_clear();
        let mut message = String::from("failed to generate Cargo.lock");
        let failed = failed.trim();
        if !failed.is_empty() {
            message.push('\n');
            message.push_str(failed);
        }
        message.push_str(
            "\n\nThe Solana toolchain bundles an older cargo that cannot resolve\nsome newer \
             crate versions. Ensure your system cargo is up to date:\n  rustup update",
        );
        return Err(CliError::message(message));
    }

    eprintln!(
        "  {}",
        style::dim("warning: could not refresh Cargo.lock; building with existing lockfile")
    );
    Ok(())
}

pub(super) fn missing_sbpf_linker() -> CliError {
    CliError::message(
        "sbpf-linker not found on PATH.\n\n  Install platform-tools first:\n    git clone https://github.com/anza-xyz/platform-tools\n    cd platform-tools\n    cargo install-with-gallery",
    )
}

fn workspace_manifest_paths() -> Option<Vec<PathBuf>> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .ok()
        .filter(|output| output.status.success())?;

    let metadata: CargoMetadata = serde_json::from_slice(&output.stdout).ok()?;
    let workspace_members: HashSet<_> = metadata.workspace_members.into_iter().collect();
    Some(
        metadata
            .packages
            .into_iter()
            .filter(|pkg| workspace_members.contains(&pkg.id))
            .map(|pkg| pkg.manifest_path)
            .collect(),
    )
}

#[derive(Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoMetadataPackage>,
    workspace_members: Vec<String>,
}

#[derive(Deserialize)]
struct CargoMetadataPackage {
    id: String,
    manifest_path: PathBuf,
}
