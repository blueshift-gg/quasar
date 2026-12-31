use {
    crate::{
        config::QuasarConfig,
        error::{CliError, CliResult},
        rpc, style, utils,
    },
    std::{
        path::PathBuf,
        process::{Command, Stdio},
    },
};

pub fn run(
    program_keypair: Option<PathBuf>,
    upgrade_authority: Option<PathBuf>,
    keypair: Option<PathBuf>,
    url: Option<String>,
    skip_build: bool,
    no_idl: bool,
    priority_fee: Option<u64>,
) -> CliResult {
    let config = QuasarConfig::load()?;
    let name = &config.project.name;

    if !skip_build {
        crate::build::run(false, false, false, None)?;
    }

    let Some(so_path) = utils::find_so(&config, false) else {
        return Err(CliError::message(format!(
            "no compiled binary found for \"{name}\"\n\n  Run quasar build first."
        )));
    };

    let keypair_path = program_keypair.unwrap_or_else(|| {
        let module = config.module_name();
        utils::find_in_deploy(&format!("{name}-keypair.json"))
            .or_else(|| utils::find_in_deploy(&format!("{module}-keypair.json")))
            .unwrap_or_else(|| {
                PathBuf::from("target").join("deploy").join(format!("{name}-keypair.json"))
            })
    });

    if !keypair_path.exists() {
        return Err(CliError::message(format!(
            "program keypair not found: {}\n\n  Run quasar keys new to generate one, or pass \
             --program-keypair explicitly.",
            keypair_path.display()
        )));
    }

    // Resolve the target cluster once so `solana program deploy` and the post-deploy
    // PMP IDL upload always target the exact same RPC endpoint.
    let effective_url = rpc::resolve_rpc_url(url.as_deref())?;

    let sp = style::spinner("Deploying...");

    let mut cmd = Command::new("solana");
    cmd.args([
        "program",
        "deploy",
        so_path.to_str().unwrap_or_default(),
        "--program-id",
        keypair_path.to_str().unwrap_or_default(),
        "--url",
        &effective_url,
    ]);

    if let Some(authority) = &upgrade_authority {
        cmd.args(["--upgrade-authority", authority.to_str().unwrap_or_default()]);
    }

    if let Some(payer) = &keypair {
        cmd.args(["--keypair", payer.to_str().unwrap_or_default()]);
    }

    let output = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output();

    sp.finish_and_clear();

    match output {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);

            let parsed_program_id = stdout
                .lines()
                .find(|l| l.contains("Program Id:"))
                .and_then(|l| l.split(':').nth(1))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            let resolved_program_id = match parsed_program_id {
                Some(id) => Some(id),
                None => crate::keys::read_program_id(&keypair_path).ok(),
            };

            let display_id = resolved_program_id.as_deref().unwrap_or("(unknown)");
            println!("\n  {}", style::success(&format!("Deployed to {}", style::bold(display_id))));

            if !no_idl {
                match (resolved_program_id.as_deref(), crate::idl::find_project_idl(&config)) {
                    (Some(program_id), Some(idl_path)) => {
                        // Match `solana program deploy` signer roles: upgrade_authority signs for
                        // the program, while payer defaults to `--keypair` or Solana CLI config.
                        let authority_kp = upgrade_authority.as_deref().or(keypair.as_deref());
                        let payer_kp = keypair.as_deref();
                        if let Err(err) = crate::idl::upload_for_deploy(
                            program_id,
                            &idl_path,
                            authority_kp,
                            payer_kp,
                            &effective_url,
                            priority_fee,
                        ) {
                            let mut signer_flags = String::new();
                            if let Some(auth) = authority_kp {
                                signer_flags.push_str(&format!(" -k {}", auth.display()));
                            }
                            if let Some(payer) = payer_kp
                                && authority_kp != Some(payer)
                            {
                                signer_flags.push_str(&format!(" --payer {}", payer.display()));
                            }
                            eprintln!(
                                "  {}",
                                style::warn(&format!(
                                    "Program deployed, but IDL upload failed: {err}\n  Retry \
                                     with: quasar idl init {program_id} -f {}{signer_flags} -u \
                                     {effective_url} (or `quasar idl upgrade`)",
                                    idl_path.display()
                                ))
                            );
                        }
                    }
                    (Some(_), None) => {
                        println!(
                            "  {}",
                            style::warn(
                                "No IDL file found in target/idl/; skipping IDL upload. Run \
                                 `quasar build` or pass --no-idl."
                            )
                        );
                    }
                    (None, _) => {
                        println!(
                            "  {}",
                            style::warn(
                                "Could not determine deployed program ID; skipping IDL upload."
                            )
                        );
                    }
                }
            }

            println!();
            Ok(())
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            let stdout = String::from_utf8_lossy(&o.stdout);
            let mut message = String::new();
            if !stderr.is_empty() {
                message.push_str(stderr.trim_end());
            }
            if !stdout.is_empty() {
                if !message.is_empty() {
                    message.push('\n');
                }
                message.push_str(stdout.trim_end());
            }
            if !message.is_empty() {
                message.push_str("\n\n");
            }
            message.push_str("deploy failed");
            Err(CliError::process_failure(message, o.status.code().unwrap_or(1)))
        }
        Err(e) => Err(CliError::message(format!(
            "failed to run solana program deploy: {e}\n\n  Make sure the solana CLI is installed \
             and configured."
        ))),
    }
}
