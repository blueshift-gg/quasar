use {
    base64::Engine as _,
    ed25519_dalek::{SigningKey, VerifyingKey},
    flate2::{Compression as FlateCompression, write::GzEncoder},
    quasar_cli::pmp::{
        AccountDiscriminator, Compression, DataSource, Encoding, Format, HEADER_LEN,
        IDL_SEED_BYTES, MAX_REALLOC_INCREASE, MAX_TX_BYTES, PMP_PROGRAM_ID, PmpInstruction,
        SEED_LEN, derive_metadata_pda,
    },
    serde_json::{Value, json},
    solana_address::Address,
    solana_sdk_ids::{bpf_loader_upgradeable, compute_budget, system_program, sysvar},
    std::{
        collections::HashMap,
        error::Error,
        fs,
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        path::{Path, PathBuf},
        process::Command,
        str::FromStr,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    },
    tempfile::tempdir,
};

// ---------------------------------------------------------------------------
// In-process Solana JSON-RPC + faithful PMP state-machine simulator
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SimAccount {
    lamports: u64,
    owner: Address,
    executable: bool,
    data: Vec<u8>,
}

struct Ledger {
    accounts: HashMap<Address, SimAccount>,
    tx_count: usize,
    priority_fees_seen: Vec<u64>,
    cu_limits_seen: Vec<u32>,
    extend_count: usize,
    trim_count: usize,
}

fn derive_program_data_pda(program_id: &Address) -> Address {
    Address::find_program_address(&[program_id.as_ref()], &bpf_loader_upgradeable::ID).0
}

impl Ledger {
    fn new(deploy_pmp: bool) -> Self {
        let mut accounts = HashMap::new();
        if deploy_pmp {
            accounts.insert(
                PMP_PROGRAM_ID,
                SimAccount {
                    lamports: 1_000_000,
                    owner: bpf_loader_upgradeable::ID,
                    executable: true,
                    data: vec![2; 36],
                },
            );
        }
        Self {
            accounts,
            tx_count: 0,
            priority_fees_seen: Vec::new(),
            cu_limits_seen: Vec::new(),
            extend_count: 0,
            trim_count: 0,
        }
    }

    fn rent_for(len: usize) -> u64 {
        890_880 + (len as u64) * 6_960
    }

    fn add_funded_wallet(&mut self, addr: Address, lamports: u64) {
        self.accounts.insert(
            addr,
            SimAccount { lamports, owner: system_program::ID, executable: false, data: vec![] },
        );
    }

    fn add_upgradeable_program(&mut self, program_id: Address, upgrade_authority: Option<Address>) {
        let program_data_addr = derive_program_data_pda(&program_id);

        let mut prog_data = vec![0u8; 36];
        prog_data[0..4].copy_from_slice(&2u32.to_le_bytes()); // UpgradeableLoaderState::Program
        prog_data[4..36].copy_from_slice(program_data_addr.as_ref());
        self.accounts.insert(
            program_id,
            SimAccount {
                lamports: Self::rent_for(prog_data.len()),
                owner: bpf_loader_upgradeable::ID,
                executable: true,
                data: prog_data,
            },
        );

        let mut pd_bytes = vec![0u8; 45];
        pd_bytes[0..4].copy_from_slice(&3u32.to_le_bytes()); // UpgradeableLoaderState::ProgramData
        if let Some(auth) = upgrade_authority {
            pd_bytes[12] = 1; // Option::Some(upgrade_authority)
            pd_bytes[13..45].copy_from_slice(auth.as_ref());
        } else {
            pd_bytes[12] = 0; // Option::None (immutable/frozen)
        }
        self.accounts.insert(
            program_data_addr,
            SimAccount {
                lamports: Self::rent_for(pd_bytes.len()),
                owner: bpf_loader_upgradeable::ID,
                executable: false,
                data: pd_bytes,
            },
        );
    }

    fn execute_tx(&mut self, raw_tx: &[u8]) -> Result<String, String> {
        if raw_tx.len() > MAX_TX_BYTES {
            return Err(format!("tx exceeds {MAX_TX_BYTES} bytes"));
        }
        let mut cursor = 0usize;
        let sig_count = decode_short_vec(raw_tx, &mut cursor)?;
        if sig_count == 0 {
            return Err("no signatures".into());
        }
        let mut sigs = Vec::with_capacity(sig_count);
        for _ in 0..sig_count {
            if cursor + 64 > raw_tx.len() {
                return Err("truncated signature".into());
            }
            let sig: [u8; 64] = raw_tx[cursor..cursor + 64].try_into().unwrap();
            sigs.push(sig);
            cursor += 64;
        }

        let msg_bytes = &raw_tx[cursor..];
        let mut m = 0usize;
        if msg_bytes.len() < 3 {
            return Err("truncated header".into());
        }
        let num_req_sigs = msg_bytes[m] as usize;
        let num_ro_signed = msg_bytes[m + 1] as usize;
        let num_ro_unsigned = msg_bytes[m + 2] as usize;
        m += 3;

        if num_req_sigs != sig_count {
            return Err(format!(
                "signature count {sig_count} != header num_required_signatures {num_req_sigs}"
            ));
        }

        let key_count = decode_short_vec(msg_bytes, &mut m)?;
        let mut keys = Vec::with_capacity(key_count);
        for _ in 0..key_count {
            if m + 32 > msg_bytes.len() {
                return Err("truncated key".into());
            }
            let arr: [u8; 32] = msg_bytes[m..m + 32].try_into().unwrap();
            keys.push(Address::new_from_array(arr));
            m += 32;
        }

        // Verify every Ed25519 signature strictly over the message bytes.
        for i in 0..num_req_sigs {
            let vk = VerifyingKey::from_bytes(keys[i].as_array())
                .map_err(|e| format!("invalid pubkey at {i}: {e}"))?;
            let sig = ed25519_dalek::Signature::from_bytes(&sigs[i]);
            vk.verify_strict(msg_bytes, &sig)
                .map_err(|e| format!("invalid signature at {i}: {e}"))?;
        }

        // Skip 32-byte recent blockhash.
        if m + 32 > msg_bytes.len() {
            return Err("truncated blockhash".into());
        }
        m += 32;

        let ix_count = decode_short_vec(msg_bytes, &mut m)?;
        let mut ixs = Vec::with_capacity(ix_count);
        for _ in 0..ix_count {
            if m >= msg_bytes.len() {
                return Err("truncated ix program_id".into());
            }
            let prog_idx = msg_bytes[m] as usize;
            m += 1;
            let acct_len = decode_short_vec(msg_bytes, &mut m)?;
            let mut acct_indices = Vec::with_capacity(acct_len);
            for _ in 0..acct_len {
                if m >= msg_bytes.len() {
                    return Err("truncated ix account idx".into());
                }
                acct_indices.push(msg_bytes[m] as usize);
                m += 1;
            }
            let data_len = decode_short_vec(msg_bytes, &mut m)?;
            if m + data_len > msg_bytes.len() {
                return Err("truncated ix data".into());
            }
            let data = msg_bytes[m..m + data_len].to_vec();
            m += data_len;
            ixs.push((keys[prog_idx], acct_indices, data));
        }

        let writable_signed_end = num_req_sigs - num_ro_signed;
        let writable_unsigned_end = key_count - num_ro_unsigned;
        let is_writable = |idx: usize| {
            idx < writable_signed_end || (idx >= num_req_sigs && idx < writable_unsigned_end)
        };

        // Execute atomically on a cloned state snapshot.
        let mut next_accounts = self.accounts.clone();
        let mut next_fees = self.priority_fees_seen.clone();
        let mut next_cu_limits = self.cu_limits_seen.clone();
        let mut next_extends = self.extend_count;
        let mut next_trims = self.trim_count;

        for (prog_id, acct_indices, data) in ixs {
            let is_signer = |idx: usize| idx < num_req_sigs;
            if prog_id == compute_budget::ID {
                if data.len() == 5 && data[0] == 2 {
                    let units = u32::from_le_bytes(data[1..5].try_into().unwrap());
                    next_cu_limits.push(units);
                } else if data.len() == 9 && data[0] == 3 {
                    let price = u64::from_le_bytes(data[1..9].try_into().unwrap());
                    next_fees.push(price);
                }
            } else if prog_id == system_program::ID {
                if data.len() < 4 {
                    return Err("system ix truncated".into());
                }
                let tag = u32::from_le_bytes(data[0..4].try_into().unwrap());
                match tag {
                    // SystemProgram::CreateAccount
                    0 => {
                        if data.len() != 52 {
                            return Err("CreateAccount: invalid data length".into());
                        }
                        let lamports = u64::from_le_bytes(data[4..12].try_into().unwrap());
                        let space = u64::from_le_bytes(data[12..20].try_into().unwrap()) as usize;
                        let owner = Address::new_from_array(data[20..52].try_into().unwrap());
                        let from_idx = acct_indices[0];
                        let to_idx = acct_indices[1];
                        if !is_signer(from_idx) || !is_writable(from_idx) {
                            return Err("CreateAccount: payer must be writable signer".into());
                        }
                        if !is_signer(to_idx) || !is_writable(to_idx) {
                            return Err("CreateAccount: new account must be writable signer".into());
                        }
                        let from = keys[from_idx];
                        let to = keys[to_idx];
                        if next_accounts
                            .get(&to)
                            .is_some_and(|a| !a.data.is_empty() || a.lamports > 0)
                        {
                            return Err("CreateAccount: target account already in use".into());
                        }
                        let from_acct = next_accounts
                            .get_mut(&from)
                            .ok_or_else(|| format!("payer {from} missing"))?;
                        if from_acct.lamports < lamports {
                            return Err("CreateAccount: insufficient lamports".into());
                        }
                        from_acct.lamports -= lamports;
                        next_accounts.insert(
                            to,
                            SimAccount {
                                lamports,
                                owner,
                                executable: false,
                                data: vec![0u8; space],
                            },
                        );
                    }
                    // SystemProgram::Transfer
                    2 => {
                        if data.len() != 12 {
                            return Err("Transfer: invalid data length".into());
                        }
                        let lamports = u64::from_le_bytes(data[4..12].try_into().unwrap());
                        let from_idx = acct_indices[0];
                        let to_idx = acct_indices[1];
                        if !is_signer(from_idx) || !is_writable(from_idx) {
                            return Err("system transfer missing writable signer".into());
                        }
                        if !is_writable(to_idx) {
                            return Err("system transfer target must be writable".into());
                        }
                        let from = keys[from_idx];
                        let to = keys[to_idx];
                        let from_acct = next_accounts
                            .get_mut(&from)
                            .ok_or_else(|| format!("payer {from} missing"))?;
                        if from_acct.lamports < lamports {
                            return Err("insufficient lamports".into());
                        }
                        from_acct.lamports -= lamports;
                        next_accounts
                            .entry(to)
                            .or_insert(SimAccount {
                                lamports: 0,
                                owner: system_program::ID,
                                executable: false,
                                data: vec![],
                            })
                            .lamports += lamports;
                    }
                    other => return Err(format!("unsupported system instruction {other}")),
                }
            } else if prog_id == PMP_PROGRAM_ID {
                execute_pmp_ix(
                    &mut next_accounts,
                    &keys,
                    &acct_indices,
                    num_req_sigs,
                    &is_writable,
                    &data,
                    &mut next_extends,
                    &mut next_trims,
                )?;
            } else {
                return Err(format!("unsupported program {prog_id}"));
            }
        }

        self.accounts = next_accounts;
        self.priority_fees_seen = next_fees;
        self.cu_limits_seen = next_cu_limits;
        self.extend_count = next_extends;
        self.trim_count = next_trims;
        self.tx_count += 1;

        Ok(bs58::encode(&sigs[0]).into_string())
    }
}

fn is_program_authority(
    accounts: &HashMap<Address, SimAccount>,
    program: &Address,
    program_data: &Address,
    authority: &Address,
) -> Result<bool, String> {
    let Some(prog_acct) = accounts.get(program) else {
        return Err("missing program account".into());
    };
    if prog_acct.owner != bpf_loader_upgradeable::ID {
        return Ok(prog_acct.executable && program == authority);
    }
    if program_data == &PMP_PROGRAM_ID {
        return Ok(false);
    }
    if !prog_acct.executable || prog_acct.data.len() < 36 || prog_acct.data[0] != 2 {
        return Err("invalid program state".into());
    }
    let expected_pd = Address::new_from_array(prog_acct.data[4..36].try_into().unwrap());
    if &expected_pd != program_data {
        return Err("program_data mismatch".into());
    }
    let Some(pd_acct) = accounts.get(program_data) else {
        return Err("missing program_data account".into());
    };
    if pd_acct.executable || pd_acct.data.len() < 45 || pd_acct.data[0] != 3 {
        return Err("invalid program_data state".into());
    }
    if pd_acct.data[12] == 1 {
        let auth = Address::new_from_array(pd_acct.data[13..45].try_into().unwrap());
        Ok(&auth == authority)
    } else {
        Ok(false)
    }
}

fn validate_pmp_authority(
    accounts: &HashMap<Address, SimAccount>,
    header_data: &[u8],
    is_buffer: bool,
    authority: &Address,
    program: &Address,
    program_data: &Address,
) -> Result<(), String> {
    let (explicit_auth, canonical, hdr_prog) = if is_buffer {
        let prog = Address::new_from_array(header_data[1..33].try_into().unwrap());
        let auth = Address::new_from_array(header_data[33..65].try_into().unwrap());
        let can = header_data[65] != 0;
        (auth, can, prog)
    } else {
        let prog = Address::new_from_array(header_data[1..33].try_into().unwrap());
        let auth = Address::new_from_array(header_data[33..65].try_into().unwrap());
        let can = header_data[66] != 0;
        (auth, can, prog)
    };

    let zero = Address::new_from_array([0u8; 32]);
    let explicit_ok = explicit_auth != zero && &explicit_auth == authority;
    if explicit_ok {
        return Ok(());
    }

    let canonical_ok = canonical
        && &hdr_prog == program
        && is_program_authority(accounts, program, program_data, authority)?;

    if canonical_ok { Ok(()) } else { Err(format!("incorrect PMP authority {authority}")) }
}

#[allow(clippy::too_many_arguments)]
fn execute_pmp_ix<F>(
    accounts: &mut HashMap<Address, SimAccount>,
    keys: &[Address],
    acct_indices: &[usize],
    num_req_sigs: usize,
    is_writable: &F,
    data: &[u8],
    extend_count: &mut usize,
    trim_count: &mut usize,
) -> Result<(), String>
where
    F: Fn(usize) -> bool,
{
    let (&disc, rest) = data.split_first().ok_or("empty PMP ix data")?;
    let is_signer = |pos: usize| acct_indices[pos] < num_req_sigs;
    let must_be_writable = |pos: usize, label: &str| {
        if !is_writable(acct_indices[pos]) {
            Err(format!("{label} must be writable"))
        } else {
            Ok(())
        }
    };
    let key_at = |pos: usize| keys[acct_indices[pos]];

    match disc {
        d if d == PmpInstruction::Allocate as u8 => {
            must_be_writable(0, "Allocate buffer")?;
            if !is_signer(1) {
                return Err("Allocate: authority must sign".into());
            }
            let buffer = key_at(0);
            let authority = key_at(1);
            let program = key_at(2);
            let program_data = key_at(3);

            // Match upstream `allocate.rs:41`: keypair buffer iff `buffer == authority`.
            let (is_pda, canonical, seed) = if buffer == authority {
                if !rest.is_empty() {
                    return Err("Allocate: keypair buffer must not carry seed".into());
                }
                (false, false, [0u8; SEED_LEN])
            } else {
                if rest.len() != SEED_LEN {
                    return Err("Allocate: PDA buffer requires 16-byte seed".into());
                }
                let seed: [u8; SEED_LEN] = rest.try_into().unwrap();
                let canonical =
                    is_program_authority(accounts, &program, &program_data, &authority)?;
                let (expected, _) =
                    derive_metadata_pda(&program, (!canonical).then_some(&authority), &seed);
                if expected != buffer {
                    return Err("Allocate: PDA mismatch".into());
                }
                (true, canonical, seed)
            };

            let acct = accounts.get_mut(&buffer).ok_or("Allocate: buffer not pre-funded")?;
            if acct.lamports == 0 {
                return Err("Allocate: buffer not rent exempt".into());
            }
            if acct.data.is_empty() {
                acct.owner = PMP_PROGRAM_ID;
                acct.data = vec![0u8; HEADER_LEN];
            } else if acct.data.len() >= HEADER_LEN {
                if acct.owner == PMP_PROGRAM_ID && acct.data[0] != AccountDiscriminator::Empty as u8
                {
                    return Err("Allocate: buffer already initialized".into());
                }
                acct.owner = PMP_PROGRAM_ID;
            } else {
                return Err("Allocate: invalid existing buffer size".into());
            }
            acct.data[0] = AccountDiscriminator::Buffer as u8;
            if is_pda {
                acct.data[1..33].copy_from_slice(program.as_ref());
                acct.data[65] = canonical as u8;
                acct.data[66..82].copy_from_slice(&seed);
            }
            acct.data[33..65].copy_from_slice(authority.as_ref());
            Ok(())
        }
        d if d == PmpInstruction::Write as u8 => {
            must_be_writable(0, "Write target")?;
            if !is_signer(1) {
                return Err("Write: authority must sign".into());
            }
            if rest.len() < 4 {
                return Err("Write: missing offset".into());
            }
            let offset = u32::from_le_bytes(rest[0..4].try_into().unwrap()) as usize;
            let bytes = &rest[4..];
            let target = key_at(0);
            let authority = key_at(1);

            let acct = accounts.get_mut(&target).ok_or("Write: target missing")?;
            if acct.owner != PMP_PROGRAM_ID
                || acct.data.len() < HEADER_LEN
                || acct.data[0] != AccountDiscriminator::Buffer as u8
            {
                return Err("Write: target is not a buffer".into());
            }
            let buf_auth = Address::new_from_array(acct.data[33..65].try_into().unwrap());
            if buf_auth != authority {
                return Err("Write: authority mismatch".into());
            }
            let end = HEADER_LEN + offset + bytes.len();
            if end > acct.data.len() {
                if end - acct.data.len() > MAX_REALLOC_INCREASE {
                    return Err("Write: realloc exceeded 10 KiB".into());
                }
                acct.data.resize(end, 0);
            }
            if acct.lamports < Ledger::rent_for(acct.data.len()) {
                return Err("Write: buffer not rent exempt".into());
            }
            acct.data[HEADER_LEN + offset..HEADER_LEN + offset + bytes.len()]
                .copy_from_slice(bytes);
            Ok(())
        }
        d if d == PmpInstruction::Initialize as u8 => {
            must_be_writable(0, "Initialize metadata")?;
            if !is_signer(1) {
                return Err("Initialize: authority must sign".into());
            }
            if rest.len() < SEED_LEN + 4 {
                return Err("Initialize: short instruction data".into());
            }
            let metadata = key_at(0);
            let authority = key_at(1);
            let program = key_at(2);
            let program_data = key_at(3);

            let seed: [u8; SEED_LEN] = rest[0..SEED_LEN].try_into().unwrap();
            let encoding = rest[SEED_LEN];
            let compression = rest[SEED_LEN + 1];
            let format = rest[SEED_LEN + 2];
            let data_source = rest[SEED_LEN + 3];
            let remaining = &rest[SEED_LEN + 4..];

            let canonical = is_program_authority(accounts, &program, &program_data, &authority)?;
            let (expected, _) =
                derive_metadata_pda(&program, (!canonical).then_some(&authority), &seed);
            if expected != metadata {
                return Err(format!("Initialize: PDA mismatch (canonical={canonical})"));
            }

            let acct = accounts.get_mut(&metadata).ok_or("Initialize: metadata not pre-funded")?;
            let data_len = if acct.data.is_empty() {
                if remaining.is_empty() {
                    return Err("Initialize: missing inline data".into());
                }
                acct.owner = PMP_PROGRAM_ID;
                acct.data = vec![0u8; HEADER_LEN + remaining.len()];
                acct.data[HEADER_LEN..].copy_from_slice(remaining);
                remaining.len()
            } else if acct.data[0] == AccountDiscriminator::Buffer as u8 {
                if !remaining.is_empty() {
                    return Err("Initialize: buffer path must not include inline data".into());
                }
                acct.data.len() - HEADER_LEN
            } else {
                return Err("Initialize: account already initialized".into());
            };

            if acct.lamports < Ledger::rent_for(acct.data.len()) {
                return Err("Initialize: not rent exempt".into());
            }

            acct.data[0] = AccountDiscriminator::Metadata as u8;
            acct.data[1..33].copy_from_slice(program.as_ref());
            if canonical {
                acct.data[33..65].fill(0);
            } else {
                acct.data[33..65].copy_from_slice(authority.as_ref());
            }
            acct.data[65] = 1; // mutable
            acct.data[66] = canonical as u8;
            acct.data[67..83].copy_from_slice(&seed);
            acct.data[83] = encoding;
            acct.data[84] = compression;
            acct.data[85] = format;
            acct.data[86] = data_source;
            acct.data[87..91].copy_from_slice(&(data_len as u32).to_le_bytes());
            acct.data[91..96].fill(0);
            Ok(())
        }
        d if d == PmpInstruction::SetData as u8 => {
            must_be_writable(0, "SetData metadata")?;
            if !is_signer(1) {
                return Err("SetData: authority must sign".into());
            }
            if rest.len() < 4 {
                return Err("SetData: short instruction data".into());
            }
            let metadata = key_at(0);
            let authority = key_at(1);
            let buffer = key_at(2);
            let program = key_at(3);
            let program_data = key_at(4);

            let encoding = rest[0];
            let compression = rest[1];
            let format = rest[2];
            let data_source = rest[3];
            let inline = &rest[4..];

            let current_hdr =
                accounts.get(&metadata).ok_or("SetData: metadata missing")?.data.clone();
            if current_hdr.len() < HEADER_LEN
                || current_hdr[0] != AccountDiscriminator::Metadata as u8
            {
                return Err("SetData: uninitialized".into());
            }
            if current_hdr[65] == 0 {
                return Err("SetData: immutable".into());
            }
            validate_pmp_authority(
                accounts,
                &current_hdr,
                false,
                &authority,
                &program,
                &program_data,
            )?;

            let payload = if buffer != PMP_PROGRAM_ID {
                if !inline.is_empty() {
                    return Err("SetData: cannot pass both buffer and inline data".into());
                }
                let buf = accounts.get(&buffer).ok_or("SetData: buffer missing")?;
                if buf.owner != PMP_PROGRAM_ID
                    || buf.data.len() < HEADER_LEN
                    || buf.data[0] != AccountDiscriminator::Buffer as u8
                {
                    return Err("SetData: invalid buffer".into());
                }
                buf.data[HEADER_LEN..].to_vec()
            } else {
                inline.to_vec()
            };

            let acct = accounts.get_mut(&metadata).unwrap();
            let new_len = HEADER_LEN + payload.len();
            if new_len > acct.data.len() && new_len - acct.data.len() > MAX_REALLOC_INCREASE {
                return Err(format!(
                    "SetData: realloc increase {} exceeds {MAX_REALLOC_INCREASE}",
                    new_len - acct.data.len()
                ));
            }
            acct.data.resize(new_len, 0);
            if acct.lamports < Ledger::rent_for(acct.data.len()) {
                return Err("SetData: not rent exempt".into());
            }
            acct.data[83] = encoding;
            acct.data[84] = compression;
            acct.data[85] = format;
            acct.data[86] = data_source;
            acct.data[87..91].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            acct.data[HEADER_LEN..].copy_from_slice(&payload);
            Ok(())
        }
        d if d == PmpInstruction::Extend as u8 => {
            must_be_writable(0, "Extend target")?;
            if !is_signer(1) {
                return Err("Extend: authority must sign".into());
            }
            if rest.len() != 2 {
                return Err("Extend: expected u16".into());
            }
            let add = u16::from_le_bytes(rest[0..2].try_into().unwrap()) as usize;
            if add > MAX_REALLOC_INCREASE {
                return Err(format!("Extend: {add} exceeds {MAX_REALLOC_INCREASE}"));
            }
            let target = key_at(0);
            let authority = key_at(1);
            let program = key_at(2);
            let program_data = key_at(3);

            let hdr = accounts.get(&target).ok_or("Extend: target missing")?.data.clone();
            let is_buffer = hdr[0] == AccountDiscriminator::Buffer as u8;
            if !is_buffer && hdr[65] == 0 {
                return Err("Extend: immutable metadata".into());
            }
            validate_pmp_authority(accounts, &hdr, is_buffer, &authority, &program, &program_data)?;

            let acct = accounts.get_mut(&target).unwrap();
            let new_len = acct.data.len() + add;
            acct.data.resize(new_len, 0);
            *extend_count += 1;
            Ok(())
        }
        d if d == PmpInstruction::Trim as u8 => {
            must_be_writable(0, "Trim target")?;
            must_be_writable(4, "Trim destination")?;
            if !is_signer(1) {
                return Err("Trim: authority must sign".into());
            }
            if key_at(5) != sysvar::rent::ID {
                return Err("Trim: missing Rent sysvar".into());
            }
            let target = key_at(0);
            let authority = key_at(1);
            let program = key_at(2);
            let program_data = key_at(3);
            let destination = key_at(4);

            let hdr = accounts.get(&target).ok_or("Trim: target missing")?.data.clone();
            if hdr[0] == AccountDiscriminator::Metadata as u8 && hdr[65] == 0 {
                return Err("Trim: immutable metadata".into());
            }
            validate_pmp_authority(accounts, &hdr, false, &authority, &program, &program_data)?;
            let declared_len =
                HEADER_LEN + u32::from_le_bytes(hdr[87..91].try_into().unwrap()) as usize;
            let min_bal = Ledger::rent_for(declared_len);
            let excess = {
                let acct = accounts.get_mut(&target).unwrap();
                acct.data.resize(declared_len, 0);
                let ex = acct.lamports.checked_sub(min_bal).ok_or("Trim: underfunded")?;
                acct.lamports = min_bal;
                ex
            };
            accounts
                .entry(destination)
                .or_insert(SimAccount {
                    lamports: 0,
                    owner: system_program::ID,
                    executable: false,
                    data: vec![],
                })
                .lamports += excess;
            *trim_count += 1;
            Ok(())
        }
        d if d == PmpInstruction::Close as u8 => {
            must_be_writable(0, "Close target")?;
            must_be_writable(4, "Close destination")?;
            if !is_signer(1) {
                return Err("Close: authority must sign".into());
            }
            let target = key_at(0);
            let authority = key_at(1);
            let program = key_at(2);
            let program_data = key_at(3);
            let destination = key_at(4);

            let hdr = accounts.get(&target).ok_or("Close: target missing")?.data.clone();
            let is_buffer = hdr[0] == AccountDiscriminator::Buffer as u8;
            if !is_buffer && hdr[65] == 0 {
                return Err("Close: immutable metadata".into());
            }
            validate_pmp_authority(accounts, &hdr, is_buffer, &authority, &program, &program_data)?;

            let removed = accounts.remove(&target).unwrap();
            accounts
                .entry(destination)
                .or_insert(SimAccount {
                    lamports: 0,
                    owner: system_program::ID,
                    executable: false,
                    data: vec![],
                })
                .lamports += removed.lamports;
            Ok(())
        }
        d if d == PmpInstruction::SetAuthority as u8 => {
            must_be_writable(0, "SetAuthority target")?;
            if !is_signer(1) {
                return Err("SetAuthority: authority must sign".into());
            }
            let (&has_new, new_bytes) = rest.split_first().ok_or("SetAuthority: missing flag")?;
            let target = key_at(0);
            let authority = key_at(1);
            let program = key_at(2);
            let program_data = key_at(3);

            let hdr = accounts.get(&target).ok_or("SetAuthority: target missing")?.data.clone();
            match AccountDiscriminator::try_from(hdr[0]).map_err(|e| e.to_string())? {
                AccountDiscriminator::Buffer => {
                    validate_pmp_authority(
                        accounts,
                        &hdr,
                        true,
                        &authority,
                        &program,
                        &program_data,
                    )?;
                    if has_new == 0 || new_bytes.len() != 32 || new_bytes == [0u8; 32] {
                        return Err("SetAuthority: buffer requires non-zero new authority".into());
                    }
                    let acct = accounts.get_mut(&target).unwrap();
                    acct.data[33..65].copy_from_slice(new_bytes);
                }
                AccountDiscriminator::Metadata => {
                    if hdr[66] == 0 {
                        return Err("SetAuthority: non-canonical cannot change authority".into());
                    }
                    if hdr[65] == 0 {
                        return Err("SetAuthority: immutable metadata".into());
                    }
                    validate_pmp_authority(
                        accounts,
                        &hdr,
                        false,
                        &authority,
                        &program,
                        &program_data,
                    )?;
                    let acct = accounts.get_mut(&target).unwrap();
                    if has_new == 0 {
                        acct.data[33..65].fill(0);
                    } else {
                        if new_bytes.len() != 32 || new_bytes == [0u8; 32] {
                            return Err("SetAuthority: invalid new authority".into());
                        }
                        acct.data[33..65].copy_from_slice(new_bytes);
                    }
                }
                _ => return Err("SetAuthority: invalid account discriminator".into()),
            }
            Ok(())
        }
        other => Err(format!("unsupported PMP instruction {other}")),
    }
}

fn decode_short_vec(bytes: &[u8], cursor: &mut usize) -> Result<usize, String> {
    let mut len = 0usize;
    let mut shift = 0u32;
    loop {
        if *cursor >= bytes.len() {
            return Err("truncated short_vec".into());
        }
        let b = bytes[*cursor];
        *cursor += 1;
        len |= ((b & 0x7f) as usize) << shift;
        if b & 0x80 == 0 {
            return Ok(len);
        }
        shift += 7;
        if shift > 14 {
            return Err("short_vec overflow".into());
        }
    }
}

struct MockRpcServer {
    url: String,
    ledger: Arc<Mutex<Ledger>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockRpcServer {
    fn start(ledger: Ledger) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock RPC");
        listener.set_nonblocking(true).expect("set nonblocking");
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}");
        let ledger = Arc::new(Mutex::new(ledger));
        let stop = Arc::new(AtomicBool::new(false));

        let l = Arc::clone(&ledger);
        let s = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = handle_http(stream, &l);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self { url, ledger, stop, handle: Some(handle) }
    }
}

impl Drop for MockRpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_http(mut stream: TcpStream, ledger: &Arc<Mutex<Ledger>>) -> Result<(), Box<dyn Error>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }

    let header_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let content_len = header_str
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);

    while raw.len() < header_end + content_len {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let body = &raw[header_end..header_end + content_len];

    let req: Value = serde_json::from_slice(body)?;
    let id = req.get("id").cloned().unwrap_or(json!(1));
    let rpc_method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").and_then(Value::as_array).cloned().unwrap_or_default();

    let resp = {
        let mut guard = ledger.lock().unwrap();
        match rpc_method {
            "getAccountInfo" => {
                let addr_str = params.first().and_then(Value::as_str).unwrap_or("");
                let addr = Address::from_str(addr_str)?;
                let value = match guard.accounts.get(&addr) {
                    Some(acct) => json!({
                        "lamports": acct.lamports,
                        "owner": acct.owner.to_string(),
                        "executable": acct.executable,
                        "data": [base64::engine::general_purpose::STANDARD.encode(&acct.data), "base64"],
                        "rentEpoch": 0
                    }),
                    None => Value::Null,
                };
                json!({ "jsonrpc": "2.0", "id": id, "result": { "context": { "slot": 1 }, "value": value } })
            }
            "getMinimumBalanceForRentExemption" => {
                let len = params.first().and_then(Value::as_u64).unwrap_or(0) as usize;
                json!({ "jsonrpc": "2.0", "id": id, "result": Ledger::rent_for(len) })
            }
            "getLatestBlockhash" => {
                let bh = bs58::encode([42u8; 32]).into_string();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "context": { "slot": 1 }, "value": { "blockhash": bh, "lastValidBlockHeight": 1000 } }
                })
            }
            "getBlockHeight" => json!({ "jsonrpc": "2.0", "id": id, "result": 100 }),
            "sendTransaction" => {
                let tx_b64 = params.first().and_then(Value::as_str).unwrap_or("");
                let raw_tx = base64::engine::general_purpose::STANDARD.decode(tx_b64)?;
                match guard.execute_tx(&raw_tx) {
                    Ok(sig) => json!({ "jsonrpc": "2.0", "id": id, "result": sig }),
                    Err(msg) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32002, "message": msg }
                    }),
                }
            }
            "getSignatureStatuses" => {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "context": { "slot": 2 },
                        "value": [{ "slot": 1, "confirmations": 1, "err": null, "confirmationStatus": "confirmed" }]
                    }
                })
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unknown method {other}") }
            }),
        }
    };

    let resp_bytes = serde_json::to_vec(&resp)?;
    write_http(&mut stream, "200 OK", "application/json", &resp_bytes)?;
    Ok(())
}

fn write_http(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: \
         close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn generate_keypair_file(dir: &Path, name: &str) -> (PathBuf, Address) {
    let sk = SigningKey::generate(&mut rand::thread_rng());
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(sk.as_bytes());
    bytes.extend_from_slice(sk.verifying_key().as_bytes());
    let path = dir.join(name);
    fs::write(&path, serde_json::to_string(&bytes).unwrap()).unwrap();
    let addr = Address::new_from_array(sk.verifying_key().to_bytes());
    (path, addr)
}

fn quasar_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_quasar"))
}

// ---------------------------------------------------------------------------
// End-to-end CLI tests
// ---------------------------------------------------------------------------

#[test]
fn canonical_idl_init_fetch_upgrade_set_authority_and_close() -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let (auth_path, auth_addr) = generate_keypair_file(temp.path(), "authority.json");
    let (delegate_path, delegate_addr) = generate_keypair_file(temp.path(), "delegate.json");
    let (stranger_path, stranger_addr) = generate_keypair_file(temp.path(), "stranger.json");
    let (_, dest_addr) = generate_keypair_file(temp.path(), "destination.json");
    let (_, program_id) = generate_keypair_file(temp.path(), "program.json");

    let mut ledger = Ledger::new(true);
    ledger.add_funded_wallet(auth_addr, 10_000_000_000);
    ledger.add_funded_wallet(delegate_addr, 10_000_000_000);
    ledger.add_funded_wallet(stranger_addr, 10_000_000_000);
    ledger.add_upgradeable_program(program_id, Some(auth_addr));
    let server = MockRpcServer::start(ledger);

    let idl_v1 = json!({
        "address": program_id.to_string(),
        "name": "vault",
        "version": "0.1.0",
        "instructions": [{ "name": "deposit", "discriminator": [0] }]
    });
    let idl_v1_path = temp.path().join("vault_v1.json");
    fs::write(&idl_v1_path, serde_json::to_string_pretty(&idl_v1)?)?;

    // 0. Non-upgrade-authority canonical init fails early with `--non-canonical` suggestion (0 txs sent).
    let bad_init = quasar_bin()
        .args([
            "idl",
            "init",
            "-f",
            idl_v1_path.to_str().unwrap(),
            "-k",
            stranger_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(!bad_init.status.success());
    assert!(
        String::from_utf8_lossy(&bad_init.stderr).contains("--non-canonical"),
        "expected --non-canonical hint, got: {}",
        String::from_utf8_lossy(&bad_init.stderr)
    );
    assert_eq!(server.ledger.lock().unwrap().tx_count, 0);

    // 1. Initialize canonical IDL (with priority fee -> must include BOTH CU limit and CU price!)
    let out = quasar_bin()
        .args([
            "idl",
            "init",
            "-f",
            idl_v1_path.to_str().unwrap(),
            "-k",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
            "--priority-fee",
            "5000",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "idl init failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    {
        let guard = server.ledger.lock().unwrap();
        assert_eq!(guard.priority_fees_seen, vec![5000]);
        assert_eq!(guard.cu_limits_seen, vec![50_000]);
    }

    // 2. Fetch to stdout and verify exact JSON match
    let fetch_out =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(
        fetch_out.status.success(),
        "idl fetch failed: {}",
        String::from_utf8_lossy(&fetch_out.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&fetch_out.stdout)?, idl_v1);

    // 3. Fetch to file (-o)
    let fetched_file = temp.path().join("out/fetched.json");
    let fetch_file_out = quasar_bin()
        .args([
            "idl",
            "fetch",
            &program_id.to_string(),
            "-u",
            &server.url,
            "-o",
            fetched_file.to_str().unwrap(),
        ])
        .output()?;
    assert!(fetch_file_out.status.success());
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&fetched_file)?)?, idl_v1);

    // 4. Delegate authority via `idl set-authority`
    let set_auth_out = quasar_bin()
        .args([
            "idl",
            "set-authority",
            &program_id.to_string(),
            "--new-authority",
            &delegate_addr.to_string(),
            "-k",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        set_auth_out.status.success(),
        "idl set-authority failed: {}",
        String::from_utf8_lossy(&set_auth_out.stderr)
    );

    // 5. Upgrade using the delegated authority
    let idl_v2 = json!({
        "address": program_id.to_string(),
        "name": "vault",
        "version": "0.2.0",
        "instructions": [
            { "name": "deposit", "discriminator": [0] },
            { "name": "withdraw", "discriminator": [1] }
        ]
    });
    let idl_v2_path = temp.path().join("vault_v2.json");
    fs::write(&idl_v2_path, serde_json::to_string_pretty(&idl_v2)?)?;

    let upg_out = quasar_bin()
        .args([
            "idl",
            "upgrade",
            "-f",
            idl_v2_path.to_str().unwrap(),
            "-k",
            delegate_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        upg_out.status.success(),
        "idl upgrade by delegate failed: {}",
        String::from_utf8_lossy(&upg_out.stderr)
    );

    let fetch_v2 =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(fetch_v2.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&fetch_v2.stdout)?, idl_v2);

    // 6. Clear explicit authority (program upgrade authority retains control)
    let clear_out = quasar_bin()
        .args([
            "idl",
            "set-authority",
            &program_id.to_string(),
            "--clear",
            "-k",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(clear_out.status.success());
    assert!(
        String::from_utf8_lossy(&clear_out.stdout).contains("program upgrade authority retained")
    );

    // 7. Close canonical IDL account and reclaim rent to custom destination
    let close_out = quasar_bin()
        .args([
            "idl",
            "close",
            &program_id.to_string(),
            "--destination",
            &dest_addr.to_string(),
            "-k",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        close_out.status.success(),
        "idl close failed: {}",
        String::from_utf8_lossy(&close_out.stderr)
    );
    assert!(server.ledger.lock().unwrap().accounts.get(&dest_addr).unwrap().lamports > 0);

    // Subsequent fetch must fail cleanly.
    let fetch_after_close =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(!fetch_after_close.status.success());

    Ok(())
}

#[test]
fn large_idl_upgrade_uses_upstream_keypair_buffer_handoff_separate_payer_extend_and_trim()
-> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let (auth_path, auth_addr) = generate_keypair_file(temp.path(), "authority.json");
    let (payer_path, payer_addr) = generate_keypair_file(temp.path(), "payer.json");
    let (_, program_id) = generate_keypair_file(temp.path(), "program.json");

    let mut ledger = Ledger::new(true);
    ledger.add_funded_wallet(auth_addr, 0); // Authority has 0 lamports — payer funds everything!
    ledger.add_funded_wallet(payer_addr, 50_000_000_000);
    ledger.add_upgradeable_program(program_id, Some(auth_addr));
    let server = MockRpcServer::start(ledger);

    let large_instructions: Vec<Value> = (0..180)
        .map(|i| {
            json!({
                "name": format!("instruction_with_descriptive_name_{i:03}"),
                "discriminator": [i as u8],
                "docs": format!("Handler {i} executing deterministic account transitions in Quasar")
            })
        })
        .collect();
    let large_idl = json!({
        "address": program_id.to_string(),
        "name": "large_program",
        "version": "1.0.0",
        "instructions": large_instructions,
    });
    let large_path = temp.path().join("large.json");
    let large_str = serde_json::to_string(&large_idl)?;
    assert!(large_str.len() > 15_000, "test IDL should exceed 15 KB");
    fs::write(&large_path, &large_str)?;

    // 1. Multi-chunk PDA-buffer init with separate `--payer` and `--keypair`
    let init_out = quasar_bin()
        .args([
            "idl",
            "init",
            "-f",
            large_path.to_str().unwrap(),
            "--compression",
            "none",
            "-k",
            auth_path.to_str().unwrap(),
            "--payer",
            payer_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        init_out.status.success(),
        "large idl init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let fetched =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(fetched.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&fetched.stdout)?, large_idl);

    // 2. Shrink via upgrade -> triggers `Trim` to reclaim excess rent to `--payer`
    let small_idl = json!({
        "address": program_id.to_string(),
        "name": "large_program",
        "version": "1.0.1",
        "instructions": []
    });
    let small_path = temp.path().join("small.json");
    fs::write(&small_path, serde_json::to_string(&small_idl)?)?;

    let shrink_out = quasar_bin()
        .args([
            "idl",
            "upgrade",
            "-f",
            small_path.to_str().unwrap(),
            "--compression",
            "none",
            "-k",
            auth_path.to_str().unwrap(),
            "--payer",
            payer_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        shrink_out.status.success(),
        "shrink upgrade failed: {}",
        String::from_utf8_lossy(&shrink_out.stderr)
    );
    assert!(server.ledger.lock().unwrap().trim_count >= 1, "shrinking upgrade should invoke Trim");

    // 3. Grow back from tiny -> > 15 KB using upstream keypair buffer handoff:
    //    CreateAccount + Allocate(buf, authority=buf) + SetAuthority(buf -> auth) + Write + Extend + SetData + Close
    let grow_out = quasar_bin()
        .args([
            "idl",
            "upgrade",
            "-f",
            large_path.to_str().unwrap(),
            "--compression",
            "none",
            "-k",
            auth_path.to_str().unwrap(),
            "--payer",
            payer_path.to_str().unwrap(),
            "--priority-fee",
            "5000",
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        grow_out.status.success(),
        "large grow upgrade failed: {}",
        String::from_utf8_lossy(&grow_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&grow_out.stderr).contains("staging buffer"),
        "expected staging buffer address to be printed for recovery visibility"
    );

    {
        let guard = server.ledger.lock().unwrap();
        assert!(guard.extend_count >= 2, "growing by >15 KB must invoke Extend");
        let leftover_buffers = guard
            .accounts
            .values()
            .filter(|a| {
                a.owner == PMP_PROGRAM_ID
                    && a.data.first().copied() == Some(AccountDiscriminator::Buffer as u8)
            })
            .count();
        assert_eq!(leftover_buffers, 0, "temporary keypair buffer must be closed atomically");
    }

    let fetched_again =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(fetched_again.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&fetched_again.stdout)?, large_idl);

    Ok(())
}

#[test]
fn set_authority_clear_guards_frozen_program_and_close_recovers_orphaned_buffer_and_closed_program()
-> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let (auth_path, auth_addr) = generate_keypair_file(temp.path(), "authority.json");
    let (delegate_path, delegate_addr) = generate_keypair_file(temp.path(), "delegate.json");
    let (_, program_id) = generate_keypair_file(temp.path(), "program.json");
    let (_, orphan_buf_addr) = generate_keypair_file(temp.path(), "orphan_buf.json");

    let mut ledger = Ledger::new(true);
    ledger.add_funded_wallet(auth_addr, 10_000_000_000);
    ledger.add_funded_wallet(delegate_addr, 10_000_000_000);
    // Start with active upgrade authority, initialize & delegate, then freeze the program!
    ledger.add_upgradeable_program(program_id, Some(auth_addr));

    // Also plant an orphaned PMP buffer owned by `delegate_addr`.
    let mut buf_data = vec![0u8; HEADER_LEN + 128];
    buf_data[0] = AccountDiscriminator::Buffer as u8;
    buf_data[33..65].copy_from_slice(delegate_addr.as_ref());
    ledger.accounts.insert(
        orphan_buf_addr,
        SimAccount {
            lamports: Ledger::rent_for(buf_data.len()),
            owner: PMP_PROGRAM_ID,
            executable: false,
            data: buf_data,
        },
    );

    let server = MockRpcServer::start(ledger);

    // Recover orphaned buffer via `quasar idl close --buffer <ADDRESS>`
    let close_buf = quasar_bin()
        .args([
            "idl",
            "close",
            "--buffer",
            &orphan_buf_addr.to_string(),
            "-k",
            delegate_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        close_buf.status.success(),
        "close --buffer failed: {}",
        String::from_utf8_lossy(&close_buf.stderr)
    );
    assert!(!server.ledger.lock().unwrap().accounts.contains_key(&orphan_buf_addr));

    // Initialize canonical IDL and delegate explicit authority to `delegate_addr`.
    let idl_path = temp.path().join("frozen.json");
    fs::write(&idl_path, serde_json::to_string(&json!({ "name": "frozen", "version": "0.1.0" }))?)?;

    assert!(
        quasar_bin()
            .args([
                "idl",
                "init",
                &program_id.to_string(),
                "-f",
                idl_path.to_str().unwrap(),
                "-k",
                auth_path.to_str().unwrap(),
                "-u",
                &server.url,
            ])
            .output()?
            .status
            .success()
    );
    assert!(
        quasar_bin()
            .args([
                "idl",
                "set-authority",
                &program_id.to_string(),
                "--new-authority",
                &delegate_addr.to_string(),
                "-k",
                auth_path.to_str().unwrap(),
                "-u",
                &server.url,
            ])
            .output()?
            .status
            .success()
    );

    // Freeze program (revoke Loader v3 upgrade authority).
    let pd_addr = derive_program_data_pda(&program_id);
    server.ledger.lock().unwrap().accounts.get_mut(&pd_addr).unwrap().data[12] = 0;

    // `set-authority --clear` WITHOUT `--force` must be refused!
    let clear_refused = quasar_bin()
        .args([
            "idl",
            "set-authority",
            &program_id.to_string(),
            "--clear",
            "-k",
            delegate_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(!clear_refused.status.success());
    assert!(
        String::from_utf8_lossy(&clear_refused.stderr).contains("--force"),
        "expected --force guard message, got: {}",
        String::from_utf8_lossy(&clear_refused.stderr)
    );

    // Even if the target program itself is closed, the explicit delegate can still close the metadata account!
    server.ledger.lock().unwrap().accounts.remove(&program_id);
    let close_after_prog_removed = quasar_bin()
        .args([
            "idl",
            "close",
            &program_id.to_string(),
            "-k",
            delegate_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        close_after_prog_removed.status.success(),
        "explicit authority should be able to close metadata after program closes: {}",
        String::from_utf8_lossy(&close_after_prog_removed.stderr)
    );

    Ok(())
}

#[test]
fn non_canonical_idl_lifecycle_works_for_third_party_authority() -> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let (_, upgrade_auth) = generate_keypair_file(temp.path(), "upgrade_auth.json");
    let (third_party_path, third_party_addr) =
        generate_keypair_file(temp.path(), "third_party.json");
    let (_, program_id) = generate_keypair_file(temp.path(), "program.json");

    let mut ledger = Ledger::new(true);
    ledger.add_funded_wallet(third_party_addr, 10_000_000_000);
    ledger.add_upgradeable_program(program_id, Some(upgrade_auth));
    let server = MockRpcServer::start(ledger);

    let idl = json!({
        "address": program_id.to_string(),
        "name": "community_idl",
        "version": "0.1.0",
        "instructions": []
    });
    let idl_path = temp.path().join("community.json");
    fs::write(&idl_path, serde_json::to_string(&idl)?)?;

    let init_out = quasar_bin()
        .args([
            "idl",
            "init",
            "--non-canonical",
            "-f",
            idl_path.to_str().unwrap(),
            "-k",
            third_party_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(
        init_out.status.success(),
        "non-canonical init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    // Canonical fetch must NOT find it.
    let canonical_fetch =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(!canonical_fetch.status.success());

    // Non-canonical fetch with `--authority <pubkey>` finds it.
    let non_canonical_fetch = quasar_bin()
        .args([
            "idl",
            "fetch",
            &program_id.to_string(),
            "--authority",
            &third_party_addr.to_string(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(non_canonical_fetch.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&non_canonical_fetch.stdout)?, idl);

    // Close non-canonical account.
    let close_out = quasar_bin()
        .args([
            "idl",
            "close",
            &program_id.to_string(),
            "--non-canonical",
            "-k",
            third_party_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .output()?;
    assert!(close_out.status.success());

    Ok(())
}

#[test]
fn fetch_decompresses_third_party_gzip_idl_and_rejects_unsupported_sources()
-> Result<(), Box<dyn Error>> {
    let temp = tempdir()?;
    let (_, program_id) = generate_keypair_file(temp.path(), "program.json");

    let mut ledger = Ledger::new(true);
    let gz_idl = json!({ "name": "gzip_idl", "version": "1.0.0" });
    let mut gz = GzEncoder::new(Vec::new(), FlateCompression::best());
    gz.write_all(&serde_json::to_vec(&gz_idl)?)?;
    let gz_bytes = gz.finish()?;

    let (pda, _) = derive_metadata_pda(&program_id, None, &IDL_SEED_BYTES);
    let mut meta = vec![0u8; HEADER_LEN + gz_bytes.len()];
    meta[0] = AccountDiscriminator::Metadata as u8;
    meta[1..33].copy_from_slice(program_id.as_ref());
    meta[65] = 1;
    meta[66] = 1;
    meta[67..83].copy_from_slice(&IDL_SEED_BYTES);
    meta[83] = Encoding::Utf8 as u8;
    meta[84] = Compression::Gzip as u8;
    meta[85] = Format::Json as u8;
    meta[86] = DataSource::Direct as u8;
    meta[87..91].copy_from_slice(&(gz_bytes.len() as u32).to_le_bytes());
    meta[HEADER_LEN..].copy_from_slice(&gz_bytes);
    ledger.accounts.insert(
        pda,
        SimAccount {
            lamports: Ledger::rent_for(meta.len()),
            owner: PMP_PROGRAM_ID,
            executable: false,
            data: meta,
        },
    );

    let server = MockRpcServer::start(ledger);

    let out =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(out.status.success(), "gzip fetch failed: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout)?, gz_idl);

    // Non-Direct data sources return a clear error.
    server.ledger.lock().unwrap().accounts.get_mut(&pda).unwrap().data[86] = DataSource::Url as u8;
    let url_err =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert!(!url_err.status.success());
    assert!(
        String::from_utf8_lossy(&url_err.stderr).contains("unsupported PMP IDL data source"),
        "expected clear unsupported data source error, got: {}",
        String::from_utf8_lossy(&url_err.stderr)
    );

    Ok(())
}

#[cfg(unix)]
#[test]
fn deploy_auto_uploads_idl_aligns_payer_handles_failures_non_fatally_and_skips_missing_pmp()
-> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempdir()?;
    let project_dir = temp.path().join("demo");
    fs::create_dir_all(project_dir.join("target/deploy"))?;
    fs::create_dir_all(project_dir.join("target/idl"))?;

    fs::write(
        project_dir.join("Quasar.toml"),
        r#"[project]
name = "demo"

[toolchain]
type = "solana"

[testing]
language = "rust"

[clients]
path = "target/client"
languages = ["rust"]
"#,
    )?;
    fs::write(project_dir.join("target/deploy/demo.so"), b"fake-sbf-binary")?;

    let (auth_path, auth_addr) = generate_keypair_file(temp.path(), "authority.json");
    let (default_payer_path, default_payer_addr) =
        generate_keypair_file(temp.path(), "default_payer.json");
    let (wrong_auth_path, wrong_auth_addr) = generate_keypair_file(temp.path(), "wrong_auth.json");
    let (_, program_id) =
        generate_keypair_file(&project_dir.join("target/deploy"), "demo-keypair.json");

    // Configure `~/.config/solana/cli/config.yml` under a temp HOME pointing to
    // `default_payer_path` to verify `--upgrade-authority` alone charges the configured payer.
    let fake_home = temp.path().join("home");
    let solana_cfg_dir = fake_home.join(".config/solana/cli");
    fs::create_dir_all(&solana_cfg_dir)?;
    fs::write(
        solana_cfg_dir.join("config.yml"),
        format!("keypair_path: {}\n", default_payer_path.display()),
    )?;

    // Stub `solana` binary in temp PATH.
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    let solana_stub = bin_dir.join("solana");
    fs::write(&solana_stub, format!("#!/bin/sh\necho \"Program Id: {program_id}\"\n"))?;
    fs::set_permissions(&solana_stub, fs::Permissions::from_mode(0o755))?;
    let path_env = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());

    let mut ledger = Ledger::new(true);
    ledger.add_funded_wallet(auth_addr, 0); // Upgrade authority has 0 SOL!
    ledger.add_funded_wallet(default_payer_addr, 10_000_000_000); // Configured default payer funds it!
    ledger.add_funded_wallet(wrong_auth_addr, 10_000_000_000);
    ledger.add_upgradeable_program(program_id, Some(auth_addr));
    let server = MockRpcServer::start(ledger);

    let idl_v1 = json!({
        "address": program_id.to_string(),
        "name": "demo",
        "version": "0.1.0",
        "instructions": [{ "name": "ping", "discriminator": [0] }]
    });
    fs::write(project_dir.join("target/idl/demo.json"), serde_json::to_string_pretty(&idl_v1)?)?;

    // A. First deploy with `--upgrade-authority` alone: authority signs, configured payer pays!
    let deploy1 = quasar_bin()
        .args([
            "deploy",
            "--skip-build",
            "--upgrade-authority",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .current_dir(&project_dir)
        .env("PATH", &path_env)
        .env("HOME", &fake_home)
        .output()?;
    assert!(
        deploy1.status.success(),
        "first deploy failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&deploy1.stdout),
        String::from_utf8_lossy(&deploy1.stderr)
    );
    let tx_after_first = server.ledger.lock().unwrap().tx_count;
    assert_eq!(tx_after_first, 1);

    let fetched1 =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert_eq!(serde_json::from_slice::<Value>(&fetched1.stdout)?, idl_v1);

    // B. Second deploy with identical IDL skips redundant transactions.
    let deploy2 = quasar_bin()
        .args([
            "deploy",
            "--skip-build",
            "--upgrade-authority",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .current_dir(&project_dir)
        .env("PATH", &path_env)
        .env("HOME", &fake_home)
        .output()?;
    assert!(deploy2.status.success());
    assert!(
        String::from_utf8_lossy(&deploy2.stdout).contains("IDL already up to date"),
        "expected up-to-date message, got: {}",
        String::from_utf8_lossy(&deploy2.stdout)
    );
    assert_eq!(server.ledger.lock().unwrap().tx_count, tx_after_first);

    // C. Third deploy with updated IDL automatically upgrades on-chain IDL.
    let idl_v2 = json!({
        "address": program_id.to_string(),
        "name": "demo",
        "version": "0.2.0",
        "instructions": [{ "name": "pong", "discriminator": [1] }]
    });
    fs::write(project_dir.join("target/idl/demo.json"), serde_json::to_string_pretty(&idl_v2)?)?;

    let deploy3 = quasar_bin()
        .args([
            "deploy",
            "--skip-build",
            "--upgrade-authority",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .current_dir(&project_dir)
        .env("PATH", &path_env)
        .env("HOME", &fake_home)
        .output()?;
    assert!(deploy3.status.success());
    let fetched2 =
        quasar_bin().args(["idl", "fetch", &program_id.to_string(), "-u", &server.url]).output()?;
    assert_eq!(serde_json::from_slice::<Value>(&fetched2.stdout)?, idl_v2);

    // D. Deploy where IDL upload fails (wrong authority) prints warning with retry command and still exits 0.
    let idl_v3 = json!({
        "address": program_id.to_string(),
        "name": "demo",
        "version": "0.3.0",
        "instructions": []
    });
    fs::write(project_dir.join("target/idl/demo.json"), serde_json::to_string_pretty(&idl_v3)?)?;

    let deploy_warn = quasar_bin()
        .args([
            "deploy",
            "--skip-build",
            "-k",
            wrong_auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .current_dir(&project_dir)
        .env("PATH", &path_env)
        .output()?;
    assert!(
        deploy_warn.status.success(),
        "post-deploy IDL failure should warn without failing the already-deployed binary"
    );
    assert!(
        String::from_utf8_lossy(&deploy_warn.stderr)
            .contains("Program deployed, but IDL upload failed"),
        "expected non-fatal post-deploy warning, got: {}",
        String::from_utf8_lossy(&deploy_warn.stderr)
    );

    // E. Deploy with `--no-idl` skips upload entirely.
    let tx_before_no_idl = server.ledger.lock().unwrap().tx_count;
    let deploy_no_idl = quasar_bin()
        .args([
            "deploy",
            "--skip-build",
            "--no-idl",
            "-k",
            auth_path.to_str().unwrap(),
            "-u",
            &server.url,
        ])
        .current_dir(&project_dir)
        .env("PATH", &path_env)
        .output()?;
    assert!(deploy_no_idl.status.success());
    assert_eq!(server.ledger.lock().unwrap().tx_count, tx_before_no_idl);

    // F. Deploy against a cluster without PMP skips BEFORE loading local JSON keypairs (so
    //    even an unreadable/hardware keypair path like `usb://ledger` succeeds cleanly!).
    let mut no_pmp_ledger = Ledger::new(false);
    no_pmp_ledger.add_upgradeable_program(program_id, Some(auth_addr));
    let no_pmp_server = MockRpcServer::start(no_pmp_ledger);

    let deploy_no_pmp = quasar_bin()
        .args(["deploy", "--skip-build", "-k", "usb://ledger", "-u", &no_pmp_server.url])
        .current_dir(&project_dir)
        .env("PATH", &path_env)
        .output()?;
    assert!(
        deploy_no_pmp.status.success(),
        "deploy without PMP should skip before loading keypair, stderr: {}",
        String::from_utf8_lossy(&deploy_no_pmp.stderr)
    );
    assert!(
        String::from_utf8_lossy(&deploy_no_pmp.stdout).contains("not deployed"),
        "expected missing PMP warning, got: {}",
        String::from_utf8_lossy(&deploy_no_pmp.stdout)
    );

    Ok(())
}
