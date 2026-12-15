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

fn run_init(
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
        .arg("--verbose")
        .arg("--toolchain")
        .arg("upstream")
        .arg("--test-language")
        .arg("none")
        .arg("--template")
        .arg("minimal")
        .args(extra_args)
        .current_dir(work_dir)
        .env("PATH", path_env)
        .env("HOME", home_dir)
        .env("USERPROFILE", home_dir)
        .env("GIT_AUTHOR_NAME", "Quasar Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Quasar Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");

    Ok(cmd.output()?)
}

#[test]
fn init_no_git_skips_git_progress_output_and_repo_creation() -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let home_dir = temp.path().join("home");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&home_dir)?;

    let output = run_init(
        temp.path(),
        &home_dir,
        &bin_dir,
        "no-git-demo",
        &["--no-git"],
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "quasar init --no-git should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !temp.path().join("no-git-demo").join(".git").exists(),
        "generated project should not contain a .git directory"
    );

    let combined = format!("{stdout}\n{stderr}");
    assert!(
        !combined.contains("Configuring git"),
        "output should not claim git is being configured:\n{combined}"
    );
    assert!(
        !combined.contains("Git setup complete"),
        "output should not claim git setup completed:\n{combined}"
    );

    Ok(())
}

#[test]
fn init_default_reports_git_setup_and_creates_repo() -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let home_dir = temp.path().join("home");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&home_dir)?;

    let output = run_init(temp.path(), &home_dir, &bin_dir, "with-git-demo", &[])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "quasar init should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        temp.path().join("with-git-demo").join(".git").exists(),
        "generated project should contain a .git directory"
    );

    let combined = format!("{stdout}\n{stderr}");
    assert!(
        combined.contains("Configuring git..."),
        "normal init output should report configuring git:\n{combined}"
    );
    assert!(
        combined.contains("Git setup complete"),
        "normal init output should report git setup complete:\n{combined}"
    );

    Ok(())
}
