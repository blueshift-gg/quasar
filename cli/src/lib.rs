use {
    clap::{ArgAction, Args, CommandFactory, Parser, Subcommand},
    std::path::PathBuf,
};

pub mod build;
pub mod cfg;
pub mod clean;
pub mod client;
pub mod config;
pub mod deploy;
pub mod dump;
pub mod error;
pub mod idl;
pub mod init;
pub mod keys;
pub mod lint;
pub mod new;
pub mod pmp;
pub mod rpc;
pub mod style;
pub mod test;
pub mod toolchain;
pub mod utils;
pub use error::CliResult;

#[derive(Parser, Debug)]
#[command(
    name = "quasar",
    version,
    about = "Build programs that execute at the speed of light",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Scaffold a new Quasar project
    Init(InitCommand),
    /// Add instructions, state, and errors to the project
    Add(AddCommand),
    /// Compile the on-chain program
    Build(BuildCommand),
    /// Run the test suite
    Test(TestCommand),
    /// Deploy the program to a cluster
    Deploy(DeployCommand),
    /// Remove build artifacts
    Clean(CleanCommand),
    /// Manage global settings
    Config(ConfigCommand),
    /// Generate and manage program IDLs (local build and on-chain PMP)
    Idl(IdlCommand),
    /// Generate client code from the program IDL
    Client(ClientCommand),
    /// Audit the program surface for pre-deploy and upgrade-safety issues
    Lint(LintCommand),
    /// Measure compute-unit usage
    Profile(ProfileCommand),
    /// Dump sBPF assembly
    Dump(DumpCommand),
    /// Manage program keypair
    Keys(KeysCommand),
    /// Generate shell completions
    Completions(CompletionsCommand),
}

#[derive(Args, Debug, Default)]
pub struct InitCommand {
    /// Project name; skips the interactive name prompt
    #[arg(value_name = "NAME")]
    pub name: Option<String>,

    /// Skip prompts and use saved defaults
    #[arg(long, short, action = ArgAction::SetTrue)]
    pub yes: bool,

    /// Skip git init and the initial commit
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_git: bool,

    /// Test language (none, rust, typescript)
    #[arg(long, value_enum)]
    pub test_language: Option<init::TestLanguage>,

    /// Rust test framework (mollusk)
    #[arg(long, value_enum)]
    pub rust_framework: Option<init::RustFramework>,

    /// TypeScript SDK (kit, web3.js)
    #[arg(long, value_enum)]
    pub ts_sdk: Option<init::TypeScriptSdk>,

    /// Project template (minimal, full)
    #[arg(long, value_enum)]
    pub template: Option<init::Template>,

    /// Toolchain (solana, upstream)
    #[arg(long, value_enum)]
    pub toolchain: Option<init::Toolchain>,

    /// Show each scaffold step as it runs
    #[arg(long, action = ArgAction::SetTrue)]
    pub verbose: bool,
}

#[derive(Args, Debug)]
pub struct AddCommand {
    /// Add a new instruction handler
    #[arg(short, long, value_name = "NAME")]
    pub instruction: Option<String>,

    /// Add a new state account
    #[arg(short, long, value_name = "NAME")]
    pub state: Option<String>,

    /// Add a new error enum
    #[arg(short, long, value_name = "NAME")]
    pub error: Option<String>,
}

#[derive(Args, Debug, Default)]
pub struct BuildCommand {
    /// Emit debug symbols (required for profiling)
    #[arg(long, action = ArgAction::SetTrue)]
    pub debug: bool,

    /// Stream the underlying build command output directly
    #[arg(long, action = ArgAction::SetTrue)]
    pub verbose: bool,

    /// Watch src/ for changes and rebuild automatically
    #[arg(long, short, action = ArgAction::SetTrue)]
    pub watch: bool,

    /// Cargo features to enable (comma-separated or repeated)
    #[arg(long, value_name = "FEATURES")]
    pub features: Option<String>,
}

#[derive(Args, Debug, Default)]
pub struct TestCommand {
    /// Build with debug symbols before testing
    #[arg(long, action = ArgAction::SetTrue)]
    pub debug: bool,

    /// Forward `--show-output` to `cargo test`
    #[arg(long, action = ArgAction::SetTrue)]
    pub show_output: bool,

    /// Only run tests whose name matches PATTERN
    #[arg(long, short, value_name = "PATTERN")]
    pub filter: Option<String>,

    /// Watch src/ for changes and re-run tests automatically
    #[arg(long, short, action = ArgAction::SetTrue)]
    pub watch: bool,

    /// Skip the build step (use existing binary)
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_build: bool,

    /// Cargo features to enable (comma-separated or repeated)
    #[arg(long, value_name = "FEATURES")]
    pub features: Option<String>,

    /// Show build/test commands as they run
    #[arg(long, action = ArgAction::SetTrue)]
    pub verbose: bool,
}

#[derive(Args, Debug, Default)]
pub struct DeployCommand {
    /// Path to a program keypair (default: target/deploy/<name>-keypair.json)
    #[arg(long, value_name = "KEYPAIR")]
    pub program_keypair: Option<PathBuf>,

    /// Upgrade authority keypair (default: Solana CLI default keypair)
    #[arg(long, value_name = "KEYPAIR")]
    pub upgrade_authority: Option<PathBuf>,

    /// Payer keypair (default: Solana CLI default keypair)
    #[arg(long, short, value_name = "KEYPAIR")]
    pub keypair: Option<PathBuf>,

    /// Cluster URL (default: Solana CLI configured cluster)
    #[arg(long, short, value_name = "URL")]
    pub url: Option<String>,

    /// Skip the build step
    #[arg(long, action = ArgAction::SetTrue)]
    pub skip_build: bool,

    /// Skip uploading the program IDL to the Program Metadata Program
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_idl: bool,

    /// Priority fee in micro-lamports per compute unit for IDL upload
    #[arg(long, value_name = "MICRO_LAMPORTS")]
    pub priority_fee: Option<u64>,
}

#[derive(Args, Debug, Default)]
pub struct CleanCommand {
    /// Also run cargo clean (removes all build artifacts)
    #[arg(long, short, action = ArgAction::SetTrue)]
    pub all: bool,
}

#[derive(Args, Debug)]
pub struct ConfigCommand {
    #[command(subcommand)]
    pub action: Option<ConfigAction>,
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Read a single config value
    Get {
        /// Config key (e.g. ui.animation, defaults.toolchain, defaults.git)
        #[arg(value_name = "KEY")]
        key: String,
    },
    /// Write a config value
    Set {
        /// Config key
        #[arg(value_name = "KEY")]
        key: String,
        /// New value
        #[arg(value_name = "VALUE")]
        value: String,
    },
    /// Print every config value
    List,
    /// Restore factory defaults
    Reset,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdlCompression {
    /// Zlib compression (PMP default)
    #[default]
    Zlib,
    /// Store uncompressed UTF-8 JSON
    None,
}

impl From<IdlCompression> for pmp::Compression {
    fn from(value: IdlCompression) -> Self {
        match value {
            IdlCompression::Zlib => Self::Zlib,
            IdlCompression::None => Self::None,
        }
    }
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct IdlCommand {
    #[command(subcommand)]
    pub action: Option<IdlAction>,

    /// Path to the program crate directory (shorthand for `quasar idl build <PATH>`)
    #[arg(value_name = "PATH")]
    pub crate_path: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum IdlAction {
    /// Generate the IDL JSON and Rust client for a program crate
    Build(IdlBuildArgs),
    /// Initialize an on-chain IDL account via the Program Metadata Program (PMP)
    Init(IdlUploadArgs),
    /// Upgrade an existing on-chain IDL account via the Program Metadata Program (PMP)
    Upgrade(IdlUploadArgs),
    /// Fetch an on-chain IDL from the Program Metadata Program (PMP)
    Fetch(IdlFetchArgs),
    /// Close an on-chain IDL metadata account (or stranded PMP buffer) and reclaim rent lamports
    Close(IdlCloseArgs),
    /// Update or clear the authority on a canonical on-chain IDL metadata account
    SetAuthority(IdlSetAuthorityArgs),
}

#[derive(Args, Debug)]
pub struct IdlBuildArgs {
    /// Path to the program crate directory (auto-detected from Quasar.toml if omitted)
    #[arg(value_name = "PATH")]
    pub crate_path: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct IdlUploadArgs {
    /// Program ID (defaults to IDL address or project keypair)
    #[arg(value_name = "PROGRAM_ID")]
    pub program_id: Option<String>,

    /// Path to the IDL JSON file (defaults to target/idl/<name>.json)
    #[arg(short, long, value_name = "FILE")]
    pub filepath: Option<PathBuf>,

    /// Target a non-canonical (third-party) metadata account
    #[arg(long, action = ArgAction::SetTrue)]
    pub non_canonical: bool,

    /// Compression algorithm for on-chain payload
    #[arg(long, value_enum, default_value_t = IdlCompression::Zlib)]
    pub compression: IdlCompression,

    /// Authority keypair (default: Solana CLI configured keypair)
    #[arg(long, short, value_name = "KEYPAIR")]
    pub keypair: Option<PathBuf>,

    /// Fee and rent payer keypair (defaults to --keypair)
    #[arg(long, value_name = "KEYPAIR")]
    pub payer: Option<PathBuf>,

    /// Priority fee in micro-lamports per compute unit
    #[arg(long, value_name = "MICRO_LAMPORTS")]
    pub priority_fee: Option<u64>,

    /// Cluster URL or moniker (m/mainnet-beta, d/devnet, t/testnet, l/localhost)
    #[arg(long, short, value_name = "URL")]
    pub url: Option<String>,
}

#[derive(Args, Debug)]
pub struct IdlFetchArgs {
    /// Program ID to fetch the IDL for (defaults to project keypair)
    #[arg(value_name = "PROGRAM_ID")]
    pub program_id: Option<String>,

    /// Output file path (prints JSON to stdout if omitted)
    #[arg(short, long, value_name = "FILE")]
    pub out: Option<PathBuf>,

    /// Fetch a non-canonical (third-party) metadata account
    #[arg(long, action = ArgAction::SetTrue)]
    pub non_canonical: bool,

    /// Authority pubkey for a non-canonical metadata account (implies --non-canonical)
    #[arg(long, value_name = "PUBKEY")]
    pub authority: Option<String>,

    /// Keypair used to infer authority when --non-canonical is set without --authority
    #[arg(long, short, value_name = "KEYPAIR")]
    pub keypair: Option<PathBuf>,

    /// Cluster URL or moniker (m/mainnet-beta, d/devnet, t/testnet, l/localhost)
    #[arg(long, short, value_name = "URL")]
    pub url: Option<String>,
}

#[derive(Args, Debug)]
pub struct IdlCloseArgs {
    /// Program ID whose IDL metadata account should be closed (defaults to project keypair)
    #[arg(value_name = "PROGRAM_ID", conflicts_with = "buffer")]
    pub program_id: Option<String>,

    /// Close a PMP buffer account directly by address (for recovering rent from interrupted uploads)
    #[arg(long, value_name = "PUBKEY")]
    pub buffer: Option<String>,

    /// Close a non-canonical (third-party) metadata account
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "buffer")]
    pub non_canonical: bool,

    /// Destination address for reclaimed rent lamports (defaults to payer)
    #[arg(long, value_name = "PUBKEY")]
    pub destination: Option<String>,

    /// Authority keypair (default: Solana CLI configured keypair)
    #[arg(long, short, value_name = "KEYPAIR")]
    pub keypair: Option<PathBuf>,

    /// Fee payer keypair (defaults to --keypair)
    #[arg(long, value_name = "KEYPAIR")]
    pub payer: Option<PathBuf>,

    /// Priority fee in micro-lamports per compute unit
    #[arg(long, value_name = "MICRO_LAMPORTS")]
    pub priority_fee: Option<u64>,

    /// Cluster URL or moniker (m/mainnet-beta, d/devnet, t/testnet, l/localhost)
    #[arg(long, short, value_name = "URL")]
    pub url: Option<String>,
}

#[derive(Args, Debug)]
pub struct IdlSetAuthorityArgs {
    /// Program ID whose IDL metadata authority should be updated (defaults to project keypair)
    #[arg(value_name = "PROGRAM_ID")]
    pub program_id: Option<String>,

    /// New authority public key
    #[arg(long, value_name = "PUBKEY", conflicts_with = "clear")]
    pub new_authority: Option<String>,

    /// Clear explicit metadata authority (program upgrade authority retains control if present)
    #[arg(long, action = ArgAction::SetTrue)]
    pub clear: bool,

    /// Allow clearing explicit authority even if the program has no upgrade authority (locks metadata permanently)
    #[arg(long, action = ArgAction::SetTrue)]
    pub force: bool,

    /// Current authority keypair (default: Solana CLI configured keypair)
    #[arg(long, short, value_name = "KEYPAIR")]
    pub keypair: Option<PathBuf>,

    /// Fee payer keypair (defaults to --keypair)
    #[arg(long, value_name = "KEYPAIR")]
    pub payer: Option<PathBuf>,

    /// Priority fee in micro-lamports per compute unit
    #[arg(long, value_name = "MICRO_LAMPORTS")]
    pub priority_fee: Option<u64>,

    /// Cluster URL or moniker (m/mainnet-beta, d/devnet, t/testnet, l/localhost)
    #[arg(long, short, value_name = "URL")]
    pub url: Option<String>,
}

#[derive(Args, Debug)]
pub struct ClientCommand {
    /// Path to an IDL JSON file (e.g. target/idl/my_program.json)
    #[arg(value_name = "IDL")]
    pub idl_path: PathBuf,

    /// Languages to generate (default: all). Comma-separated.
    /// Options: typescript, python, golang
    #[arg(long, value_delimiter = ',', value_name = "LANG")]
    pub lang: Vec<String>,
}

#[derive(Args, Debug, Default)]
pub struct LintCommand {
    /// Write the current program surface to quasar.lock.json
    #[arg(long, action = ArgAction::SetTrue)]
    pub update_lock: bool,

    /// Do not compare against quasar.lock.json even when it exists
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_diff: bool,

    /// Treat warnings and info findings as failures
    #[arg(long, action = ArgAction::SetTrue)]
    pub strict: bool,
}

#[derive(Args, Debug, Clone)]
pub struct DumpCommand {
    /// Path to a compiled .so (auto-detected from target/deploy/ if omitted)
    #[arg(value_name = "ELF")]
    pub elf_path: Option<PathBuf>,

    /// Disassemble only this symbol (demangled name)
    #[arg(long, short, value_name = "SYMBOL")]
    pub function: Option<String>,

    /// Interleave source code (requires debug build)
    #[arg(long, short = 'S', action = ArgAction::SetTrue)]
    pub source: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ProfileCommand {
    /// Path to a compiled .so (auto-detected from target/deploy/ if omitted)
    #[arg(value_name = "ELF")]
    pub elf_path: Option<PathBuf>,

    /// Compare CU cost against an on-chain program by name
    #[arg(long = "diff", value_name = "PROGRAM", conflicts_with = "elf_path")]
    pub diff_program: Option<String>,

    /// Upload the profile result and get a shareable link
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "diff_program")]
    pub share: bool,

    /// Show full terminal output with all functions
    #[arg(long, action = ArgAction::SetTrue)]
    pub expand: bool,

    /// Watch src/ for changes and re-profile automatically
    #[arg(long, short, action = ArgAction::SetTrue)]
    pub watch: bool,
}

#[derive(Args, Debug)]
pub struct KeysCommand {
    #[command(subcommand)]
    pub action: KeysAction,
}

#[derive(Subcommand, Debug)]
pub enum KeysAction {
    /// Print the program ID from the keypair file
    List,
    /// Update declare_id!() to match the keypair
    Sync,
    /// Generate a new program keypair
    New {
        /// Overwrite existing keypair
        #[arg(long, action = ArgAction::SetTrue)]
        force: bool,
    },
}

#[derive(Args, Debug)]
pub struct CompletionsCommand {
    /// Shell to generate completions for
    #[arg(value_enum)]
    pub shell: clap_complete::Shell,
}

pub fn run(cli: Cli) -> CliResult {
    match cli.command {
        Command::Init(cmd) => init::run(cmd),
        Command::Add(cmd) => {
            if cmd.instruction.is_none() && cmd.state.is_none() && cmd.error.is_none() {
                return Err(error::CliError::message(
                    "specify at least one of -i/--instruction, -s/--state, or -e/--error",
                ));
            }
            if let Some(name) = cmd.instruction {
                new::run_instruction(&name)?;
            }
            if let Some(name) = cmd.state {
                new::run_state(&name)?;
            }
            if let Some(name) = cmd.error {
                new::run_error(&name)?;
            }
            Ok(())
        }
        Command::Build(cmd) => build::run(cmd.debug, cmd.verbose, cmd.watch, cmd.features),
        Command::Test(cmd) => test::run(
            cmd.debug,
            cmd.show_output,
            cmd.filter,
            cmd.watch,
            cmd.no_build,
            cmd.features,
            cmd.verbose,
        ),
        Command::Deploy(cmd) => deploy::run(
            cmd.program_keypair,
            cmd.upgrade_authority,
            cmd.keypair,
            cmd.url,
            cmd.skip_build,
            cmd.no_idl,
            cmd.priority_fee,
        ),
        Command::Clean(cmd) => clean::run(cmd.all),
        Command::Config(cmd) => cfg::run(cmd.action),
        Command::Idl(cmd) => idl::run(cmd),
        Command::Client(cmd) => client::run(cmd),
        Command::Lint(cmd) => lint::run(cmd),
        Command::Dump(cmd) => dump::run(cmd.elf_path, cmd.function, cmd.source),
        Command::Completions(cmd) => {
            clap_complete::generate(
                cmd.shell,
                &mut Cli::command(),
                "quasar",
                &mut std::io::stdout(),
            );
            Ok(())
        }
        Command::Keys(cmd) => match cmd.action {
            KeysAction::List => keys::list(),
            KeysAction::Sync => keys::sync(),
            KeysAction::New { force } => keys::new(force),
        },
        Command::Profile(cmd) => {
            if cmd.watch {
                return profile_watch(cmd.expand);
            }

            let elf_path = if let Some(path) = cmd.elf_path {
                path
            } else if cmd.diff_program.is_none() {
                // Auto-build with debug symbols for profiling
                build::profile_build()?
            } else {
                // --diff mode doesn't need an ELF
                std::path::PathBuf::new()
            };

            quasar_profile::run(quasar_profile::ProfileCommand {
                elf_path: if elf_path.as_os_str().is_empty() { None } else { Some(elf_path) },
                diff_program: cmd.diff_program,
                share: cmd.share,
                expand: cmd.expand,
            });
            Ok(())
        }
    }
}

/// Print the custom top-level help shown for `quasar`, `quasar -h`,
/// `quasar --help`, and `quasar help`.
pub fn print_help() {
    let v = env!("CARGO_PKG_VERSION");

    println!();
    println!("  {} {}", style::bold("quasar"), style::dim(&format!("v{v}")));
    println!("  {}", style::dim("Build programs that execute at the speed of light"));
    println!();
    println!("  {}", style::bold("Commands:"));
    print_cmd("init    [name] [-y] [--no-git] [--template] [--verbose]", "Scaffold a new project");
    print_cmd("add     [-i name] [-s name] [-e name]", "Add instructions, state, errors");
    print_cmd("build   [--debug] [--verbose] [-w] [--features]", "Compile the on-chain program");
    print_cmd(
        "test    [--debug] [--show-output] [-f] [-w] [--features] [--verbose]",
        "Run the test suite",
    );
    print_cmd("deploy  [-u url] [-k keypair] [--skip-build] [--no-idl]", "Deploy to a cluster");
    print_cmd("clean   [-a]", "Remove build artifacts");
    print_cmd("config  [get|set|list|reset]", "Manage global settings");
    print_cmd("idl     [build|init|upgrade|fetch|close|set-authority]", "Generate and manage IDLs");
    print_cmd("client  <idl> [--lang ts,py,go]", "Generate client code from IDL");
    print_cmd("profile [elf] [--expand] [--diff] [-w]", "Measure compute-unit usage");
    print_cmd("keys    [list|sync|new]", "Manage program keypair");
    print_cmd("dump    [elf] [-f] [-S]", "Dump sBPF assembly");
    println!();
    println!("  {}", style::bold("Options:"));
    print_cmd("-h, --help", "Print help");
    print_cmd("-V, --version", "Print version");
    println!();
    println!("  Run {} for details on any command.", style::bold("quasar <command> --help"));
    println!();
}

fn print_cmd(cmd: &str, desc: &str) {
    println!("    {}  {}", style::color(45, &format!("{cmd:<34}")), desc);
}

fn profile_watch(expand: bool) -> CliResult {
    build::watch_loop(|| {
        let elf = build::profile_build()?;
        quasar_profile::run(quasar_profile::ProfileCommand {
            elf_path: Some(elf),
            diff_program: None,
            share: false,
            expand,
        });
        Ok(())
    })
}
