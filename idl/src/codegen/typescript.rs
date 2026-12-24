use {
    super::model::{
        ProgramModel, account_field_type, builtin_defined_primitive, is_string_type,
        optional_dynamic_inner,
    },
    crate::types::{
        Idl, IdlAccountDef, IdlArg, IdlCodec, IdlFieldDef, IdlInstruction, IdlPdaSeed, IdlResolver,
        IdlType, ScalarRepr,
    },
    quasar_schema::{
        snake_to_pascal, to_camel_case, to_screaming_snake as pascal_to_screaming_snake,
    },
    std::{
        collections::{HashMap, HashSet},
        fmt::Write,
    },
};

const SOLANA_KIT_VERSION: &str = "^6.4.0";
const SOLANA_WEB3JS_VERSION: &str = "^3.0.0-rc.1";

/// Target flavor for TypeScript client generation.
#[derive(Clone, Copy, PartialEq)]
pub enum TsTarget {
    Web3js,
    Kit,
}

pub fn client_dependency_version(target: TsTarget) -> &'static str {
    match target {
        TsTarget::Web3js => SOLANA_WEB3JS_VERSION,
        TsTarget::Kit => SOLANA_KIT_VERSION,
    }
}

/// Generate a TypeScript client targeting @solana/web3.js.
pub fn generate_ts_client(idl: &Idl) -> String {
    generate_ts(idl, TsTarget::Web3js)
}

/// Generate a TypeScript client targeting @solana/kit.
pub fn generate_ts_client_kit(idl: &Idl) -> String {
    generate_ts(idl, TsTarget::Kit)
}

pub fn generate_package_json(idl: &Idl) -> String {
    let model = ProgramModel::new(idl);
    let codecs_dep =
        if model.features.needs_codecs { "\n    \"@solana/codecs\": \"^6.2.0\"," } else { "" };

    format!(
        r#"{{
  "name": "{package_name}",
  "version": "{version}",
  "private": true,
  "exports": {{
    "./web3.js": "./web3.ts",
    "./kit": "./kit.ts"
  }},
  "dependencies": {{{codecs_dep}
    "@solana/kit": "{solana_kit_version}",
    "@solana/web3.js": "{solana_web3js_version}"
  }}
}}
"#,
        package_name = model.identity.typescript_package,
        solana_kit_version = client_dependency_version(TsTarget::Kit),
        solana_web3js_version = client_dependency_version(TsTarget::Web3js),
        version = idl.version,
    )
}

fn generate_ts(idl: &Idl, target: TsTarget) -> String {
    let model = ProgramModel::new(idl);
    let mut out = String::new();
    let pdas = collect_pdas(idl);
    let exportable_pda_helpers = pda_helper_lookup(&pdas);

    let used = collect_used_codecs(idl);
    let has_dyn_string = used.contains("dynString");
    let has_dyn_vec = used.contains("dynVec");
    let has_instructions = model.features.has_instructions;
    let has_public_key = used.contains("pubkey");
    let has_pdas = model.features.has_pdas;
    let has_pda_account_seeds = model.features.has_pda_account_seeds;
    let has_pda_account_field_seeds = has_account_field_pda_seeds(idl);
    let plugin_accounts = eligible_plugin_accounts(idl);
    let plugin_instructions = eligible_plugin_instructions(idl);
    let emit_plugin =
        target == TsTarget::Kit && (!plugin_accounts.is_empty() || !plugin_instructions.is_empty());

    match target {
        TsTarget::Web3js => {
            out.push_str("import { PublicKey as Address, TransactionInstruction } from \"@solana/web3.js\";\n");
        }
        TsTarget::Kit => {
            let mut kit_imports: Vec<&str> = vec!["type Address", "address"];
            if has_instructions {
                kit_imports.push("AccountRole");
                kit_imports.push("type Instruction");
            }
            if has_pdas {
                kit_imports.push("getProgramDerivedAddress");
            }
            if has_pda_account_seeds || has_public_key {
                kit_imports.push("getAddressCodec");
            }
            if !plugin_accounts.is_empty() {
                kit_imports.push("type ClientWithRpc");
                kit_imports.push("type GetAccountInfoApi");
                kit_imports.push("type GetMultipleAccountsApi");
            }
            if !plugin_instructions.is_empty() {
                kit_imports.push("type ClientWithPayer");
                kit_imports.push("type ClientWithTransactionPlanning");
                kit_imports.push("type ClientWithTransactionSending");
            }
            writeln!(out, "import {{ {} }} from \"@solana/kit\";", kit_imports.join(", "))
                .expect("write to String");

            if emit_plugin {
                let mut core_imports: Vec<&str> = Vec::new();
                if !plugin_accounts.is_empty() {
                    core_imports.push("addSelfFetchFunctions");
                }
                if !plugin_instructions.is_empty() {
                    core_imports.push("addSelfPlanAndSendFunctions");
                }
                writeln!(
                    out,
                    "import {{ {} }} from \"@solana/kit/program-client-core\";",
                    core_imports.join(", ")
                )
                .expect("write to String");
            }
        }
    }

    // Build codec imports list
    let has_struct_codec = model.features.needs_codecs;
    let mut codec_imports: Vec<&str> = Vec::new();
    if has_struct_codec {
        codec_imports.push("getStructCodec");
    }
    let integer_codec_map = [
        ("u8", "getU8Codec"),
        ("u16", "getU16Codec"),
        ("u32", "getU32Codec"),
        ("u64", "getU64Codec"),
        ("u128", "getU128Codec"),
        ("i8", "getI8Codec"),
        ("i16", "getI16Codec"),
        ("i32", "getI32Codec"),
        ("i64", "getI64Codec"),
        ("i128", "getI128Codec"),
    ];
    for (used_type, codec) in integer_codec_map {
        if used.contains(used_type) {
            codec_imports.push(codec);
        }
    }
    if used.contains("bool") {
        codec_imports.push("getBooleanCodec");
    }
    if used.contains("option") {
        codec_imports.push("getOptionCodec");
    }
    // For Web3.js v3, a custom codec is needed to handle its Address type
    if target == TsTarget::Web3js && has_public_key {
        codec_imports.extend_from_slice(&["getBytesCodec", "fixCodecSize", "transformCodec"]);
    }

    let has_fixed_bytes = used.contains("fixedBytes");
    if has_fixed_bytes {
        codec_imports.extend_from_slice(&["fixCodecSize", "getBytesCodec", "transformCodec"]);
    }

    if has_dyn_string || used.contains("string") {
        codec_imports.extend_from_slice(&["addCodecSizePrefix", "getUtf8Codec"]);
    }

    if has_dyn_vec || used.contains("fixedArray") {
        codec_imports.push("getArrayCodec");
    }

    codec_imports.sort_unstable();
    codec_imports.dedup();

    if !codec_imports.is_empty() {
        writeln!(out, "import {{ {} }} from \"@solana/codecs\";", codec_imports.join(", "))
            .expect("write to String");
    }
    out.push('\n');

    if has_pda_account_field_seeds {
        out.push_str("export interface AccountDataResolver {\n");
        out.push_str("  getAccountData(address: Address): Promise<Uint8Array | null>;\n");
        out.push_str("}\n\n");
    }

    if target == TsTarget::Web3js && has_public_key {
        out.push_str(WEB3JS_ADDRESS_CODEC_HELPER);
        out.push('\n');
    }

    let has_decoders =
        !idl.accounts.is_empty() || !idl.events.is_empty() || !idl.instructions.is_empty();
    if has_decoders {
        out.push_str(MATCH_DISC_HELPER);
        out.push('\n');
    }

    // === Constants ===
    out.push_str("/* Constants */\n");
    // On Web3js the program address is a public readonly on the client class.
    if target == TsTarget::Kit {
        writeln!(out, "export const PROGRAM_ADDRESS = address(\"{}\");", idl.address)
            .expect("write to String");
    }

    // Account discriminators
    for account in &idl.accounts {
        let const_name = pascal_to_screaming_snake(&account.name);
        let disc_str = super::format_disc_array(&account.discriminator);
        writeln!(out, "export const {const_name}_DISCRIMINATOR = new Uint8Array({disc_str});")
            .expect("write to String");
    }

    // Event discriminators
    for event in &idl.events {
        let const_name = pascal_to_screaming_snake(&event.name);
        let disc_str = super::format_disc_array(&event.discriminator);
        writeln!(out, "export const {const_name}_DISCRIMINATOR = new Uint8Array({disc_str});")
            .expect("write to String");
    }

    // Instruction discriminators
    for ix in &idl.instructions {
        let pascal = snake_to_pascal(&ix.name);
        let const_name = pascal_to_screaming_snake(&pascal);
        let disc_str = super::format_disc_array(&ix.discriminator);
        writeln!(
            out,
            "export const {const_name}_INSTRUCTION_DISCRIMINATOR = new Uint8Array({disc_str});"
        )
        .expect("write to String");
    }

    out.push('\n');

    // === Interfaces ===
    out.push_str("/* Interfaces */\n");

    // Type interfaces
    for type_def in &idl.types {
        let name = &type_def.name;
        let fields = &type_def.fields;
        writeln!(out, "export interface {name} {{").expect("write to String");
        for field in fields {
            writeln!(out, "  {}: {};", field.name, ts_type(&field.ty)).expect("write to String");
        }
        out.push_str("}\n\n");
    }

    // Instruction args interfaces
    for ix in &idl.instructions {
        if ix.args.is_empty() {
            continue;
        }
        let pascal = snake_to_pascal(&ix.name);
        writeln!(out, "export interface {pascal}InstructionArgs {{").expect("write to String");
        for arg in &ix.args {
            writeln!(out, "  {}: {};", arg.name, ts_type(&arg.ty)).expect("write to String");
        }
        out.push_str("}\n\n");
    }

    // Instruction input interfaces
    for ix in &idl.instructions {
        let has_remaining = ix.remaining_accounts.is_some();
        let user_accs: Vec<_> =
            ix.accounts.iter().filter(|a| matches!(a.resolver, IdlResolver::Input {})).collect();

        if user_accs.is_empty() && ix.args.is_empty() && !has_remaining {
            continue;
        }

        let pascal = snake_to_pascal(&ix.name);

        writeln!(out, "export interface {pascal}InstructionInput {{").expect("write to String");

        for acc in &user_accs {
            writeln!(out, "  {}: Address;", acc.name).expect("write to String");
        }
        for arg in &ix.args {
            writeln!(out, "  {}: {};", arg.name, ts_type(&arg.ty)).expect("write to String");
        }

        if has_remaining {
            match target {
                TsTarget::Kit => {
                    out.push_str(
                        "  remainingAccounts?: Array<{ address: Address; role: AccountRole }>;\n",
                    );
                }
                TsTarget::Web3js => {
                    out.push_str(
                        "  remainingAccounts?: Array<{ pubkey: Address; isSigner: boolean; \
                         isWritable: boolean }>;\n",
                    );
                }
            }
        }

        out.push_str("}\n\n");
    }

    // === Codecs ===
    if !idl.types.is_empty() {
        out.push_str("/* Codecs */\n");
    }
    for type_def in &idl.types {
        let name = &type_def.name;
        let fields = field_members(&type_def.fields);

        if fields.iter().any(Member::is_dynamic) {
            emit_compact_type_codec(&mut out, name, &fields, target);
        } else {
            writeln!(out, "export const {name}Codec = getStructCodec([").expect("write to String");
            for field in &fields {
                writeln!(out, "  [\"{}\", {}],", field.name, field.ts_codec(target))
                    .expect("write to String");
            }
            out.push_str("]);\n\n");
        }
    }

    // === Enums ===
    out.push_str("/* Enums */\n");

    if !idl.events.is_empty() {
        out.push_str("export const ProgramEvent = {\n");
        for event in &idl.events {
            writeln!(out, "  {}: \"{}\",", event.name, event.name).expect("write to String");
        }
        out.push_str("} as const;\n\n");

        out.push_str(
            "export type ProgramEvent =\n  (typeof ProgramEvent)[keyof typeof ProgramEvent];\n\n",
        );

        out.push_str("export type DecodedEvent =\n");
        for (i, event) in idl.events.iter().enumerate() {
            let has_type = idl.types.iter().any(|t| t.name == event.name);
            if has_type {
                write!(
                    out,
                    "  | {{ type: typeof ProgramEvent.{}; data: {} }}",
                    event.name, event.name
                )
                .expect("write to String");
            } else {
                write!(out, "  | {{ type: typeof ProgramEvent.{} }}", event.name)
                    .expect("write to String");
            }
            if i < idl.events.len() - 1 {
                out.push('\n');
            }
        }
        out.push_str(";\n\n");
    }

    if !idl.instructions.is_empty() {
        out.push_str("export const ProgramInstruction = {\n");
        for ix in &idl.instructions {
            let pascal = snake_to_pascal(&ix.name);
            writeln!(out, "  {pascal}: \"{pascal}\",").expect("write to String");
        }
        out.push_str("} as const;\n\n");

        out.push_str(
            "export type ProgramInstruction =\n  (typeof ProgramInstruction)[keyof typeof \
             ProgramInstruction];\n\n",
        );

        out.push_str("export type DecodedInstruction =\n");
        for (i, ix) in idl.instructions.iter().enumerate() {
            let pascal = snake_to_pascal(&ix.name);
            if ix.args.is_empty() {
                write!(out, "  | {{ type: typeof ProgramInstruction.{pascal} }}")
                    .expect("write to String");
            } else {
                write!(
                    out,
                    "  | {{ type: typeof ProgramInstruction.{pascal}; args: {pascal}InstructionArgs }}"
                )
                .expect("write to String");
            }
            if i < idl.instructions.len() - 1 {
                out.push('\n');
            }
        }
        out.push_str(";\n\n");
    }

    // === Client class ===
    out.push_str("/* Client */\n");
    let class_name = client_class_name(idl);
    writeln!(out, "export class {class_name} {{").expect("write to String");

    if target == TsTarget::Web3js {
        writeln!(out, "  static readonly programId = new Address(\"{}\");", idl.address)
            .expect("write to String");
    }

    for account in &idl.accounts {
        let name = &account.name;
        let const_name = pascal_to_screaming_snake(name);
        out.push('\n');
        writeln!(out, "  decode{name}(data: Uint8Array): {name} {{").expect("write to String");
        writeln!(
            out,
            "    if (!matchDisc(data, {const_name}_DISCRIMINATOR)) throw new Error(\"Invalid {name} \
             discriminator\");"
        )
        .expect("write to String");
        writeln!(
            out,
            "    return {name}Codec.decode(data.slice({const_name}_DISCRIMINATOR.length));"
        )
        .expect("write to String");
        out.push_str("  }\n");
    }

    if !idl.events.is_empty() {
        out.push('\n');
        out.push_str("  decodeEvent(data: Uint8Array): DecodedEvent | null {\n");
        for event in &idl.events {
            let has_type = idl.types.iter().any(|t| t.name == event.name);
            let const_name = format!("{}_DISCRIMINATOR", pascal_to_screaming_snake(&event.name));
            writeln!(out, "    if (matchDisc(data, {const_name}))").expect("write to String");
            if has_type {
                writeln!(
                    out,
                    "      return {{ type: ProgramEvent.{0}, data: \
                     {0}Codec.decode(data.slice({1}.length)) }};",
                    event.name, const_name
                )
                .expect("write to String");
            } else {
                writeln!(out, "      return {{ type: ProgramEvent.{} }};", event.name)
                    .expect("write to String");
            }
        }
        out.push_str("    return null;\n");
        out.push_str("  }\n");
    }

    if !idl.instructions.is_empty() {
        out.push('\n');
        out.push_str("  decodeInstruction(data: Uint8Array): DecodedInstruction | null {\n");
        for ix in &idl.instructions {
            let pascal = snake_to_pascal(&ix.name);
            let const_name =
                format!("{}_INSTRUCTION_DISCRIMINATOR", pascal_to_screaming_snake(&pascal));
            if ix.args.is_empty() {
                writeln!(out, "    if (matchDisc(data, {const_name}))").expect("write to String");
                writeln!(out, "      return {{ type: ProgramInstruction.{pascal} }};")
                    .expect("write to String");
            } else {
                writeln!(out, "    if (matchDisc(data, {const_name})) {{")
                    .expect("write to String");

                let args = arg_members(&ix.args);
                if args.iter().any(Member::is_dynamic) {
                    // Compact decode: [disc][fixed][prefixes][data]
                    writeln!(out, "      let offset = {const_name}.length;")
                        .expect("write to String");
                    let decoded = emit_compact_decoding(&mut out, &args, "      ", target);
                    writeln!(
                        out,
                        "      return {{ type: ProgramInstruction.{pascal}, args: {{ {decoded} }} \
                         }};"
                    )
                    .expect("write to String");
                } else {
                    emit_struct_codec(&mut out, "argsCodec", &args, "      ", target);
                    writeln!(
                        out,
                        "      return {{ type: ProgramInstruction.{pascal}, args: \
                         argsCodec.decode(data.slice({const_name}.length)) }};"
                    )
                    .expect("write to String");
                }
                out.push_str("    }\n");
            }
        }
        out.push_str("    return null;\n");
        out.push_str("  }\n");
    }

    emit_instruction_builders(&mut out, idl, &exportable_pda_helpers, target);

    out.push_str("}\n\n");

    if emit_plugin {
        emit_kit_program_plugin(&mut out, &model, &plugin_accounts, &plugin_instructions);
    }

    if !pdas.is_empty() {
        emit_pda_helpers(&mut out, &pdas, target, &class_name);
    }

    // === Errors ===
    if !idl.errors.is_empty() {
        out.push_str("/* Errors */\n");
        out.push_str(
            "export const PROGRAM_ERRORS: Record<number, { name: string; msg?: string }> = {\n",
        );
        for err in &idl.errors {
            match &err.msg {
                Some(msg) => {
                    writeln!(
                        out,
                        "  {}: {{ name: \"{}\", msg: \"{}\" }},",
                        err.code, err.name, msg
                    )
                    .expect("write to String");
                }
                None => {
                    writeln!(out, "  {}: {{ name: \"{}\" }},", err.code, err.name)
                        .expect("write to String");
                }
            }
        }
        out.push_str("};\n\n");
    }

    out
}

fn client_class_name(idl: &Idl) -> String {
    format!("{}Client", snake_to_pascal(&idl.name))
}

fn emit_kit_program_plugin(
    out: &mut String,
    model: &ProgramModel,
    accounts: &[&IdlAccountDef],
    instructions: &[&IdlInstruction],
) {
    let program_pascal = snake_to_pascal(&model.identity.program_name);
    let program_camel = lower_first(&program_pascal);
    let class_name = format!("{program_pascal}Client");

    out.push_str("/* Program Plugin */\n");

    let mut requirements = Vec::new();
    if !accounts.is_empty() {
        requirements.push("ClientWithRpc<GetAccountInfoApi & GetMultipleAccountsApi>");
    }
    if !instructions.is_empty() {
        requirements.push("ClientWithPayer");
        requirements.push("ClientWithTransactionPlanning");
        requirements.push("ClientWithTransactionSending");
    }

    writeln!(
        out,
        "export type {program_pascal}PluginRequirements = {};\n",
        requirements.join(" &\n  ")
    )
    .expect("write to String");

    writeln!(out, "export function {program_camel}Program() {{").expect("write to String");
    writeln!(out, "  const __client = new {class_name}();").expect("write to String");
    writeln!(out, "  return <T extends {program_pascal}PluginRequirements>(client: T) => ({{")
        .expect("write to String");
    out.push_str("    ...client,\n");
    writeln!(out, "    {program_camel}: {{").expect("write to String");

    if !accounts.is_empty() {
        out.push_str("      accounts: {\n");
        for account in accounts {
            let key = lower_first(&account.name);
            writeln!(out, "        {key}: addSelfFetchFunctions(client, {}Codec),", account.name)
                .expect("write to String");
        }
        out.push_str("      },\n");
    }

    if !instructions.is_empty() {
        out.push_str("      instructions: {\n");
        for ix in instructions {
            let ix_pascal = snake_to_pascal(&ix.name);
            let ix_camel = to_camel_case(&ix.name);
            if kit_plugin_instruction_has_input(ix) {
                writeln!(
                    out,
                    "        {ix_camel}: (input: {ix_pascal}InstructionInput) => \
                     addSelfPlanAndSendFunctions(client, \
                     __client.create{ix_pascal}Instruction(input)),"
                )
                .expect("write to String");
            } else {
                writeln!(
                    out,
                    "        {ix_camel}: () => addSelfPlanAndSendFunctions(client, \
                     __client.create{ix_pascal}Instruction()),"
                )
                .expect("write to String");
            }
        }
        out.push_str("      },\n");
    }

    out.push_str("    },\n");
    out.push_str("  });\n");
    out.push_str("}\n\n");
}

fn eligible_plugin_accounts(idl: &Idl) -> Vec<&IdlAccountDef> {
    idl.accounts
        .iter()
        .filter(|account| {
            idl.types
                .iter()
                .find(|ty| ty.name == account.name)
                .is_some_and(|ty| !field_members(&ty.fields).iter().any(Member::is_dynamic))
        })
        .collect()
}

fn eligible_plugin_instructions(idl: &Idl) -> Vec<&IdlInstruction> {
    idl.instructions.iter().filter(|ix| !instruction_has_account_field_pda_seeds(ix)).collect()
}

fn kit_plugin_instruction_has_input(ix: &IdlInstruction) -> bool {
    ix.remaining_accounts.is_some()
        || !ix.args.is_empty()
        || ix.accounts.iter().any(|account| matches!(account.resolver, IdlResolver::Input {}))
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

fn emit_instruction_builders(
    out: &mut String,
    idl: &Idl,
    exportable_pda_helpers: &HashMap<String, String>,
    target: TsTarget,
) {
    let class_name = client_class_name(idl);
    let (instruction_type, address_ctor) = match target {
        TsTarget::Web3js => ("TransactionInstruction", "new Address"),
        TsTarget::Kit => ("Instruction", "address"),
    };

    for ix in &idl.instructions {
        let has_remaining = ix.remaining_accounts.is_some();
        out.push('\n');
        let pascal = snake_to_pascal(&ix.name);
        let arg_types = instruction_arg_types(ix);

        let input_account_names: HashSet<&str> = ix
            .accounts
            .iter()
            .filter(|a| matches!(a.resolver, IdlResolver::Input {}))
            .map(|a| a.name.as_str())
            .collect();

        let account_expr = |name: &str| {
            if input_account_names.contains(name) {
                format!("input.{name}")
            } else {
                format!("accountsMap[\"{name}\"]")
            }
        };

        // Method signature
        let mut method_params = Vec::new();
        if !input_account_names.is_empty() || !ix.args.is_empty() || has_remaining {
            method_params.push(format!("input: {pascal}InstructionInput"));
        }
        if instruction_has_account_field_pda_seeds(ix) {
            method_params.push("resolver: AccountDataResolver".to_string());
        }
        // Deriving a PDA is async in both libraries.
        let has_pdas = ix.accounts.iter().any(|a| matches!(a.resolver, IdlResolver::Pda { .. }));
        let (async_kw, return_type) = if has_pdas {
            ("async ", format!("Promise<{instruction_type}>"))
        } else {
            ("", instruction_type.to_string())
        };
        writeln!(
            out,
            "  {async_kw}create{pascal}Instruction({}): {return_type} {{",
            method_params.join(", ")
        )
        .expect("write to String");

        if ix.accounts.iter().any(|a| !matches!(a.resolver, IdlResolver::Input {})) {
            out.push_str("    const accountsMap: Record<string, Address> = {};\n");
        }

        // Derive fixed-address accounts
        for acc in &ix.accounts {
            if let IdlResolver::Const { address } = &acc.resolver {
                writeln!(out, "    accountsMap[\"{}\"] = {address_ctor}(\"{address}\");", acc.name)
                    .expect("write to String");
            }
        }

        // Derive PDA accounts
        for acc in &ix.accounts {
            if let IdlResolver::Pda { seeds, .. } = &acc.resolver {
                if let Some(helper_name) = exportable_pda_helpers.get(&format!("{seeds:?}")) {
                    let args = helper_call_args(seeds, &account_expr);
                    writeln!(
                        out,
                        "    accountsMap[\"{}\"] = await {}({});",
                        acc.name, helper_name, args
                    )
                    .expect("write to String");
                } else {
                    emit_account_field_seed_resolvers(out, seeds, idl, &account_expr);
                    emit_inline_pda_derivation(
                        out,
                        &acc.name,
                        seeds,
                        idl,
                        target,
                        &arg_types,
                        &account_expr,
                    );
                }
            }
        }

        // Encode instruction data
        let disc_str = super::format_disc_decimal(&ix.discriminator);
        let args = arg_members(&ix.args);
        if args.is_empty() {
            writeln!(out, "    const data = Uint8Array.from([{disc_str}]);")
                .expect("write to String");
        } else if !args.iter().any(Member::is_dynamic) {
            emit_struct_codec(out, "argsCodec", &args, "    ", target);
            writeln!(
                out,
                "    const data = Uint8Array.from([{disc_str}, ...argsCodec.encode({{ {} }})]);",
                copy_members(&args, "input")
            )
            .expect("write to String");
        } else {
            // Compact layout: [disc][fixed fields][all prefixes][all dynamic data]
            writeln!(out, "    const disc = new Uint8Array([{disc_str}]);")
                .expect("write to String");
            let parts = emit_compact_encoding(out, &args, "input", target);
            writeln!(out, "    const data = Uint8Array.from([...disc, {parts}]);")
                .expect("write to String");
        }

        match target {
            TsTarget::Web3js => {
                out.push_str("    return new TransactionInstruction({\n");
                writeln!(out, "      programId: {class_name}.programId,").expect("write to String");
                if !ix.accounts.is_empty() || has_remaining {
                    out.push_str("      keys: [\n");
                    for acc in &ix.accounts {
                        writeln!(
                            out,
                            "        {{ pubkey: {}, isSigner: {}, isWritable: {} }},",
                            account_expr(&acc.name),
                            acc.signer.is_true(),
                            acc.writable.is_true()
                        )
                        .expect("write to String");
                    }
                    if has_remaining {
                        out.push_str("        ...(input.remainingAccounts ?? []),\n");
                    }
                    out.push_str("      ],\n");
                } else {
                    out.push_str("      keys: [],\n");
                }
                out.push_str("      data,\n");
                out.push_str("    });\n");
            }
            TsTarget::Kit => {
                out.push_str("    return {\n");
                out.push_str("      programAddress: PROGRAM_ADDRESS,\n");
                if !ix.accounts.is_empty() || has_remaining {
                    out.push_str("      accounts: [\n");
                    for acc in &ix.accounts {
                        writeln!(
                            out,
                            "        {{ address: {}, role: {} }},",
                            account_expr(&acc.name),
                            account_role(acc.signer.is_true(), acc.writable.is_true())
                        )
                        .expect("write to String");
                    }
                    if has_remaining {
                        out.push_str("        ...(input.remainingAccounts ?? []),\n");
                    }
                    out.push_str("      ],\n");
                }
                out.push_str("      data,\n");
                out.push_str("    };\n");
            }
        }
        out.push_str("  }\n");
    }
}

/// A type's field or an instruction argument, as its codec sees it.
#[derive(Clone, Copy)]
struct Member<'a> {
    name: &'a str,
    ty: &'a IdlType,
    codec: Option<&'a IdlCodec>,
}

impl Member<'_> {
    /// Returns `true` for a SizePrefixed or Remainder codec.
    fn is_dynamic(&self) -> bool {
        matches!(self.codec, Some(IdlCodec::SizePrefixed { .. } | IdlCodec::Remainder { .. }))
    }

    /// Prefix byte width, u32 unless the codec says otherwise.
    fn prefix_bytes(&self) -> usize {
        match self.codec {
            Some(IdlCodec::SizePrefixed { prefix, .. }) => scalar_repr_bytes(prefix),
            _ => 4,
        }
    }

    /// Generate the codec expression, using codec metadata if present.
    fn ts_codec(&self, target: TsTarget) -> String {
        if let Some(IdlCodec::SizePrefixed { item, .. }) = self.codec {
            let pfx_codec = prefix_codec(self.prefix_bytes());
            if is_string_type(self.ty) {
                return format!("addCodecSizePrefix(getUtf8Codec(), {pfx_codec})");
            }
            if let IdlType::Vec { vec } = self.ty {
                let item_ty = item.as_ref().map_or(&**vec, |item| &item.ty);
                return format!(
                    "getArrayCodec({}, {{ size: {pfx_codec} }})",
                    ts_codec(item_ty, target)
                );
            }
        }
        ts_codec(self.ty, target)
    }
}

fn field_members(fields: &[IdlFieldDef]) -> Vec<Member<'_>> {
    fields.iter().map(|f| Member { name: &f.name, ty: &f.ty, codec: f.codec.as_ref() }).collect()
}

fn arg_members(args: &[IdlArg]) -> Vec<Member<'_>> {
    args.iter().map(|a| Member { name: &a.name, ty: &a.ty, codec: a.codec.as_ref() }).collect()
}

/// `a: source.a, b: source.b`
fn copy_members(members: &[Member<'_>], source: &str) -> String {
    members
        .iter()
        .map(|m| format!("{}: {source}.{}", m.name, m.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn emit_struct_codec(
    out: &mut String,
    var: &str,
    members: &[Member<'_>],
    pad: &str,
    target: TsTarget,
) {
    writeln!(out, "{pad}const {var} = getStructCodec([").expect("write to String");
    for m in members {
        writeln!(out, "{pad}  [\"{}\", {}],", m.name, m.ts_codec(target)).expect("write to String");
    }
    writeln!(out, "{pad}]);").expect("write to String");
}

/// Emit a custom codec object for a type with dynamic fields (compact layout).
fn emit_compact_type_codec(out: &mut String, name: &str, fields: &[Member<'_>], target: TsTarget) {
    writeln!(out, "export const {name}Codec = {{").expect("write to String");

    writeln!(out, "  encode(value: {name}): Uint8Array {{").expect("write to String");
    let parts = emit_compact_encoding(out, fields, "value", target);
    writeln!(out, "    return Uint8Array.from([{parts}]);").expect("write to String");
    out.push_str("  },\n");

    writeln!(out, "  decode(data: Uint8Array): {name} {{").expect("write to String");
    out.push_str("    let offset = 0;\n");
    let decoded = emit_compact_decoding(out, fields, "    ", target);
    writeln!(out, "    return {{ {decoded} }};").expect("write to String");
    out.push_str("  },\n");

    out.push_str("};\n\n");
}

/// Emit the encoding of the members of `source` and return the byte arrays to
/// concatenate.
///
/// Layout: `[fixed fields][all length prefixes][all tail data]`
fn emit_compact_encoding(
    out: &mut String,
    members: &[Member<'_>],
    source: &str,
    target: TsTarget,
) -> String {
    let (dynamic, fixed): (Vec<_>, Vec<_>) = members.iter().partition(|m| m.is_dynamic());

    // Phase 1: fixed fields
    if fixed.is_empty() {
        out.push_str("    const fixedBytes = new Uint8Array(0);\n");
    } else {
        emit_struct_codec(out, "fixedCodec", &fixed, "    ", target);
        writeln!(
            out,
            "    const fixedBytes = fixedCodec.encode({{ {} }});",
            copy_members(&fixed, source)
        )
        .expect("write to String");
    }

    // Phase 2: length prefixes
    let mut parts = vec!["...fixedBytes".to_string()];
    for m in &dynamic {
        let name = m.name;
        let pfx_codec = prefix_codec(m.prefix_bytes());
        if optional_dynamic_inner(m.ty).is_some() {
            writeln!(
                out,
                "    const {name}Tag = getU8Codec().encode({source}.{name} === null ? 0 : 1);"
            )
            .expect("write to String");
            parts.push(format!("...{name}Tag"));
            continue;
        }
        if is_string_type(m.ty) {
            writeln!(out, "    const {name}Bytes = new TextEncoder().encode({source}.{name});")
                .expect("write to String");
            writeln!(out, "    const {name}Prefix = {pfx_codec}.encode({name}Bytes.length);")
                .expect("write to String");
        } else {
            writeln!(out, "    const {name}Prefix = {pfx_codec}.encode({source}.{name}.length);")
                .expect("write to String");
        }
        parts.push(format!("...{name}Prefix"));
    }

    // Phase 3: tail data
    for m in &dynamic {
        let name = m.name;
        if let Some(inner) = optional_dynamic_inner(m.ty) {
            let pfx_codec = prefix_codec(m.prefix_bytes());
            if is_string_type(inner) {
                writeln!(
                    out,
                    "    const {name}Payload = {source}.{name} === null ? new Uint8Array(0) : new \
                     TextEncoder().encode({source}.{name});"
                )
                .expect("write to String");
                writeln!(
                    out,
                    "    const {name}Bytes = {source}.{name} === null ? new Uint8Array(0) : \
                     Uint8Array.from([...{pfx_codec}.encode({name}Payload.length), \
                     ...{name}Payload]);"
                )
                .expect("write to String");
            } else if let IdlType::Vec { vec } = inner {
                let item_codec = ts_codec(vec, target);
                writeln!(
                    out,
                    "    const {name}Payload = {source}.{name} === null ? new Uint8Array(0) : \
                     getArrayCodec({item_codec}, {{ size: {source}.{name}.length \
                     }}).encode({source}.{name});"
                )
                .expect("write to String");
                writeln!(
                    out,
                    "    const {name}Bytes = {source}.{name} === null ? new Uint8Array(0) : \
                     Uint8Array.from([...{pfx_codec}.encode({source}.{name}.length), \
                     ...{name}Payload]);"
                )
                .expect("write to String");
            }
        } else if let IdlType::Vec { vec } = m.ty {
            // A string is already encoded as `{name}Bytes` in phase 2.
            let item_codec = ts_codec(vec, target);
            writeln!(
                out,
                "    const {name}Bytes = getArrayCodec({item_codec}, {{ size: \
                 {source}.{name}.length }}).encode({source}.{name});"
            )
            .expect("write to String");
        }
        parts.push(format!("...{name}Bytes"));
    }

    parts.join(", ")
}

/// Emit the decoding of a compact layout from `data` at `offset`, and return
/// the members of the decoded object literal.
fn emit_compact_decoding(
    out: &mut String,
    members: &[Member<'_>],
    pad: &str,
    target: TsTarget,
) -> String {
    let (dynamic, fixed): (Vec<_>, Vec<_>) = members.iter().partition(|m| m.is_dynamic());

    // Phase 1: decode fixed fields
    if !fixed.is_empty() {
        emit_struct_codec(out, "fixedCodec", &fixed, pad, target);
        writeln!(out, "{pad}const fixedResult = fixedCodec.decode(data.slice(offset));")
            .expect("write to String");
        writeln!(
            out,
            "{pad}offset += fixedCodec.fixedSize ?? fixedCodec.encode(fixedResult).length;"
        )
        .expect("write to String");
    }

    // Phase 2: decode length prefixes
    for m in &dynamic {
        let name = m.name;
        if optional_dynamic_inner(m.ty).is_some() {
            writeln!(out, "{pad}const {name}Tag = getU8Codec().decode(data.slice(offset));")
                .expect("write to String");
            writeln!(out, "{pad}offset += 1;").expect("write to String");
            writeln!(
                out,
                "{pad}if ({name}Tag !== 0 && {name}Tag !== 1) throw new Error(\"invalid option tag \
                 for {name}\");"
            )
            .expect("write to String");
        } else {
            emit_length_decoding(out, m, pad);
        }
    }

    // Phase 3: decode tail data
    for m in &dynamic {
        let name = m.name;
        if let Some(inner) = optional_dynamic_inner(m.ty) {
            writeln!(out, "{pad}let {name}: {} | null = null;", ts_type(inner))
                .expect("write to String");
            writeln!(out, "{pad}if ({name}Tag === 1) {{").expect("write to String");
            let inner_pad = format!("{pad}  ");
            emit_length_decoding(out, m, &inner_pad);
            emit_payload_decoding(out, name, inner, &inner_pad, "", target);
            writeln!(out, "{pad}}}").expect("write to String");
        } else {
            emit_payload_decoding(out, name, m.ty, pad, "const ", target);
        }
    }

    let mut exprs: Vec<String> =
        fixed.iter().map(|m| format!("{}: fixedResult.{}", m.name, m.name)).collect();
    exprs.extend(dynamic.iter().map(|m| m.name.to_string()));
    exprs.join(", ")
}

fn emit_length_decoding(out: &mut String, m: &Member<'_>, pad: &str) {
    let name = m.name;
    let pfx = m.prefix_bytes();
    let pfx_codec = prefix_codec(pfx);
    writeln!(out, "{pad}const {name}Len = {pfx_codec}.decode(data.slice(offset));")
        .expect("write to String");
    writeln!(out, "{pad}offset += {pfx};").expect("write to String");
}

/// Emit the decoding of a string or vec whose length is in `{name}Len`.
fn emit_payload_decoding(
    out: &mut String,
    name: &str,
    ty: &IdlType,
    pad: &str,
    binding: &str,
    target: TsTarget,
) {
    if is_string_type(ty) {
        writeln!(
            out,
            "{pad}{binding}{name} = new TextDecoder().decode(data.slice(offset, offset + \
             Number({name}Len)));"
        )
        .expect("write to String");
        writeln!(out, "{pad}offset += Number({name}Len);").expect("write to String");
    } else if let IdlType::Vec { vec } = ty {
        let item_codec = ts_codec(vec, target);
        writeln!(
            out,
            "{pad}const {name}Codec = getArrayCodec({item_codec}, {{ size: Number({name}Len) }});"
        )
        .expect("write to String");
        writeln!(out, "{pad}{binding}{name} = {name}Codec.decode(data.slice(offset));")
            .expect("write to String");
        writeln!(out, "{pad}offset += {name}Codec.encode({name}).length;")
            .expect("write to String");
    }
}

fn account_role(signer: bool, writable: bool) -> &'static str {
    match (signer, writable) {
        (true, true) => "AccountRole.WRITABLE_SIGNER",
        (true, false) => "AccountRole.READONLY_SIGNER",
        (false, true) => "AccountRole.WRITABLE",
        (false, false) => "AccountRole.READONLY",
    }
}

struct PdaParam {
    name: String,
    ty: PdaParamType,
}

enum PdaParamType {
    Account,
    Arg(IdlType),
}

/// A collected PDA with its field name, seeds, and helper signature params.
struct PdaInfo {
    helper_name: String,
    seeds: Vec<IdlPdaSeed>,
    params: Vec<PdaParam>,
}

fn collect_pdas(idl: &Idl) -> Vec<PdaInfo> {
    let mut pdas: Vec<PdaInfo> = Vec::new();
    let mut seen_seeds: HashSet<String> = HashSet::new();
    let mut used_helper_names: HashMap<String, usize> = HashMap::new();

    for ix in &idl.instructions {
        let arg_types = instruction_arg_types(ix);
        for account in &ix.accounts {
            let IdlResolver::Pda { seeds, .. } = &account.resolver else { continue };
            if seeds.is_empty() || !pda_is_exportable(seeds, &arg_types) {
                continue;
            }

            // Use a serialized form for dedup since IdlPdaSeed doesn't impl Hash
            if !seen_seeds.insert(format!("{seeds:?}")) {
                continue;
            }

            let mut params: Vec<PdaParam> = Vec::new();
            for seed in seeds {
                let (path, ty) = match seed {
                    IdlPdaSeed::Const { .. } | IdlPdaSeed::AccountField { .. } => continue,
                    IdlPdaSeed::Account { path } => (path, PdaParamType::Account),
                    IdlPdaSeed::Arg { path, ty, .. } => (path, PdaParamType::Arg(ty.clone())),
                };
                if !params.iter().any(|param| param.name == *path) {
                    params.push(PdaParam { name: path.clone(), ty });
                }
            }

            pdas.push(PdaInfo {
                helper_name: unique_pda_helper_name(&account.name, &mut used_helper_names),
                seeds: seeds.clone(),
                params,
            });
        }
    }

    pdas
}

fn emit_pda_helpers(out: &mut String, pdas: &[PdaInfo], target: TsTarget, class_name: &str) {
    out.push_str("/* PDA Helpers */\n");

    for pda in pdas {
        let arg_types = pda_arg_types(pda);
        let params = pda
            .params
            .iter()
            .map(|param| match &param.ty {
                PdaParamType::Account => format!("{}: Address", param.name),
                PdaParamType::Arg(ty) => format!("{}: {}", param.name, ts_type(ty)),
            })
            .collect::<Vec<_>>()
            .join(", ");

        writeln!(out, "export async function {}({params}): Promise<Address> {{", pda.helper_name)
            .expect("write to String");
        match target {
            TsTarget::Web3js => {
                out.push_str("  return (await Address.findProgramAddress(\n");
                out.push_str("    [\n");
                write_ts_pda_seed_lines(out, &pda.seeds, target, &arg_types);
                writeln!(out, "    ],\n    {class_name}.programId,\n  ))[0];")
                    .expect("write to String");
            }
            TsTarget::Kit => {
                out.push_str("  return (await getProgramDerivedAddress({\n");
                out.push_str("    programAddress: PROGRAM_ADDRESS,\n");
                out.push_str("    seeds: [\n");
                write_ts_pda_seed_lines(out, &pda.seeds, target, &arg_types);
                out.push_str("    ],\n");
                out.push_str("  }))[0];\n");
            }
        }
        out.push_str("}\n\n");
    }
}

fn unique_pda_helper_name(
    field_name: &str,
    used_helper_names: &mut HashMap<String, usize>,
) -> String {
    let base = format!("find{}Address", snake_to_pascal(field_name));
    let count = used_helper_names.entry(base.clone()).or_insert(0);
    *count += 1;
    if *count == 1 { base } else { format!("{base}{count}") }
}

fn pda_helper_lookup(pdas: &[PdaInfo]) -> HashMap<String, String> {
    pdas.iter().map(|pda| (format!("{:?}", pda.seeds), pda.helper_name.clone())).collect()
}

fn helper_call_args(seeds: &[IdlPdaSeed], account_expr: &impl Fn(&str) -> String) -> String {
    let mut args = Vec::new();
    let mut seen = HashSet::new();

    for seed in seeds {
        let (name, expr) = match seed {
            IdlPdaSeed::Const { .. } => continue,
            IdlPdaSeed::Account { path } => (path.as_str(), account_expr(path)),
            IdlPdaSeed::AccountField { .. } => continue,
            IdlPdaSeed::Arg { path, .. } => (path.as_str(), format!("input.{path}")),
        };

        if seen.insert(name.to_string()) {
            args.push(expr);
        }
    }

    args.join(", ")
}

fn write_ts_pda_seed_lines(
    out: &mut String,
    seeds: &[IdlPdaSeed],
    target: TsTarget,
    arg_types: &HashMap<String, IdlType>,
) {
    for seed in seeds {
        match seed {
            IdlPdaSeed::Const { value } => write_byte_array(out, value),
            IdlPdaSeed::Account { path } => match target {
                TsTarget::Web3js => {
                    writeln!(out, "      {path}.toBytes(),").expect("write to String");
                }
                TsTarget::Kit => {
                    writeln!(out, "      getAddressCodec().encode({path}),")
                        .expect("write to String");
                }
            },
            IdlPdaSeed::AccountField { .. } => {}
            IdlPdaSeed::Arg { path, .. } => {
                let expr = arg_types
                    .get(path)
                    .map_or_else(|| path.clone(), |ty| ts_pda_arg_seed_expr(path, ty, target));
                writeln!(out, "      {expr},").expect("write to String");
            }
        }
    }
}

fn emit_inline_pda_derivation(
    out: &mut String,
    account_name: &str,
    seeds: &[IdlPdaSeed],
    idl: &Idl,
    target: TsTarget,
    arg_types: &HashMap<String, IdlType>,
    account_expr: &impl Fn(&str) -> String,
) {
    match target {
        TsTarget::Web3js => {
            writeln!(
                out,
                "    accountsMap[\"{account_name}\"] = (await Address.findProgramAddress("
            )
            .expect("write to String");
            out.push_str("      [\n");
            write_inline_pda_seed_lines(out, seeds, idl, target, arg_types, account_expr);
            writeln!(out, "      ],\n      {}.programId,\n    ))[0];", client_class_name(idl))
                .expect("write to String");
        }
        TsTarget::Kit => {
            writeln!(
                out,
                "    accountsMap[\"{account_name}\"] = (await getProgramDerivedAddress({{"
            )
            .expect("write to String");
            out.push_str("      programAddress: PROGRAM_ADDRESS,\n");
            out.push_str("      seeds: [\n");
            write_inline_pda_seed_lines(out, seeds, idl, target, arg_types, account_expr);
            out.push_str("      ],\n");
            out.push_str("    }))[0];\n");
        }
    }
}

fn write_inline_pda_seed_lines(
    out: &mut String,
    seeds: &[IdlPdaSeed],
    idl: &Idl,
    target: TsTarget,
    arg_types: &HashMap<String, IdlType>,
    account_expr: &impl Fn(&str) -> String,
) {
    for seed in seeds {
        match seed {
            IdlPdaSeed::Const { value } => write_byte_array(out, value),
            IdlPdaSeed::Account { path } => match target {
                TsTarget::Web3js => {
                    writeln!(out, "        {}.toBytes(),", account_expr(path))
                        .expect("write to String");
                }
                TsTarget::Kit => {
                    writeln!(out, "        getAddressCodec().encode({}),", account_expr(path))
                        .expect("write to String");
                }
            },
            IdlPdaSeed::AccountField { path, account, field } => {
                let expr = account_field_seed_var(path, field);
                let Some(ty) = account_field_type(idl, account, field) else {
                    writeln!(out, "        {expr},").expect("write to String");
                    continue;
                };
                writeln!(out, "        {},", ts_pda_arg_seed_expr(&expr, &ty, target))
                    .expect("write to String");
            }
            IdlPdaSeed::Arg { path, .. } => {
                let expr = arg_types.get(path).map_or_else(
                    || format!("input.{path}"),
                    |ty| ts_pda_arg_seed_expr(&format!("input.{path}"), ty, target),
                );
                writeln!(out, "        {expr},").expect("write to String");
            }
        }
    }
}

fn instruction_arg_types(ix: &IdlInstruction) -> HashMap<String, IdlType> {
    ix.args.iter().map(|arg| (arg.name.clone(), arg.ty.clone())).collect()
}

fn pda_arg_types(pda: &PdaInfo) -> HashMap<String, IdlType> {
    pda.params
        .iter()
        .filter_map(|param| match &param.ty {
            PdaParamType::Arg(ty) => Some((param.name.clone(), ty.clone())),
            PdaParamType::Account => None,
        })
        .collect()
}

fn pda_is_exportable(seeds: &[IdlPdaSeed], arg_types: &HashMap<String, IdlType>) -> bool {
    seeds.iter().all(|seed| match seed {
        IdlPdaSeed::Const { .. } => true,
        IdlPdaSeed::Account { path } => is_identifier(path),
        IdlPdaSeed::AccountField { .. } => false,
        IdlPdaSeed::Arg { path, .. } => is_identifier(path) && arg_types.contains_key(path),
    })
}

fn emit_account_field_seed_resolvers(
    out: &mut String,
    seeds: &[IdlPdaSeed],
    idl: &Idl,
    account_expr: &impl Fn(&str) -> String,
) {
    let mut seen = HashSet::new();
    for seed in seeds {
        let IdlPdaSeed::AccountField { path, account, field } = seed else {
            continue;
        };
        let key = format!("{path}.{field}");
        if !seen.insert(key) {
            continue;
        }
        if account_field_type(idl, account, field).is_none() {
            continue;
        }

        let data_var = account_field_data_var(path, field);
        let account_var = account_field_account_var(path, field);
        let value_var = account_field_seed_var(path, field);
        writeln!(
            out,
            "    const {data_var} = await resolver.getAccountData({});",
            account_expr(path)
        )
        .expect("write to String");
        writeln!(
            out,
            "    if ({data_var} === null) throw new Error(\"Unable to resolve account data for \
             {path}\");"
        )
        .expect("write to String");
        writeln!(out, "    const {account_var} = this.decode{account}({data_var});")
            .expect("write to String");
        writeln!(out, "    const {value_var} = {account_var}.{field};").expect("write to String");
    }
}

fn has_account_field_pda_seeds(idl: &Idl) -> bool {
    idl.instructions.iter().any(instruction_has_account_field_pda_seeds)
}

fn instruction_has_account_field_pda_seeds(ix: &IdlInstruction) -> bool {
    ix.accounts.iter().any(|account| {
        if let IdlResolver::Pda { seeds, .. } = &account.resolver {
            seeds.iter().any(|seed| matches!(seed, IdlPdaSeed::AccountField { .. }))
        } else {
            false
        }
    })
}

fn account_field_data_var(path: &str, field: &str) -> String {
    format!("__{}Data", account_field_var_stem(path, field))
}

fn account_field_account_var(path: &str, field: &str) -> String {
    format!("__{}Account", account_field_var_stem(path, field))
}

fn account_field_seed_var(path: &str, field: &str) -> String {
    format!("__{}Seed", account_field_var_stem(path, field))
}

fn account_field_var_stem(path: &str, field: &str) -> String {
    let mut out = String::new();
    for part in path.split('.').chain(field.split('.')) {
        if part.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(part);
        } else {
            out.push_str(&snake_to_pascal(part));
        }
    }
    out
}

fn is_identifier(path: &str) -> bool {
    let mut chars = path.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn ts_pda_arg_seed_expr(expr: &str, ty: &IdlType, target: TsTarget) -> String {
    match ty {
        IdlType::Primitive(p) => match p.as_str() {
            "pubkey" if target == TsTarget::Web3js => format!("{expr}.toBytes()"),
            "pubkey" | "bool" | "u8" | "u16" | "u32" | "u64" | "u128" | "i8" | "i16" | "i32"
            | "i64" | "i128" => format!("{}.encode({expr})", primitive_ts_codec(p, target)),
            _ => expr.to_string(),
        },
        _ => expr.to_string(),
    }
}

fn is_u8_type(ty: &IdlType) -> bool {
    matches!(ty, IdlType::Primitive(p) if p == "u8")
        || matches!(
            ty,
            IdlType::Defined { defined } if builtin_defined_primitive(&defined.name) == Some("u8")
        )
}

fn primitive_ts_type(primitive: &str) -> String {
    match primitive {
        "u8" | "u16" | "u32" | "i8" | "i16" | "i32" => "number".to_string(),
        "u64" | "u128" | "i64" | "i128" => "bigint".to_string(),
        "bool" => "boolean".to_string(),
        "pubkey" => "Address".to_string(),
        "string" => "string".to_string(),
        "bytes" => "Uint8Array".to_string(),
        other if other.starts_with('[') => "Uint8Array".to_string(),
        other => other.to_string(),
    }
}

fn primitive_ts_codec(primitive: &str, target: TsTarget) -> String {
    match primitive {
        "u8" => "getU8Codec()".to_string(),
        "u16" => "getU16Codec()".to_string(),
        "u32" => "getU32Codec()".to_string(),
        "u64" => "getU64Codec()".to_string(),
        "u128" => "getU128Codec()".to_string(),
        "i8" => "getI8Codec()".to_string(),
        "i16" => "getI16Codec()".to_string(),
        "i32" => "getI32Codec()".to_string(),
        "i64" => "getI64Codec()".to_string(),
        "i128" => "getI128Codec()".to_string(),
        "bool" => "getBooleanCodec()".to_string(),
        "pubkey" => match target {
            TsTarget::Web3js => "getWeb3jsAddressCodec()".to_string(),
            TsTarget::Kit => "getAddressCodec()".to_string(),
        },
        "string" => "addCodecSizePrefix(getUtf8Codec(), getU32Codec())".to_string(),
        other if other.starts_with('[') => {
            fixed_bytes_codec(super::parse_fixed_array_size(other).unwrap_or(1))
        }
        other => format!("/* unknown: {other} */"),
    }
}

fn fixed_bytes_codec(size: usize) -> String {
    format!(
        "transformCodec(fixCodecSize(getBytesCodec(), {size}), (value: Uint8Array) => value, value => Uint8Array.from(value))"
    )
}

fn ts_type(ty: &IdlType) -> String {
    match ty {
        IdlType::Primitive(p) => primitive_ts_type(p),
        IdlType::Option { option } => format!("{} | null", ts_type(option)),
        IdlType::Defined { defined } => builtin_defined_primitive(&defined.name)
            .map_or_else(|| defined.name.clone(), primitive_ts_type),
        IdlType::Vec { vec } => format!("Array<{}>", ts_type(vec)),
        IdlType::Array { array } => {
            let (item, _size) = array;
            if is_u8_type(item) {
                "Uint8Array".to_string()
            } else {
                format!("Array<{}>", ts_type(item))
            }
        }
        IdlType::Generic { generic } => generic.clone(),
    }
}

/// Generate codec expression for a type (no codec metadata).
fn ts_codec(ty: &IdlType, target: TsTarget) -> String {
    match ty {
        IdlType::Primitive(p) => primitive_ts_codec(p, target),
        IdlType::Option { option } => format!("getOptionCodec({})", ts_codec(option, target)),
        IdlType::Defined { defined } => builtin_defined_primitive(&defined.name).map_or_else(
            || format!("{}Codec", defined.name),
            |primitive| primitive_ts_codec(primitive, target),
        ),
        IdlType::Vec { vec } => {
            format!("getArrayCodec({}, {{ size: getU32Codec() }})", ts_codec(vec, target))
        }
        IdlType::Array { array } => {
            let (item, size) = array;
            if is_u8_type(item) {
                fixed_bytes_codec(*size)
            } else {
                format!("getArrayCodec({}, {{ size: {} }})", ts_codec(item, target), size)
            }
        }
        IdlType::Generic { generic } => format!("/* generic: {generic} */"),
    }
}

/// Extract prefix byte width from a codec's ScalarRepr.
fn scalar_repr_bytes(repr: &ScalarRepr) -> usize {
    match repr.ty.as_str() {
        "u8" => 1,
        "u16" => 2,
        "u32" => 4,
        "u64" => 8,
        _ => 4,
    }
}

/// Map prefix byte width to the corresponding TS codec expression.
fn prefix_codec(prefix_bytes: usize) -> &'static str {
    match prefix_bytes {
        1 => "getU8Codec()",
        2 => "getU16Codec()",
        4 => "getU32Codec()",
        _ => "getU64Codec()",
    }
}

/// Map prefix byte width to the integer type name used for codec tracking.
fn prefix_int_type(prefix_bytes: usize) -> &'static str {
    match prefix_bytes {
        1 => "u8",
        2 => "u16",
        4 => "u32",
        _ => "u64",
    }
}

fn collect_used_codecs(idl: &Idl) -> HashSet<String> {
    let mut used = HashSet::new();

    fn visit_type_into(ty: &IdlType, used: &mut HashSet<String>) {
        match ty {
            IdlType::Primitive(p) => {
                if p == "string" {
                    used.insert("u32".into());
                }
                used.insert(p.clone());
            }
            IdlType::Option { option } => {
                used.insert("option".to_string());
                visit_type_into(option, used);
            }
            IdlType::Vec { vec } => {
                used.insert("dynVec".to_string());
                visit_type_into(vec, used);
            }
            IdlType::Array { array } => {
                if is_u8_type(&array.0) {
                    used.insert("fixedBytes".to_string());
                } else {
                    used.insert("fixedArray".to_string());
                    visit_type_into(&array.0, used);
                }
            }
            IdlType::Defined { defined } => {
                if let Some(primitive) = builtin_defined_primitive(&defined.name) {
                    used.insert(primitive.to_string());
                }
            }
            IdlType::Generic { .. } => {}
        }
    }

    fn visit_codec_into(codec: &Option<IdlCodec>, used: &mut HashSet<String>) {
        if let Some(IdlCodec::SizePrefixed { prefix, .. }) = codec {
            let pfx_bytes = scalar_repr_bytes(prefix);
            used.insert(prefix_int_type(pfx_bytes).to_string());
            used.insert("dynString".to_string());
        }
    }

    for type_def in &idl.types {
        for field in &type_def.fields {
            visit_type_into(&field.ty, &mut used);
            visit_codec_into(&field.codec, &mut used);
        }
    }
    for ix in &idl.instructions {
        for arg in &ix.args {
            visit_type_into(&arg.ty, &mut used);
            visit_codec_into(&arg.codec, &mut used);
        }
    }

    used
}

/// Write a `new Uint8Array([...])` seed line directly to the output.
fn write_byte_array(out: &mut String, value: &[u8]) {
    out.push_str("        new Uint8Array([");
    for (i, b) in value.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write!(out, "{b}").expect("write to String");
    }
    out.push_str("]),\n");
}

const WEB3JS_ADDRESS_CODEC_HELPER: &str = r#"function getWeb3jsAddressCodec() {
  return transformCodec(
    fixCodecSize(getBytesCodec(), 32),
    (value: Address) => value.toBytes(),
    bytes => new Address(bytes),
  );
}
"#;

const MATCH_DISC_HELPER: &str = r#"function matchDisc(data: Uint8Array, disc: Uint8Array): boolean {
  if (data.length < disc.length) return false;
  for (let i = 0; i < disc.length; i++) {
    if (data[i] !== disc[i]) return false;
  }
  return true;
}
"#;
