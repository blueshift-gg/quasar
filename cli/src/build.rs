#[path = "build_diagnostics.rs"]
mod diagnostics;
#[path = "build_lockfile.rs"]
mod lockfile;
#[path = "build_watch.rs"]
mod watch;

pub(crate) use watch::{poll_delay, watch_loop};
/// Match the compiler used by the workspace benchmark and verification gate.
const PLATFORM_TOOLS_VERSION: &str = "v1.57";
use {
    crate::{
        config::{QuasarConfig, ToolchainConfig},
        error::{CliError, CliResult},
        style, toolchain, utils,
    },
    diagnostics::{extract_warnings, format_build_errors},
    lockfile::{ensure_lockfile, missing_sbpf_linker, read_target_rustflags},
    std::{
        fs,
        path::{Path, PathBuf},
        process::{Command, ExitStatus, Output, Stdio},
        time::Instant,
    },
};

enum BuildResult {
    Captured(Output),
    Streamed(ExitStatus),
}

fn solana_build_command(toolchain: &ToolchainConfig) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.args([
        "build-sbf",
        "--tools-version",
        toolchain.tools_version.as_deref().unwrap_or(PLATFORM_TOOLS_VERSION),
        "--arch",
        toolchain.arch.as_deref().unwrap_or("v3"),
    ]);
    cmd
}

pub fn run(debug: bool, verbose: bool, watch: bool, features: Option<String>) -> CliResult {
    if watch {
        run_watch(debug, verbose, features);
    }

    run_once(debug, verbose, features.as_deref())
}

fn run_once(debug: bool, verbose: bool, features: Option<&str>) -> CliResult {
    let config = QuasarConfig::load()?;
    let clients_path = config.client_path();
    let start = Instant::now();
    let mut progress = style::Progress::new(verbose);

    let languages = config.client_languages();
    let crate_root = utils::find_program_crate(&config);
    progress.step("Generating IDL and clients...");
    let idl = crate::idl::generate_with_features(&crate_root, &languages, &clients_path, features)?;
    progress.done("Generated IDL and clients");
    progress.step("Linting program surface...");
    crate::lint::run_for_build(&crate_root, &idl)?;
    progress.done("Linted program surface");

    if verbose {
        eprintln!("  {}", style::step("Building program..."));
    }
    let sp = if verbose { indicatif::ProgressBar::hidden() } else { style::spinner("Building...") };

    if config.is_solana_toolchain() {
        toolchain::check_build_sbf().map_err(|e| {
            sp.finish_and_clear();
            CliError::message(e)
        })?;
        ensure_lockfile(&sp)?;
    }

    // In a workspace, scope the build to the program crate so we don't try
    // to compile CLIs, test suites, or other members for the BPF target.
    let manifest = crate_root.join("Cargo.toml");
    let scoped = manifest.exists() && crate_root != Path::new(".");

    let output = if config.is_solana_toolchain() {
        let mut cmd = solana_build_command(&config.toolchain);
        if scoped {
            cmd.args(["--manifest-path", &manifest.to_string_lossy()]);
        }
        if debug {
            cmd.arg("--debug");
        }
        if let Some(f) = features {
            cmd.args(["--features", f]);
        }
        run_build_command(&mut cmd, verbose)
    } else {
        if !toolchain::has_sbpf_linker() {
            sp.finish_and_clear();
            return Err(missing_sbpf_linker());
        }

        let mut cmd = Command::new("cargo");
        if debug {
            let mut flags = read_target_rustflags();
            flags.extend(["-C", "link-arg=--btf", "-C", "debuginfo=2"].map(str::to_owned));
            cmd.env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"));
        }
        cmd.args(["+nightly", "build-bpf"]);
        if scoped {
            cmd.args(["--manifest-path", &manifest.to_string_lossy()]);
        }
        if let Some(f) = features {
            cmd.args(["--features", f]);
        }
        run_build_command(&mut cmd, verbose)
    };

    sp.finish_and_clear();
    progress.clear();

    match output {
        Ok(BuildResult::Captured(o)) if o.status.success() => {
            let elapsed = start.elapsed();

            if !config.is_solana_toolchain() {
                let program = config.module_name();
                let src = PathBuf::from("target")
                    .join("bpfel-unknown-none")
                    .join("release")
                    .join(format!("lib{program}.so"));
                let dest_dir = PathBuf::from("target").join("deploy");
                fs::create_dir_all(&dest_dir)?;
                let dest = dest_dir.join(format!("lib{program}.so"));
                fs::copy(&src, &dest).map_err(|e| {
                    eprintln!(
                        "  {}",
                        style::fail(&format!("failed to copy {}: {e}", src.display()))
                    );
                    e
                })?;
            }

            // Show warnings even on success
            let stderr = String::from_utf8_lossy(&o.stderr);
            let warnings = extract_warnings(&stderr);
            if !warnings.is_empty() {
                eprintln!();
                for line in &warnings {
                    eprintln!("  {line}");
                }
            }

            let so_path = utils::find_so(&config, false);
            let size_info = so_path
                .and_then(|p| {
                    let meta = fs::metadata(&p).ok()?;
                    let new_size = meta.len();
                    let delta = size_delta(&p, new_size);
                    save_last_size(&p, new_size);
                    Some(format!(" ({}{delta})", style::dim(&style::human_size(new_size))))
                })
                .unwrap_or_default();

            println!(
                "  {}",
                style::success(&format!(
                    "Build complete in {}{size_info}",
                    style::bold(&style::human_duration(elapsed))
                ))
            );
            Ok(())
        }
        Ok(BuildResult::Captured(o)) => {
            let elapsed = start.elapsed();
            let stderr = String::from_utf8_lossy(&o.stderr);
            Err(CliError::process_failure(
                format_build_errors(&stderr, elapsed),
                o.status.code().unwrap_or(1),
            ))
        }
        Ok(BuildResult::Streamed(status)) if status.success() => {
            let elapsed = start.elapsed();

            if !config.is_solana_toolchain() {
                let program = config.module_name();
                let src = PathBuf::from("target")
                    .join("bpfel-unknown-none")
                    .join("release")
                    .join(format!("lib{program}.so"));
                let dest_dir = PathBuf::from("target").join("deploy");
                fs::create_dir_all(&dest_dir)?;
                let dest = dest_dir.join(format!("lib{program}.so"));
                fs::copy(&src, &dest).map_err(|e| {
                    eprintln!(
                        "  {}",
                        style::fail(&format!("failed to copy {}: {e}", src.display()))
                    );
                    e
                })?;
            }

            let so_path = utils::find_so(&config, false);
            let size_info = so_path
                .and_then(|p| {
                    let meta = fs::metadata(&p).ok()?;
                    let new_size = meta.len();
                    let delta = size_delta(&p, new_size);
                    save_last_size(&p, new_size);
                    Some(format!(" ({}{delta})", style::dim(&style::human_size(new_size))))
                })
                .unwrap_or_default();

            println!(
                "  {}",
                style::success(&format!(
                    "Build complete in {}{size_info}",
                    style::bold(&style::human_duration(elapsed))
                ))
            );
            Ok(())
        }
        Ok(BuildResult::Streamed(status)) => Err(CliError::process_failure(
            format!("build failed after {}", style::human_duration(start.elapsed())),
            status.code().unwrap_or(1),
        )),
        Err(e) => Err(CliError::message(format!("failed to run build command: {e}"))),
    }
}

/// Build with debug symbols only (no feature flags) for profiling.
/// Copies the .so to target/profile/ and returns the path.
pub fn profile_build() -> Result<PathBuf, crate::error::CliError> {
    let config = QuasarConfig::load()?;
    let clients_path = config.client_path();
    let start = Instant::now();

    let languages = config.client_languages();
    let crate_root = utils::find_program_crate(&config);
    crate::idl::generate(&crate_root, &languages, &clients_path)?;

    let sp = style::spinner("Profile build...");

    if config.is_solana_toolchain() {
        toolchain::check_build_sbf().map_err(|e| {
            sp.finish_and_clear();
            CliError::message(e)
        })?;
        ensure_lockfile(&sp)?;
    }

    let manifest = crate_root.join("Cargo.toml");
    let scoped = manifest.exists() && crate_root != Path::new(".");

    let output = if config.is_solana_toolchain() {
        let mut cmd = solana_build_command(&config.toolchain);
        cmd.arg("--debug");
        if scoped {
            cmd.args(["--manifest-path", &manifest.to_string_lossy()]);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()
    } else {
        if !toolchain::has_sbpf_linker() {
            sp.finish_and_clear();
            return Err(missing_sbpf_linker());
        }

        // Read existing rustflags from .cargo/config.toml and append debug flags
        let existing_flags = read_target_rustflags();
        let mut all_flags = existing_flags;
        all_flags.extend([
            "-C".to_string(),
            "link-arg=--btf".to_string(),
            "-C".to_string(),
            "debuginfo=2".to_string(),
        ]);

        // Use CARGO_ENCODED_RUSTFLAGS (0x1f-separated) which takes priority
        let encoded = all_flags.join("\x1f");
        let mut cmd = Command::new("cargo");
        cmd.env("CARGO_ENCODED_RUSTFLAGS", encoded);
        cmd.args(["+nightly", "build-bpf"]);
        if scoped {
            cmd.args(["--manifest-path", &manifest.to_string_lossy()]);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()
    };

    sp.finish_and_clear();

    match output {
        Ok(o) if o.status.success() => {
            let elapsed = start.elapsed();
            let program = config.module_name();
            let profile_dir = PathBuf::from("target").join("profile");
            fs::create_dir_all(&profile_dir)?;

            // Find the built .so and copy to target/profile/
            let src = if config.is_solana_toolchain() {
                // build-sbf --debug puts it in target/deploy/ or
                // target/sbf-solana-solana/release/
                utils::find_so(&config, false).unwrap_or_else(|| {
                    PathBuf::from("target")
                        .join("sbf-solana-solana")
                        .join("release")
                        .join(format!("{program}.so"))
                })
            } else {
                PathBuf::from("target")
                    .join("bpfel-unknown-none")
                    .join("release")
                    .join(format!("lib{program}.so"))
            };

            let dest = profile_dir.join(format!("{program}.so"));
            fs::copy(&src, &dest).map_err(|e| {
                eprintln!("  {}", style::fail(&format!("failed to copy {}: {e}", src.display())));
                e
            })?;

            let size = fs::metadata(&dest).map_or(0, |m| m.len());
            println!(
                "  {}",
                style::success(&format!(
                    "Profile build in {} ({})",
                    style::bold(&style::human_duration(elapsed)),
                    style::dim(&style::human_size(size))
                ))
            );

            Ok(dest)
        }
        Ok(o) => {
            let elapsed = start.elapsed();
            let stderr = String::from_utf8_lossy(&o.stderr);
            Err(CliError::process_failure(
                format_build_errors(&stderr, elapsed),
                o.status.code().unwrap_or(1),
            ))
        }
        Err(e) => Err(CliError::message(format!("failed to run build command: {e}"))),
    }
}

fn run_watch(debug: bool, verbose: bool, features: Option<String>) -> ! {
    watch_loop(|| run_once(debug, verbose, features.as_deref()))
}

fn run_build_command(cmd: &mut Command, verbose: bool) -> std::io::Result<BuildResult> {
    if verbose {
        let status = cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit()).status()?;
        Ok(BuildResult::Streamed(status))
    } else {
        let output = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()?;
        Ok(BuildResult::Captured(output))
    }
}

const LAST_SIZE_FILE: &str = "target/.quasar-last-size";

fn size_delta(so_path: &Path, new_size: u64) -> String {
    let key = so_path.to_string_lossy();
    let last = fs::read_to_string(LAST_SIZE_FILE)
        .ok()
        .and_then(|contents| contents.lines().find_map(|line| parse_size_entry(line, &key)));

    let Some(prev) = last else {
        return String::new();
    };

    if new_size == prev {
        return String::new();
    }

    let diff = new_size as i64 - prev as i64;
    if diff > 0 {
        format!(", {}", style::color(196, &format!("+{}", style::human_size(diff as u64))))
    } else {
        format!(", {}", style::color(83, &format!("-{}", style::human_size((-diff) as u64))))
    }
}

fn save_last_size(so_path: &Path, size: u64) {
    let key = so_path.to_string_lossy();
    let entry = format!("{key} {size}");

    // Read existing entries, replace or append
    let mut lines: Vec<String> = fs::read_to_string(LAST_SIZE_FILE)
        .unwrap_or_default()
        .lines()
        .filter(|line| !size_entry_matches(line, &key))
        .map(String::from)
        .collect();
    lines.push(entry);
    let _ = fs::write(LAST_SIZE_FILE, lines.join("\n"));
}

fn parse_size_entry(line: &str, key: &str) -> Option<u64> {
    let (entry_key, size) = line.rsplit_once(' ')?;
    (entry_key == key).then(|| size.parse().ok()).flatten()
}

fn size_entry_matches(line: &str, key: &str) -> bool {
    line.rsplit_once(' ').is_some_and(|(entry_key, _)| entry_key == key)
}

#[cfg(test)]
mod tests {
    use super::{ToolchainConfig, parse_size_entry, size_entry_matches, solana_build_command};

    #[test]
    fn solana_build_defaults_to_v3_and_honors_tools_and_arch_overrides() {
        assert!(
            include_str!("../../Makefile").contains(&format!(
                "PLATFORM_TOOLS_VERSION ?= {}\n",
                super::PLATFORM_TOOLS_VERSION
            )),
            "CLI and workspace must use the same SBF platform-tools"
        );
        for (settings, expected) in [
            ("", vec!["build-sbf", "--tools-version", "v1.57", "--arch", "v3"]),
            (
                "tools_version = 'v1.53'",
                vec!["build-sbf", "--tools-version", "v1.53", "--arch", "v3"],
            ),
            ("arch = 'v0'", vec!["build-sbf", "--tools-version", "v1.57", "--arch", "v0"]),
            (
                "tools_version = 'v1.53'\narch = 'v3'",
                vec!["build-sbf", "--tools-version", "v1.53", "--arch", "v3"],
            ),
        ] {
            let config: ToolchainConfig =
                toml::from_str(&format!("type = 'solana'\n{settings}")).unwrap();
            let command = solana_build_command(&config);
            assert_eq!(command.get_program(), "cargo");
            assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn size_entry_match_is_exact_even_for_prefix_paths() {
        let key = "target/deploy/app.so";
        let longer = "target/deploy/app.so.backup 200";

        assert_eq!(parse_size_entry(longer, key), None);
        assert!(!size_entry_matches(longer, key));
    }

    #[test]
    fn size_entry_allows_spaces_in_paths() {
        let key = "target/deploy/my app.so";
        let line = "target/deploy/my app.so 1234";

        assert_eq!(parse_size_entry(line, key), Some(1234));
        assert!(size_entry_matches(line, key));
    }
}
