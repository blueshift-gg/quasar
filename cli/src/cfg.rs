use {
    crate::{
        ConfigAction,
        config::GlobalConfig,
        error::{CliError, CliResult},
        style,
    },
    dialoguer::{Select, theme::ColorfulTheme},
};

pub fn run(action: Option<ConfigAction>) -> CliResult {
    let mut config = GlobalConfig::load()?;

    match action {
        // No subcommand: interactive menu
        None => run_interactive(&mut config)?,
        Some(ConfigAction::Get { key }) => {
            println!("{}", get_value(&config, &key).ok_or_else(|| unknown_key(&key))?);
        }
        Some(ConfigAction::Set { key, value }) => {
            if let Err(valid) = validate_value(&key, &value) {
                return Err(CliError::message(format!(
                    "invalid value for {key}: {value}\n  valid: {valid}"
                )));
            }
            if set_value(&mut config, &key, &value) {
                config.save()?;
                println!("  {}", style::success(&format!("{key} = {value}")));
            } else {
                return Err(unknown_key(&key));
            }
        }
        Some(ConfigAction::List) => print_all(&config),
        Some(ConfigAction::Reset) => {
            let was_animated = config.ui.animation;
            config = GlobalConfig::default();
            // Preserve animation=false once it's been shown
            config.ui.animation = was_animated;
            config.save()?;
            println!("  {}", style::success("config reset to defaults"));
            println!();
            print_all(&config);
        }
    }

    Ok(())
}

fn unknown_key(key: &str) -> CliError {
    CliError::message(format!(
        "unknown config key: {key}\n\n  Available keys:\n    defaults.toolchain, \
         defaults.test_language, defaults.rust_framework,\n    defaults.ts_sdk, \
         defaults.template, defaults.git\n    ui.animation, ui.color"
    ))
}

fn or_not_set(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("(not set)")
}

fn print_all(config: &GlobalConfig) {
    let path = GlobalConfig::path();
    println!("  {}", style::dim(&format!("config: {}", path.display())));
    println!();
    println!("  [defaults]");
    println!("    toolchain  = {}", or_not_set(&config.defaults.toolchain));
    println!("    test_language    = {}", or_not_set(&config.defaults.test_language));
    println!("    rust_framework  = {}", or_not_set(&config.defaults.rust_framework));
    println!("    ts_sdk          = {}", or_not_set(&config.defaults.ts_sdk));
    println!("    template   = {}", or_not_set(&config.defaults.template));
    println!("    git        = {}", or_not_set(&config.defaults.git));
    println!();
    println!("  [ui]");
    println!("    animation  = {}", config.ui.animation);
    println!("    color      = {}", config.ui.color);
}

struct ConfigItem {
    key: &'static str,
    label: &'static str,
    options: &'static [&'static str],
}

const BOOL: &[&str] = &["true", "false"];

const ITEMS: &[ConfigItem] = &[
    ConfigItem {
        key: "defaults.toolchain",
        label: "Default toolchain",
        options: &["solana", "upstream"],
    },
    ConfigItem {
        key: "defaults.test_language",
        label: "Default test language",
        options: &["none", "rust", "typescript"],
    },
    ConfigItem {
        key: "defaults.rust_framework",
        label: "Rust test framework",
        options: &["mollusk"],
    },
    ConfigItem { key: "defaults.ts_sdk", label: "TypeScript SDK", options: &["kit", "web3.js"] },
    ConfigItem {
        key: "defaults.template",
        label: "Default template",
        options: &["minimal", "full"],
    },
    ConfigItem {
        key: "defaults.git",
        label: "Default git setup",
        options: &["commit", "init", "skip"],
    },
    ConfigItem { key: "ui.animation", label: "Show init animation", options: BOOL },
    ConfigItem { key: "ui.color", label: "Colored output", options: BOOL },
];

fn run_interactive(config: &mut GlobalConfig) -> CliResult {
    let theme = ColorfulTheme::default();
    let path = GlobalConfig::path();

    loop {
        let items: Vec<String> = ITEMS
            .iter()
            .map(|item| {
                let val = get_value(config, item.key).unwrap_or_default();
                format!("{:<24} {}", item.label, style::dim(&val))
            })
            .chain(std::iter::once(String::from("Exit")))
            .collect();

        println!();
        println!("  {}", style::dim(&format!("config: {}", path.display())));

        let selection = Select::with_theme(&theme)
            .with_prompt("  Settings")
            .items(&items)
            .default(0)
            .interact_opt()
            .unwrap_or(None);

        let Some(idx) = selection else {
            break;
        };

        if idx >= ITEMS.len() {
            break;
        }

        let item = &ITEMS[idx];
        if pick_choice(config, item, &theme) {
            config.save()?;
            println!("  {}", style::success(&format!("{} saved", item.key)));
        }
    }

    Ok(())
}

fn pick_choice(config: &mut GlobalConfig, item: &ConfigItem, theme: &ColorfulTheme) -> bool {
    let current = get_value(config, item.key).unwrap_or_default();
    let default = item.options.iter().position(|&o| o == current).unwrap_or(0);

    let sel = Select::with_theme(theme)
        .with_prompt(format!("  {}", item.label))
        .items(item.options)
        .default(default)
        .interact_opt()
        .unwrap_or(None);

    if let Some(idx) = sel {
        let new_val = item.options[idx];
        if new_val != current {
            set_value(config, item.key, new_val);
            return true;
        }
    }
    false
}

fn get_value(config: &GlobalConfig, key: &str) -> Option<String> {
    let value = match key {
        "defaults.toolchain" => &config.defaults.toolchain,
        "defaults.test_language" => &config.defaults.test_language,
        "defaults.rust_framework" => &config.defaults.rust_framework,
        "defaults.ts_sdk" => &config.defaults.ts_sdk,
        "defaults.template" => &config.defaults.template,
        "defaults.git" => &config.defaults.git,
        "ui.animation" => return Some(config.ui.animation.to_string()),
        "ui.color" => return Some(config.ui.color.to_string()),
        _ => return None,
    };
    Some(or_not_set(value).to_string())
}

fn set_value(config: &mut GlobalConfig, key: &str, value: &str) -> bool {
    match key {
        "defaults.toolchain" => config.defaults.toolchain = some_or_none(value),
        "defaults.test_language" => config.defaults.test_language = some_or_none(value),
        "defaults.rust_framework" => config.defaults.rust_framework = some_or_none(value),
        "defaults.ts_sdk" => config.defaults.ts_sdk = some_or_none(value),
        "defaults.template" => config.defaults.template = some_or_none(value),
        "defaults.git" => config.defaults.git = some_or_none(value),
        "ui.animation" => config.ui.animation = parse_bool(value),
        "ui.color" => config.ui.color = parse_bool(value),
        _ => return false,
    }
    true
}

/// Returns Ok(()) if valid, Err(valid_options_string) if not.
fn validate_value(key: &str, value: &str) -> Result<(), &'static str> {
    let unset = some_or_none(value).is_none();
    let (accepted, valid) = match key {
        "defaults.toolchain" => (matches!(value, "solana" | "upstream"), "solana, upstream"),
        "defaults.test_language" => {
            (matches!(value, "rust" | "typescript"), "none, rust, typescript")
        }
        "defaults.rust_framework" => (matches!(value, "quasar-svm" | "mollusk"), "mollusk"),
        "defaults.ts_sdk" => (matches!(value, "kit" | "web3.js"), "kit, web3.js"),
        "defaults.template" => (matches!(value, "minimal" | "full"), "minimal, full"),
        "defaults.git" => (matches!(value, "commit" | "init" | "skip"), "commit, init, skip"),
        "ui.animation" | "ui.color" => {
            return if parse_bool(value) || matches!(value, "false" | "0" | "no" | "off") {
                Ok(())
            } else {
                Err("true, false")
            };
        }
        _ => return Ok(()), // unknown keys are handled elsewhere
    };
    if accepted || unset { Ok(()) } else { Err(valid) }
}

fn some_or_none(s: &str) -> Option<String> {
    if s.is_empty() || s == "none" || s == "null" { None } else { Some(s.to_string()) }
}

fn parse_bool(s: &str) -> bool {
    matches!(s, "true" | "1" | "yes" | "on")
}
