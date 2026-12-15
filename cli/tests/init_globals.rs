use {
    std::{env, error::Error, fs, path::Path, process::Command},
    tempfile::tempdir,
};

fn setup_fake_toolchain(bin_dir: &Path) -> Result<std::ffi::OsString, Box<dyn Error>> {
    fs::create_dir_all(bin_dir)?;

    let linker_name = if cfg!(windows) {
        "sbpf-linker.exe"
    } else {
        "sbpf-linker"
    };
    let linker_path = bin_dir.join(linker_name);
    fs::write(&linker_path, "#!/bin/sh\nexit 0\n")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&linker_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&linker_path, perms)?;
    }

    let mut paths = vec![bin_dir.to_path_buf()];
    if let Some(existing) = env::var_os("PATH") {
        paths.extend(env::split_paths(&existing));
    }
    Ok(env::join_paths(paths)?)
}

fn run_yes_init(
    work_dir: &Path,
    home_dir: &Path,
    bin_dir: &Path,
    project_name: &str,
    extra_args: &[&str],
) -> Result<std::process::Output, Box<dyn Error>> {
    let path_env = setup_fake_toolchain(bin_dir)?;

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_quasar"));
    cmd.arg("init")
        .arg(project_name)
        .arg("--yes")
        .args(extra_args)
        .current_dir(work_dir)
        .env("PATH", path_env)
        .env("HOME", home_dir)
        .env("USERPROFILE", home_dir);

    Ok(cmd.output()?)
}

const EXPLICIT_ARGS: &[&str] = &[
    "--toolchain",
    "upstream",
    "--test-language",
    "rust",
    "--rust-framework",
    "mollusk",
    "--template",
    "minimal",
    "--no-git",
];

#[test]
fn explicit_non_interactive_init_leaves_existing_global_config_unchanged(
) -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let home_dir = temp.path().join("home");
    let bin_dir = temp.path().join("bin");
    let config_dir = home_dir.join(".quasar");
    fs::create_dir_all(&config_dir)?;

    let config_path = config_dir.join("config.toml");
    let initial_contents = b"# user global config\n[defaults]\ntoolchain = \"solana\"\ntest_language = \"typescript\"\nts_sdk = \"web3.js\"\ntemplate = \"full\"\ngit = \"commit\"\npackage_manager = \"pnpm\"\n\n[ui]\nanimation = true\ncolor = true\n";
    fs::write(&config_path, initial_contents)?;

    let before_bytes = fs::read(&config_path)?;
    let output = run_yes_init(
        temp.path(),
        &home_dir,
        &bin_dir,
        "explicit-demo",
        EXPLICIT_ARGS,
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "quasar init --yes should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let after_bytes = fs::read(&config_path)?;
    assert_eq!(
        before_bytes, after_bytes,
        "global config must remain byte-for-byte unchanged"
    );

    Ok(())
}

#[test]
fn non_interactive_init_using_saved_defaults_leaves_global_config_unchanged(
) -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let home_dir = temp.path().join("home");
    let bin_dir = temp.path().join("bin");
    let config_dir = home_dir.join(".quasar");
    fs::create_dir_all(&config_dir)?;

    let config_path = config_dir.join("config.toml");
    let initial_contents = b"# keep exact formatting\n[defaults]\ntoolchain = \"upstream\"\ntest_language = \"rust\"\nrust_framework = \"quasar-svm\"\ntemplate = \"minimal\"\ngit = \"skip\"\n\n[ui]\nanimation = true\ncolor = true\n";
    fs::write(&config_path, initial_contents)?;

    let before_bytes = fs::read(&config_path)?;
    let output = run_yes_init(temp.path(), &home_dir, &bin_dir, "defaults-demo", &[])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "quasar init --yes using saved defaults should \
         succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let after_bytes = fs::read(&config_path)?;
    assert_eq!(
        before_bytes, after_bytes,
        "global config must remain byte-for-byte unchanged when --yes uses saved defaults"
    );

    Ok(())
}

#[test]
fn explicit_non_interactive_init_does_not_create_missing_global_config(
) -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let home_dir = temp.path().join("home");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&home_dir)?;

    let config_path = home_dir.join(".quasar").join("config.toml");
    assert!(!config_path.exists());

    let output = run_yes_init(
        temp.path(),
        &home_dir,
        &bin_dir,
        "no-config-demo",
        EXPLICIT_ARGS,
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "quasar init --yes should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !config_path.exists(),
        "global config file must not be created by explicit non-interactive init"
    );

    Ok(())
}
