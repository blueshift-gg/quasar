use {
    crate::types::{Idl, IdlArg, IdlCodec, IdlInstruction, IdlPdaSeed, IdlResolver, IdlType},
    quasar_schema::{camel_to_pascal, camel_to_snake, snake_to_pascal},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedIdentity {
    pub program_name: String,
    pub crate_name: String,
    pub client_name: String,
    pub typescript_dir: String,
    pub typescript_package: String,
    pub python_package: String,
    pub go_package: String,
    pub rust_client_crate: String,
}

impl ResolvedIdentity {
    pub fn from_idl(idl: &Idl) -> Self {
        let program_name = idl.name.clone();
        let crate_name = idl.metadata.crate_name.clone().unwrap_or_default();
        let client_name =
            if crate_name.is_empty() { program_name.clone() } else { crate_name.clone() };
        let go_package = client_name.replace('-', "_");

        Self {
            program_name,
            crate_name,
            typescript_dir: client_name.clone(),
            typescript_package: format!("{client_name}-client"),
            python_package: client_name.clone(),
            go_package,
            rust_client_crate: format!("{client_name}-client"),
            client_name,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramFeatures {
    pub has_instructions: bool,
    pub has_accounts: bool,
    pub has_events: bool,
    pub has_types: bool,
    pub has_errors: bool,
    pub has_args: bool,
    pub has_pdas: bool,
    pub has_pda_account_seeds: bool,
    pub has_public_key: bool,
    pub has_option: bool,
    pub has_dynamic: bool,
    pub has_float: bool,
    pub needs_codecs: bool,
}

impl ProgramFeatures {
    pub fn from_idl(idl: &Idl) -> Self {
        let mut features = Self {
            has_instructions: !idl.instructions.is_empty(),
            has_accounts: !idl.accounts.is_empty(),
            has_events: !idl.events.is_empty(),
            has_types: !idl.types.is_empty(),
            has_errors: !idl.errors.is_empty(),
            has_args: idl.instructions.iter().any(|ix| !ix.args.is_empty()),
            has_pdas: idl.instructions.iter().any(|ix| {
                ix.accounts
                    .iter()
                    .any(|account| matches!(account.resolver, IdlResolver::Pda { .. }))
            }),
            has_pda_account_seeds: idl.instructions.iter().any(|ix| {
                ix.accounts.iter().any(|account| {
                    if let IdlResolver::Pda { seeds, .. } = &account.resolver {
                        seeds.iter().any(|seed| {
                            matches!(
                                seed,
                                IdlPdaSeed::Account { .. } | IdlPdaSeed::AccountField { .. }
                            )
                        })
                    } else {
                        false
                    }
                })
            }),
            ..Self::default()
        };

        let mut visit = |ty: &IdlType| {
            if type_has_public_key(ty) {
                features.has_public_key = true;
            }
            if type_has_option(ty) {
                features.has_option = true;
            }
            if type_has_float(ty) {
                features.has_float = true;
            }
        };

        for type_def in &idl.types {
            for field in &type_def.fields {
                visit_type(&field.ty, &mut visit);
            }
        }
        for ix in &idl.instructions {
            for arg in &ix.args {
                visit_type(&arg.ty, &mut visit);
                // Check codec for dynamic fields
                if arg.codec.is_some() {
                    features.has_dynamic = true;
                }
            }
        }

        features.needs_codecs = features.has_types || features.has_args;
        features
    }
}

#[derive(Clone)]
pub struct ProgramModel<'a> {
    pub idl: &'a Idl,
    pub identity: ResolvedIdentity,
    pub features: ProgramFeatures,
}

impl<'a> ProgramModel<'a> {
    pub fn new(idl: &'a Idl) -> Self {
        Self {
            idl,
            identity: ResolvedIdentity::from_idl(idl),
            features: ProgramFeatures::from_idl(idl),
        }
    }
}

pub fn visit_type(ty: &IdlType, visit: &mut impl FnMut(&IdlType)) {
    visit(ty);
    match ty {
        IdlType::Option { option } => visit_type(option, visit),
        IdlType::Vec { vec } => visit_type(vec, visit),
        IdlType::Array { array } => visit_type(&array.0, visit),
        _ => {}
    }
}

pub fn type_has_option(ty: &IdlType) -> bool {
    match ty {
        IdlType::Option { .. } => true,
        IdlType::Vec { vec } => type_has_option(vec),
        IdlType::Array { array } => type_has_option(&array.0),
        _ => false,
    }
}

pub fn type_has_float(ty: &IdlType) -> bool {
    match ty {
        IdlType::Primitive(p) => p == "f32" || p == "f64",
        IdlType::Option { option } => type_has_float(option),
        IdlType::Vec { vec } => type_has_float(vec),
        IdlType::Array { array } => type_has_float(&array.0),
        _ => false,
    }
}

pub fn type_has_public_key(ty: &IdlType) -> bool {
    match ty {
        IdlType::Primitive(p) => p == "pubkey",
        IdlType::Option { option } => type_has_public_key(option),
        IdlType::Vec { vec } => type_has_public_key(vec),
        IdlType::Array { array } => type_has_public_key(&array.0),
        _ => false,
    }
}

/// The primitive behind one of the runtime's `Pod*` integer wrappers.
pub(super) fn builtin_defined_primitive(name: &str) -> Option<&'static str> {
    match name {
        "PodBool" => Some("bool"),
        "PodU8" => Some("u8"),
        "PodI8" => Some("i8"),
        "PodU16" => Some("u16"),
        "PodI16" => Some("i16"),
        "PodU32" => Some("u32"),
        "PodI32" => Some("i32"),
        "PodU64" => Some("u64"),
        "PodI64" => Some("i64"),
        "PodU128" => Some("u128"),
        "PodI128" => Some("i128"),
        _ => None,
    }
}

pub(super) fn is_string_type(ty: &IdlType) -> bool {
    matches!(ty, IdlType::Primitive(p) if p == "string")
}

/// The string or vec directly inside an option.
pub(super) fn optional_dynamic_inner(ty: &IdlType) -> Option<&IdlType> {
    match ty {
        IdlType::Option { option }
            if is_string_type(option) || matches!(**option, IdlType::Vec { .. }) =>
        {
            Some(option)
        }
        _ => None,
    }
}

/// The string or vec at the bottom of any nesting of options.
pub(super) fn dynamic_payload_type(ty: &IdlType) -> Option<&IdlType> {
    match ty {
        IdlType::Primitive(p) if p == "string" => Some(ty),
        IdlType::Vec { .. } => Some(ty),
        IdlType::Option { option } => dynamic_payload_type(option),
        _ => None,
    }
}

pub(super) fn is_optional_dynamic(ty: &IdlType) -> bool {
    matches!(ty, IdlType::Option { option } if dynamic_payload_type(option).is_some())
}

/// Returns `true` if the arg is a top-level dynamic type (string with codec or
/// Vec with codec). These require compact 3-phase encoding at the instruction
/// level.
pub(super) fn is_direct_dynamic(arg: &IdlArg) -> bool {
    arg.codec.is_some() && dynamic_payload_type(&arg.ty).is_some()
}

pub(super) fn arg_prefix_bytes(arg: &IdlArg) -> usize {
    arg.codec.as_ref().map_or(2, IdlCodec::prefix_bytes)
}

/// An account field used as a PDA seed, which the caller passes as an input.
pub(super) struct AccountFieldSeedInput {
    pub(super) path: String,
    pub(super) field: String,
    pub(super) ty: IdlType,
}

pub(super) fn account_field_seed_inputs(
    ix: &IdlInstruction,
    idl: &Idl,
) -> Vec<AccountFieldSeedInput> {
    let mut inputs: Vec<AccountFieldSeedInput> = Vec::new();
    for acc in &ix.accounts {
        let IdlResolver::Pda { seeds, .. } = &acc.resolver else {
            continue;
        };
        for seed in seeds {
            let IdlPdaSeed::AccountField { path, account, field } = seed else {
                continue;
            };
            if inputs.iter().any(|input| input.path == *path && input.field == *field) {
                continue;
            }
            if let Some(ty) = account_field_type(idl, account, field) {
                inputs.push(AccountFieldSeedInput { path: path.clone(), field: field.clone(), ty });
            }
        }
    }
    inputs
}

/// Resolve a dotted `field` path starting from the type named `account`.
pub(super) fn account_field_type(idl: &Idl, account: &str, field: &str) -> Option<IdlType> {
    let mut current_account = account;
    let mut field_ty = None;

    for segment in field.split('.') {
        let type_def = idl.types.iter().find(|ty| ty.name == current_account)?;
        let field_def = type_def.fields.iter().find(|f| f.name == segment)?;
        field_ty = Some(&field_def.ty);
        if let IdlType::Defined { defined } = &field_def.ty {
            current_account = &defined.name;
        }
    }

    field_ty.cloned()
}

pub fn python_field_path(path: &str) -> String {
    path.split('.').map(camel_to_snake).collect::<Vec<_>>().join(".")
}

pub fn go_field_path(path: &str) -> String {
    path.split('.')
        .map(|segment| {
            if segment.contains('_') { snake_to_pascal(segment) } else { camel_to_pascal(segment) }
        })
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use {super::*, crate::types::IdlMetadata};

    fn idl_with_names(name: &str, crate_name: &str) -> Idl {
        Idl {
            spec: "quasar-idl/1.0.0".to_string(),
            name: name.to_string(),
            version: "0.1.0".to_string(),
            address: "11111111111111111111111111111111".to_string(),
            metadata: IdlMetadata {
                crate_name: if crate_name.is_empty() { None } else { Some(crate_name.to_string()) },
                ..Default::default()
            },
            docs: vec![],
            instructions: vec![],
            accounts: vec![],
            events: vec![],
            types: vec![],
            errors: vec![],
            constants: vec![],
            wrappers: None,
            extensions: None,
            hashes: None,
        }
    }

    #[test]
    fn resolved_identity_prefers_crate_name_when_present() {
        let idl = idl_with_names("multisig", "quasar-multisig");
        let identity = ResolvedIdentity::from_idl(&idl);

        assert_eq!(identity.client_name, "quasar-multisig");
        assert_eq!(identity.typescript_dir, "quasar-multisig");
        assert_eq!(identity.typescript_package, "quasar-multisig-client");
        assert_eq!(identity.python_package, "quasar-multisig");
        assert_eq!(identity.go_package, "quasar_multisig");
        assert_eq!(identity.rust_client_crate, "quasar-multisig-client");
    }

    #[test]
    fn resolved_identity_falls_back_to_program_name_when_crate_name_missing() {
        let idl = idl_with_names("vault", "");
        let identity = ResolvedIdentity::from_idl(&idl);

        assert_eq!(identity.client_name, "vault");
        assert_eq!(identity.typescript_package, "vault-client");
        assert_eq!(identity.go_package, "vault");
    }

    #[test]
    fn path_lowering_matches_generated_field_conventions() {
        assert_eq!(
            python_field_path("walletConfig.approvalThreshold"),
            "wallet_config.approval_threshold"
        );
        assert_eq!(
            go_field_path("walletConfig.approval_threshold"),
            "WalletConfig.ApprovalThreshold"
        );
    }
}
