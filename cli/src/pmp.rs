//! Native Rust client for the Solana Program Metadata Program (PMP).
//!
//! Targets `ProgM6JCCvbYkfKqJYHePx4xxSUSqJp7rh8Lyv7nk7S` (`solana-program/program-metadata`),
//! implementing PDA derivation, header/payload encoding and decoding, instruction builders,
//! and legacy Solana transaction compilation and Ed25519 signing.

use {
    crate::error::CliError,
    ed25519_dalek::{Signer as _, SigningKey},
    flate2::{
        Compression as FlateCompression,
        read::{GzDecoder, ZlibDecoder},
        write::ZlibEncoder,
    },
    solana_address::Address,
    solana_instruction::{AccountMeta, Instruction},
    solana_sdk_ids::{bpf_loader_upgradeable, compute_budget, system_program, sysvar},
    std::{
        collections::HashMap,
        fs,
        io::{Read, Write},
        path::Path,
        str::FromStr,
    },
};

/// Official Solana Program Metadata Program (PMP) address.
pub const PMP_PROGRAM_ID: Address =
    Address::from_str_const("ProgM6JCCvbYkfKqJYHePx4xxSUSqJp7rh8Lyv7nk7S");

/// Fixed byte length of a PMP metadata seed.
pub const SEED_LEN: usize = 16;

/// Fixed 16-byte PMP seed for IDL accounts (`"idl"` zero-padded on the right).
pub const IDL_SEED_BYTES: [u8; SEED_LEN] = *b"idl\0\0\0\0\0\0\0\0\0\0\0\0\0";

/// Fixed byte length of both PMP `Header` and `Buffer` account headers.
pub const HEADER_LEN: usize = 96;

/// Maximum serialized legacy Solana transaction size in bytes.
pub const MAX_TX_BYTES: usize = 1232;

/// Maximum Solana account data length (10 MiB).
pub const MAX_ACCOUNT_DATA_LEN: usize = 10 * 1024 * 1024;

/// Maximum decompressed payload size accepted by `fetch` (16 MiB guard against decompression bombs).
pub const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum data growth permitted by the Solana runtime in a single realloc instruction.
pub const MAX_REALLOC_INCREASE: usize = 10_240;

/// Maximum payload size sent inline inside a single `Initialize` or `SetData` transaction.
///
/// Leaves comfortable headroom for up to two signatures, transfer/compute-budget
/// instructions, and 5+ account keys under the 1232-byte packet limit.
pub const INLINE_DATA_LIMIT: usize = 700;

/// Chunk size for `Write` instructions into buffer accounts.
pub const WRITE_CHUNK_SIZE: usize = 750;

/// PMP account discriminator byte (`account_data[0]`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountDiscriminator {
    Empty = 0,
    Buffer = 1,
    Metadata = 2,
}

impl TryFrom<u8> for AccountDiscriminator {
    type Error = CliError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Empty),
            1 => Ok(Self::Buffer),
            2 => Ok(Self::Metadata),
            other => Err(CliError::message(format!("unknown PMP account discriminator: {other}"))),
        }
    }
}

/// PMP instruction discriminators matching `ProgramMetadataInstruction`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PmpInstruction {
    Write = 0,
    Initialize = 1,
    SetAuthority = 2,
    SetData = 3,
    SetImmutable = 4,
    Trim = 5,
    Close = 6,
    Allocate = 7,
    Extend = 8,
}

/// PMP content encoding enum (`header.encoding`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    None = 0,
    Utf8 = 1,
    Base58 = 2,
    Base64 = 3,
}

impl TryFrom<u8> for Encoding {
    type Error = CliError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Utf8),
            2 => Ok(Self::Base58),
            3 => Ok(Self::Base64),
            other => Err(CliError::message(format!("unknown PMP encoding: {other}"))),
        }
    }
}

/// PMP payload compression enum (`header.compression`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None = 0,
    Gzip = 1,
    Zlib = 2,
}

impl TryFrom<u8> for Compression {
    type Error = CliError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Gzip),
            2 => Ok(Self::Zlib),
            other => Err(CliError::message(format!("unknown PMP compression: {other}"))),
        }
    }
}

/// PMP content format enum (`header.format`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    None = 0,
    Json = 1,
    Yaml = 2,
    Toml = 3,
}

impl TryFrom<u8> for Format {
    type Error = CliError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Json),
            2 => Ok(Self::Yaml),
            3 => Ok(Self::Toml),
            other => Err(CliError::message(format!("unknown PMP format: {other}"))),
        }
    }
}

/// PMP data storage source enum (`header.data_source`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataSource {
    Direct = 0,
    Url = 1,
    External = 2,
}

impl TryFrom<u8> for DataSource {
    type Error = CliError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Direct),
            1 => Ok(Self::Url),
            2 => Ok(Self::External),
            other => Err(CliError::message(format!("unknown PMP data source: {other}"))),
        }
    }
}

/// Parsed 96-byte PMP `Header` structure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataHeader {
    pub discriminator: AccountDiscriminator,
    pub program: Address,
    pub authority: Option<Address>,
    pub mutable: bool,
    pub canonical: bool,
    pub seed: [u8; SEED_LEN],
    pub encoding: Encoding,
    pub compression: Compression,
    pub format: Format,
    pub data_source: DataSource,
    pub data_length: u32,
}

impl MetadataHeader {
    /// Parse a PMP metadata account into its header and declared payload slice.
    pub fn parse(account_data: &[u8]) -> Result<(Self, &[u8]), CliError> {
        if account_data.len() < HEADER_LEN {
            return Err(CliError::message(format!(
                "invalid PMP metadata account: expected at least {HEADER_LEN} bytes, found {}",
                account_data.len()
            )));
        }

        let discriminator = AccountDiscriminator::try_from(account_data[0])?;
        if discriminator != AccountDiscriminator::Metadata {
            return Err(CliError::message(format!(
                "account is not an initialized PMP metadata account (discriminator: \
                 {discriminator:?})"
            )));
        }

        let program = address_from_slice(&account_data[1..33])?;
        let raw_authority = address_from_slice(&account_data[33..65])?;
        let authority =
            (raw_authority != Address::new_from_array([0u8; 32])).then_some(raw_authority);
        let mutable = account_data[65] != 0;
        let canonical = account_data[66] != 0;

        let mut seed = [0u8; SEED_LEN];
        seed.copy_from_slice(&account_data[67..83]);

        let encoding = Encoding::try_from(account_data[83])?;
        let compression = Compression::try_from(account_data[84])?;
        let format = Format::try_from(account_data[85])?;
        let data_source = DataSource::try_from(account_data[86])?;
        let data_length = u32::from_le_bytes([
            account_data[87],
            account_data[88],
            account_data[89],
            account_data[90],
        ]);

        let end = HEADER_LEN
            .checked_add(data_length as usize)
            .ok_or_else(|| CliError::message("PMP metadata data_length overflow"))?;
        if account_data.len() < end {
            return Err(CliError::message(format!(
                "truncated PMP metadata account: header declares {data_length} bytes after header, \
                 but account has only {} payload bytes",
                account_data.len() - HEADER_LEN
            )));
        }

        let header = Self {
            discriminator,
            program,
            authority,
            mutable,
            canonical,
            seed,
            encoding,
            compression,
            format,
            data_source,
            data_length,
        };

        Ok((header, &account_data[HEADER_LEN..end]))
    }
}

/// Parse a base58 Solana public key string into an [`Address`].
pub fn parse_address(s: &str) -> Result<Address, CliError> {
    Address::from_str(s.trim())
        .map_err(|e| CliError::message(format!("invalid Solana address \"{s}\": {e}")))
}

fn address_from_slice(bytes: &[u8]) -> Result<Address, CliError> {
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| CliError::message(format!("expected 32-byte address, got {}", bytes.len())))?;
    Ok(Address::new_from_array(arr))
}

/// Derive a canonical (`authority = None`) or non-canonical (`authority = Some(..)`) PMP metadata PDA.
pub fn derive_metadata_pda(
    program_id: &Address,
    authority: Option<&Address>,
    seed: &[u8; SEED_LEN],
) -> (Address, u8) {
    match authority {
        None => Address::find_program_address(&[program_id.as_ref(), seed], &PMP_PROGRAM_ID),
        Some(auth) => Address::find_program_address(
            &[program_id.as_ref(), auth.as_ref(), seed],
            &PMP_PROGRAM_ID,
        ),
    }
}

/// Extract the `ProgramData` account address from an upgradeable program account's bytes.
///
/// Returns `None` for non-upgradeable (BPF Loader v1/v2) programs.
pub fn parse_program_data_address(
    program_owner: &Address,
    program_account_data: &[u8],
) -> Option<Address> {
    if program_owner != &bpf_loader_upgradeable::ID {
        return None;
    }
    if program_account_data.len() < 36 {
        return None;
    }
    let state_tag = u32::from_le_bytes([
        program_account_data[0],
        program_account_data[1],
        program_account_data[2],
        program_account_data[3],
    ]);
    // UpgradeableLoaderState::Program == 2
    if state_tag != 2 {
        return None;
    }
    address_from_slice(&program_account_data[4..36]).ok()
}

/// Extract the upgrade authority from a BPF Loader Upgradeable `ProgramData` account.
///
/// Returns `Ok(Some(authority))` when set, `Ok(None)` when the program is immutable/frozen,
/// or `Err` if the account bytes are not a valid `UpgradeableLoaderState::ProgramData`.
pub fn parse_program_upgrade_authority(
    program_data_bytes: &[u8],
) -> Result<Option<Address>, CliError> {
    if program_data_bytes.len() < 13 {
        return Err(CliError::message("invalid ProgramData account: truncated header"));
    }
    let state_tag = u32::from_le_bytes([
        program_data_bytes[0],
        program_data_bytes[1],
        program_data_bytes[2],
        program_data_bytes[3],
    ]);
    // UpgradeableLoaderState::ProgramData == 3
    if state_tag != 3 {
        return Err(CliError::message(format!(
            "invalid ProgramData account discriminator: {state_tag}"
        )));
    }
    match program_data_bytes[12] {
        0 => Ok(None),
        1 => {
            if program_data_bytes.len() < 45 {
                return Err(CliError::message("invalid ProgramData account: truncated authority"));
            }
            Ok(Some(address_from_slice(&program_data_bytes[13..45])?))
        }
        other => {
            Err(CliError::message(format!("invalid ProgramData authority option byte: {other}")))
        }
    }
}

/// Compress raw payload bytes according to the selected PMP [`Compression`].
pub fn compress_payload(data: &[u8], compression: Compression) -> Result<Vec<u8>, CliError> {
    match compression {
        Compression::None => Ok(data.to_vec()),
        Compression::Zlib => {
            let mut encoder = ZlibEncoder::new(Vec::new(), FlateCompression::best());
            encoder
                .write_all(data)
                .map_err(|e| CliError::message(format!("zlib compression failed: {e}")))?;
            encoder.finish().map_err(|e| CliError::message(format!("zlib compression failed: {e}")))
        }
        Compression::Gzip => {
            Err(CliError::message("gzip compression is not supported for writes; use zlib or none"))
        }
    }
}

/// Decompress raw payload bytes according to the metadata header's [`Compression`]
/// (`None`, `Zlib`, or `Gzip`), bounded at [`MAX_DECOMPRESSED_BYTES`].
pub fn decompress_payload(data: &[u8], compression: Compression) -> Result<Vec<u8>, CliError> {
    match compression {
        Compression::None => {
            if data.len() > MAX_DECOMPRESSED_BYTES {
                return Err(CliError::message(format!(
                    "metadata payload exceeds {MAX_DECOMPRESSED_BYTES}-byte limit"
                )));
            }
            Ok(data.to_vec())
        }
        Compression::Zlib => read_bounded(ZlibDecoder::new(data), "zlib"),
        Compression::Gzip => read_bounded(GzDecoder::new(data), "gzip"),
    }
}

fn read_bounded<R: Read>(reader: R, kind: &str) -> Result<Vec<u8>, CliError> {
    let mut out = Vec::new();
    let mut limited = reader.take((MAX_DECOMPRESSED_BYTES + 1) as u64);
    limited
        .read_to_end(&mut out)
        .map_err(|e| CliError::message(format!("{kind} decompression failed: {e}")))?;
    if out.len() > MAX_DECOMPRESSED_BYTES {
        return Err(CliError::message(format!(
            "{kind} decompressed metadata exceeds {MAX_DECOMPRESSED_BYTES}-byte safety limit"
        )));
    }
    Ok(out)
}

/// Decode decompressed UTF-8 IDL payload bytes.
pub fn decode_utf8_content(bytes: &[u8], encoding: Encoding) -> Result<String, CliError> {
    match encoding {
        Encoding::Utf8 => String::from_utf8(bytes.to_vec())
            .map_err(|e| CliError::message(format!("metadata content is not valid UTF-8: {e}"))),
        other => Err(CliError::message(format!(
            "unsupported PMP IDL encoding {other:?} (expected Utf8)"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Instruction builders
// ---------------------------------------------------------------------------

/// `SystemProgram::CreateAccount` (`[0u32 LE, lamports u64 LE, space u64 LE, owner [u8; 32]]`).
pub fn ix_system_create_account(
    from: &Address,
    new_account: &Address,
    lamports: u64,
    space: u64,
    owner: &Address,
) -> Instruction {
    let mut data = Vec::with_capacity(52);
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&lamports.to_le_bytes());
    data.extend_from_slice(&space.to_le_bytes());
    data.extend_from_slice(owner.as_ref());
    Instruction {
        program_id: system_program::ID,
        accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*new_account, true)],
        data,
    }
}

/// `SystemProgram::Transfer` (`[2u32 LE, lamports u64 LE]`).
pub fn ix_system_transfer(from: &Address, to: &Address, lamports: u64) -> Instruction {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&2u32.to_le_bytes());
    data.extend_from_slice(&lamports.to_le_bytes());
    Instruction {
        program_id: system_program::ID,
        accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*to, false)],
        data,
    }
}

/// `ComputeBudget::SetComputeUnitLimit` (`[2u8, units u32 LE]`).
pub fn ix_set_compute_unit_limit(units: u32) -> Instruction {
    let mut data = Vec::with_capacity(5);
    data.push(2u8);
    data.extend_from_slice(&units.to_le_bytes());
    Instruction { program_id: compute_budget::ID, accounts: vec![], data }
}

/// `ComputeBudget::SetComputeUnitPrice` (`[3u8, micro_lamports u64 LE]`).
pub fn ix_set_compute_unit_price(micro_lamports: u64) -> Instruction {
    let mut data = Vec::with_capacity(9);
    data.push(3u8);
    data.extend_from_slice(&micro_lamports.to_le_bytes());
    Instruction { program_id: compute_budget::ID, accounts: vec![], data }
}

/// `PMP::Allocate` (discriminator `7`).
///
/// Upstream PMP identifies a keypair buffer by `buffer == authority` (with `seed = None`
/// and `buffer` signing). To assign a different authority, follow `Allocate` with
/// `ix_set_authority` in the same transaction.
///
/// For PDA buffers, pass `is_keypair_buffer = false`, `program = Some(..)`, and
/// `seed = Some(..)`.
pub fn ix_allocate(
    buffer: &Address,
    is_keypair_buffer: bool,
    authority: &Address,
    program: Option<&Address>,
    program_data: Option<&Address>,
    seed: Option<&[u8; SEED_LEN]>,
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*buffer, is_keypair_buffer),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*program.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(system_program::ID, false),
    ];

    let mut data = Vec::with_capacity(1 + seed.map_or(0, |_| SEED_LEN));
    data.push(PmpInstruction::Allocate as u8);
    if let Some(s) = seed {
        data.extend_from_slice(s);
    }

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data }
}

/// `PMP::Write` (discriminator `0`).
pub fn ix_write(
    target_buffer: &Address,
    authority: &Address,
    source_buffer: Option<&Address>,
    offset: u32,
    bytes: &[u8],
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*target_buffer, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*source_buffer.unwrap_or(&PMP_PROGRAM_ID), false),
    ];

    let mut data = Vec::with_capacity(5 + bytes.len());
    data.push(PmpInstruction::Write as u8);
    data.extend_from_slice(&offset.to_le_bytes());
    data.extend_from_slice(bytes);

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data }
}

/// `PMP::Initialize` (discriminator `1`).
///
/// When initializing from a pre-allocated PDA buffer, pass `use_system_program = false`
/// and `inline_data = &[]`. When initializing directly into an unallocated pre-funded PDA,
/// pass `use_system_program = true` and the inline payload bytes.
#[allow(clippy::too_many_arguments)]
pub fn ix_initialize(
    metadata: &Address,
    authority: &Address,
    program: &Address,
    program_data: Option<&Address>,
    use_system_program: bool,
    seed: &[u8; SEED_LEN],
    encoding: Encoding,
    compression: Compression,
    format: Format,
    data_source: DataSource,
    inline_data: &[u8],
) -> Instruction {
    let system_account = if use_system_program { system_program::ID } else { PMP_PROGRAM_ID };
    let accounts = vec![
        AccountMeta::new(*metadata, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*program, false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(system_account, false),
    ];

    let mut data = Vec::with_capacity(1 + SEED_LEN + 4 + inline_data.len());
    data.push(PmpInstruction::Initialize as u8);
    data.extend_from_slice(seed);
    data.push(encoding as u8);
    data.push(compression as u8);
    data.push(format as u8);
    data.push(data_source as u8);
    data.extend_from_slice(inline_data);

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data }
}

/// `PMP::SetData` (discriminator `3`).
///
/// Pass `buffer = Some(..)` and `inline_data = &[]` to copy from a buffer account,
/// or `buffer = None` and non-empty `inline_data` to update inline.
#[allow(clippy::too_many_arguments)]
pub fn ix_set_data(
    metadata: &Address,
    authority: &Address,
    buffer: Option<&Address>,
    program: Option<&Address>,
    program_data: Option<&Address>,
    encoding: Encoding,
    compression: Compression,
    format: Format,
    data_source: DataSource,
    inline_data: &[u8],
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*metadata, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*buffer.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
    ];

    let mut data = Vec::with_capacity(5 + inline_data.len());
    data.push(PmpInstruction::SetData as u8);
    data.push(encoding as u8);
    data.push(compression as u8);
    data.push(format as u8);
    data.push(data_source as u8);
    data.extend_from_slice(inline_data);

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data }
}

/// `PMP::Extend` (discriminator `8`).
pub fn ix_extend(
    account: &Address,
    authority: &Address,
    program: Option<&Address>,
    program_data: Option<&Address>,
    additional_bytes: u16,
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*account, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*program.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
    ];

    let mut data = Vec::with_capacity(3);
    data.push(PmpInstruction::Extend as u8);
    data.extend_from_slice(&additional_bytes.to_le_bytes());

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data }
}

/// `PMP::Trim` (discriminator `5`).
pub fn ix_trim(
    account: &Address,
    authority: &Address,
    program: Option<&Address>,
    program_data: Option<&Address>,
    destination: &Address,
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*account, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*program.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new(*destination, false),
        AccountMeta::new_readonly(sysvar::rent::ID, false),
    ];

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data: vec![PmpInstruction::Trim as u8] }
}

/// `PMP::Close` (discriminator `6`).
pub fn ix_close(
    account: &Address,
    authority: &Address,
    program: Option<&Address>,
    program_data: Option<&Address>,
    destination: &Address,
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*account, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*program.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new(*destination, false),
    ];

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data: vec![PmpInstruction::Close as u8] }
}

/// `PMP::SetAuthority` (discriminator `2`).
pub fn ix_set_authority(
    account: &Address,
    authority: &Address,
    program: Option<&Address>,
    program_data: Option<&Address>,
    new_authority: Option<&Address>,
) -> Instruction {
    let accounts = vec![
        AccountMeta::new(*account, false),
        AccountMeta::new_readonly(*authority, true),
        AccountMeta::new_readonly(*program.unwrap_or(&PMP_PROGRAM_ID), false),
        AccountMeta::new_readonly(*program_data.unwrap_or(&PMP_PROGRAM_ID), false),
    ];

    let mut data = Vec::with_capacity(if new_authority.is_some() { 34 } else { 2 });
    data.push(PmpInstruction::SetAuthority as u8);
    match new_authority {
        None => data.push(0),
        Some(new_auth) => {
            data.push(1);
            data.extend_from_slice(new_auth.as_ref());
        }
    }

    Instruction { program_id: PMP_PROGRAM_ID, accounts, data }
}

// ---------------------------------------------------------------------------
// Keypair & legacy Solana transaction compiler
// ---------------------------------------------------------------------------

/// Ed25519 signing keypair compatible with Solana CLI JSON keypair files.
pub struct Keypair {
    signing_key: SigningKey,
}

impl Keypair {
    /// Generate a fresh random keypair (e.g. for an ephemeral PMP buffer account).
    pub fn generate() -> Self {
        Self { signing_key: SigningKey::generate(&mut rand::thread_rng()) }
    }

    /// Load a 64-byte Solana CLI keypair JSON file (`[secret(32) | public(32)]`).
    pub fn from_file(path: &Path) -> Result<Self, CliError> {
        let json = fs::read_to_string(path).map_err(|e| CliError::io_path("read", path, e))?;
        let bytes: Vec<u8> = serde_json::from_str(&json)
            .map_err(|e| CliError::json_parse(format!("keypair file {}", path.display()), e))?;
        if bytes.len() != 64 {
            return Err(CliError::message(format!(
                "invalid keypair file {}: expected 64 bytes, found {}",
                path.display(),
                bytes.len()
            )));
        }
        let secret: [u8; 32] = bytes[0..32]
            .try_into()
            .map_err(|_| CliError::message("invalid keypair secret bytes"))?;
        let signing_key = SigningKey::from_bytes(&secret);
        let expected_pub = signing_key.verifying_key().to_bytes();
        if bytes[32..64] != expected_pub {
            return Err(CliError::message(format!(
                "invalid keypair file {}: public key bytes do not match secret key",
                path.display()
            )));
        }
        Ok(Self { signing_key })
    }

    /// Public key as a Solana [`Address`].
    pub fn address(&self) -> Address {
        Address::new_from_array(self.signing_key.verifying_key().to_bytes())
    }

    /// Sign a serialized Solana message.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }
}

/// Extract the primary (fee-payer) base58 transaction signature from a compiled wire transaction.
pub fn extract_tx_signature(tx_bytes: &[u8]) -> Result<String, CliError> {
    if tx_bytes.len() < 65 || tx_bytes[0] == 0 {
        return Err(CliError::message("compiled transaction is missing a primary signature"));
    }
    Ok(bs58::encode(&tx_bytes[1..65]).into_string())
}

/// Compile instructions into a signed legacy Solana wire transaction.
pub fn build_and_sign_transaction(
    instructions: &[Instruction],
    payer: &Address,
    signers: &[&Keypair],
    recent_blockhash: &[u8; 32],
) -> Result<Vec<u8>, CliError> {
    if instructions.is_empty() {
        return Err(CliError::message("cannot build an empty transaction"));
    }

    // Track (is_signer, is_writable) per unique account key, preserving insertion order.
    let mut order: Vec<Address> = Vec::new();
    let mut flags: HashMap<Address, (bool, bool)> = HashMap::new();

    let mut register = |pubkey: Address, is_signer: bool, is_writable: bool| {
        if let Some((s, w)) = flags.get_mut(&pubkey) {
            *s |= is_signer;
            *w |= is_writable;
        } else {
            order.push(pubkey);
            flags.insert(pubkey, (is_signer, is_writable));
        }
    };

    // Fee payer is always index 0, writable signer.
    register(*payer, true, true);

    for ix in instructions {
        for meta in &ix.accounts {
            register(meta.pubkey, meta.is_signer, meta.is_writable);
        }
        register(ix.program_id, false, false);
    }

    // Partition into Solana's 4 canonical key groups.
    let mut writable_signers = Vec::new();
    let mut readonly_signers = Vec::new();
    let mut writable_non_signers = Vec::new();
    let mut readonly_non_signers = Vec::new();

    for key in order {
        let (is_signer, is_writable) = flags[&key];
        match (is_signer, is_writable) {
            (true, true) => writable_signers.push(key),
            (true, false) => readonly_signers.push(key),
            (false, true) => writable_non_signers.push(key),
            (false, false) => readonly_non_signers.push(key),
        }
    }

    let num_required_signatures = writable_signers.len() + readonly_signers.len();
    let num_readonly_signed = readonly_signers.len();
    let num_readonly_unsigned = readonly_non_signers.len();

    let mut account_keys = Vec::with_capacity(flags.len());
    account_keys.extend_from_slice(&writable_signers);
    account_keys.extend_from_slice(&readonly_signers);
    account_keys.extend_from_slice(&writable_non_signers);
    account_keys.extend_from_slice(&readonly_non_signers);

    if account_keys.len() > u8::MAX as usize {
        return Err(CliError::message(format!(
            "transaction references too many accounts ({})",
            account_keys.len()
        )));
    }

    let key_index: HashMap<Address, u8> =
        account_keys.iter().enumerate().map(|(i, k)| (*k, i as u8)).collect();

    // Serialize legacy Message.
    let mut message = Vec::with_capacity(256);
    message.push(num_required_signatures as u8);
    message.push(num_readonly_signed as u8);
    message.push(num_readonly_unsigned as u8);

    encode_short_vec_len(&mut message, account_keys.len())?;
    for key in &account_keys {
        message.extend_from_slice(key.as_ref());
    }

    message.extend_from_slice(recent_blockhash);

    encode_short_vec_len(&mut message, instructions.len())?;
    for ix in instructions {
        let program_idx = key_index[&ix.program_id];
        message.push(program_idx);
        encode_short_vec_len(&mut message, ix.accounts.len())?;
        for meta in &ix.accounts {
            message.push(key_index[&meta.pubkey]);
        }
        encode_short_vec_len(&mut message, ix.data.len())?;
        message.extend_from_slice(&ix.data);
    }

    // Collect signatures in exact account_keys[0..num_required_signatures] order.
    let signer_map: HashMap<Address, &Keypair> =
        signers.iter().map(|kp| (kp.address(), *kp)).collect();

    let mut tx = Vec::with_capacity(1 + num_required_signatures * 64 + message.len());
    encode_short_vec_len(&mut tx, num_required_signatures)?;
    for required in &account_keys[..num_required_signatures] {
        let kp = signer_map.get(required).ok_or_else(|| {
            CliError::message(format!("missing required transaction signer: {required}"))
        })?;
        tx.extend_from_slice(&kp.sign(&message));
    }
    tx.extend_from_slice(&message);

    if tx.len() > MAX_TX_BYTES {
        return Err(CliError::message(format!(
            "compiled transaction exceeds Solana packet limit ({} > {MAX_TX_BYTES} bytes)",
            tx.len()
        )));
    }

    Ok(tx)
}

/// Encode a length using Solana's `short_vec` (compact-u16) format.
fn encode_short_vec_len(out: &mut Vec<u8>, len: usize) -> Result<(), CliError> {
    if len > u16::MAX as usize {
        return Err(CliError::message(format!("short_vec length exceeds u16::MAX: {len}")));
    }
    let mut rem = len as u16;
    loop {
        let mut elem = (rem & 0x7f) as u8;
        rem >>= 7;
        if rem == 0 {
            out.push(elem);
            return Ok(());
        }
        elem |= 0x80;
        out.push(elem);
    }
}

#[cfg(test)]
mod tests {
    use {super::*, flate2::write::GzEncoder};

    fn derive_program_data_pda(program_id: &Address) -> Address {
        Address::find_program_address(&[program_id.as_ref()], &bpf_loader_upgradeable::ID).0
    }

    #[test]
    fn canonical_and_non_canonical_pdas_differ_and_are_deterministic() {
        let program = Address::from_str_const("11111111111111111111111111111111");
        let authority = Keypair::generate().address();

        let (canonical_a, bump_a) = derive_metadata_pda(&program, None, &IDL_SEED_BYTES);
        let (canonical_b, bump_b) = derive_metadata_pda(&program, None, &IDL_SEED_BYTES);
        assert_eq!(canonical_a, canonical_b);
        assert_eq!(bump_a, bump_b);

        let (non_canonical, _) = derive_metadata_pda(&program, Some(&authority), &IDL_SEED_BYTES);
        assert_ne!(canonical_a, non_canonical);
    }

    #[test]
    fn parses_96_byte_metadata_header_and_payload() {
        let program = Keypair::generate().address();
        let authority = Keypair::generate().address();
        let payload = b"{\"name\":\"demo\"}";

        let mut account = vec![0u8; HEADER_LEN + payload.len() + 8]; // trailing slack allowed
        account[0] = AccountDiscriminator::Metadata as u8;
        account[1..33].copy_from_slice(program.as_ref());
        account[33..65].copy_from_slice(authority.as_ref());
        account[65] = 1; // mutable
        account[66] = 1; // canonical
        account[67..83].copy_from_slice(&IDL_SEED_BYTES);
        account[83] = Encoding::Utf8 as u8;
        account[84] = Compression::Zlib as u8;
        account[85] = Format::Json as u8;
        account[86] = DataSource::Direct as u8;
        account[87..91].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        account[HEADER_LEN..HEADER_LEN + payload.len()].copy_from_slice(payload);

        let (header, slice) = MetadataHeader::parse(&account).unwrap();
        assert_eq!(header.program, program);
        assert_eq!(header.authority, Some(authority));
        assert!(header.mutable);
        assert!(header.canonical);
        assert_eq!(header.seed, IDL_SEED_BYTES);
        assert_eq!(header.encoding, Encoding::Utf8);
        assert_eq!(header.compression, Compression::Zlib);
        assert_eq!(header.format, Format::Json);
        assert_eq!(header.data_source, DataSource::Direct);
        assert_eq!(header.data_length, payload.len() as u32);
        assert_eq!(slice, payload);
    }

    #[test]
    fn parses_zero_authority_as_none() {
        let mut account = vec![0u8; HEADER_LEN + 2];
        account[0] = AccountDiscriminator::Metadata as u8;
        account[83] = Encoding::Utf8 as u8;
        account[84] = Compression::None as u8;
        account[85] = Format::Json as u8;
        account[86] = DataSource::Direct as u8;
        account[87..91].copy_from_slice(&2u32.to_le_bytes());
        account[HEADER_LEN..HEADER_LEN + 2].copy_from_slice(b"{}");

        let (header, slice) = MetadataHeader::parse(&account).unwrap();
        assert_eq!(header.authority, None);
        assert_eq!(slice, b"{}");
    }

    #[test]
    fn compression_round_trip_and_gzip_decompression() {
        let original = r#"{"name":"quasar_demo","instructions":[{"name":"noop"}]}"#;

        for compression in [Compression::None, Compression::Zlib] {
            let compressed = compress_payload(original.as_bytes(), compression).unwrap();
            let decompressed = decompress_payload(&compressed, compression).unwrap();
            let text = decode_utf8_content(&decompressed, Encoding::Utf8).unwrap();
            assert_eq!(text, original);
        }

        // Gzip decompression remains supported on fetch for third-party metadata.
        let mut gz = GzEncoder::new(Vec::new(), FlateCompression::best());
        gz.write_all(original.as_bytes()).unwrap();
        let gzipped = gz.finish().unwrap();
        let decompressed = decompress_payload(&gzipped, Compression::Gzip).unwrap();
        assert_eq!(decode_utf8_content(&decompressed, Encoding::Utf8).unwrap(), original);

        assert!(decode_utf8_content(b"raw", Encoding::Base64).is_err());
    }

    #[test]
    fn parses_program_data_upgrade_authority() {
        let auth = Keypair::generate().address();
        let mut with_auth = vec![0u8; 45];
        with_auth[0..4].copy_from_slice(&3u32.to_le_bytes());
        with_auth[12] = 1;
        with_auth[13..45].copy_from_slice(auth.as_ref());
        assert_eq!(parse_program_upgrade_authority(&with_auth).unwrap(), Some(auth));

        let mut frozen = vec![0u8; 13];
        frozen[0..4].copy_from_slice(&3u32.to_le_bytes());
        frozen[12] = 0;
        assert_eq!(parse_program_upgrade_authority(&frozen).unwrap(), None);
    }

    #[test]
    fn compiles_and_verifies_multi_signer_legacy_transaction() {
        let payer = Keypair::generate();
        let authority = Keypair::generate();
        let program = Keypair::generate().address();
        let (pda, _) = derive_metadata_pda(&program, None, &IDL_SEED_BYTES);
        let program_data = derive_program_data_pda(&program);

        let ix1 = ix_system_transfer(&payer.address(), &pda, 1_500_000);
        let ix2 = ix_initialize(
            &pda,
            &authority.address(),
            &program,
            Some(&program_data),
            true,
            &IDL_SEED_BYTES,
            Encoding::Utf8,
            Compression::None,
            Format::Json,
            DataSource::Direct,
            b"{}",
        );
        let blockhash = [7u8; 32];

        let tx = build_and_sign_transaction(
            &[ix1, ix2],
            &payer.address(),
            &[&payer, &authority],
            &blockhash,
        )
        .unwrap();

        assert_eq!(tx[0], 2);
        let sig_payer: [u8; 64] = tx[1..65].try_into().unwrap();
        assert_eq!(extract_tx_signature(&tx).unwrap(), bs58::encode(sig_payer).into_string());
        let sig_auth: [u8; 64] = tx[65..129].try_into().unwrap();
        let msg = &tx[129..];

        assert_eq!(msg[0], 2);
        assert_eq!(msg[1], 1);

        payer
            .signing_key
            .verifying_key()
            .verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig_payer))
            .expect("payer signature must verify");
        authority
            .signing_key
            .verifying_key()
            .verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig_auth))
            .expect("authority signature must verify");
    }

    #[test]
    fn instruction_discriminators_and_layouts_match_pmp_spec() {
        let pda = Keypair::generate().address();
        let auth = Keypair::generate().address();
        let prog = Keypair::generate().address();

        let alloc = ix_allocate(&pda, false, &auth, Some(&prog), None, Some(&IDL_SEED_BYTES));
        assert_eq!(alloc.data[0], 7);
        assert_eq!(&alloc.data[1..17], &IDL_SEED_BYTES);
        assert_eq!(alloc.accounts.len(), 5);
        assert_eq!(alloc.accounts[3].pubkey, PMP_PROGRAM_ID);

        let write = ix_write(&pda, &auth, None, 128, b"abc");
        assert_eq!(write.data[0], 0);
        assert_eq!(&write.data[1..5], &128u32.to_le_bytes());
        assert_eq!(&write.data[5..], b"abc");
        assert_eq!(write.accounts[2].pubkey, PMP_PROGRAM_ID);

        let ext = ix_extend(&pda, &auth, Some(&prog), None, 4096);
        assert_eq!(ext.data, vec![8, 0, 16]);

        let close = ix_close(&pda, &auth, Some(&prog), None, &auth);
        assert_eq!(close.data, vec![6]);
        assert_eq!(close.accounts.len(), 5);

        let set_auth_clear = ix_set_authority(&pda, &auth, Some(&prog), None, None);
        assert_eq!(set_auth_clear.data, vec![2, 0]);

        let new_auth = Keypair::generate().address();
        let set_auth_some = ix_set_authority(&pda, &auth, Some(&prog), None, Some(&new_auth));
        assert_eq!(set_auth_some.data[0], 2);
        assert_eq!(set_auth_some.data[1], 1);
        assert_eq!(&set_auth_some.data[2..34], new_auth.as_ref());

        let cu_limit = ix_set_compute_unit_limit(50_000);
        assert_eq!(cu_limit.data[0], 2);
        assert_eq!(&cu_limit.data[1..5], &50_000u32.to_le_bytes());

        let create = ix_system_create_account(&auth, &pda, 1000, 96, &PMP_PROGRAM_ID);
        assert_eq!(create.data.len(), 52);
        assert_eq!(&create.data[0..4], &0u32.to_le_bytes());
        assert_eq!(&create.data[4..12], &1000u64.to_le_bytes());
        assert_eq!(&create.data[12..20], &96u64.to_le_bytes());
        assert_eq!(&create.data[20..52], PMP_PROGRAM_ID.as_ref());
    }
}
